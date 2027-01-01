//! Authorization endpoint: same-host login form, consent screen and
//! authorization-code issuance (RFC 6749 code flow + RFC 9207 `iss`).
//! Errors are always answered directly with 400, never via redirect
//! (open-redirect prevention).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use scomp_admin_api::{SESSION_TTL, session_cookie_header};
use scomp_storage::{OAuthCodeInput, random_hex};

use super::util::{oauth_error_response, parse_form};
use super::{OAuthState, PendingAuth};

use crate::util::now_secs;

/// Pending consent transactions expire after 10 minutes.
const PENDING_TTL: Duration = Duration::from_secs(600);
/// Upper bound on concurrent pending consent transactions.
const MAX_PENDING_AUTHS: usize = 1024;
/// Body limit for `POST /oauth/authorize/login` (16 KiB).
const LOGIN_BODY_LIMIT: usize = 16 * 1024;
/// Maximum password length accepted by the login form.
const MAX_PASSWORD_LEN: usize = 1024;
/// Random bytes for a generated authorization code.
const CODE_RANDOM_BYTES: usize = 32;
/// Random bytes for a generated pending transaction id.
const TXN_RANDOM_BYTES: usize = 16;

const HTML_CSP: &str = "default-src 'none'; frame-ancestors 'none'; form-action 'self'";

/// Authorization routes (public; the login form authenticates the owner).
pub fn router() -> Router<OAuthState> {
    Router::new()
        .route("/oauth/authorize", get(authorize))
        .route(
            "/oauth/authorize/login",
            post(authorize_login).layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT)),
        )
        .route("/oauth/authorize/decision", post(authorize_decision))
}

/// Escapes text interpolated into HTML (elements and attributes).
fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn html_response(status: StatusCode, body: String) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(HTML_CSP),
    );
    (status, headers, Html(body)).into_response()
}

fn redirect_response(status: StatusCode, location: &str, cookie: Option<HeaderValue>) -> Response {
    let Ok(value) = HeaderValue::from_str(location) else {
        return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::LOCATION, value);
    if let Some(cookie) = cookie {
        headers.append(header::SET_COOKIE, cookie);
    }
    (status, headers).into_response()
}

/// Appends `state` (when present) and `iss` (RFC 9207, advertised in the AS
/// metadata) to the authorization-response query — identical on approve and
/// deny so the two shapes cannot diverge.
fn append_state_and_iss(
    query: &mut form_urlencoded::Serializer<String>,
    state: &OAuthState,
    auth_state: &Option<String>,
) {
    if let Some(auth_state) = auth_state {
        query.append_pair("state", auth_state);
    }
    query.append_pair("iss", &state.issuer);
}

/// Joins an already serialized authorization response to a registered redirect URI.
fn response_redirect_uri(redirect_uri: &str, query: String) -> String {
    let separator = if redirect_uri.contains('?') { '&' } else { '?' };
    format!("{redirect_uri}{separator}{query}")
}

fn validate_scope(provided: Option<&str>) -> Option<&'static str> {
    let Some(raw) = provided else {
        return Some("mcp");
    };
    let mut tokens = raw.split_ascii_whitespace();
    let first = tokens.next()?;
    if first != "mcp" || tokens.any(|t| t != "mcp") {
        return None;
    }
    Some("mcp")
}

struct RegisteredClient {
    name: String,
    redirect_uris: Vec<String>,
}

/// Config-preregistered clients first, then DCR-persisted clients.
fn resolve_client(state: &OAuthState, client_id: &str) -> Result<RegisteredClient, Response> {
    if let Some(client) = state.preregistered_clients.get(client_id) {
        return Ok(RegisteredClient {
            name: client.name.clone(),
            redirect_uris: client.redirect_uris.clone(),
        });
    }
    match state.store.oauth_client_get(client_id) {
        Ok(Some(client)) => Ok(RegisteredClient {
            name: client.name,
            redirect_uris: client.redirect_uris,
        }),
        Ok(None) => Err(oauth_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )),
        Err(error) => {
            tracing::error!(%error, "OAuth client lookup failed");
            Err(oauth_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
            ))
        }
    }
}

fn login_form(return_to: &str, error: Option<&str>) -> String {
    let error_html = error
        .map(|message| format!("<p>{}</p>", html_escape(message)))
        .unwrap_or_default();
    format!(
        "<!doctype html><html><head><title>Sign in</title></head><body><h1>Sign in</h1>{error}<form method=\"post\" action=\"/oauth/authorize/login\"><input type=\"hidden\" name=\"return_to\" value=\"{return_to}\"/><label>Password <input type=\"password\" name=\"password\"/></label><button type=\"submit\">Sign in</button></form></body></html>",
        error = error_html,
        return_to = html_escape(return_to),
    )
}

fn consent_form(
    txn_id: &str,
    client_name: &str,
    redirect_uri: &str,
    resource: &str,
    scope: &str,
) -> String {
    format!(
        "<!doctype html><html><head><title>Authorize</title></head><body><h1>Authorize {client}</h1><p>Client name: <code>{client}</code></p><p>Redirect URI: <code>{redirect}</code></p><p>Resource: {resource}</p><p>Scope: {scope}</p><form method=\"post\" action=\"/oauth/authorize/decision\"><input type=\"hidden\" name=\"txn_id\" value=\"{txn}\"/><button type=\"submit\" name=\"decision\" value=\"approve\">Approve</button><button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button></form></body></html>",
        client = html_escape(client_name),
        redirect = html_escape(redirect_uri),
        resource = html_escape(resource),
        scope = html_escape(scope),
        txn = html_escape(txn_id),
    )
}

async fn authorize(State(state): State<OAuthState>, headers: HeaderMap, uri: Uri) -> Response {
    let Ok(params) = parse_form(uri.query().unwrap_or("").as_bytes()) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let get = |key: &str| params.get(key).cloned();

    if get("response_type").as_deref() != Some("code") {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Some(client_id) = get("client_id") else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let client = match resolve_client(&state, &client_id) {
        Ok(client) => client,
        Err(response) => return response,
    };
    let Some(redirect_uri) = get("redirect_uri") else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if !client.redirect_uris.iter().any(|uri| uri == &redirect_uri) {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Some(code_challenge) = get("code_challenge").filter(|c| !c.is_empty()) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if get("code_challenge_method").as_deref() != Some("S256") {
        // `plain` and a missing method are refused.
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Some(resource) = state.resolve_resource(get("resource").as_deref()) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_target");
    };
    let Some(scope) = validate_scope(get("scope").as_deref()) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_scope");
    };
    let auth_state = get("state");

    if !state.admin.is_authenticated(&headers) {
        // No live admin session: serve the same-host login form.
        return html_response(StatusCode::OK, login_form(uri.query().unwrap_or(""), None));
    }

    let txn_id = match random_hex(TXN_RANDOM_BYTES) {
        Ok(id) => id,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    // Build the consent HTML from the exact redirect_uri that is validated
    // and bound into the pending transaction.
    let consent_html = consent_form(&txn_id, &client.name, &redirect_uri, &resource, scope);
    let pending = PendingAuth {
        client_id,
        client_name: client.name.clone(),
        redirect_uri,
        resource: resource.clone(),
        scope: scope.to_owned(),
        code_challenge,
        state: auth_state,
        created: Instant::now(),
    };
    {
        let mut map = match state.pending.lock() {
            Ok(map) => map,
            Err(_) => {
                return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
            }
        };
        map.retain(|_, entry| entry.created.elapsed() <= PENDING_TTL);
        if map.len() >= MAX_PENDING_AUTHS {
            return oauth_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
            );
        }
        map.insert(txn_id.clone(), pending);
    }
    html_response(StatusCode::OK, consent_html)
}

async fn authorize_login(
    State(state): State<OAuthState>,
    extensions: Extensions,
    body: Bytes,
) -> Response {
    let client_ip = extensions
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    if !state.login_limiter.allow(client_ip) {
        return oauth_error_response(StatusCode::TOO_MANY_REQUESTS, "temporarily_unavailable");
    }
    let Ok(params) = parse_form(&body) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let return_to = params.get("return_to").cloned().unwrap_or_default();
    if return_to.bytes().any(|b| !(0x20..0x7f).contains(&b)) {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let password = params.get("password").cloned().unwrap_or_default();
    if password.len() > MAX_PASSWORD_LEN {
        return html_response(
            StatusCode::UNAUTHORIZED,
            login_form(&return_to, Some("invalid password")),
        );
    }

    let _permit = match state.login_semaphore.acquire().await {
        Ok(permit) => permit,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    match state.admin.verify_password(&password).await {
        Ok(None) => {
            return html_response(
                StatusCode::UNAUTHORIZED,
                login_form(&return_to, Some("sign-in is not configured")),
            );
        }
        Ok(Some(false)) => {
            return html_response(
                StatusCode::UNAUTHORIZED,
                login_form(&return_to, Some("invalid password")),
            );
        }
        Ok(Some(true)) => {}
        Err(error) => {
            tracing::error!(%error, "password verification task failed");
            return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        }
    }
    let session_id = match state.admin.create_session() {
        Ok(id) => id,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    let issuer_is_https = state
        .issuer
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
    let cookie = match session_cookie_header(&session_id, SESSION_TTL, issuer_is_https) {
        Ok(cookie) => cookie,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    redirect_response(
        StatusCode::SEE_OTHER,
        &format!("/oauth/authorize?{return_to}"),
        Some(cookie),
    )
}

async fn authorize_decision(
    State(state): State<OAuthState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.admin.is_authenticated(&headers) {
        return oauth_error_response(StatusCode::UNAUTHORIZED, "access_denied");
    }
    let Ok(params) = parse_form(&body) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let decision = params.get("decision").map(|value| value.as_str());
    if decision != Some("approve") && decision != Some("deny") {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Some(txn_id) = params.get("txn_id") else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let pending = {
        let mut map = match state.pending.lock() {
            Ok(map) => map,
            Err(_) => {
                return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
            }
        };
        match map.remove(txn_id) {
            Some(pending) if pending.created.elapsed() <= PENDING_TTL => pending,
            _ => return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request"),
        }
    };
    if decision == Some("deny") {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("error", "access_denied");
        append_state_and_iss(&mut query, &state, &pending.state);
        return redirect_response(
            StatusCode::FOUND,
            &response_redirect_uri(&pending.redirect_uri, query.finish()),
            None,
        );
    }
    // Approve: issue the authorization code (stored hashed, single-use).
    let code = match random_hex(CODE_RANDOM_BYTES) {
        Ok(code) => code,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    let input = OAuthCodeInput {
        code: code.clone(),
        client_id: pending.client_id,
        redirect_uri: pending.redirect_uri.clone(),
        resource: pending.resource,
        scope: pending.scope,
        code_challenge: pending.code_challenge,
        code_challenge_method: "S256".to_owned(),
        expires_at: now_secs() + state.authorization_code_ttl_secs as i64,
    };
    if state.store.oauth_code_insert(&input).is_err() {
        return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    }
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("code", &code);
    append_state_and_iss(&mut query, &state, &pending.state);
    redirect_response(
        StatusCode::FOUND,
        &response_redirect_uri(&pending.redirect_uri, query.finish()),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now_secs;
    use axum::body::Body;
    use axum::http::Request;
    use scomp_storage::{OAuthCodeExchange, OAuthTokenTtl, hash_secret, s256_challenge};
    use tower::ServiceExt;

    use crate::oauth::{test_state, test_state_with_password};

    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const QUERY: &str = "response_type=code&client_id=client-1&redirect_uri=https%3A%2F%2Fa.test%2Fcb&code_challenge=abc&code_challenge_method=S256&state=xyz";

    fn register_client(state: &OAuthState) {
        state
            .store
            .oauth_client_insert(&scomp_storage::OAuthClientInput {
                client_id: "client-1".to_owned(),
                name: "Test client".to_owned(),
                redirect_uris: vec!["https://a.test/cb".to_owned()],
                token_endpoint_auth_method: "none".to_owned(),
            })
            .unwrap();
    }

    fn register_query_client(state: &mut OAuthState) {
        state.preregistered_clients.insert(
            "client-1".to_owned(),
            crate::config::PreregisteredClient {
                client_id: "client-1".to_owned(),
                name: "Test client".to_owned(),
                redirect_uris: vec!["https://a.test/cb?next=1&x=2".to_owned()],
            },
        );
    }

    fn query_with_existing_redirect() -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("response_type", "code");
        query.append_pair("client_id", "client-1");
        query.append_pair("redirect_uri", "https://a.test/cb?next=1&x=2");
        query.append_pair("code_challenge", "abc");
        query.append_pair("code_challenge_method", "S256");
        query.append_pair("state", "xyz");
        query.finish()
    }

    fn location_params(location: &str) -> std::collections::HashMap<String, String> {
        let query = location.split_once('?').unwrap().1;
        form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }

    async fn get_authorize(state: OAuthState, query: &str, cookie: Option<&str>) -> Response {
        let app = router().with_state(state);
        let mut builder = Request::builder()
            .method("GET")
            .uri(format!("/oauth/authorize?{query}"));
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        app.oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn post_form(state: OAuthState, uri: &str, body: &str, cookie: Option<&str>) -> Response {
        let app = router().with_state(state);
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        app.oneshot(builder.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap()
    }

    async fn body_text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn login_cookie(state: OAuthState, password: &str) -> String {
        let response = post_form(
            state,
            "/oauth/authorize/login",
            &format!("return_to={QUERY}&password={password}"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn unknown_client_is_400() {
        let response = get_authorize(test_state(), QUERY, None).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn redirect_uri_mismatch_is_400_without_redirect() {
        let state = test_state();
        register_client(&state);
        let response = get_authorize(
            state,
            &QUERY.replace("https%3A%2F%2Fa.test%2Fcb", "https%3A%2F%2Fevil.test%2Fcb"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!response.headers().contains_key(header::LOCATION));
    }

    #[tokio::test]
    async fn plain_pkce_is_400() {
        let state = test_state();
        register_client(&state);
        let response = get_authorize(
            state,
            &QUERY.replace("code_challenge_method=S256", "code_challenge_method=plain"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn wrong_resource_is_400() {
        let state = test_state();
        register_client(&state);
        let response = get_authorize(
            state,
            &format!("{QUERY}&resource=http%3A%2F%2Fother.test%2Fmcp"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unauthenticated_gets_login_form() {
        let state = test_state();
        register_client(&state);
        let response = get_authorize(state, QUERY, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            HTML_CSP
        );
        let body = body_text(response).await;
        assert!(body.contains("action=\"/oauth/authorize/login\""));
    }

    #[tokio::test]
    async fn wrong_password_is_401() {
        let state = test_state_with_password(Some("secret"));
        let response = post_form(
            state,
            "/oauth/authorize/login",
            &format!("return_to={QUERY}&password=wrong"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_success_sets_cookie_and_303() {
        let state = test_state_with_password(Some("secret"));
        let cookie = login_cookie(state.clone(), "secret").await;
        assert!(cookie.starts_with("scomp_admin="));
    }

    #[tokio::test]
    async fn invalid_decisions_preserve_pending_transaction() {
        for decision in [None, Some(""), Some("unknown")] {
            let state = test_state_with_password(Some("secret"));
            register_client(&state);
            let cookie = login_cookie(state.clone(), "secret").await;
            let response = get_authorize(state.clone(), QUERY, Some(&cookie)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let txn_id = {
                let map = state.pending.lock().unwrap();
                map.keys().next().unwrap().clone()
            };
            let body = match decision {
                Some(value) => format!("txn_id={txn_id}&decision={value}"),
                None => format!("txn_id={txn_id}"),
            };
            let response = post_form(
                state.clone(),
                "/oauth/authorize/decision",
                &body,
                Some(&cookie),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(!response.headers().contains_key(header::LOCATION));
            let response_body = body_text(response).await;
            assert!(response_body.contains("invalid_request"));
            assert!(!response_body.contains("code="));
            assert!(state.pending.lock().unwrap().contains_key(&txn_id));

            // The same transaction remains approvable after each invalid attempt.
            let response = post_form(
                state,
                "/oauth/authorize/decision",
                &format!("txn_id={txn_id}&decision=approve"),
                Some(&cookie),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FOUND);
            assert!(response.headers().contains_key(header::LOCATION));
        }
    }

    #[tokio::test]
    async fn approve_redirects_with_code_state_and_iss() {
        let state = test_state_with_password(Some("secret"));
        register_client(&state);
        let cookie = login_cookie(state.clone(), "secret").await;
        let challenge = s256_challenge(VERIFIER);
        let query = QUERY.replace("code_challenge=abc", &format!("code_challenge={challenge}"));
        let response = get_authorize(state.clone(), &query, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let txn_id = {
            let map = state.pending.lock().unwrap();
            map.keys().next().unwrap().clone()
        };
        let response = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            &format!("txn_id={txn_id}&decision=approve&client_id=attacker&redirect_uri=https%3A%2F%2Fevil.test%2Fcb"),
            Some(&cookie),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(location.starts_with("https://a.test/cb?"));
        assert!(location.contains("code="));
        assert!(location.contains("state=xyz"));
        assert!(location.contains("iss=http%3A%2F%2F127.0.0.1%3A8787"));
        // The code row is persisted hashed and single-use, bound to client/redirect/resource/PKCE.
        let code = location
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        let code_hash = hash_secret(code);
        let ttl = OAuthTokenTtl {
            access_secs: 3600,
            refresh_secs: 86_400,
        };
        let now = now_secs();
        let pair = state
            .store
            .oauth_code_exchange(&OAuthCodeExchange {
                code_hash: &code_hash,
                client_id: "client-1",
                redirect_uri: "https://a.test/cb",
                resource: &state.resource,
                code_verifier: VERIFIER,
                ttl,
                now,
            })
            .unwrap()
            .unwrap();
        assert_eq!(pair.client_id, "client-1");
        assert!(
            state
                .store
                .oauth_code_exchange(&OAuthCodeExchange {
                    code_hash: &code_hash,
                    client_id: "client-1",
                    redirect_uri: "https://a.test/cb",
                    resource: &state.resource,
                    code_verifier: VERIFIER,
                    ttl,
                    now,
                })
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn deny_redirects_with_access_denied() {
        let state = test_state_with_password(Some("secret"));
        register_client(&state);
        let cookie = login_cookie(state.clone(), "secret").await;
        let response = get_authorize(state.clone(), QUERY, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let txn_id = {
            let map = state.pending.lock().unwrap();
            map.keys().next().unwrap().clone()
        };
        let response = post_form(
            state,
            "/oauth/authorize/decision",
            &format!("txn_id={txn_id}&decision=deny&client_id=attacker&redirect_uri=https%3A%2F%2Fevil.test%2Fcb"),
            Some(&cookie),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(location.starts_with("https://a.test/cb"));
        assert!(!location.contains("evil.test"));
        assert!(location.contains("error=access_denied"));
        assert!(location.contains("state=xyz"));
        assert!(location.contains("iss="));
    }

    #[tokio::test]
    async fn approve_preserves_existing_redirect_query() {
        let mut state = test_state_with_password(Some("secret"));
        register_query_client(&mut state);
        let cookie = login_cookie(state.clone(), "secret").await;
        let query = query_with_existing_redirect();
        let response = get_authorize(state.clone(), &query, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let txn_id = {
            let map = state.pending.lock().unwrap();
            map.keys().next().unwrap().clone()
        };
        let response = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            &format!("txn_id={txn_id}&decision=approve"),
            Some(&cookie),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(location.starts_with("https://a.test/cb?next=1&x=2&"));
        let params = location_params(location);
        assert_eq!(params.get("next").map(|value| value.as_str()), Some("1"));
        assert_eq!(params.get("x").map(|value| value.as_str()), Some("2"));
        assert!(params.get("code").is_some_and(|code| !code.is_empty()));
        assert_eq!(params.get("state").map(|value| value.as_str()), Some("xyz"));
        assert_eq!(
            params.get("iss").map(|value| value.as_str()),
            Some(state.issuer.as_str())
        );
    }

    #[tokio::test]
    async fn deny_preserves_existing_redirect_query() {
        let mut state = test_state_with_password(Some("secret"));
        register_query_client(&mut state);
        let cookie = login_cookie(state.clone(), "secret").await;
        let query = query_with_existing_redirect();
        let response = get_authorize(state.clone(), &query, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let txn_id = {
            let map = state.pending.lock().unwrap();
            map.keys().next().unwrap().clone()
        };
        let response = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            &format!("txn_id={txn_id}&decision=deny"),
            Some(&cookie),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(location.starts_with("https://a.test/cb?next=1&x=2&"));
        let params = location_params(location);
        assert_eq!(params.get("next").map(|value| value.as_str()), Some("1"));
        assert_eq!(params.get("x").map(|value| value.as_str()), Some("2"));
        assert_eq!(
            params.get("error").map(|value| value.as_str()),
            Some("access_denied")
        );
        assert!(!params.contains_key("code"));
        assert_eq!(params.get("state").map(|value| value.as_str()), Some("xyz"));
        assert_eq!(
            params.get("iss").map(|value| value.as_str()),
            Some(state.issuer.as_str())
        );
    }

    #[test]
    fn html_escape_neutralizes_markup() {
        assert_eq!(html_escape("<b>\"&'"), "&lt;b&gt;&quot;&amp;&#39;");
    }

    #[tokio::test]
    async fn empty_code_challenge_is_400() {
        let state = test_state();
        register_client(&state);
        let response = get_authorize(
            state,
            &QUERY.replace("code_challenge=abc", "code_challenge="),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn scope_validation_accepts_mcp_and_rejects_others() {
        let state = test_state();
        register_client(&state);
        let ok = get_authorize(state.clone(), &format!("{QUERY}&scope=mcp"), None).await;
        assert_eq!(ok.status(), StatusCode::OK);

        for scope in ["", "admin", "mcp%20other"] {
            let response =
                get_authorize(state.clone(), &format!("{QUERY}&scope={scope}"), None).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body = body_text(response).await;
            assert!(body.contains("invalid_scope"));
        }
    }

    #[tokio::test]
    async fn duplicate_query_param_is_400() {
        let state = test_state();
        register_client(&state);
        let response = get_authorize(state, &format!("{QUERY}&client_id=other"), None).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn login_without_configured_password_is_401() {
        let state = test_state_with_password(None);
        let response = post_form(
            state,
            "/oauth/authorize/login",
            &format!("return_to={QUERY}&password=anything"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_rejects_control_chars_in_return_to() {
        let state = test_state_with_password(Some("secret"));
        let response = post_form(
            state,
            "/oauth/authorize/login",
            "return_to=a%0d%0ab&password=secret",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn decision_rejects_unauthenticated_unknown_replayed_and_expired_txn() {
        let state = test_state_with_password(Some("secret"));
        register_client(&state);

        // (1) Unauthenticated decision -> 401 access_denied
        let response = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            "txn_id=x&decision=approve",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(body_text(response).await.contains("access_denied"));

        let cookie = login_cookie(state.clone(), "secret").await;

        // (2) Unknown txn_id -> 400 invalid_request
        let response = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            "txn_id=missing&decision=approve",
            Some(&cookie),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(body_text(response).await.contains("invalid_request"));

        // (3) Replayed txn_id -> 400 invalid_request
        let response = get_authorize(state.clone(), QUERY, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let txn_id = state.pending.lock().unwrap().keys().next().unwrap().clone();
        let first = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            &format!("txn_id={txn_id}&decision=deny"),
            Some(&cookie),
        )
        .await;
        assert_eq!(first.status(), StatusCode::FOUND);
        let replay = post_form(
            state.clone(),
            "/oauth/authorize/decision",
            &format!("txn_id={txn_id}&decision=approve"),
            Some(&cookie),
        )
        .await;
        assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
        assert!(body_text(replay).await.contains("invalid_request"));

        // (4) Expired txn_id -> 400 invalid_request
        state.pending.lock().unwrap().insert(
            "expired-txn".to_owned(),
            PendingAuth {
                client_id: "client-1".to_owned(),
                client_name: "Test client".to_owned(),
                redirect_uri: "https://a.test/cb".to_owned(),
                resource: state.resource.clone(),
                scope: "mcp".to_owned(),
                code_challenge: "abc".to_owned(),
                state: None,
                created: Instant::now() - PENDING_TTL - Duration::from_secs(1),
            },
        );
        let expired = post_form(
            state,
            "/oauth/authorize/decision",
            "txn_id=expired-txn&decision=approve",
            Some(&cookie),
        )
        .await;
        assert_eq!(expired.status(), StatusCode::BAD_REQUEST);
        assert!(body_text(expired).await.contains("invalid_request"));
    }

    #[tokio::test]
    async fn consent_form_escapes_client_name_and_redirect_uri() {
        let state = test_state_with_password(Some("secret"));
        state
            .store
            .oauth_client_insert(&scomp_storage::OAuthClientInput {
                client_id: "client-1".to_owned(),
                name: "<b>Client</b> & \"Q\"".to_owned(),
                redirect_uris: vec!["https://a.test/cb?next=1&x=2".to_owned()],
                token_endpoint_auth_method: "none".to_owned(),
            })
            .unwrap();
        let cookie = login_cookie(state.clone(), "secret").await;
        let mut q = form_urlencoded::Serializer::new(String::new());
        q.append_pair("response_type", "code");
        q.append_pair("client_id", "client-1");
        q.append_pair("redirect_uri", "https://a.test/cb?next=1&x=2");
        q.append_pair("code_challenge", "abc");
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("state", "xyz");
        let response = get_authorize(state, &q.finish(), Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("Client name: <code>"));
        assert!(body.contains("Redirect URI: <code>"));
        assert!(body.contains("&lt;b&gt;Client&lt;/b&gt; &amp; &quot;Q&quot;"));
        assert!(body.contains("https://a.test/cb?next=1&amp;x=2"));
        assert!(!body.contains("<b>Client</b>"));
    }

    #[tokio::test]
    async fn login_rejects_non_ascii_return_to_without_creating_session() {
        let state = test_state_with_password(Some("secret"));
        let response = post_form(
            state.clone(),
            "/oauth/authorize/login",
            "return_to=a%C3%A9&password=secret",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
    }

    #[tokio::test]
    async fn login_sets_secure_cookie_only_for_https_issuer() {
        for (issuer, expect_secure) in [
            ("https://scomp.example", true),
            ("HTTPS://scomp.example", true),
            ("http://127.0.0.1:8787", false),
        ] {
            let mut state = test_state_with_password(Some("secret"));
            state.issuer = issuer.to_owned();
            let response = post_form(
                state,
                "/oauth/authorize/login",
                &format!("return_to={QUERY}&password=secret"),
                None,
            )
            .await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
            assert_eq!(
                cookie.contains("; Secure"),
                expect_secure,
                "issuer={issuer}, cookie={cookie}"
            );
        }
    }

    #[tokio::test]
    async fn login_rejects_oversized_password_and_body() {
        let state = test_state_with_password(Some("secret"));
        let long_pw = "a".repeat(MAX_PASSWORD_LEN + 1);
        let resp = post_form(
            state.clone(),
            "/oauth/authorize/login",
            &format!("return_to={QUERY}&password={long_pw}"),
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let huge_body = "x".repeat(LOGIN_BODY_LIMIT + 1);
        let resp = post_form(state, "/oauth/authorize/login", &huge_body, None).await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn authorize_enforces_max_pending_auths() {
        let state = test_state_with_password(Some("secret"));
        register_client(&state);
        let cookie = login_cookie(state.clone(), "secret").await;
        {
            let mut map = state.pending.lock().unwrap();
            for i in 0..MAX_PENDING_AUTHS {
                map.insert(
                    format!("txn-{i}"),
                    PendingAuth {
                        client_id: "client-1".to_owned(),
                        client_name: "Test".to_owned(),
                        redirect_uri: "https://a.test/cb".to_owned(),
                        resource: state.resource.clone(),
                        scope: "mcp".to_owned(),
                        code_challenge: "abc".to_owned(),
                        state: None,
                        created: Instant::now(),
                    },
                );
            }
        }
        let response = get_authorize(state, QUERY, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
