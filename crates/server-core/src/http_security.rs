use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

#[derive(Clone)]
pub struct HttpSecurity {
    allowed_hosts: Arc<[String]>,
    allowed_origins: Arc<[String]>,
}

impl HttpSecurity {
    #[must_use]
    pub fn new(allowed_hosts: Vec<String>, allowed_origins: Vec<String>) -> Self {
        Self {
            allowed_hosts: Arc::from(allowed_hosts),
            allowed_origins: Arc::from(allowed_origins),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

fn normalize_host(host: &str) -> String {
    host.trim_matches(['[', ']']).to_ascii_lowercase()
}

fn authority(host: &str, port: Option<u16>) -> Authority {
    Authority {
        host: normalize_host(host),
        port,
    }
}

fn parse_allowed_authority(raw: &str) -> Option<Authority> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('@') {
        return None;
    }
    if let Ok(parsed) = axum::http::uri::Authority::try_from(raw) {
        return Some(authority(parsed.host(), parsed.port_u16()));
    }
    Some(authority(raw, None))
}

fn parse_host(uri: &Uri, headers: &HeaderMap) -> Result<Authority, Response> {
    if let Some(host) = headers.get(HOST) {
        let host = host.to_str().map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "Bad Request: Invalid Host header encoding",
            )
                .into_response()
        })?;
        if host.contains('@') {
            return Err(
                (StatusCode::BAD_REQUEST, "Bad Request: Invalid Host header").into_response(),
            );
        }
        let parsed = axum::http::uri::Authority::try_from(host).map_err(|_| {
            (StatusCode::BAD_REQUEST, "Bad Request: Invalid Host header").into_response()
        })?;
        return Ok(authority(parsed.host(), parsed.port_u16()));
    }
    let parsed = uri.authority().ok_or_else(|| {
        (StatusCode::BAD_REQUEST, "Bad Request: missing Host header").into_response()
    })?;
    if parsed.as_str().contains('@') {
        return Err((StatusCode::BAD_REQUEST, "Bad Request: Invalid Host header").into_response());
    }
    Ok(authority(parsed.host(), parsed.port_u16()))
}

fn host_is_allowed(host: &Authority, allowed_hosts: &[String]) -> bool {
    allowed_hosts.is_empty()
        || allowed_hosts
            .iter()
            .filter_map(|raw| parse_allowed_authority(raw))
            .any(|allowed| {
                allowed.host == host.host && allowed.port.is_none_or(|port| host.port == Some(port))
            })
}

#[derive(Debug, PartialEq, Eq)]
enum Origin {
    Null,
    Tuple {
        scheme: String,
        host: String,
        port: Option<u16>,
    },
}

fn parse_origin(raw: &str) -> Option<Origin> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.eq_ignore_ascii_case("null") {
        return Some(Origin::Null);
    }
    let (_, rest) = raw.split_once("://")?;
    if rest.contains(['/', '?', '#', '@']) {
        return None;
    }
    let uri = Uri::try_from(raw).ok()?;
    Some(Origin::Tuple {
        scheme: uri.scheme_str()?.to_ascii_lowercase(),
        host: normalize_host(uri.authority()?.host()),
        port: uri.authority()?.port_u16(),
    })
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum AllowedPort {
    Any,
    Exact(u16),
}

impl AllowedPort {
    fn matches(self, scheme: &str, port: Option<u16>) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => port.or_else(|| default_port(scheme)) == Some(expected),
        }
    }
}

enum AllowedOrigin {
    Null,
    Tuple {
        scheme: String,
        host: String,
        port: AllowedPort,
    },
}

fn parse_allowed_origin(raw: &str) -> Option<AllowedOrigin> {
    let raw = raw.trim();
    if let Some(base) = raw.strip_suffix(":*") {
        let Origin::Tuple {
            scheme,
            host,
            port: None,
        } = parse_origin(base)?
        else {
            return None;
        };
        return Some(AllowedOrigin::Tuple {
            scheme,
            host,
            port: AllowedPort::Any,
        });
    }
    match parse_origin(raw)? {
        Origin::Null => Some(AllowedOrigin::Null),
        Origin::Tuple { scheme, host, port } => {
            let port = port.or_else(|| default_port(&scheme))?;
            Some(AllowedOrigin::Tuple {
                scheme,
                host,
                port: AllowedPort::Exact(port),
            })
        }
    }
}

fn origin_is_allowed(origin: &Origin, allowed_origins: &[String]) -> bool {
    allowed_origins
        .iter()
        .filter_map(|raw| parse_allowed_origin(raw))
        .any(|allowed| match (&allowed, origin) {
            (AllowedOrigin::Null, Origin::Null) => true,
            (
                AllowedOrigin::Tuple {
                    scheme: allowed_scheme,
                    host: allowed_host,
                    port: allowed_port,
                },
                Origin::Tuple { scheme, host, port },
            ) => {
                allowed_scheme == scheme
                    && allowed_host == host
                    && allowed_port.matches(scheme, *port)
            }
            _ => false,
        })
}

fn validate_request(uri: &Uri, headers: &HeaderMap, state: &HttpSecurity) -> Result<(), Response> {
    let host = parse_host(uri, headers)?;
    if !host_is_allowed(&host, &state.allowed_hosts) {
        return Err((
            StatusCode::FORBIDDEN,
            "Forbidden: Host header is not allowed",
        )
            .into_response());
    }
    let Some(origin) = headers.get(ORIGIN) else {
        return Ok(());
    };
    let origin = origin.to_str().map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "Forbidden: Invalid Origin header encoding",
        )
            .into_response()
    })?;
    let origin = parse_origin(origin).ok_or_else(|| {
        (StatusCode::FORBIDDEN, "Forbidden: Invalid Origin header").into_response()
    })?;
    if !origin_is_allowed(&origin, &state.allowed_origins) {
        return Err((
            StatusCode::FORBIDDEN,
            "Forbidden: Origin header is not allowed",
        )
            .into_response());
    }
    Ok(())
}

pub async fn validate_host_and_origin(
    State(state): State<HttpSecurity>,
    request: Request,
    next: Next,
) -> Response {
    match validate_request(request.uri(), request.headers(), &state) {
        Ok(()) => next.run(request).await,
        Err(response) => response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_matching_supports_ports_and_ipv6() {
        let allowed = vec!["localhost".to_owned(), "[::1]:8787".to_owned()];
        assert!(host_is_allowed(
            &authority("LOCALHOST", Some(3000)),
            &allowed
        ));
        assert!(host_is_allowed(&authority("::1", Some(8787)), &allowed));
        assert!(!host_is_allowed(&authority("::1", Some(8788)), &allowed));
        assert!(!host_is_allowed(&authority("example.com", None), &allowed));
    }

    #[test]
    fn origin_matching_supports_default_and_wildcard_ports() {
        let allowed = vec![
            "https://app.example:443".to_owned(),
            "http://localhost:*".to_owned(),
            "null".to_owned(),
        ];
        assert!(origin_is_allowed(
            &parse_origin("https://app.example").unwrap(),
            &allowed
        ));
        assert!(origin_is_allowed(
            &parse_origin("http://localhost:3000").unwrap(),
            &allowed
        ));
        assert!(origin_is_allowed(&parse_origin("null").unwrap(), &allowed));
        assert!(!origin_is_allowed(
            &parse_origin("https://app.example:444").unwrap(),
            &allowed
        ));
    }

    #[test]
    fn origin_without_explicit_port_rejects_non_default_port() {
        let allowed = vec!["https://app.example".to_owned()];
        assert!(origin_is_allowed(
            &parse_origin("https://app.example").unwrap(),
            &allowed
        ));
        assert!(origin_is_allowed(
            &parse_origin("https://app.example:443").unwrap(),
            &allowed
        ));
        assert!(!origin_is_allowed(
            &parse_origin("https://app.example:9999").unwrap(),
            &allowed
        ));
    }

    #[test]
    fn rejects_userinfo_and_extra_origin_components() {
        assert_eq!(parse_allowed_authority("user@example.com"), None);
        let uri = Uri::from_static("/mcp");
        let mut headers = HeaderMap::new();
        headers.insert(HOST, "user@example.com".parse().unwrap());
        assert!(parse_host(&uri, &headers).is_err());

        for bad in [
            "https://user@app.example",
            "https://app.example/",
            "https://app.example/path",
            "https://app.example?q=1",
            "https://app.example#frag",
        ] {
            assert_eq!(parse_origin(bad), None, "expected {bad} to be rejected");
        }
    }
}
