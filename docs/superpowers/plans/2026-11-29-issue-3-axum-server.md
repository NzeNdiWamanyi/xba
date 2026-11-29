# Axum server skeleton, configuration and health check (issue #3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the `src/server.rs` placeholder with a runnable Axum server: env-based config, tracing request logging, `GET /health`, and the built frontend served at `/`.

**Architecture:** Config parses `XBA_*` env vars via a pure function over name/value pairs (tests never mutate global env); the router mounts `/health` plus a `ServeDir` fallback to `dist/index.html`; `main` wires tracing init, config, and graceful shutdown together.

**Tech Stack:** axum 0.8, tokio 1 (`macros`, `rt-multi-thread`, `net`, `signal`), tower-http 0.6 (`fs`, `trace`), tracing + tracing-subscriber (`env-filter`), serde/serde_json, tower 0.5 (`util`, for `oneshot` tests).

**Spec:** `docs/superpowers/specs/2026-11-29-issue-3-axum-server-design.md`

## Global Constraints

- PRD §5: required features only — no extra tokio/tower-http features beyond those listed above.
- No config files; env vars only (PRD §14).
- Never log `XBA_SECRET_KEY` or any secret value; error messages name the variable, never the secret value (PRD §12).
- CI must stay green: `cargo fmt --check --all`, `cargo build --release`, `cargo clippy -- -D warnings`, `cargo test` (note the `--` before `-D warnings`).
- Toolchain: stable via `rust-toolchain.toml` (1.95.0), edition 2021.
- Commits: conventional-commit subject referencing `(#3)`; commit bodies use the Changes/Verification standard.

## Review Focus

- **Secret leakage:** `XBA_SECRET_KEY` value must never appear in logs, error messages, or startup output. Pinned by `missing_secret_key_fails` (asserts the error names `XBA_SECRET_KEY`; the code must never include the value in any message).
- **Set-but-empty env values** (`XBA_PORT=""`): must fail fast naming the variable, not silently fall back to defaults. Pinned by `empty_port_fails` in Task 1.
- **Bad numeric config** (`XBA_PORT=abc`, `XBA_MAX_BODY_BYTES=abc`): fail fast with the variable name in the error. Pinned by `invalid_port_fails` / `invalid_limit_fails` in Task 1.
- **Missing dist directory at runtime:** server still starts and `/health` still works; static paths return an error status instead of panicking. Not unit-tested; behavior comes from `ServeDir` — verified manually in Task 4.
- **Bind failure** (port already in use, bad host): `run` returns an error and `main` exits with a message rather than panicking. Not unit-tested; verified manually in Task 4.

---

### Task 1: Environment-based `Config` with pure parsing

**Files:**
- Modify: `src/server.rs` (replace placeholder doc comment with the module's real content)
- Modify: `src/lib.rs` (update the `server` module doc comment: config, routing, health — implemented in Phase 2)

**Interfaces:**
- Consumes: nothing (std only — no new dependencies this task).
- Produces (used by Tasks 2–3):
  ```rust
  pub struct Config {
      pub host: String,          // XBA_HOST, default "127.0.0.1"
      pub port: u16,             // XBA_PORT, default 8080
      pub db_path: PathBuf,      // XBA_DB_PATH, default "./data/xba.db"
      pub secret_key: String,    // XBA_SECRET_KEY, required, non-empty
      pub static_dir: PathBuf,   // XBA_STATIC_DIR, default "./frontend/dist"
      pub max_body_bytes: usize, // XBA_MAX_BODY_BYTES, default 1_048_576
      pub max_browser_sessions: u32, // XBA_MAX_BROWSER_SESSIONS, default 4
  }
  pub fn config_from_pairs<'a>(
      vars: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
  ) -> Result<Config, String>;
  pub fn config_from_env() -> Result<Config, String>; // reads std::env for the 7 names above, forwards to config_from_pairs
  ```

- [ ] **Step 1: Write the failing tests** in `src/server.rs` (a `#[cfg(test)] mod tests` at the bottom):

```rust
use std::path::PathBuf;

fn config(
    vars: &[(&str, Option<&str>)],
) -> Result<super::Config, String> {
    super::config_from_pairs(vars.iter().copied())
}

#[test]
fn defaults_for_optional_vars() {
    let cfg = config(&[("XBA_SECRET_KEY", Some("test-secret"))]).unwrap();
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
    ])
    .unwrap();
    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 9000);
    assert_eq!(cfg.db_path, PathBuf::from("/tmp/xba.db"));
    assert_eq!(cfg.static_dir, PathBuf::from("/srv/xba/ui"));
    assert_eq!(cfg.max_body_bytes, 2048);
    assert_eq!(cfg.max_browser_sessions, 8);
    assert_eq!(cfg.secret_key, "s3cret");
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
    let err = config(&[
        ("XBA_SECRET_KEY", Some("s")),
        ("XBA_PORT", Some("abc")),
    ])
    .unwrap_err();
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
fn empty_port_fails() {
    let err = config(&[
        ("XBA_SECRET_KEY", Some("s")),
        ("XBA_PORT", Some("")),
    ])
    .unwrap_err();
    assert!(err.contains("XBA_PORT"), "error: {err}");
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test`
Expected: FAIL — compile error, `Config` / `config_from_pairs` do not exist (module is still a doc-comment placeholder).

- [ ] **Step 3: Implement** in `src/server.rs`

Signatures exactly as in the Interfaces block. Approach notes:
- `config_from_pairs`: iterate the fixed name list (`XBA_HOST`, `XBA_PORT`, `XBA_DB_PATH`, `XBA_SECRET_KEY`, `XBA_STATIC_DIR`, `XBA_MAX_BODY_BYTES`, `XBA_MAX_BROWSER_SESSIONS`); for each name, look up the value in the passed pairs (later pairs must not need to be in order — build a lookup from the iterator). Missing optional var → default; missing/empty secret → `Err` naming the variable **without** echoing the value; unparsable numeric → `Err` naming the variable.
- `config_from_env`: `std::env::var(name).ok()` for each of the 7 names in order, then delegate to `config_from_pairs`.
- Replace the placeholder doc comment with module docs describing the server's responsibilities (config, routing, health, static serving).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: PASS — all existing tests plus the 7 new ones.

- [ ] **Step 5: Commit**

```bash
git add src/server.rs src/lib.rs
git commit -m "feat: env-based server configuration (#3)

Changes:
- Add Config with XBA_HOST/PORT/DB_PATH/SECRET_KEY/STATIC_DIR/MAX_BODY_BYTES/MAX_BROWSER_SESSIONS parsing
- Pure parser over name/value pairs; env reader delegates to it; fail-fast on missing/empty secret and bad numbers
- Error messages name the variable, never the secret value

Verification:
- cargo test: 8 tests pass (7 new config tests + version test)"
```

### Task 2: Router with `/health`, static fallback, request logging

**Files:**
- Modify: `Cargo.toml` (add dependencies)
- Modify: `src/server.rs` (router + health handler + tests)

**Interfaces:**
- Consumes: `Config` from Task 1.
- Produces (used by Task 3):
  ```rust
  pub fn build_router(config: &Config) -> axum::Router;
  // GET /health -> 200 JSON {"status":"ok","version":"<crate VERSION>"}
  // fallback: ServeDir rooted at config.static_dir, SPA fallback to <static_dir>/index.html
  // layers: axum DefaultBodyLimit::max(config.max_body_bytes), tower-http TraceLayer (INFO-level request lines)
  ```

- [ ] **Step 1: Add dependencies** to `Cargo.toml` `[dependencies]`:

```toml
axum = "0.8"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "net", "signal"] }
tower = { version = "0.5", features = ["util"] }
tower-http = { version = "0.6", features = ["fs", "trace"] }
tracing = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

- [ ] **Step 2: Write the failing tests** in `src/server.rs` `mod tests`:

```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

fn test_config(static_dir: &std::path::Path) -> super::Config {
    super::Config {
        host: "127.0.0.1".into(),
        port: 8080,
        db_path: std::path::PathBuf::from("./data/xba.db"),
        secret_key: "test-secret".into(),
        static_dir: static_dir.to_path_buf(),
        max_body_bytes: 1_048_576,
        max_browser_sessions: 4,
    }
}

fn temp_static_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("xba-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<html>xba-test</html>").unwrap();
    dir
}

#[tokio::test]
async fn health_route_returns_200_with_status_and_version() {
    let router = super::build_router(&test_config(std::path::Path::new("/nonexistent")));
    let res = router
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["version"], crate::VERSION);
}

#[tokio::test]
async fn unknown_path_falls_back_to_index_html() {
    let dir = temp_static_dir();
    let router = super::build_router(&test_config(&dir));
    for uri in ["/", "/some/spa/route"] {
        let res = router
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "uri: {uri}");
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(bytes.as_ref(), b"<html>xba-test</html>", "uri: {uri}");
    }
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test`
Expected: FAIL — compile error, `build_router` does not exist.

- [ ] **Step 4: Implement `build_router` and the health handler** in `src/server.rs`

- `struct HealthStatus { status: String, version: String }` with `#[derive(serde::Serialize)]`; handler `async fn health() -> axum::Json<HealthStatus>` returning `status: "ok"`, `version: crate::VERSION.to_string()`.
- Router: `.route("/health", axum::routing::get(health))`, then `.fallback_service(tower_http::services::ServeDir::new(&config.static_dir).fallback(tower_http::services::ServeFile::new(config.static_dir.join("index.html"))))`, then `.layer(axum::extract::DefaultBodyLimit::max(config.max_body_bytes))`, then `.layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(...).on_request(...).on_response(...))` with `tracing::Level::INFO` on all three so request lines (method, path, status, duration) appear at default `RUST_LOG=info`; `DefaultMakeSpan` must not include headers (it doesn't by default — leave it so).
- `build_router` logs nothing itself; it never receives or touches `secret_key`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test`
Expected: PASS — 10 tests total.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock src/server.rs
git commit -m "feat: router with health check and static frontend serving (#3)

Changes:
- build_router: GET /health returns {status,version} JSON, ServeDir fallback to index.html for SPA routes
- DefaultBodyLimit from config; TraceLayer INFO request lines (method, path, status, duration), no headers or bodies
- Add axum/tokio/tower-http/tracing/serde dependencies (required features only)

Verification:
- cargo test: 10 tests pass (config, health route, SPA fallback)"
```

### Task 3: Binary wiring — tracing init, graceful shutdown, run docs

**Files:**
- Modify: `Cargo.toml` (add `tracing-subscriber`)
- Modify: `src/server.rs` (`run` + `shutdown_signal`)
- Modify: `src/main.rs` (replace the placeholder binary)
- Modify: `docs/development.md` (real run commands + env var table)
- Modify: `README.md` (only if it still shows the placeholder `cargo run` behavior)

**Interfaces:**
- Consumes: `Config::from_env` (Task 1), `build_router` (Task 2).
- Produces:
  ```rust
  pub async fn run(config: Config) -> std::io::Result<()>; // bind host:port, serve router until shutdown
  ```

- [ ] **Step 1: Add dependency** to `Cargo.toml`:

```toml
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
```

- [ ] **Step 2: Implement `run` and `shutdown_signal`** in `src/server.rs`:

```rust
pub async fn run(config: Config) -> std::io::Result<()>
```

- Bind `tokio::net::TcpListener` to `format!("{}:{}", config.host, config.port)`.
- Emit one `tracing::info!` startup line with bind address, `db_path`, `static_dir`, `max_browser_sessions` — **never** `secret_key`.
- `axum::serve(listener, build_router(&config)).with_graceful_shutdown(shutdown_signal()).await`.
- `async fn shutdown_signal()`: `tokio::select!` over `tokio::signal::ctrl_c()` and, on unix, `SignalKind::terminate()`.

- [ ] **Step 3: Replace `src/main.rs`:**

```rust
#[tokio::main]
async fn main() {}
```

body: init tracing subscriber with `EnvFilter::try_from_default_env()` falling back to `info`; `Config::from_env()` — on `Err`, `eprintln!` the message and `std::process::exit(1)`; log the startup config summary via `tracing::info!` (no secret); call `server::run(config).await` — on `Err`, `tracing::error!` + `eprintln!` and `exit(1)`.

- [ ] **Step 4: Update `docs/development.md`:**

Replace the `cargo run` placeholder line; add an "Environment variables" subsection listing all 7 `XBA_*` vars with defaults from the spec table, marking `XBA_SECRET_KEY` as required. Example run command: `XBA_SECRET_KEY=dev-only-secret cargo run`. Update the README only if it still documents `cargo run` as printing a version.

- [ ] **Step 5: Verify the binary end-to-end**

```bash
cd frontend && npm run build   # refresh dist/ (Node 22)
cd .. && XBA_SECRET_KEY=dev-only-secret cargo run &
sleep 3 && curl -si http://127.0.0.1:8080/health
curl -si http://127.0.0.1:8080/ | head -20
```

Expected: `/health` → `200` with `{"status":"ok","version":"0.1.0"}`; `/` → the built `index.html`; server logs show an INFO request line per request with no secret or page content; stopping with Ctrl-C exits cleanly.

Also verify fail-fast: `cargo run` without `XBA_SECRET_KEY` exits 1 with a message naming the variable.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock src/server.rs src/main.rs docs/development.md README.md
git commit -m "feat: wire server binary, tracing and graceful shutdown (#3)

Changes:
- main: tracing subscriber (RUST_LOG, default info), Config::from_env fail-fast, server::run
- run: bind, serve with graceful shutdown on Ctrl-C/SIGTERM; startup log excludes secret key
- docs: development.md run commands and XBA_* env table

Verification:
- cargo test: all pass
- XBA_SECRET_KEY=dev-only-secret cargo run: /health 200 JSON, / serves built index.html, INFO request lines, clean Ctrl-C
- cargo run (no secret): exits 1 naming XBA_SECRET_KEY"
```

### Task 4: Full Done-when verification (no new code)

**Files:**
- Modify: nothing (unless a check fails — then fix and re-run)

**Interfaces:**
- Consumes: the finished branch. Produces: the command/output evidence for the PR body.

- [ ] **Step 1: Run the CI set and capture output**

```bash
cargo fmt --check --all && cargo build --release && cargo clippy -- -D warnings && cargo test
```

Expected: all four clean.

- [ ] **Step 2: Run each Done-when item and record real output**

1. `XBA_SECRET_KEY=dev-only-secret cargo run` starts; `/health` → 200 + body (curl -si output).
2. `curl -s http://127.0.0.1:8080/` returns built UI HTML.
3. Log excerpt showing structured request lines with no page/credential content.
4. `cargo test` output showing config-parsing and health-route tests.

- [ ] **Step 3: If any check failed, fix, re-run, amend the relevant task's commit. If all green, record outputs for the PR body.**

---

## Self-Review

- **Spec coverage:** env config (Task 1), tracing logging (Tasks 2–3), `/health` (Task 2), static serving at `/` (Task 2), binary startup + shutdown (Task 3), tests for config + health (Tasks 1–2), docs run commands (Task 3), Done-when evidence (Task 4). No gaps.
- **Type consistency:** `Config` field names identical across Tasks 1–3; `build_router(&Config)` and `run(Config)` signatures consistent between Tasks 2–3; `crate::VERSION` exists in `src/lib.rs`.
- **Proportion:** plan pins signatures, values and tests; implementation bodies stay with the builder.
