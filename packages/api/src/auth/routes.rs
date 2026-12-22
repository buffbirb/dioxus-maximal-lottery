//! The OAuth routes. Plain axum handlers, not server functions: they redirect
//! and set several cookies per response, and a server function gets one
//! header slot per name.
//!
//! Codes, states, and tokens are never logged.
use std::collections::HashMap;

use chrono::Utc;
use dioxus::server::axum::{
    Router,
    extract::{Path, Query},
    response::{AppendHeaders, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use http::{HeaderName, StatusCode, header::SET_COOKIE, request::Parts};
use oauth2::{CsrfToken, PkceCodeChallenge, RedirectUrl};

use super::provider::{Callback, Provider};
use super::{return_to, session, state};
use crate::{cookies, db, origin};

pub fn router() -> Router {
    Router::new()
        .route("/login/{provider}", get(start))
        .route("/login/{provider}/callback", get(callback))
        .route("/logout", post(logout))
}

/// Recomputed identically by the callback; the provider rejects any value
/// not registered for the app, so a spoofed Host cannot redirect the code.
fn redirect_uri(parts: &Parts, provider: Provider) -> Option<RedirectUrl> {
    let origin = origin::derive_origin(parts)?;
    RedirectUrl::new(format!("{origin}/login/{}/callback", provider.id())).ok()
}

async fn start(
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    parts: Parts,
) -> Response {
    let Some(provider) = Provider::from_id(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(redirect_uri) = redirect_uri(&parts, provider) else {
        tracing::error!("no trustworthy request origin for the redirect URI; set PUBLIC_BASE_URL");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let return_to = return_to::sanitize(query.get("return_to").map(String::as_str));
    let state = CsrfToken::new_random();
    let (code_challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let secure = cookies::is_https_request(&parts);
    let cookie = state::set_header(&state, &verifier, &return_to, secure);
    let url = provider.authorize_url(&redirect_uri, state, code_challenge);

    (
        AppendHeaders([(SET_COOKIE, cookie)]),
        Redirect::to(url.as_str()),
    )
        .into_response()
}

async fn callback(
    Path(id): Path<String>,
    Query(mut params): Query<HashMap<String, String>>,
    parts: Parts,
) -> Response {
    let Some(provider) = Provider::from_id(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let secure = cookies::is_https_request(&parts);
    let stored = cookies::value(&parts, state::NAME).and_then(|value| state::parse(&value));
    let presented = params.remove("state");
    let stored = match (stored, presented) {
        (Some(stored), Some(presented)) if state::matches(&stored.state, &presented) => stored,
        (stored, _) => {
            tracing::info!(
                provider = provider.id(),
                "sign-in callback matches no pending attempt"
            );
            // The cookie may hold a newer attempt from another tab: keep it.
            let return_to = stored.map_or_else(|| return_to::sanitize(None), |s| s.return_to);
            return sign_in_failed(&return_to, None);
        }
    };
    // Single-use: cleared on every outcome below.
    let clear_state = (SET_COOKIE, state::clear_header(secure));
    let fail = || sign_in_failed(&stored.return_to, Some(clear_state.clone()));

    if let Some(error) = params.get("error") {
        tracing::info!(
            provider = provider.id(),
            error,
            "sign-in not completed at the provider"
        );
        // Back to the chooser, still bound for where the user started.
        return (
            AppendHeaders([clear_state]),
            Redirect::to(&format!("/login?return_to={}", stored.return_to)),
        )
            .into_response();
    }

    let Some(code) = params.remove("code") else {
        return fail();
    };
    let Some(redirect_uri) = redirect_uri(&parts, provider) else {
        tracing::error!("no trustworthy request origin for the redirect URI; set PUBLIC_BASE_URL");
        return fail();
    };

    let callback = Callback {
        code,
        code_verifier: stored.code_verifier,
        params,
    };
    let identity = match provider.exchange(&callback, &redirect_uri).await {
        Ok(identity) => identity,
        Err(e) => {
            tracing::warn!(provider = provider.id(), "sign-in failed: {e}");
            return fail();
        }
    };

    let fallback_name = format!("{} user", provider.label());
    let user_id = match db::upsert_identity(
        identity.provider,
        &identity.subject,
        identity.display_name.as_deref(),
        identity.avatar_url.as_deref(),
        &fallback_name,
    )
    .await
    {
        Ok(user_id) => user_id,
        Err(e) => {
            tracing::error!(provider = provider.id(), "account lookup failed: {e}");
            return fail();
        }
    };

    // The cookie below replaces any session the browser already holds; revoke
    // that row too, or it stays valid until expiry.
    if let Some(previous) = session::token_from_request(&parts)
        && let Err(e) = db::delete_session(&cookies::hash_token(&previous)).await
    {
        tracing::warn!("previous session delete failed: {e}");
    }

    let token = cookies::new_token();
    let expires_at = Utc::now() + chrono::Duration::seconds(session::MAX_AGE_SECS);
    if let Err(e) = db::insert_session(user_id, &cookies::hash_token(&token), expires_at).await {
        tracing::error!("session insert failed: {e}");
        return fail();
    }

    (
        AppendHeaders([
            clear_state,
            (SET_COOKIE, session::set_header(&token, secure)),
        ]),
        Redirect::to(&stored.return_to),
    )
        .into_response()
}

/// Back to the login page, which says so and offers another try.
/// `return_to` must be sanitised.
fn sign_in_failed(return_to: &str, clear_state: Option<(HeaderName, String)>) -> Response {
    (
        AppendHeaders(clear_state),
        Redirect::to(&format!("/login?failed=true&return_to={return_to}")),
    )
        .into_response()
}

/// Clears a presented cookie even when no row matches or the delete fails.
async fn logout(parts: Parts) -> Response {
    let token = session::token_from_request(&parts);
    if let Some(token) = &token
        && let Err(e) = db::delete_session(&cookies::hash_token(token)).await
    {
        tracing::warn!("session delete failed: {e}");
    }
    signed_out(token.is_some(), cookies::is_https_request(&parts))
}

/// Another site's form posts here without the `SameSite=Lax` cookie, so
/// clearing one that wasn't presented would let any site sign users out.
fn signed_out(presented: bool, secure: bool) -> Response {
    let clear = presented.then(|| (SET_COOKIE, session::clear_header(secure)));
    (AppendHeaders(clear), Redirect::to("/")).into_response()
}

#[cfg(test)]
mod tests {
    use http::header::LOCATION;

    use super::*;

    fn header(response: &Response, name: HeaderName) -> Option<&str> {
        response.headers().get(name)?.to_str().ok()
    }

    const VERIFIER: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ0123-_6";

    async fn callback_with(cookie: Option<String>, params: &[(&str, &str)]) -> Response {
        let mut request = http::Request::get("/login/github/callback");
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let (parts, ()) = request.body(()).expect("test request").into_parts();
        let params = params
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        callback(Path("github".to_string()), Query(params), parts).await
    }

    fn pending(state: &str) -> Option<String> {
        Some(format!("{}={state}:{VERIFIER}:/p/abc123", state::NAME))
    }

    #[tokio::test]
    async fn an_older_tab_fails_without_ending_the_newer_attempt() {
        let response = callback_with(pending("new"), &[("code", "x"), ("state", "old")]).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            header(&response, LOCATION),
            Some("/login?failed=true&return_to=/p/abc123")
        );
        assert_eq!(header(&response, SET_COOKIE), None);
    }

    #[tokio::test]
    async fn an_expired_attempt_returns_to_the_login_page() {
        let response = callback_with(None, &[("code", "x"), ("state", "st")]).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            header(&response, LOCATION),
            Some("/login?failed=true&return_to=/")
        );
    }

    #[tokio::test]
    async fn a_matched_attempt_is_single_use_even_when_it_fails() {
        let response = callback_with(pending("st"), &[("state", "st")]).await;
        assert_eq!(
            header(&response, LOCATION),
            Some("/login?failed=true&return_to=/p/abc123")
        );
        assert_eq!(
            header(&response, SET_COOKIE),
            Some(state::clear_header(false).as_str())
        );
    }

    #[test]
    fn sign_out_clears_a_presented_session_cookie() {
        let response = signed_out(true, false);
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(header(&response, LOCATION), Some("/"));
        assert_eq!(
            header(&response, SET_COOKIE),
            Some(session::clear_header(false).as_str())
        );
    }

    #[tokio::test]
    async fn sign_out_without_a_session_cookie_leaves_cookies_alone() {
        let (parts, ()) = http::Request::post("/logout")
            .header("cookie", "vote_token=abc")
            .body(())
            .expect("test request")
            .into_parts();
        let response = logout(parts).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(header(&response, LOCATION), Some("/"));
        assert_eq!(header(&response, SET_COOKIE), None);
    }
}
