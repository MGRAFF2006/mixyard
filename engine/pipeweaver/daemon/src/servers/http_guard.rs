//! Mixyard: request checks for the loopback-only control API.
//!
//! The API has no authentication yet, so it binds to 127.0.0.1 only. A web page the user visits
//! can still reach loopback ports from their browser, so every request must also:
//!
//! - name a loopback host and this port in `Host`. A DNS-rebinding page (attacker hostname that
//!   resolves to 127.0.0.1) sends its own hostname and is rejected;
//! - carry no `Origin`, or exactly the origin of the request itself (`http://` + its `Host`).
//!   Browsers send `Origin` on cross-origin requests, on every POST and on every WebSocket
//!   upgrade, so a cross-site page cannot send commands or open the status/meter sockets. The
//!   loopback spellings are distinct origins: a page served by another program on
//!   `[::1]:6498` must not reach the daemon on `127.0.0.1:6498`. Non-browser clients (the CLI's
//!   `--use-http`, curl) send no `Origin`.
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

const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    MissingHost,
    ForeignHost,
    ForeignOrigin,
}

impl Rejection {
    fn message(&self) -> &'static str {
        match self {
            Rejection::MissingHost => "Forbidden: missing Host header",
            Rejection::ForeignHost => "Forbidden: this API only answers to a loopback Host",
            Rejection::ForeignOrigin => "Forbidden: cross-origin requests are not accepted",
        }
    }
}

fn is_loopback_authority(authority: &str, port: u16) -> bool {
    let authority = authority.to_ascii_lowercase();
    LOOPBACK_HOSTS
        .iter()
        .any(|host| authority == format!("{host}:{port}"))
}

/// Decide whether a request may reach the control API.
pub(crate) fn check_request(
    host: Option<&str>,
    origin: Option<&str>,
    port: u16,
) -> Result<(), Rejection> {
    let host = host.ok_or(Rejection::MissingHost)?;
    if !is_loopback_authority(host, port) {
        return Err(Rejection::ForeignHost);
    }
    if let Some(origin) = origin {
        // The UI is served over plain HTTP from this daemon and talks to the host it was loaded
        // from, so its origin is `http://<Host>`. `null`, other schemes and other loopback
        // spellings are foreign.
        let own_origin = origin
            .strip_prefix("http://")
            .is_some_and(|authority| authority.eq_ignore_ascii_case(host));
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
    let header = |name: actix_web::http::header::HeaderName| {
        req.headers()
            .get(name)
            .map(|value| value.to_str().unwrap_or("\u{fffd}"))
    };
    if let Err(rejection) = check_request(header(HOST), header(ORIGIN), crate::HTTP_PORT) {
        warn!(
            "[HTTP] Rejected {} {} (Host {:?}, Origin {:?}): {:?}",
            req.method(),
            req.path(),
            header(HOST),
            header(ORIGIN),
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
        // Same-origin UI on each loopback spelling, and clients that send no Origin.
        for host in [
            "127.0.0.1:6498",
            "localhost:6498",
            "[::1]:6498",
            "LocalHost:6498",
        ] {
            assert_eq!(check_request(Some(host), None, PORT), Ok(()), "{host}");
            let origin = format!("http://{host}");
            assert_eq!(
                check_request(Some(host), Some(&origin), PORT),
                Ok(()),
                "{host}"
            );
        }
        assert_eq!(
            check_request(Some("localhost:6498"), Some("http://LOCALHOST:6498"), PORT),
            Ok(())
        );
    }

    #[test]
    fn rejects_other_loopback_origins() {
        // Another program can serve pages on a different loopback address with the same port;
        // those pages are a different origin from the daemon's.
        for (host, origin) in [
            ("127.0.0.1:6498", "http://[::1]:6498"),
            ("127.0.0.1:6498", "http://localhost:6498"),
            ("localhost:6498", "http://127.0.0.1:6498"),
            ("[::1]:6498", "http://127.0.0.1:6498"),
        ] {
            assert_eq!(
                check_request(Some(host), Some(origin), PORT),
                Err(Rejection::ForeignOrigin),
                "{host} {origin}"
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
}
