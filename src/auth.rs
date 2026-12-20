//! Authentication — token primitives, the SQLite session lifecycle, the
//! shared application state, the `AuthUser` extractor and the session routes
//! (issue #5). Session tokens are 256 bits of OS randomness handed to the
//! browser as the `xba_session` cookie; only their sha256 hex is persisted as
//! the `sessions.id` primary key, so a database dump never yields a usable
//! credential. Expired rows are removed lazily on lookup misses — no sweeper
//! thread. Rejection responses are logged at debug level; token values never
//! appear in logs.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Duration;
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::header::COOKIE;
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

use crate::persistence::Db;
use crate::supabase::SupabaseError;

/// Browser cookie carrying the raw session token (issue #5).
pub const SESSION_COOKIE: &str = "xba_session";

/// Browser cookie carrying the CSRF token that must mirror the
/// [`CSRF_HEADER`] value on state-changing requests (issue #5).
pub const CSRF_COOKIE: &str = "xba_csrf";

/// Header carrying the CSRF token on state-changing requests (issue #5).
pub const CSRF_HEADER: &str = "x-csrf-token";

/// Generate a session token: 32 `OsRng` bytes, hex-encoded to 64 lowercase
/// characters. The value exists only in this return and the browser cookie;
/// the database stores [`hash_token`] of it.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// sha256 of `token`, hex-encoded to 64 lowercase characters — the form the
/// `sessions.id` primary key and `device_token_hash` column hold.
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Insert the Telegram identity, or refresh the username when the Telegram
/// id already has a row; returns the local `users.id` either way.
pub fn upsert_telegram_user(
    db: &Db,
    telegram_user_id: i64,
    telegram_username: &str,
) -> rusqlite::Result<i64> {
    db.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (telegram_user_id, telegram_username) VALUES (?1, ?2)
             ON CONFLICT (telegram_user_id) DO UPDATE SET
                 telegram_username = excluded.telegram_username",
            rusqlite::params![telegram_user_id, telegram_username],
        )?;
        conn.query_row(
            "SELECT id FROM users WHERE telegram_user_id = ?1",
            [telegram_user_id],
            |row| row.get(0),
        )
    })
}

/// A session row as returned by [`valid_session`] — everything a handler
/// needs besides the (unknown to the database) raw token.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSession {
    /// Local user the session belongs to.
    pub user_id: i64,
    /// Telegram username of that user.
    pub telegram_username: String,
    /// sha256 hex of the device token that created the session.
    pub device_token_hash: String,
}

/// Create a session for `user_id` lasting `ttl_hours` and return the raw
/// token for the session cookie. Only [`hash_token`] of the token is
/// stored; `device_token_hash` is likewise a hash, never a raw device token.
pub fn create_session(
    db: &Db,
    user_id: i64,
    device_token_hash: &str,
    ttl_hours: u32,
) -> rusqlite::Result<String> {
    let token = generate_token();
    // Same fixed-width shape as SQLite's strftime('%Y-%m-%dT%H:%M:%fZ')
    // timestamps, so the lexicographic expiry comparisons in SQL hold.
    let expires_at = (chrono::Utc::now() + Duration::hours(i64::from(ttl_hours)))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    db.with_connection(|conn| {
        conn.execute(
            "INSERT INTO sessions (id, user_id, device_token_hash, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![hash_token(&token), user_id, device_token_hash, expires_at],
        )?;
        Ok(token)
    })
}

/// Look up the session behind `raw_token` if it exists and is not expired.
/// On a miss (unknown token or expiry), expired rows are lazily deleted
/// first — sessions die by expiry, logout or user deletion, and nothing
/// sweeps them in the background.
pub fn valid_session(db: &Db, raw_token: &str) -> Option<StoredSession> {
    let stored = db
        .with_connection(|conn| {
            conn.query_row(
                "SELECT s.user_id, u.telegram_username, s.device_token_hash
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.id = ?1
                   AND s.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                [hash_token(raw_token)],
                |row| {
                    Ok(StoredSession {
                        user_id: row.get(0)?,
                        telegram_username: row.get(1)?,
                        device_token_hash: row.get(2)?,
                    })
                },
            )
            .optional()
        })
        .ok()
        .flatten();
    if stored.is_some() {
        return stored;
    }
    // Miss: drop every expired row while we are here.
    let _ = db.with_connection(|conn| {
        conn.execute(
            "DELETE FROM sessions WHERE expires_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [],
        )
    });
    None
}

/// Delete the session behind `raw_token` (logout). Deleting an unknown
/// token is still a success — the session is gone either way.
pub fn delete_session(db: &Db, raw_token: &str) -> rusqlite::Result<()> {
    db.with_connection(|conn| {
        conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            [hash_token(raw_token)],
        )?;
        Ok(())
    })
}

/// Fixed-window per-IP login rate limiter for `POST /auth/session` (issue
/// #5). One instance lives in [`AppState`] so every login request shares the
/// same counters.
#[derive(Debug, Default)]
pub struct LoginLimiter {
    attempts: Mutex<HashMap<String, (u64, u32)>>,
}

/// Optional client address, read directly from Axum's connection-info
/// extension so requests without one remain valid and use the shared
/// fallback rate-limit bucket.
pub(crate) struct MaybeConnectInfo(Option<SocketAddr>);

impl FromRequestParts<AppState> for MaybeConnectInfo {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(address)| *address),
        ))
    }
}

impl LoginLimiter {
    /// Returns true when this request is within the current 60-second window.
    pub fn check(&self, key: &str, limit_per_min: u32) -> bool {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.check_with_now(key, limit_per_min, now_unix)
    }

    /// Deterministic form of [`Self::check`] for tests; `now_unix` is seconds
    /// since the Unix epoch and is divided into 60-second windows.
    pub fn check_with_now(&self, key: &str, limit_per_min: u32, now_unix: u64) -> bool {
        let window = now_unix / 60;
        let mut attempts = self.attempts.lock().unwrap();
        attempts.retain(|_, (entry_window, _)| *entry_window == window);
        let (entry_window, count) = attempts.entry(key.to_owned()).or_insert((window, 0));
        if *entry_window != window {
            *entry_window = window;
            *count = 0;
        }
        if *count >= limit_per_min {
            return false;
        }
        *count += 1;
        true
    }
}

/// State threaded through every handler and extractor (issue #5). Cloning is
/// cheap: the SQLite store is one mutex-guarded connection behind an `Arc`,
/// and the Supabase client and limiter are shared handles.
#[derive(Clone)]
pub struct AppState {
    /// Startup configuration: session TTL, Supabase URL and anon key, limits.
    pub config: crate::server::Config,
    /// Migrated SQLite store (users, sessions, browser sessions).
    pub db: std::sync::Arc<Db>,
    /// Supabase REST client validating device tokens.
    pub supabase: crate::supabase::SupabaseClient,
    /// Shared login rate limiter for `POST /auth/session`.
    pub limiter: std::sync::Arc<LoginLimiter>,
    /// Shared manager for authenticated server-owned browser sessions.
    pub browser_sessions: std::sync::Arc<crate::browser::BrowserSessionManager>,
}

/// A JSON error body: `{"detail": "..."}`.
#[derive(Serialize)]
struct ErrorDetail {
    detail: &'static str,
}

/// `status` + `{"detail": ...}` — the shape of every auth rejection.
fn error_response(status: StatusCode, detail: &'static str) -> Response {
    (status, Json(ErrorDetail { detail })).into_response()
}

/// Double-submit CSRF guard for state-changing routes. The initial device
/// token exchange is exempt because it is the proof used to establish the
/// session; all other POST, PATCH and DELETE requests must mirror the CSRF
/// cookie in the `x-csrf-token` header.
pub async fn csrf_middleware(
    State(_app): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method();
    let path = request.uri().path();
    let is_login_exchange = method == Method::POST && path == "/auth/session";
    let changes_state = matches!(*method, Method::POST | Method::PATCH | Method::DELETE);
    if !changes_state || is_login_exchange {
        return next.run(request).await;
    }

    let cookie_token = cookie_value(request.headers(), CSRF_COOKIE);
    let header_token = request
        .headers()
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok());
    if matches!((cookie_token.as_deref(), header_token), (Some(cookie), Some(header)) if cookie == header)
    {
        return next.run(request).await;
    }

    tracing::debug!(method = %method, path, "request rejected: CSRF validation failed");
    error_response(StatusCode::FORBIDDEN, "csrf validation failed")
}

/// First value of cookie `name` across all `Cookie` headers, or `None`.
/// Cookie values are never logged — this helper handles session tokens.
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|header| {
            header
                .split(';')
                .filter_map(|pair| {
                    let (cookie_name, value) = pair.trim().split_once('=')?;
                    cookie_name.trim().eq(name).then(|| value.trim().to_owned())
                })
                .next()
        })
}

/// Authenticated caller, extracted from the [`SESSION_COOKIE`] cookie.
/// Handlers taking `AuthUser` are unreachable without a live session:
/// missing, unknown and expired cookies all reject with
/// `401 {"detail":"unauthorized"}` before the handler runs. Rejections are
/// logged at debug level; cookie values never appear in logs.
#[derive(Debug, Clone)]
pub struct AuthUser {
    /// Local `users.id` owning the session.
    pub user_id: i64,
    /// Telegram username of that user.
    pub telegram_username: String,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let reject = |reason: &str| {
            tracing::debug!("auth rejected: {reason}");
            error_response(StatusCode::UNAUTHORIZED, "unauthorized")
        };
        let Some(raw_token) = cookie_value(&parts.headers, SESSION_COOKIE) else {
            return Err(reject("no session cookie"));
        };
        match valid_session(&state.db, &raw_token) {
            Some(session) => Ok(AuthUser {
                user_id: session.user_id,
                telegram_username: session.telegram_username,
            }),
            None => Err(reject("unknown or expired session")),
        }
    }
}

/// `GET /api/auth/config` response — the bootstrap the login view needs to
/// reach the Supabase edge functions directly (issue #5).
#[derive(Serialize)]
struct AuthConfigResponse {
    supabase_url: String,
    anon_key: String,
}

/// `GET /api/auth/config` — public; serves the Supabase project URL and the
/// anon key (the service key never leaves the server).
pub(crate) async fn auth_config(State(app): State<AppState>) -> Response {
    Json(AuthConfigResponse {
        supabase_url: app.config.supabase_url.clone(),
        anon_key: app.config.supabase_anon_key.clone(),
    })
    .into_response()
}

/// `POST /auth/session` request body (`pub(crate)`: it appears in the
/// handler's extractor position, which the routing generics expose).
#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    device_token: String,
}

/// `POST /auth/session` success body.
#[derive(Serialize)]
struct LoginResponse {
    telegram_username: String,
}

/// `POST /auth/session` — exchanges a device token for session cookies
/// (issue #5). The presented token is hashed and checked against Supabase's
/// `devices` table; unknown devices and Supabase rejections fail closed with
/// one shared `401` (never revealing which), transport failures surface as
/// `503`. On success the Telegram identity is upserted locally, a session
/// row is created, and the raw session token plus a CSRF token go to the
/// browser as cookies. The device heartbeat (`touch_device`) runs
/// best-effort in the background.
pub(crate) async fn post_auth_session(
    MaybeConnectInfo(peer): MaybeConnectInfo,
    State(app): State<AppState>,
    Json(request): Json<LoginRequest>,
) -> Response {
    let rate_limit_key = peer
        .map(|address| address.ip().to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    if !app
        .limiter
        .check(&rate_limit_key, app.config.login_rate_limit_per_min)
    {
        tracing::debug!("login rejected: request rate limit exceeded");
        let mut response = error_response(StatusCode::TOO_MANY_REQUESTS, "too many login attempts");
        response
            .headers_mut()
            .insert("retry-after", HeaderValue::from_static("60"));
        return response;
    }

    let device_token_hash = hash_token(&request.device_token);
    let device = match app.supabase.find_active_device(&device_token_hash).await {
        Ok(Some(device)) => device,
        Ok(None) => {
            tracing::debug!("login rejected: no active device for the presented token");
            return error_response(StatusCode::UNAUTHORIZED, "invalid device token");
        }
        // A Supabase-level rejection (revoked mid-flight, service role
        // denied, ...) is still "not a live device": same 401, no detail.
        Err(SupabaseError::Status(status)) => {
            tracing::debug!(
                status,
                "login rejected: device lookup answered with an error status"
            );
            return error_response(StatusCode::UNAUTHORIZED, "invalid device token");
        }
        Err(SupabaseError::Http(error)) => {
            tracing::warn!(error = %error, "login unavailable: device lookup failed");
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "login service unavailable");
        }
    };

    let user_id =
        match upsert_telegram_user(&app.db, device.telegram_user_id, &device.telegram_username) {
            Ok(user_id) => user_id,
            Err(error) => {
                tracing::error!(error = %error, "login failed: user upsert failed");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "login failed");
            }
        };
    let token = match create_session(
        &app.db,
        user_id,
        &device_token_hash,
        app.config.session_ttl_hours,
    ) {
        Ok(token) => token,
        Err(error) => {
            tracing::error!(error = %error, "login failed: session creation failed");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "login failed");
        }
    };
    let csrf = generate_token();

    // Heartbeat: `last_seen_at = now` for this device. Best-effort — the
    // login never waits for it and a failure is only a warning.
    let supabase = app.supabase.clone();
    let heartbeat_hash = device_token_hash.clone();
    tokio::spawn(async move {
        if let Err(error) = supabase.touch_device(&heartbeat_hash).await {
            tracing::warn!(error = %error, "device heartbeat failed");
        }
    });

    let mut response = (
        StatusCode::OK,
        Json(LoginResponse {
            telegram_username: device.telegram_username,
        }),
    )
        .into_response();
    let session_cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={}",
        u64::from(app.config.session_ttl_hours) * 3600
    );
    let csrf_cookie = format!("{CSRF_COOKIE}={csrf}; Secure; SameSite=Lax; Path=/");
    match (
        HeaderValue::from_str(&session_cookie),
        HeaderValue::from_str(&csrf_cookie),
    ) {
        (Ok(session_value), Ok(csrf_value)) => {
            response
                .headers_mut()
                .append(header::SET_COOKIE, session_value);
            response
                .headers_mut()
                .append(header::SET_COOKIE, csrf_value);
            response
        }
        _ => error_response(StatusCode::INTERNAL_SERVER_ERROR, "login failed"),
    }
}

/// `GET /api/me` response body.
#[derive(Serialize)]
struct MeResponse {
    telegram_username: String,
}

/// `GET /api/me` — identity of the caller's session (issue #5).
pub(crate) async fn get_api_me(user: AuthUser) -> Response {
    Json(MeResponse {
        telegram_username: user.telegram_username,
    })
    .into_response()
}

/// Browser session fields exposed by the ownership route.
#[derive(Serialize)]
struct BrowserSessionResponse {
    id: i64,
    display_name: String,
    status: String,
    created_at: String,
}

/// `GET /api/browser-sessions` — returns only rows owned by the authenticated
/// local user. This is the ownership boundary for browser session data.
pub(crate) async fn get_api_browser_sessions(
    State(app): State<AppState>,
    user: AuthUser,
) -> Response {
    let rows = app.db.with_connection(|conn| {
        let mut statement = conn.prepare(
            "SELECT id, display_name, status, created_at
             FROM browser_sessions WHERE user_id = ?1 ORDER BY id",
        )?;
        let rows = statement.query_map([user.user_id], |row| {
            Ok(BrowserSessionResponse {
                id: row.get(0)?,
                display_name: row.get(1)?,
                status: row.get(2)?,
                created_at: row.get(3)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    });

    match rows {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "browser session lookup failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "browser session lookup failed",
            )
        }
    }
}

/// `DELETE /auth/session` — deletes the caller's session and then revokes its
/// device in Supabase. Device revocation is best-effort so an unavailable
/// identity service cannot keep a user signed in locally.
pub(crate) async fn delete_auth_session(
    State(app): State<AppState>,
    headers: HeaderMap,
    _user: AuthUser,
) -> Response {
    let Some(raw_token) = cookie_value(&headers, SESSION_COOKIE) else {
        return error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let Some(session) = valid_session(&app.db, &raw_token) else {
        return error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    if let Err(error) = delete_session(&app.db, &raw_token) {
        tracing::error!(error = %error, "logout failed: session deletion failed");
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "logout failed");
    }
    if let Err(error) = app.supabase.revoke_device(&session.device_token_hash).await {
        tracing::warn!(error = %error, "device revocation failed during logout");
    }

    let mut response = StatusCode::NO_CONTENT.into_response();
    let session_cookie = format!(
        "{SESSION_COOKIE}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
    );
    let csrf_cookie = format!(
        "{CSRF_COOKIE}=; Secure; SameSite=Lax; Path=/; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
    );
    for cookie in [session_cookie, csrf_cookie] {
        match HeaderValue::from_str(&cookie) {
            Ok(value) => {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
            Err(error) => {
                tracing::error!(error = %error, "logout failed: invalid cookie header");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "logout failed");
            }
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh, fully migrated in-memory database for one test.
    fn test_db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.migrate().unwrap();
        db
    }

    #[test]
    fn generate_token_is_64_hex_and_unique() {
        let token = generate_token();
        assert_eq!(token.len(), 64);
        assert!(
            token.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
            "token must be 64 lowercase hex chars, got {token}"
        );
        assert_ne!(generate_token(), token, "tokens must not repeat");
    }

    #[test]
    fn hash_token_is_sha256_hex() {
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn upsert_telegram_user_inserts_then_updates() {
        let db = test_db();
        let first = upsert_telegram_user(&db, 42, "alice").unwrap();
        let second = upsert_telegram_user(&db, 42, "alice-renamed").unwrap();
        assert_eq!(first, second, "same telegram id must map to one user row");
        db.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM users WHERE telegram_user_id = 42",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1, "upsert must not duplicate the user row");
            let username: String = conn.query_row(
                "SELECT telegram_username FROM users WHERE telegram_user_id = 42",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(username, "alice-renamed");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn create_session_roundtrip_via_valid_session() {
        let db = test_db();
        let user_id = upsert_telegram_user(&db, 7, "bob").unwrap();
        let token = create_session(&db, user_id, "device-hash", 168).unwrap();
        assert_eq!(token.len(), 64);
        let stored = valid_session(&db, &token).expect("fresh session must validate");
        assert_eq!(
            stored,
            StoredSession {
                user_id,
                telegram_username: "bob".to_string(),
                device_token_hash: "device-hash".to_string(),
            }
        );
    }

    #[test]
    fn expired_session_is_rejected_and_deleted() {
        let db = test_db();
        let user_id = upsert_telegram_user(&db, 7, "bob").unwrap();
        let token = create_session(&db, user_id, "device-hash", 1).unwrap();
        db.with_connection(|conn| {
            conn.execute(
                "UPDATE sessions SET expires_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(
            valid_session(&db, &token).is_none(),
            "expired session must not validate"
        );
        db.with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
            assert_eq!(count, 0, "expired row must be lazily deleted on miss");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn delete_session_removes_row() {
        let db = test_db();
        let user_id = upsert_telegram_user(&db, 7, "bob").unwrap();
        let token = create_session(&db, user_id, "device-hash", 168).unwrap();
        delete_session(&db, &token).unwrap();
        assert!(valid_session(&db, &token).is_none());
        db.with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
            assert_eq!(count, 0, "logout must remove the sessions row");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unknown_token_returns_none() {
        let db = test_db();
        assert!(valid_session(&db, "not-a-real-token").is_none());
    }

    #[test]
    fn login_limiter_caps_within_window() {
        let limiter = LoginLimiter::default();
        assert!(limiter.check_with_now("192.0.2.1", 2, 120));
        assert!(limiter.check_with_now("192.0.2.1", 2, 120));
        assert!(!limiter.check_with_now("192.0.2.1", 2, 120));
    }

    #[test]
    fn login_rate_limit_allows_after_window() {
        let limiter = LoginLimiter::default();
        assert!(limiter.check_with_now("192.0.2.2", 1, 120));
        assert!(!limiter.check_with_now("192.0.2.2", 1, 179));
        assert!(limiter.check_with_now("192.0.2.2", 1, 180));
    }
}
