//! Mixyard: request checks for the loopback-only control API.
//!
//! The API has no authentication yet, so it binds to 127.0.0.1 only. A web page the user visits
//! can still reach loopback ports from their browser, so every request must also:
//!
//! - name exactly `127.0.0.1:<port>` in `Host`, the address the daemon binds and the UI is opened
//!   at. A DNS-rebinding page (attacker hostname that resolves to 127.0.0.1) sends its own
//!   hostname and is rejected. `localhost` is rejected too: it can resolve to `::1`, where
//!   another program may serve pages under the same `http://localhost:<port>` origin and later
//!   reach the daemon when the browser falls back to IPv4;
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
use actix_web::dev::{ServiceRequest, ServiceResponse};
use actix_web::http::header::{
    CONTENT_SECURITY_POLICY, HOST, HeaderValue, ORIGIN, X_FRAME_OPTIONS,
};
use actix_web::middleware::Next;
use log::warn;

/// The one host the daemon answers to (it binds this address only).
const OWN_HOST: &str = "127.0.0.1";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    MissingHost,
    RepeatedHeader,
    ForeignHost,
    ForeignOrigin,
}

impl Rejection {
    fn message(&self) -> &'static str {
        match self {
            Rejection::MissingHost => "Forbidden: missing Host header",
            Rejection::RepeatedHeader => "Forbidden: repeated Host or Origin header",
            Rejection::ForeignHost => "Forbidden: this API only answers to Host 127.0.0.1",
            Rejection::ForeignOrigin => "Forbidden: cross-origin requests are not accepted",
        }
    }
}

fn is_own_authority(authority: &str, port: u16) -> bool {
    authority == format!("{OWN_HOST}:{port}")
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
    let verdict = if hosts.len() > 1 || origins.len() > 1 {
        Err(Rejection::RepeatedHeader)
    } else {
        check_request(
            hosts.first().copied(),
            origins.first().copied(),
            crate::HTTP_PORT,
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
        let response = HttpResponse::Forbidden().body(rejection.message());
        return Ok(req.into_response(response).map_into_right_body());
    }
    next.call(req).await.map(|mut response| {
        let headers = response.headers_mut();
        headers.insert(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'"),
        );
        headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        response.map_into_left_body()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 6498;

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
        // origin; `[::1]` is never this daemon (it binds 127.0.0.1 only).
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
        let own = format!("127.0.0.1:{}", crate::HTTP_PORT);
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
