//! HTTP server (Axum): environment-based configuration, routing, health
//! check and static frontend serving (PRD sections 4, 5, 11, 14).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use axum::{Json, Router};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::{DefaultMakeSpan, DefaultOnRequest, DefaultOnResponse, TraceLayer};
use tracing::Level;

use crate::auth::AppState;

/// Server configuration, read from `XBA_*` environment variables (PRD
/// section 14). No config files; missing optional variables take defaults,
/// `XBA_SECRET_KEY` and the Supabase variables are required and non-empty.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    /// `XBA_HOST`, default `"127.0.0.1"`.
    pub host: String,
    /// `XBA_PORT`, default `8080`.
    pub port: u16,
    /// `XBA_DB_PATH`, default `"./data/xba.db"`; stored for the SQLite milestone.
    pub db_path: PathBuf,
    /// `XBA_SECRET_KEY`, required; never logged.
    pub secret_key: String,
    /// `XBA_STATIC_DIR`, default `"./frontend/dist"`; root for serving the built UI.
    pub static_dir: PathBuf,
    /// `XBA_MAX_BODY_BYTES`, default `1_048_576`; applied via `DefaultBodyLimit`.
    pub max_body_bytes: usize,
    /// `XBA_MAX_BROWSER_SESSIONS`, default `4`; stored for the session milestone.
    pub max_browser_sessions: u32,
    /// `XBA_SUPABASE_URL`, required; base URL of the Supabase project.
    pub supabase_url: String,
    /// `XBA_SUPABASE_SERVICE_ROLE_KEY`, required; never logged.
    pub supabase_service_key: String,
    /// `XBA_SUPABASE_ANON_KEY`, required.
    pub supabase_anon_key: String,
    /// `XBA_SESSION_TTL_HOURS`, default `168`; session lifetime in hours.
    pub session_ttl_hours: u32,
    /// `XBA_LOGIN_RATE_LIMIT_PER_MIN`, default `10`; stored for the session milestone.
    pub login_rate_limit_per_min: u32,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("db_path", &self.db_path)
            .field("secret_key", &"[redacted]")
            .field("static_dir", &self.static_dir)
            .field("max_body_bytes", &self.max_body_bytes)
            .field("max_browser_sessions", &self.max_browser_sessions)
            .field("supabase_url", &self.supabase_url)
            .field("supabase_service_key", &"[redacted]")
            .field("supabase_anon_key", &self.supabase_anon_key)
            .field("session_ttl_hours", &self.session_ttl_hours)
            .field("login_rate_limit_per_min", &self.login_rate_limit_per_min)
            .finish()
    }
}

/// The environment variable names `Config` reads, in field order.
const CONFIG_VARS: [&str; 12] = [
    "XBA_HOST",
    "XBA_PORT",
    "XBA_DB_PATH",
    "XBA_SECRET_KEY",
    "XBA_STATIC_DIR",
    "XBA_MAX_BODY_BYTES",
    "XBA_MAX_BROWSER_SESSIONS",
    "XBA_SUPABASE_URL",
    "XBA_SUPABASE_SERVICE_ROLE_KEY",
    "XBA_SUPABASE_ANON_KEY",
    "XBA_SESSION_TTL_HOURS",
    "XBA_LOGIN_RATE_LIMIT_PER_MIN",
];

/// Parse configuration from name/value pairs; missing optional variables
/// take defaults, `XBA_SECRET_KEY` and the Supabase variables are required.
/// Errors name the variable; error messages never echo the secret value.
pub fn config_from_pairs<'a>(
    vars: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> Result<Config, String> {
    let lookup: HashMap<&str, Option<&str>> = vars.into_iter().collect();
    let get = |name: &str| lookup.get(name).copied().flatten();

    let host = match get("XBA_HOST") {
        None => "127.0.0.1".to_owned(),
        Some("") => return Err("XBA_HOST: value must not be empty".to_owned()),
        Some(value) => value.to_owned(),
    };
    let port = optional_parse("XBA_PORT", get("XBA_PORT"), 8080)?;
    let db_path = get("XBA_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./data/xba.db"));
    let secret_key = match get("XBA_SECRET_KEY") {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => return Err("XBA_SECRET_KEY must be set to a non-empty value".to_owned()),
    };
    let static_dir = get("XBA_STATIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./frontend/dist"));
    let max_body_bytes =
        optional_parse("XBA_MAX_BODY_BYTES", get("XBA_MAX_BODY_BYTES"), 1_048_576)?;
    let max_browser_sessions = optional_parse(
        "XBA_MAX_BROWSER_SESSIONS",
        get("XBA_MAX_BROWSER_SESSIONS"),
        4,
    )?;
    if max_browser_sessions == 0 {
        return Err("XBA_MAX_BROWSER_SESSIONS: value must be greater than zero".to_owned());
    }
    let supabase_url = match get("XBA_SUPABASE_URL") {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => return Err("XBA_SUPABASE_URL must be set to a non-empty value".to_owned()),
    };
    let supabase_service_key = match get("XBA_SUPABASE_SERVICE_ROLE_KEY") {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => {
            return Err("XBA_SUPABASE_SERVICE_ROLE_KEY must be set to a non-empty value".to_owned())
        }
    };
    let supabase_anon_key = match get("XBA_SUPABASE_ANON_KEY") {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => return Err("XBA_SUPABASE_ANON_KEY must be set to a non-empty value".to_owned()),
    };
    let session_ttl_hours =
        optional_parse("XBA_SESSION_TTL_HOURS", get("XBA_SESSION_TTL_HOURS"), 168)?;
    let login_rate_limit_per_min = optional_parse(
        "XBA_LOGIN_RATE_LIMIT_PER_MIN",
        get("XBA_LOGIN_RATE_LIMIT_PER_MIN"),
        10,
    )?;

    Ok(Config {
        host,
        port,
        db_path,
        secret_key,
        static_dir,
        max_body_bytes,
        max_browser_sessions,
        supabase_url,
        supabase_service_key,
        supabase_anon_key,
        session_ttl_hours,
        login_rate_limit_per_min,
    })
}

/// Read the process environment for the `XBA_*` variables and parse them.
pub fn config_from_env() -> Result<Config, String> {
    let values: Vec<Option<String>> = CONFIG_VARS
        .iter()
        .map(|name| std::env::var(name).ok())
        .collect();
    let pairs: Vec<(&str, Option<&str>)> = CONFIG_VARS
        .iter()
        .copied()
        .zip(values.iter())
        .map(|(name, value)| (name, value.as_deref()))
        .collect();
    config_from_pairs(pairs)
}

fn optional_parse<T: std::str::FromStr>(
    name: &str,
    value: Option<&str>,
    default: T,
) -> Result<T, String> {
    match value {
        None => Ok(default),
        Some(raw) => raw
            .parse::<T>()
            .map_err(|_| format!("{name}: invalid value {raw:?}")),
    }
}

/// Router: `GET /health`, the auth routes (`POST /auth/session`,
/// `GET /api/auth/config`, `GET /api/me` — issue #5) plus the built frontend
/// served from `app.config.static_dir`, falling back to `index.html` for SPA
/// routes. Request lines are logged at INFO (method, path, status, duration);
/// bodies, headers and cookie values are never logged (PRD section 12).
pub fn build_router(app: &AppState) -> Router {
    let static_dir = app.config.static_dir.clone();
    let index_file = static_dir.join("index.html");
    Router::new()
        .route("/health", get(health))
        .route(
            "/auth/session",
            post(crate::auth::post_auth_session).delete(crate::auth::delete_auth_session),
        )
        .route("/api/auth/config", get(crate::auth::auth_config))
        .route("/api/me", get(crate::auth::get_api_me))
        .route(
            "/api/browser-sessions",
            get(crate::auth::get_api_browser_sessions),
        )
        .route(
            "/sessions",
            post(crate::browser::create_session).get(crate::browser::list_sessions),
        )
        .route(
            "/sessions/{id}",
            get(crate::browser::get_session).delete(crate::browser::delete_session),
        )
        .route("/sessions/{id}/start", post(crate::browser::start_session))
        .route("/sessions/{id}/stop", post(crate::browser::stop_session))
        .route_layer(from_fn_with_state(
            app.clone(),
            crate::auth::csrf_middleware,
        ))
        .fallback_service(ServeDir::new(&static_dir).fallback(ServeFile::new(index_file)))
        .layer(DefaultBodyLimit::max(app.config.max_body_bytes))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_request(DefaultOnRequest::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .with_state(app.clone())
}

#[derive(serde::Serialize)]
struct HealthStatus {
    status: String,
    version: String,
}

async fn health() -> Json<HealthStatus> {
    Json(HealthStatus {
        status: "ok".to_owned(),
        version: crate::VERSION.to_owned(),
    })
}

/// Open and migrate the database at `config.db_path`; failures abort startup
/// with a clear I/O error (fail fast, PRD section 14).
fn init_db(config: &Config) -> std::io::Result<(crate::persistence::Db, i64)> {
    let db = crate::persistence::Db::open(&config.db_path).map_err(|err| {
        std::io::Error::other(format!("open database {}: {err}", config.db_path.display()))
    })?;
    let schema_version = db
        .migrate()
        .map_err(|err| std::io::Error::other(format!("migrate database: {err}")))?;
    Ok((db, schema_version))
}

/// Bind `host:port` and serve the router until shutdown (Ctrl-C or SIGTERM).
/// The startup log line never includes the secret key (PRD section 12).
pub async fn run(config: Config) -> std::io::Result<()> {
    let (db, schema_version) = init_db(&config)?;
    tracing::info!(
        db_path = %config.db_path.display(),
        schema_version,
        "database ready"
    );
    let supabase =
        crate::supabase::SupabaseClient::new(&config.supabase_url, &config.supabase_service_key)
            .map_err(std::io::Error::other)?;
    let addr = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let db = Arc::new(db);
    let db_parent = config
        .db_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let browser_sessions = Arc::new(
        crate::browser::BrowserSessionManager::new(
            db.clone(),
            db_parent.join("browser-profiles"),
            config.max_browser_sessions,
        )
        .map_err(std::io::Error::other)?,
    );
    let recovered = browser_sessions
        .recover()
        .await
        .map_err(|_| std::io::Error::other("browser session recovery failed"))?;
    tracing::info!(
        recovered_browser_sessions = recovered,
        "browser sessions recovered"
    );
    tracing::info!(
        addr = %addr,
        db_path = %config.db_path.display(),
        static_dir = %config.static_dir.display(),
        max_browser_sessions = config.max_browser_sessions,
        "server listening"
    );
    let app = AppState {
        config,
        db,
        supabase,
        limiter: Arc::new(crate::auth::LoginLimiter::default()),
        browser_sessions,
    };
    serve_with_shutdown(app, listener, shutdown_signal()).await
}

async fn serve_with_shutdown<F>(
    app: AppState,
    listener: tokio::net::TcpListener,
    shutdown: F,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let router = build_router(&app);
    let serve_result = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await;
    let shutdown_result = app
        .browser_sessions
        .shutdown()
        .await
        .map_err(|_| std::io::Error::other("managed browser shutdown failed"));
    match serve_result {
        Err(error) => Err(error),
        Ok(()) => shutdown_result,
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    let sigterm = {
        let mut sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        async move {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let sigterm = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm => {}
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use std::path::PathBuf;
    use tower::ServiceExt;

    use crate::auth::{self, AppState};
    use crate::supabase::tests::{spawn_stub, spawn_stub_matching, SERVICE_KEY};
    use crate::supabase::SupabaseClient;

    /// App state for router tests: migrated in-memory database, default
    /// limiter, and a Supabase client pointed at `http://127.0.0.1:1`
    /// (unreachable — the login tests that exercise Supabase override it via
    /// [`test_state_with_supabase`]).
    fn test_state(static_dir: &std::path::Path) -> AppState {
        let supabase = SupabaseClient::new("http://127.0.0.1:1", "svc-key").unwrap();
        test_state_with_supabase(static_dir, supabase)
    }

    /// [`test_state`] with a caller-chosen Supabase client (usually one
    /// built against a freshly spawned stub server).
    fn test_state_with_supabase(
        static_dir: &std::path::Path,
        supabase: SupabaseClient,
    ) -> AppState {
        let db = crate::persistence::Db::open_in_memory().unwrap();
        db.migrate().unwrap();
        let db = std::sync::Arc::new(db);
        let config = test_config(static_dir);
        let browser_sessions = std::sync::Arc::new(
            crate::browser::BrowserSessionManager::new(
                db.clone(),
                temp_db_dir("browser-profiles"),
                config.max_browser_sessions,
            )
            .unwrap(),
        );
        AppState {
            config,
            db,
            supabase,
            limiter: std::sync::Arc::new(auth::LoginLimiter::default()),
            browser_sessions,
        }
    }

    /// `POST /auth/session` request with a JSON body.
    fn post_login(body: &serde_json::Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/auth/session")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// Response body parsed as JSON.
    async fn body_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn session_test_state() -> (AppState, i64, String, String, String, String) {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let alice_id = auth::upsert_telegram_user(&app.db, 301, "alice").unwrap();
        let bob_id = auth::upsert_telegram_user(&app.db, 302, "bob").unwrap();
        let alice_cookie = auth::create_session(&app.db, alice_id, "alice-device", 168).unwrap();
        let bob_cookie = auth::create_session(&app.db, bob_id, "bob-device", 168).unwrap();
        (
            app,
            alice_id,
            alice_cookie,
            bob_cookie,
            "alice-csrf".to_owned(),
            "bob-csrf".to_owned(),
        )
    }

    async fn create_session_via_api(app: &AppState, session: &str, csrf: &str) -> i64 {
        let response = super::build_router(app)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/sessions")
                    .header("content-type", "application/json")
                    .header(
                        "cookie",
                        format!(
                            "{}={session}; {}={csrf}",
                            auth::SESSION_COOKIE,
                            auth::CSRF_COOKIE
                        ),
                    )
                    .header(auth::CSRF_HEADER, csrf)
                    .body(Body::from(r#"{"display_name":"Research"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        body_json(response).await["id"].as_i64().unwrap()
    }

    async fn request_session(
        app: &AppState,
        session: &str,
        csrf: &str,
        method: &str,
        path: &str,
    ) -> Response {
        super::build_router(app)
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(
                        "cookie",
                        format!(
                            "{}={session}; {}={csrf}",
                            auth::SESSION_COOKIE,
                            auth::CSRF_COOKIE
                        ),
                    )
                    .header(auth::CSRF_HEADER, csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn request_session_without_csrf(
        app: &AppState,
        session: &str,
        method: &str,
        path: &str,
    ) -> Response {
        super::build_router(app)
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("cookie", format!("{}={session}", auth::SESSION_COOKIE))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    fn test_config(static_dir: &std::path::Path) -> super::Config {
        super::Config {
            host: "127.0.0.1".into(),
            port: 8080,
            db_path: std::path::PathBuf::from("./data/xba.db"),
            secret_key: "test-secret".into(),
            static_dir: static_dir.to_path_buf(),
            max_body_bytes: 1_048_576,
            max_browser_sessions: 4,
            supabase_url: "http://supabase.test".into(),
            supabase_service_key: "svc-key".into(),
            supabase_anon_key: "anon-key".into(),
            session_ttl_hours: 168,
            login_rate_limit_per_min: 10,
        }
    }

    fn temp_static_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xba-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<html>xba-test</html>").unwrap();
        dir
    }

    #[tokio::test]
    async fn health_route_returns_200_with_status_and_version() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let router = super::build_router(&app);
        let res = router
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["version"], crate::VERSION);
    }

    #[tokio::test]
    async fn unknown_path_falls_back_to_index_html() {
        let dir = temp_static_dir();
        let app = test_state(&dir);
        let router = super::build_router(&app);
        for uri in ["/", "/some/spa/route"] {
            let res = router
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK, "uri: {uri}");
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(bytes.as_ref(), b"<html>xba-test</html>", "uri: {uri}");
        }
    }

    // --- Session routes and auth extractor (issue #5) -----------------------

    #[tokio::test]
    async fn post_auth_session_sets_secure_cookie_attributes() {
        let device_token = "device-secret-for-alice";
        let (stub_url, _stub) = spawn_stub_matching(&auth::hash_token(device_token)).await;
        let supabase = SupabaseClient::new(&stub_url, SERVICE_KEY).unwrap();
        let app = test_state_with_supabase(std::path::Path::new("/nonexistent"), supabase);
        let res = super::build_router(&app)
            .oneshot(post_login(
                &serde_json::json!({ "device_token": device_token }),
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let cookies: Vec<String> = res
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok().map(ToOwned::to_owned))
            .collect();
        assert_eq!(cookies.len(), 2, "session + csrf cookies, got {cookies:?}");
        let json = body_json(res).await;
        assert_eq!(json["telegram_username"], "alice");
        let max_age = format!("Max-Age={}", u64::from(app.config.session_ttl_hours) * 3600);
        let session_cookie = cookies
            .iter()
            .find(|cookie| cookie.starts_with(&format!("{}=", auth::SESSION_COOKIE)))
            .expect("session cookie must be set");
        for attribute in [
            "HttpOnly",
            "Secure",
            "SameSite=Lax",
            "Path=/",
            max_age.as_str(),
        ] {
            assert!(
                session_cookie.contains(attribute),
                "session cookie {session_cookie:?} missing {attribute}"
            );
        }
        let csrf_cookie = cookies
            .iter()
            .find(|cookie| cookie.starts_with(&format!("{}=", auth::CSRF_COOKIE)))
            .expect("csrf cookie must be set");
        for attribute in ["Secure", "SameSite=Lax", "Path=/"] {
            assert!(
                csrf_cookie.contains(attribute),
                "csrf cookie {csrf_cookie:?} missing {attribute}"
            );
        }
        assert!(
            !csrf_cookie.contains("HttpOnly"),
            "csrf cookie must stay readable by JS: {csrf_cookie}"
        );

        // The issued cookie validates against the store with the login's
        // identity and device hash.
        let token = session_cookie
            .split(';')
            .next()
            .unwrap()
            .trim()
            .strip_prefix(&format!("{}=", auth::SESSION_COOKIE))
            .unwrap()
            .to_owned();
        let stored = auth::valid_session(&app.db, &token).expect("issued session must validate");
        assert_eq!(stored.telegram_username, "alice");
        assert_eq!(stored.device_token_hash, auth::hash_token(device_token));
    }

    #[tokio::test]
    async fn post_auth_session_rejects_unknown_device() {
        let (stub_url, _stub) = spawn_stub().await;
        let supabase = SupabaseClient::new(&stub_url, SERVICE_KEY).unwrap();
        let app = test_state_with_supabase(std::path::Path::new("/nonexistent"), supabase);
        let res = super::build_router(&app)
            .oneshot(post_login(
                &serde_json::json!({ "device_token": "nobody-has-this" }),
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(res.headers().get_all("set-cookie").iter().count(), 0);
        let json = body_json(res).await;
        assert_eq!(
            json,
            serde_json::json!({ "detail": "invalid device token" })
        );
    }

    #[tokio::test]
    async fn post_auth_session_maps_supabase_errors() {
        // Supabase reachable but rejecting the device lookup (401) is a bad
        // token, not an outage: 401, same message as an unknown device.
        let (stub_url, _stub) = spawn_stub().await;
        let supabase = SupabaseClient::new(&stub_url, "not-the-service-key").unwrap();
        let app = test_state_with_supabase(std::path::Path::new("/nonexistent"), supabase);
        let res = super::build_router(&app)
            .oneshot(post_login(&serde_json::json!({ "device_token": "t" })))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let json = body_json(res).await;
        assert_eq!(
            json,
            serde_json::json!({ "detail": "invalid device token" })
        );

        // Supabase unreachable is an outage: 503.
        let supabase = SupabaseClient::new("http://127.0.0.1:1", SERVICE_KEY).unwrap();
        let app = test_state_with_supabase(std::path::Path::new("/nonexistent"), supabase);
        let res = super::build_router(&app)
            .oneshot(post_login(&serde_json::json!({ "device_token": "t" })))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let json = body_json(res).await;
        assert_eq!(
            json,
            serde_json::json!({ "detail": "login service unavailable" })
        );
    }

    #[tokio::test]
    async fn get_api_me_requires_session() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let router = super::build_router(&app);
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/me")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        // A cookie that does not name a live session is rejected the same way.
        let res = router
            .oneshot(
                Request::builder()
                    .uri("/api/me")
                    .header(
                        "cookie",
                        format!("{}=not-a-real-token", auth::SESSION_COOKIE),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn get_api_me_returns_username_with_valid_session() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let user_id = auth::upsert_telegram_user(&app.db, 7, "bob").unwrap();
        let token = auth::create_session(&app.db, user_id, "device-hash", 168).unwrap();
        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .uri("/api/me")
                    .header("cookie", format!("{}={token}", auth::SESSION_COOKIE))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json = body_json(res).await;
        assert_eq!(json, serde_json::json!({ "telegram_username": "bob" }));
    }

    #[tokio::test]
    async fn auth_config_returns_supabase_url_and_anon_key() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .uri("/api/auth/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json = body_json(res).await;
        assert_eq!(
            json,
            serde_json::json!({
                "supabase_url": "http://supabase.test",
                "anon_key": "anon-key"
            })
        );
    }

    #[tokio::test]
    async fn delete_auth_session_deletes_row_and_clears_cookies() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let user_id = auth::upsert_telegram_user(&app.db, 91, "logout-user").unwrap();
        let token = auth::create_session(&app.db, user_id, "device-hash", 168).unwrap();

        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/auth/session")
                    .header(
                        "cookie",
                        format!(
                            "{}={token}; {}=logout-csrf",
                            auth::SESSION_COOKIE,
                            auth::CSRF_COOKIE
                        ),
                    )
                    .header(auth::CSRF_HEADER, "logout-csrf")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert!(auth::valid_session(&app.db, &token).is_none());
        let cookies: Vec<_> = res
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            cookies.len(),
            2,
            "both cookies must be expired: {cookies:?}"
        );
        for name in [auth::SESSION_COOKIE, auth::CSRF_COOKIE] {
            let cookie = cookies
                .iter()
                .find(|cookie| cookie.starts_with(&format!("{name}=")))
                .unwrap_or_else(|| panic!("missing clearing cookie {name}: {cookies:?}"));
            assert!(
                cookie.contains("Max-Age=0"),
                "cookie was not expired: {cookie}"
            );
            assert!(
                cookie.contains("Expires=Thu, 01 Jan 1970 00:00:00 GMT"),
                "cookie has no epoch expiry: {cookie}"
            );
        }
    }

    #[tokio::test]
    async fn delete_auth_session_requires_session() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/auth/session")
                    .header("cookie", format!("{}=csrf-required", auth::CSRF_COOKIE))
                    .header(auth::CSRF_HEADER, "csrf-required")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn delete_auth_session_best_effort_device_revoke() {
        let supabase = SupabaseClient::new("http://127.0.0.1:1", SERVICE_KEY).unwrap();
        let app = test_state_with_supabase(std::path::Path::new("/nonexistent"), supabase);
        let user_id = auth::upsert_telegram_user(&app.db, 92, "revoke-user").unwrap();
        let token = auth::create_session(&app.db, user_id, "device-hash", 168).unwrap();

        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/auth/session")
                    .header(
                        "cookie",
                        format!(
                            "{}={token}; {}=logout-csrf",
                            auth::SESSION_COOKIE,
                            auth::CSRF_COOKIE
                        ),
                    )
                    .header(auth::CSRF_HEADER, "logout-csrf")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert!(auth::valid_session(&app.db, &token).is_none());
    }

    #[tokio::test]
    async fn csrf_rejects_missing_and_mismatched_header() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let user_id = auth::upsert_telegram_user(&app.db, 93, "csrf-user").unwrap();
        let token = auth::create_session(&app.db, user_id, "device-hash", 168).unwrap();
        let router = super::build_router(&app);
        let cookie = format!(
            "{}={token}; {}=expected-csrf",
            auth::SESSION_COOKIE,
            auth::CSRF_COOKIE
        );

        let missing = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::FORBIDDEN);

        let mismatched = router
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/auth/session")
                    .header("cookie", cookie)
                    .header(auth::CSRF_HEADER, "wrong-csrf")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mismatched.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn csrf_accepts_matching_header() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let user_id = auth::upsert_telegram_user(&app.db, 94, "csrf-user").unwrap();
        let token = auth::create_session(&app.db, user_id, "device-hash", 168).unwrap();
        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/auth/session")
                    .header(
                        "cookie",
                        format!(
                            "{}={token}; {}=matching-csrf",
                            auth::SESSION_COOKIE,
                            auth::CSRF_COOKIE
                        ),
                    )
                    .header(auth::CSRF_HEADER, "matching-csrf")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn csrf_exempts_post_auth_session() {
        let (stub_url, _stub) = spawn_stub().await;
        let supabase = SupabaseClient::new(&stub_url, SERVICE_KEY).unwrap();
        let app = test_state_with_supabase(std::path::Path::new("/nonexistent"), supabase);
        let res = super::build_router(&app)
            .oneshot(post_login(
                &serde_json::json!({ "device_token": "unknown" }),
            ))
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    async fn dummy_state_change() -> StatusCode {
        StatusCode::OK
    }

    #[tokio::test]
    async fn csrf_middleware_default_denies_any_state_change() {
        use axum::middleware::from_fn_with_state;
        use axum::routing::post;
        use axum::Router;

        let app = test_state(std::path::Path::new("/nonexistent"));
        let router = Router::new()
            .route(
                "/mutate",
                post(dummy_state_change)
                    .patch(dummy_state_change)
                    .delete(dummy_state_change),
            )
            .layer(from_fn_with_state(app.clone(), auth::csrf_middleware))
            .with_state(app);

        for method in ["POST", "PATCH", "DELETE"] {
            let res = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/mutate")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::FORBIDDEN,
                "{method} was not denied"
            );
        }
    }

    #[tokio::test]
    async fn login_rate_limit_enforced_without_connect_info() {
        let mut app = test_state(std::path::Path::new("/nonexistent"));
        app.config.login_rate_limit_per_min = 2;
        let router = super::build_router(&app);

        for attempt in 1..=3 {
            let response = router
                .clone()
                .oneshot(post_login(
                    &serde_json::json!({ "device_token": "unknown" }),
                ))
                .await
                .unwrap();
            if attempt < 3 {
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            } else {
                assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
                assert_eq!(response.headers().get("retry-after").unwrap(), "60");
                assert_eq!(
                    body_json(response).await,
                    serde_json::json!({ "detail": "too many login attempts" })
                );
            }
        }
    }

    #[tokio::test]
    async fn browser_sessions_requires_auth() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let res = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .uri("/api/browser-sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn browser_sessions_returns_only_caller_rows() {
        let app = test_state(std::path::Path::new("/nonexistent"));
        let alice_id = auth::upsert_telegram_user(&app.db, 101, "alice").unwrap();
        let bob_id = auth::upsert_telegram_user(&app.db, 102, "bob").unwrap();
        app.db
            .with_connection(|conn| {
                conn.execute(
                    "INSERT INTO browser_sessions (user_id, status, display_name)
                     VALUES (?1, 'ready', 'Alice One'), (?1, 'running', 'Alice Two'),
                            (?2, 'ready', 'Bob One')",
                    rusqlite::params![alice_id, bob_id],
                )?;
                Ok(())
            })
            .unwrap();
        let alice_token = auth::create_session(&app.db, alice_id, "alice-device", 168).unwrap();
        let bob_token = auth::create_session(&app.db, bob_id, "bob-device", 168).unwrap();
        let router = super::build_router(&app);

        let alice_response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/browser-sessions")
                    .header("cookie", format!("{}={alice_token}", auth::SESSION_COOKIE))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_response.status(), StatusCode::OK);
        let alice_rows = body_json(alice_response).await;
        assert_eq!(alice_rows.as_array().unwrap().len(), 2);
        assert_eq!(alice_rows[0]["id"], 1);
        assert_eq!(alice_rows[0]["display_name"], "Alice One");
        assert_eq!(alice_rows[0]["status"], "ready");
        assert!(!alice_rows[0]["created_at"].as_str().unwrap().is_empty());
        assert_eq!(alice_rows[1]["id"], 2);
        assert_eq!(alice_rows[1]["display_name"], "Alice Two");
        assert_eq!(alice_rows[1]["status"], "running");
        assert!(!alice_rows[1]["created_at"].as_str().unwrap().is_empty());

        let bob_response = router
            .oneshot(
                Request::builder()
                    .uri("/api/browser-sessions")
                    .header("cookie", format!("{}={bob_token}", auth::SESSION_COOKIE))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_response.status(), StatusCode::OK);
        let bob_rows = body_json(bob_response).await;
        assert_eq!(bob_rows.as_array().unwrap().len(), 1);
        assert_eq!(bob_rows[0]["id"], 3);
        assert_eq!(bob_rows[0]["display_name"], "Bob One");
        assert_eq!(bob_rows[0]["status"], "ready");
        assert!(!bob_rows[0]["created_at"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn session_routes_require_authentication_and_owner_scope() {
        let (app, alice_id, alice_cookie, bob_cookie, alice_csrf, bob_csrf) = session_test_state();
        let unauthenticated = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .uri("/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let unauthenticated_post = super::build_router(&app)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/sessions")
                    .header("content-type", "application/json")
                    .header("cookie", format!("{}=csrf-only", auth::CSRF_COOKIE))
                    .header(auth::CSRF_HEADER, "csrf-only")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthenticated_post.status(), StatusCode::UNAUTHORIZED);

        let alice_session_id = create_session_via_api(&app, &alice_cookie, &alice_csrf).await;
        let session_path = format!("/sessions/{alice_session_id}");
        for (method, path) in vec![
            ("GET", session_path.clone()),
            ("POST", format!("{session_path}/start")),
            ("POST", format!("{session_path}/stop")),
            ("DELETE", session_path),
        ] {
            let response = request_session(&app, &bob_cookie, &bob_csrf, method, &path).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
        }
        let invalid_id = request_session(
            &app,
            &alice_cookie,
            &alice_csrf,
            "GET",
            "/sessions/not-an-id",
        )
        .await;
        assert_eq!(invalid_id.status(), StatusCode::BAD_REQUEST);

        assert_eq!(
            app.browser_sessions
                .get(alice_id, alice_session_id)
                .await
                .unwrap()
                .status,
            crate::persistence::BrowserSessionStatus::Stopped
        );
    }

    #[tokio::test]
    async fn session_routes_create_start_stop_and_delete_real_browser() {
        let _guard = crate::browser::BROWSER_TEST_LOCK.lock().await;
        let (app, alice_id, alice_cookie, _, alice_csrf, _) = session_test_state();
        let session_id = create_session_via_api(&app, &alice_cookie, &alice_csrf).await;
        let session_path = format!("/sessions/{session_id}");

        let started = request_session(
            &app,
            &alice_cookie,
            &alice_csrf,
            "POST",
            &format!("{session_path}/start"),
        )
        .await;
        assert_eq!(started.status(), StatusCode::OK);
        assert_eq!(body_json(started).await["status"], "running");

        let stopped = request_session(
            &app,
            &alice_cookie,
            &alice_csrf,
            "POST",
            &format!("{session_path}/stop"),
        )
        .await;
        assert_eq!(stopped.status(), StatusCode::OK);
        assert_eq!(body_json(stopped).await["status"], "stopped");

        let deleted =
            request_session(&app, &alice_cookie, &alice_csrf, "DELETE", &session_path).await;
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        assert!(app
            .browser_sessions
            .get(alice_id, session_id)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn graceful_server_shutdown_stops_managed_browser_sessions() {
        let _guard = crate::browser::BROWSER_TEST_LOCK.lock().await;
        let (app, alice_id, _, _, _, _) = session_test_state();
        let session = app
            .browser_sessions
            .create(alice_id, "Shutdown")
            .await
            .unwrap();
        app.browser_sessions
            .start(alice_id, session.id)
            .await
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown_sender, shutdown_receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(super::serve_with_shutdown(
            app.clone(),
            listener,
            async move {
                let _ = shutdown_receiver.await;
            },
        ));

        let health = reqwest::get(format!("http://{address}/health"))
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        shutdown_sender.send(()).unwrap();
        server.await.unwrap().unwrap();

        let stopped = app
            .browser_sessions
            .get(alice_id, session.id)
            .await
            .unwrap();
        assert_eq!(
            stopped.status,
            crate::persistence::BrowserSessionStatus::Stopped
        );
        assert!(stopped.profile_storage_reference.is_some());
    }

    #[tokio::test]
    async fn session_list_and_responses_expose_only_the_callers_public_metadata() {
        let (app, _alice_id, alice_cookie, bob_cookie, alice_csrf, bob_csrf) = session_test_state();
        let alice_id = create_session_via_api(&app, &alice_cookie, &alice_csrf).await;
        let bob_id = create_session_via_api(&app, &bob_cookie, &bob_csrf).await;

        let alice_rows =
            body_json(request_session(&app, &alice_cookie, &alice_csrf, "GET", "/sessions").await)
                .await;
        assert_eq!(alice_rows.as_array().unwrap().len(), 1);
        assert_eq!(alice_rows[0]["id"], alice_id);
        assert_eq!(alice_rows[0]["display_name"], "Research");
        assert_eq!(alice_rows[0]["status"], "stopped");
        assert!(alice_rows[0]["created_at"].as_str().is_some());
        assert!(alice_rows[0]["updated_at"].as_str().is_some());
        assert!(alice_rows[0].get("user_id").is_none());
        assert!(alice_rows[0].get("profile_storage_reference").is_none());
        assert!(alice_rows[0].get("cdp_endpoint").is_none());

        let bob_rows =
            body_json(request_session(&app, &bob_cookie, &bob_csrf, "GET", "/sessions").await)
                .await;
        assert_eq!(bob_rows.as_array().unwrap().len(), 1);
        assert_eq!(bob_rows[0]["id"], bob_id);

        let detail_path = format!("/sessions/{alice_id}");
        let detail =
            body_json(request_session(&app, &alice_cookie, &alice_csrf, "GET", &detail_path).await)
                .await;
        assert_eq!(detail["id"], alice_id);
        assert_eq!(detail["status"], "stopped");
    }

    #[tokio::test]
    async fn state_changing_session_routes_require_csrf() {
        let (app, alice_id, alice_cookie, _, _, _) = session_test_state();
        let session = app
            .browser_sessions
            .create(alice_id, "Research")
            .await
            .unwrap();
        let session_path = format!("/sessions/{}", session.id);

        for (method, path) in vec![
            ("POST", "/sessions".to_owned()),
            ("POST", format!("{session_path}/start")),
            ("POST", format!("{session_path}/stop")),
            ("DELETE", session_path),
        ] {
            let response = request_session_without_csrf(&app, &alice_cookie, method, &path).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
        }

        assert_eq!(
            app.browser_sessions
                .get(alice_id, session.id)
                .await
                .unwrap()
                .status,
            crate::persistence::BrowserSessionStatus::Stopped
        );
    }

    fn temp_db_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xba-server-test-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn init_db_creates_and_migrates_database() {
        let dir = temp_db_dir("init");
        let mut cfg = test_config(std::path::Path::new("/nonexistent"));
        cfg.db_path = dir.join("xba.db");
        let (db, schema_version) = super::init_db(&cfg).unwrap();
        assert_eq!(schema_version, 2);
        assert_eq!(db.schema_version().unwrap(), 2);
        let reopened = crate::persistence::Db::open(&cfg.db_path).unwrap();
        assert_eq!(reopened.schema_version().unwrap(), 2);
    }

    #[test]
    fn init_db_fails_fast_on_unusable_path() {
        let dir = temp_db_dir("badpath");
        let file = dir.join("file.txt");
        std::fs::write(&file, b"not a directory").unwrap();
        let mut cfg = test_config(std::path::Path::new("/nonexistent"));
        cfg.db_path = file.join("xba.db");
        let err = super::init_db(&cfg).unwrap_err();
        assert!(
            err.to_string().contains(&cfg.db_path.display().to_string()),
            "error names the path: {err}"
        );
    }

    fn config(vars: &[(&str, Option<&str>)]) -> Result<super::Config, String> {
        super::config_from_pairs(vars.iter().copied())
    }

    #[test]
    fn defaults_for_optional_vars() {
        let cfg = config(&[
            ("XBA_SECRET_KEY", Some("test-secret")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key")),
            ("XBA_SUPABASE_ANON_KEY", Some("anon-key")),
        ])
        .unwrap();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 8080);
        assert_eq!(cfg.db_path, PathBuf::from("./data/xba.db"));
        assert_eq!(cfg.static_dir, PathBuf::from("./frontend/dist"));
        assert_eq!(cfg.max_body_bytes, 1_048_576);
        assert_eq!(cfg.max_browser_sessions, 4);
        assert_eq!(cfg.secret_key, "test-secret");
    }

    #[test]
    fn parses_all_vars() {
        let cfg = config(&[
            ("XBA_HOST", Some("0.0.0.0")),
            ("XBA_PORT", Some("9000")),
            ("XBA_DB_PATH", Some("/tmp/xba.db")),
            ("XBA_SECRET_KEY", Some("s3cret")),
            ("XBA_STATIC_DIR", Some("/srv/xba/ui")),
            ("XBA_MAX_BODY_BYTES", Some("2048")),
            ("XBA_MAX_BROWSER_SESSIONS", Some("8")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key")),
            ("XBA_SUPABASE_ANON_KEY", Some("anon-key")),
            ("XBA_SESSION_TTL_HOURS", Some("24")),
            ("XBA_LOGIN_RATE_LIMIT_PER_MIN", Some("30")),
        ])
        .unwrap();
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 9000);
        assert_eq!(cfg.db_path, PathBuf::from("/tmp/xba.db"));
        assert_eq!(cfg.static_dir, PathBuf::from("/srv/xba/ui"));
        assert_eq!(cfg.max_body_bytes, 2048);
        assert_eq!(cfg.max_browser_sessions, 8);
        assert_eq!(cfg.secret_key, "s3cret");
        assert_eq!(cfg.supabase_url, "http://supabase.test");
        assert_eq!(cfg.supabase_service_key, "svc-key");
        assert_eq!(cfg.supabase_anon_key, "anon-key");
        assert_eq!(cfg.session_ttl_hours, 24);
        assert_eq!(cfg.login_rate_limit_per_min, 30);
    }

    #[test]
    fn missing_secret_key_fails() {
        let err = config(&[]).unwrap_err();
        assert!(err.contains("XBA_SECRET_KEY"), "error: {err}");
    }

    #[test]
    fn empty_secret_key_fails() {
        let err = config(&[("XBA_SECRET_KEY", Some(""))]).unwrap_err();
        assert!(err.contains("XBA_SECRET_KEY"), "error: {err}");
    }

    #[test]
    fn invalid_port_fails() {
        let err = config(&[("XBA_SECRET_KEY", Some("s")), ("XBA_PORT", Some("abc"))]).unwrap_err();
        assert!(err.contains("XBA_PORT"), "error: {err}");
    }

    #[test]
    fn invalid_limit_fails() {
        let err = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_MAX_BODY_BYTES", Some("abc")),
        ])
        .unwrap_err();
        assert!(err.contains("XBA_MAX_BODY_BYTES"), "error: {err}");
    }

    #[test]
    fn zero_browser_limit_fails() {
        let err = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_MAX_BROWSER_SESSIONS", Some("0")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key")),
            ("XBA_SUPABASE_ANON_KEY", Some("anon-key")),
        ])
        .unwrap_err();
        assert!(err.contains("XBA_MAX_BROWSER_SESSIONS"), "error: {err}");
    }

    #[test]
    fn empty_port_fails() {
        let err = config(&[("XBA_SECRET_KEY", Some("s")), ("XBA_PORT", Some(""))]).unwrap_err();
        assert!(err.contains("XBA_PORT"), "error: {err}");
    }

    #[test]
    fn empty_host_fails() {
        let err = config(&[("XBA_HOST", Some("")), ("XBA_SECRET_KEY", Some("s"))]).unwrap_err();
        assert!(err.contains("XBA_HOST"), "error: {err}");
    }

    #[test]
    fn debug_output_never_includes_secret_key() {
        let cfg = config(&[
            ("XBA_SECRET_KEY", Some("super-secret-value")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key")),
            ("XBA_SUPABASE_ANON_KEY", Some("anon-key")),
        ])
        .unwrap();
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("super-secret-value"),
            "secret leaked in Debug output: {rendered}"
        );
    }

    #[test]
    fn config_requires_supabase_vars() {
        let err = config(&[("XBA_SECRET_KEY", Some("s"))]).unwrap_err();
        assert!(err.contains("XBA_SUPABASE_URL"), "error: {err}");
        let err = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
        ])
        .unwrap_err();
        assert!(
            err.contains("XBA_SUPABASE_SERVICE_ROLE_KEY"),
            "error: {err}"
        );
        let err = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key")),
        ])
        .unwrap_err();
        assert!(err.contains("XBA_SUPABASE_ANON_KEY"), "error: {err}");
        // The Supabase vars are required non-empty, like XBA_SECRET_KEY.
        let err = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_SUPABASE_URL", Some("")),
        ])
        .unwrap_err();
        assert!(err.contains("XBA_SUPABASE_URL"), "error: {err}");
    }

    #[test]
    fn config_session_defaults() {
        let cfg = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key")),
            ("XBA_SUPABASE_ANON_KEY", Some("anon-key")),
        ])
        .unwrap();
        assert_eq!(cfg.session_ttl_hours, 168);
        assert_eq!(cfg.login_rate_limit_per_min, 10);
    }

    #[test]
    fn config_debug_redacts_supabase_service_key() {
        let cfg = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_SUPABASE_URL", Some("http://supabase.test")),
            ("XBA_SUPABASE_SERVICE_ROLE_KEY", Some("svc-key-value")),
            ("XBA_SUPABASE_ANON_KEY", Some("anon-key")),
        ])
        .unwrap();
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains(&cfg.supabase_service_key),
            "service key leaked in Debug output: {rendered}"
        );
        assert!(
            rendered.contains("[redacted]"),
            "redaction marker missing in Debug output: {rendered}"
        );
    }
}
