//! Mixyard: request checks for the loopback-only control API.
//!
//! The API binds to 127.0.0.1 only, and it answers only the user who runs the daemon: the kernel
//! knows which user owns the other end of a loopback connection ([`belongs_to`]), so no password
//! or token is needed. A web page the user visits can still reach loopback ports from their
//! browser, so every request must also:
//!
//! - name exactly `127.0.0.1:<port>` in `Host`, the address the daemon binds and the UI is opened
//!   at. A DNS-rebinding page (attacker hostname that resolves to 127.0.0.1) sends its own
//!   hostname and is rejected. `localhost` is not served either: it can resolve to `::1`, where
//!   another program may serve pages under the same `http://localhost:<port>` origin and later
//!   reach the daemon when the browser falls back to IPv4. Opening a page at `localhost` or
//!   `[::1]` leads to the same page at `127.0.0.1` ([`own_page`]), the API answers neither;
//! - carry no `Origin`, or exactly `http://127.0.0.1:<port>`. Browsers send `Origin` on
//!   cross-origin requests, on every POST and on every WebSocket upgrade, so a cross-site page
//!   cannot send commands or open the status/meter sockets. Non-browser clients (the CLI's
//!   `--use-http`, curl) send no `Origin`.
//!
//! A request with more than one `Host` or more than one `Origin` field is rejected: only one
//! value could be checked, and a server or proxy behind it might act on another.
//!
//! Every response also forbids framing (`frame-ancestors 'none'`, `X-Frame-Options: DENY`): a
//! foreign page that embeds the UI could otherwise trick the user into clicking its controls,
//! and those requests would carry the UI's own origin.

use actix_web::HttpResponse;
use actix_web::body::MessageBody;
use actix_web::dev::{Extensions, ServiceRequest, ServiceResponse};
use actix_web::http::header::{
    ACCEPT, CONTENT_SECURITY_POLICY, ContentType, HOST, HeaderMap, HeaderValue, LOCATION, ORIGIN,
    UPGRADE, X_FRAME_OPTIONS,
};
use actix_web::http::{Method, Uri};
use actix_web::middleware::Next;
use actix_web::rt::net::TcpStream;
use log::warn;
use std::any::Any;
use std::net::{Ipv4Addr, SocketAddr};

/// The one host the daemon answers to (it binds this address only).
const OWN_HOST: &str = "127.0.0.1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    OtherUser,
    UnknownUser,
    /// At `[::1]`, where only pages are sent on.
    OtherAddress,
    MissingHost,
    RepeatedHeader,
    ForeignHost,
    ForeignOrigin,
}

impl Rejection {
    fn message(&self) -> &'static str {
        match self {
            Rejection::OtherUser => "Forbidden: another user runs this Mixyard daemon",
            Rejection::UnknownUser => {
                "Forbidden: Mixyard cannot tell which user connects (see the daemon's log)"
            }
            Rejection::MissingHost => "Forbidden: missing Host header",
            Rejection::RepeatedHeader => "Forbidden: repeated Host or Origin header",
            Rejection::OtherAddress | Rejection::ForeignHost => {
                "Forbidden: this API only answers at 127.0.0.1"
            }
            Rejection::ForeignOrigin => "Forbidden: cross-origin requests are not accepted",
        }
    }
}

fn is_own_authority(authority: &str, port: u16) -> bool {
    authority == format!("{OWN_HOST}:{port}")
}

/// Where a page opened at another name of this machine is: `Some` for a page, not the API, asked
/// for at `localhost` or `[::1]` with the daemon's port. The answer tells and changes nothing.
fn own_page(method: &Method, host: Option<&str>, uri: &Uri, port: u16) -> Option<String> {
    let same_machine = ["localhost", "[::1]"]
        .iter()
        .any(|name| host.is_some_and(|host| host.eq_ignore_ascii_case(&format!("{name}:{port}"))));
    let page = [Method::GET, Method::HEAD].contains(method)
        && uri.path().starts_with('/')
        && !uri.path().starts_with("/api");
    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    (same_machine && page).then(|| format!("http://{OWN_HOST}:{port}{path}"))
}

/// The answer to a refused request: for someone who opened a page a page, with a link to the
/// right address if that was the mistake.
fn refusal(rejection: Rejection, headers: &HeaderMap, port: u16) -> HttpResponse {
    let wants_page = (headers.get(ACCEPT))
        .and_then(|accept| accept.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"));
    if !wants_page {
        return HttpResponse::Forbidden().body(rejection.message());
    }
    let (title, text) = match rejection {
        Rejection::ForeignHost | Rejection::OtherAddress => (
            "Mixyard is at another address",
            format!(
                "For your safety Mixyard answers only at its own address: \
                 <a href=\"http://{OWN_HOST}:{port}/\">http://{OWN_HOST}:{port}/</a>"
            ),
        ),
        _ => ("Mixyard refused this page", rejection.message().to_string()),
    };
    HttpResponse::Forbidden()
        .content_type(ContentType::html())
        .body(format!(
            "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title>\
             <style>body{{background:#111;color:#eee;font:18px/1.5 sans-serif;max-width:36em;\
             margin:15vh auto;padding:0 1em}}a{{color:#8cf}}</style>\
             <h1>{title}</h1><p>{text}</p></html>\n"
        ))
}

/// The states of a client that got its connection, as the kernel prints them: ESTABLISHED, and
/// FIN_WAIT1 and 2 after it sent all it has to say. Not SYN_SENT: that one has no connection yet.
const CONNECTED: [&str; 3] = ["01", "04", "05"];

/// Whether the kernel lists user `uid` as the owner of the socket at `peer` with an open
/// connection to 127.0.0.1:`port`. `tables` are the contents of `/proc/self/net/tcp` and `tcp6`;
/// a client that uses an IPv6 socket for an IPv4 address is in the second. A closed socket
/// belongs to nobody (the kernel shows user 0 without a socket inode for it).
fn belongs_to(uid: u32, peer: SocketAddr, port: u16, tables: &[String]) -> bool {
    let SocketAddr::V4(peer) = peer else {
        return false;
    };
    // An address is printed as the number its bytes make in this machine's order.
    let hex = |ip: Ipv4Addr| format!("{:08X}", u32::from_ne_bytes(ip.octets()));
    let mapped = format!("{:016X}{:08X}", 0, u32::from_ne_bytes([0, 0, 0xff, 0xff]));
    let end = |ip: Ipv4Addr, port: u16| {
        let short = format!("{}:{port:04X}", hex(ip));
        [format!("{mapped}{short}"), short]
    };
    let (local, remote) = (end(*peer.ip(), peer.port()), end(Ipv4Addr::LOCALHOST, port));
    // sl local_address rem_address st tx_queue:rx_queue tr:tm->when retrnsmt uid timeout inode
    tables.iter().flat_map(|table| table.lines()).any(|line| {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        fields.len() > 9
            && local.iter().any(|end| end == fields[1])
            && remote.iter().any(|end| end == fields[2])
            && CONNECTED.contains(&fields[3])
            && fields[7].parse() == Ok(uid)
            && fields[9] != "0"
    })
}

/// Whether the kernel shows `uid` for this user only. In a user namespace that maps just some
/// users, it shows all the others as the overflow user.
fn is_unique(uid: u32, uid_map: &str, overflow: &str) -> bool {
    let every_user = uid_map
        .split_ascii_whitespace()
        .eq(["0", "0", "4294967295"]);
    every_user
        || overflow
            .trim()
            .parse()
            .is_ok_and(|overflow: u32| overflow != uid)
}

/// What [`check_user`] said about a connection.
struct UserVerdict(Result<(), Rejection>);

/// For `HttpServer::on_connect`: checks a new connection's user, once, before its first request.
pub(crate) fn note_user(connection: &dyn Any, data: &mut Extensions) {
    let verdict = match connection.downcast_ref::<TcpStream>() {
        Some(stream) => check_user(stream, socket_tables),
        None => Err(Rejection::UnknownUser),
    };
    data.insert(UserVerdict(verdict));
}

fn read(path: &str) -> Result<String, Rejection> {
    std::fs::read_to_string(path).map_err(|e| {
        warn!("[HTTP] Cannot read {path}: {e}");
        Rejection::UnknownUser
    })
}

/// The kernel's lists of TCP sockets, for [`belongs_to`]. The second is missing without IPv6.
fn socket_tables() -> Result<[String; 2], Rejection> {
    Ok([
        read("/proc/self/net/tcp")?,
        std::fs::read_to_string("/proc/self/net/tcp6").unwrap_or_default(),
    ])
}

/// Accepts the daemon's own user as the client of a connection. Anything unclear is a no.
fn check_user(
    stream: &TcpStream,
    tables: impl FnOnce() -> Result<[String; 2], Rejection>,
) -> Result<(), Rejection> {
    let peer = |stream: &TcpStream| stream.peer_addr().map_err(|_| Rejection::UnknownUser);
    let client = peer(stream)?;
    if client.is_ipv6() {
        return Err(Rejection::OtherAddress);
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if !is_unique(
        uid,
        &read("/proc/self/uid_map")?,
        // Not there when a service sees only the process part of /proc: then unclear, unless
        // every user is mapped.
        &std::fs::read_to_string("/proc/sys/kernel/overflowuid").unwrap_or_default(),
    ) {
        warn!("[HTTP] In this user namespace, user {uid} stands for others too");
        return Err(Rejection::UnknownUser);
    }
    let tables = tables()?;
    let port = stream
        .local_addr()
        .map_err(|_| Rejection::UnknownUser)?
        .port();
    if !belongs_to(uid, client, port, &tables) {
        return Err(Rejection::OtherUser);
    }
    // Still connected (a reset socket has no peer), so the entry was this connection's and not
    // that of a later one from the same port.
    peer(stream).map(|_| ())
}

/// Decide whether a request may reach the control API.
pub(crate) fn check_request(
    host: Option<&str>,
    origin: Option<&str>,
    port: u16,
) -> Result<(), Rejection> {
    let host = host.ok_or(Rejection::MissingHost)?;
    if !is_own_authority(host, port) {
        return Err(Rejection::ForeignHost);
    }
    if let Some(origin) = origin {
        // The UI is served over plain HTTP from this daemon, so its origin is
        // `http://127.0.0.1:<port>`. `null`, other schemes, hosts and ports are foreign.
        let own_origin = origin
            .strip_prefix("http://")
            .is_some_and(|authority| is_own_authority(authority, port));
        if !own_origin {
            return Err(Rejection::ForeignOrigin);
        }
    }
    Ok(())
}

/// actix middleware applying [`check_request`] to every request, static files included.
pub(crate) async fn loopback_guard(
    req: ServiceRequest,
    next: Next<impl MessageBody + 'static>,
) -> Result<ServiceResponse<impl MessageBody>, actix_web::Error> {
    let values = |name: actix_web::http::header::HeaderName| {
        req.headers()
            .get_all(name)
            .map(|value| value.to_str().unwrap_or("\u{fffd}"))
            .collect::<Vec<_>>()
    };
    let (hosts, origins) = (values(HOST), values(ORIGIN));
    let own_page = match (hosts.as_slice(), req.headers().contains_key(UPGRADE)) {
        ([host], false) if origins.len() < 2 => {
            own_page(req.method(), Some(host), req.uri(), crate::http_port())
        }
        _ => None,
    };
    if let Some(page) = own_page {
        // Not kept by the browser: another program may use the port one day.
        let response = HttpResponse::TemporaryRedirect()
            .insert_header((LOCATION, page))
            .finish();
        let mut response = req.into_response(response).map_into_right_body();
        forbid_framing(response.headers_mut());
        return Ok(response);
    }
    let user = match req.conn_data::<UserVerdict>() {
        Some(UserVerdict(verdict)) => *verdict,
        // Every connection has a verdict; requests made by unit tests have no connection.
        None if cfg!(test) => Ok(()),
        None => Err(Rejection::UnknownUser),
    };
    let verdict = if let Err(rejection) = user {
        Err(rejection)
    } else if hosts.len() > 1 || origins.len() > 1 {
        Err(Rejection::RepeatedHeader)
    } else {
        check_request(
            hosts.first().copied(),
            origins.first().copied(),
            crate::http_port(),
        )
    };
    if let Err(rejection) = verdict {
        warn!(
            "[HTTP] Rejected {} {} (Host {:?}, Origin {:?}): {:?}",
            req.method(),
            req.path(),
            hosts,
            origins,
            rejection
        );
        let response = refusal(rejection, req.headers(), crate::http_port());
        let mut response = req.into_response(response).map_into_right_body();
        forbid_framing(response.headers_mut());
        return Ok(response);
    }
    next.call(req).await.map(|mut response| {
        forbid_framing(response.headers_mut());
        response.map_into_left_body()
    })
}

fn forbid_framing(headers: &mut HeaderMap) {
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 6498;

    #[test]
    fn the_overflow_user_counts_only_where_every_user_is_mapped() {
        let (host, container) = ("         0          0 4294967295\n", " 65534 100000 1\n");
        assert!(is_unique(1000, host, "65534\n"));
        assert!(is_unique(65534, host, "65534\n"));
        assert!(is_unique(1000, container, "65534\n"));
        assert!(!is_unique(65534, container, "65534\n"));
        assert!(!is_unique(1000, container, ""));
    }

    #[test]
    #[cfg(target_endian = "little")]
    fn only_the_owner_of_the_connection_is_served() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1962 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 901 1 0 100 0 0 10 0
   1: 0100007F:1962 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 902 1 0 20 4 30 10 -1
   2: 0100007F:C350 0100007F:1962 01 00000000:00000000 00:00000000 00000000  1001        0 903 1 0 20 4 30 10 -1
   3: 0100007F:C351 0100007F:1962 01 00000000:00000000 00:00000000 00000000  1000        0 904 1 0 20 4 30 10 -1
   4: 0100007F:C352 0100007F:1962 06 00000000:00000000 03:00000F00 00000000     0        0 0 3 0
   5: 0100007F:C353 0100007F:0050 01 00000000:00000000 00:00000000 00000000  1000        0 905 1 0 20 4 30 10 -1
   6: 0100007F:C356 0100007F:1962 02 00000000:00000000 00:00000000 00000000  1000        0 907 1 0 20 4 30 10 -1
";
        let tcp6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0000000000000000FFFF00000100007F:C354 0000000000000000FFFF00000100007F:1962 01 00000000:00000000 00:00000000 00000000  1000        0 906 1 0 20 4 30 10 -1
";
        let tables = [tcp.to_string(), tcp6.to_string()];
        let owned = |uid, port| {
            let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            belongs_to(uid, peer, PORT, &tables)
        };
        assert!(owned(1000, 50001));
        assert!(owned(1000, 50004), "an IPv6 socket with a mapped address");
        // The daemon's own end of the same connection does not count.
        assert!(!owned(1000, 50000), "another user's connection");
        assert!(owned(1001, 50000));
        assert!(
            !owned(0, 50002),
            "a closed connection is nobody's, not root's"
        );
        assert!(!owned(1000, 50003), "a connection to another port");
        assert!(!owned(1000, 50006), "a connection still being made");
        assert!(!owned(1000, 50005), "an unknown connection");
    }

    #[test]
    fn the_kernel_lists_a_real_connection_with_its_user() {
        for client_is_v6 in [false, true] {
            let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let to: SocketAddr = if client_is_v6 {
                (Ipv4Addr::LOCALHOST.to_ipv6_mapped(), port).into()
            } else {
                (Ipv4Addr::LOCALHOST, port).into()
            };
            let Ok(_client) = std::net::TcpStream::connect(to) else {
                assert!(client_is_v6, "no IPv4 loopback");
                continue; // a machine without IPv6
            };
            let (_server, peer) = listener.accept().unwrap();
            let tables = ["/proc/net/tcp", "/proc/net/tcp6"]
                .map(|path| std::fs::read_to_string(path).unwrap_or_default());
            // SAFETY: geteuid has no preconditions and cannot fail.
            let uid = unsafe { libc::geteuid() };
            assert!(belongs_to(uid, peer, port, &tables));
            assert!(!belongs_to(uid + 1, peer, port, &tables));
        }
    }

    #[actix_web::test]
    async fn a_connection_that_was_reset_is_nobodys() {
        let listener = actix_web::rt::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let to = listener.local_addr().unwrap();
        let client = std::net::TcpStream::connect(to).unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        assert_eq!(check_user(&stream, socket_tables), Ok(()));
        client.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(check_user(&stream, socket_tables), Ok(()), "it still reads");
        // Closing with unread data resets the connection: here right after it was listed.
        stream.writable().await.unwrap();
        stream.try_write(b"unread").unwrap();
        let mut byte = [0];
        client.peek(&mut byte).unwrap();
        let listed_then_reset = || {
            let tables = socket_tables();
            drop(client);
            tables
        };
        assert_eq!(
            check_user(&stream, listed_then_reset),
            Err(Rejection::UnknownUser)
        );
    }

    #[test]
    fn accepts_the_ui_and_local_tools() {
        // The same-origin UI, and clients that send no Origin.
        assert_eq!(check_request(Some("127.0.0.1:6498"), None, PORT), Ok(()));
        assert_eq!(
            check_request(Some("127.0.0.1:6498"), Some("http://127.0.0.1:6498"), PORT),
            Ok(())
        );
    }

    #[test]
    fn rejects_other_loopback_names() {
        // `localhost` can resolve to ::1, where another program may serve pages under the same
        // origin; at `[::1]` this daemon only sends pages on.
        for host in ["localhost:6498", "LocalHost:6498", "[::1]:6498"] {
            assert_eq!(
                check_request(Some(host), None, PORT),
                Err(Rejection::ForeignHost),
                "{host}"
            );
            let origin = format!("http://{host}");
            assert_eq!(
                check_request(Some(host), Some(&origin), PORT),
                Err(Rejection::ForeignHost),
                "{host}"
            );
        }
        for origin in ["http://[::1]:6498", "http://localhost:6498"] {
            assert_eq!(
                check_request(Some("127.0.0.1:6498"), Some(origin), PORT),
                Err(Rejection::ForeignOrigin),
                "{origin}"
            );
        }
    }

    #[test]
    fn rejects_dns_rebinding() {
        // An attacker's hostname resolving to 127.0.0.1: the browser sends that name as Host
        // and treats the page as same-origin, so the Origin check alone would not catch it.
        assert_eq!(
            check_request(
                Some("rebind.example:6498"),
                Some("http://rebind.example:6498"),
                PORT
            ),
            Err(Rejection::ForeignHost)
        );
        assert_eq!(
            check_request(Some("rebind.example:6498"), None, PORT),
            Err(Rejection::ForeignHost)
        );
        // A LAN address in Host is not loopback either.
        assert_eq!(
            check_request(Some("192.168.1.20:6498"), None, PORT),
            Err(Rejection::ForeignHost)
        );
        assert_eq!(check_request(None, None, PORT), Err(Rejection::MissingHost));
    }

    #[test]
    fn rejects_cross_origin_browser_requests() {
        for origin in [
            "http://evil.example",
            "null",
            // Another local web app (different port) is a different origin.
            "http://127.0.0.1:8080",
            "http://localhost",
            "https://127.0.0.1:6498",
            "http://127.0.0.1:6498.evil.example",
        ] {
            assert_eq!(
                check_request(Some("127.0.0.1:6498"), Some(origin), PORT),
                Err(Rejection::ForeignOrigin),
                "{origin}"
            );
        }
    }

    #[test]
    fn host_must_name_this_port() {
        assert_eq!(
            check_request(Some("127.0.0.1"), None, PORT),
            Err(Rejection::ForeignHost)
        );
        assert_eq!(
            check_request(Some("127.0.0.1:80"), None, PORT),
            Err(Rejection::ForeignHost)
        );
    }

    fn framing_forbidden(response: &ServiceResponse<impl MessageBody>) -> bool {
        let value = |name| response.headers().get(name).map(HeaderValue::as_bytes);
        value(CONTENT_SECURITY_POLICY) == Some(b"frame-ancestors 'none'")
            && value(X_FRAME_OPTIONS) == Some(b"DENY")
    }

    #[actix_web::test]
    async fn a_page_at_localhost_leads_to_the_own_address() {
        use actix_web::http::StatusCode;
        use actix_web::middleware::from_fn;
        use actix_web::{App, test, web};

        let app = test::init_service(
            App::new()
                .wrap(from_fn(loopback_guard))
                .default_service(web::to(|| async { "ok" })),
        )
        .await;
        let port = crate::http_port();
        let get = |host: String, path: &str| {
            test::TestRequest::get()
                .uri(path)
                .insert_header((HOST, host))
                .insert_header((ACCEPT, "text/html,*/*"))
        };
        for name in ["localhost", "LocalHost", "[::1]"] {
            let host = format!("{name}:{port}");
            let request = get(host.clone(), "/desktop?a=b").to_request();
            let response = test::call_service(&app, request).await;
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT, "{name}");
            assert!(framing_forbidden(&response));
            assert_eq!(
                response.headers().get(LOCATION).unwrap(),
                &format!("http://127.0.0.1:{port}/desktop?a=b")
            );
            // The API, a command and a socket are refused there.
            for request in [
                get(host.clone(), "/api/get-devices"),
                get(host.clone(), "/").method(Method::POST),
                get(host.clone(), "/").insert_header((UPGRADE, "websocket")),
            ] {
                let response = test::call_service(&app, request.to_request()).await;
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
            }
        }
        for host in [
            format!("rebind.example:{port}"),
            format!("localhost.example:{port}"),
            "localhost:80".to_string(),
        ] {
            let response = test::call_service(&app, get(host.clone(), "/").to_request()).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{host}");
            assert!(framing_forbidden(&response));
            let page = test::read_body(response).await;
            let page = std::str::from_utf8(&page).unwrap();
            assert!(page.contains(&format!("<a href=\"http://127.0.0.1:{port}/\">")));
            assert!(
                !page.contains("example"),
                "the page repeats nothing it was sent"
            );
        }
    }

    #[actix_web::test]
    async fn the_middleware_rejects_repeated_host_or_origin() {
        use actix_web::http::StatusCode;
        use actix_web::middleware::from_fn;
        use actix_web::{App, test, web};

        let app = test::init_service(
            App::new()
                .wrap(from_fn(loopback_guard))
                .route("/", web::get().to(|| async { "ok" })),
        )
        .await;
        let own = format!("127.0.0.1:{}", crate::http_port());
        let own_origin = format!("http://{own}");
        let (own, own_origin) = (own.as_str(), own_origin.as_str());
        let cases: [(&[&str], &[&str], StatusCode); 5] = [
            (&[own], &[], StatusCode::OK),
            (&[own], &[own_origin], StatusCode::OK),
            (&[own, "attacker.example"], &[], StatusCode::FORBIDDEN),
            (&[own, own], &[], StatusCode::FORBIDDEN),
            (
                &[own],
                &[own_origin, "http://attacker.example"],
                StatusCode::FORBIDDEN,
            ),
        ];
        for (hosts, origins, expected) in cases {
            let mut req = test::TestRequest::get().uri("/");
            for host in hosts {
                req = req.append_header((HOST, *host));
            }
            for origin in origins {
                req = req.append_header((ORIGIN, *origin));
            }
            let response = test::call_service(&app, req.to_request()).await;
            assert_eq!(
                response.status(),
                expected,
                "Host {hosts:?}, Origin {origins:?}"
            );
        }
    }
}
