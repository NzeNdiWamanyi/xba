# Phase 4: Telegram Authentication Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Protect every user-owned route with Telegram-identity sessions: bot-code login via Supabase edge functions, Axum-issued HttpOnly session cookies backed by SQLite, CSRF, login rate limiting, ownership checks, and a minimal login UI.

**Architecture:** Supabase (new dedicated project) stores login requests, the allowlist and device tokens; its Deno edge functions serve the Telegram handshake. XBA's Axum server validates device tokens against Supabase REST, upserts Telegram users into SQLite, and issues opaque session cookies from a `sessions` table. The React app talks to same-origin Axum routes and Supabase's login functions only.

**Tech Stack:** Rust/Axum/rusqlite (existing); adds `rand 0.8`, `sha2 0.10`, `hex 0.4`, `chrono 0.4`, `reqwest 0.12 (default-features=false, features=["json","rustls-tls"])`; Deno edge functions on Supabase; React + vitest (existing, no new npm deps).

**Spec:** `docs/superpowers/specs/2026-11-29-issue-5-telegram-auth-design.md`

## Global Constraints

- Every commit is authored `git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit` (owner instruction: never commit as any other identity).
- Commit subjects carry `(#5)`; message body follows `Changes:` / `Verification:` blocks.
- Migrations are append-only: migration 001 in `src/persistence.rs` is frozen; all schema change is migration 002.
- No secret value (service key, bot token, device/session tokens) appears in logs, Debug output, error messages, or repo files; follow the existing `XBA_SECRET_KEY` redaction idiom.
- Required `XBA_*` vars fail fast at startup naming the variable, never echoing secret values.
- Existing tests must keep passing (`cargo test`, `cd frontend && npm test`) at every task boundary; CI stays green.
- The reference implementation is `/home/zasourcecode/Projects/BacktestEngine` (`supabase/functions/**`, `frontend/src/lib/auth.ts`) — port, don't reinvent; the allowlist check is new logic (BE never calls `isAllowed`).

## Review Focus

- A state-changing route added without CSRF protection → expect 403 by default-deny middleware (pinned: Task 7 unit test hits a dummy POST/PATCH/DELETE route through the middleware).
- An expired-but-present session cookie → expect 401 and the expired row deleted from SQLite (pinned: Task 4 `expired_session_is_rejected_and_deleted`).
- Supabase unreachable, device revoked, or unknown token → expect 401 for revoked/unknown, 503 for unreachable, never a panic (pinned: Task 3 stub tests + Task 5 `post_auth_session_maps_supabase_errors`).
- Session cookie attribute regression (missing `HttpOnly`, `Secure`, or `SameSite=Lax`) → expect the `Set-Cookie` string to contain all three (pinned: Task 5 `post_auth_session_sets_secure_cookie_attributes`).
- Rate limiting when no `ConnectInfo` exists (reverse proxy or test `oneshot`) → expect requests to land in the `"unknown"` bucket and still be capped → 429 (pinned: Task 8 `login_rate_limit_enforced_without_connect_info`).

---

### Task 1: Config — Supabase and session variables

**Files:**
- Modify: `src/server.rs` (Config struct, `CONFIG_VARS`, `config_from_pairs`, `impl Debug for Config`, tests' `test_config`)

**Interfaces:**
- Produces: `Config { ..., supabase_url: String, supabase_service_key: String, supabase_anon_key: String, session_ttl_hours: u32, login_rate_limit_per_min: u32 }`; `CONFIG_VARS: [&str; 12]`.

- [ ] **Step 1: Write the failing tests** in the existing `config` test module:

```rust
#[test]
fn config_requires_supabase_vars() {
    // No XBA_SUPABASE_* vars → Err naming each var:
    // "XBA_SUPABASE_URL", "XBA_SUPABASE_SERVICE_ROLE_KEY", "XBA_SUPABASE_ANON_KEY"
}
#[test]
fn config_session_defaults() {
    // With required vars present and no TTL/limit vars:
    // session_ttl_hours == 168, login_rate_limit_per_min == 10
}
#[test]
fn config_debug_redacts_supabase_service_key() {
    // format!("{cfg:?}") does not contain the service key value; contains "[redacted]"
}
```

- [ ] **Step 2: Run** `cargo test config_` — expected: FAIL (fields don't exist).
- [ ] **Step 3: Implement.** Add the five fields to `Config` and `CONFIG_VARS` (`XBA_SUPABASE_URL`, `XBA_SUPABASE_SERVICE_ROLE_KEY`, `XBA_SUPABASE_ANON_KEY` required non-empty; `XBA_SESSION_TTL_HOURS` default `168`; `XBA_LOGIN_RATE_LIMIT_PER_MIN` default `10` via `optional_parse`). Extend the `Debug` impl with `supabase_service_key: "[redacted]"` and the non-secret fields verbatim.
- [ ] **Step 4: Update `test_config` helper** (server tests) to include the new fields with dummy values (`http://supabase.test`, `svc-key`, `anon-key`).
- [ ] **Step 5: Run** `cargo test` — expected: PASS.
- [ ] **Step 6: Commit**

```bash
git add src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: supabase and session config vars (#5)"
```

---

### Task 2: Migration 002 — Telegram users and sessions table

**Files:**
- Modify: `src/persistence.rs` (MIGRATIONS array, `schema_columns_match_prd_section_10` test)

**Interfaces:**
- Produces: schema version 2; `users(id, email, password_hash, telegram_user_id, telegram_username, created_at)` with `email` nullable; `sessions(id TEXT PK, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE, device_token_hash TEXT, created_at TEXT NOT NULL DEFAULT strftime('%Y-%m-%dT%H:%M:%fZ','now'), expires_at TEXT NOT NULL)` with indexes `idx_sessions_user_id`, `idx_sessions_expires_at`.

- [ ] **Step 1: Write the failing test** — update `schema_columns_match_prd_section_10`: users columns become `["id","email","password_hash","telegram_user_id","telegram_username","created_at"]` and a `("sessions", ["id","user_id","device_token_hash","created_at","expires_at"])` row is added. Add:

```rust
#[test]
fn users_email_is_nullable_after_migration_002() {
    // INSERT INTO users (password_hash) VALUES (NULL) succeeds (no email, no telegram id yet)
    // and PRAGMA table_info(users) row for email shows notnull == 0
}
#[test]
fn sessions_cascade_delete_with_user() {
    // insert user + session, DELETE the user, sessions row count == 0
}
```

- [ ] **Step 2: Run** `cargo test -p xba --lib persistence` — expected: FAIL (schema version 1).
- [ ] **Step 3: Implement migration 002.** SQLite cannot drop a column constraint, so rebuild `users`: create `users_new` with the new column set (`email TEXT` — no NOT NULL; `telegram_user_id INTEGER UNIQUE`; `telegram_username TEXT`; copy rows; drop old; rename). Then create `sessions` + the two indexes.
- [ ] **Step 4: Run** `cargo test` — expected: PASS (existing `schema_version == 1` assertions in `src/server.rs` `init_db_creates_and_migrates_database` must be updated to `2`).
- [ ] **Step 5: Commit**

```bash
git add src/persistence.rs src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: migration 002 — telegram users and sessions (#5)"
```

---

### Task 3: Supabase REST client

**Files:**
- Create: `src/supabase.rs`
- Modify: `src/lib.rs` (add `pub mod supabase;`)
- Test: `#[cfg(test)] mod tests` inside `src/supabase.rs`

**Interfaces:**
- Produces:

```rust
#[derive(Debug)]
pub struct DeviceRow { pub telegram_user_id: i64, pub telegram_username: String }
#[derive(Debug)]
pub enum SupabaseError { Status(u16), Http(String) } // Display never includes the service key
#[derive(Clone)]
pub struct SupabaseClient { /* reqwest::Url, String, reqwest::Client */ }
impl SupabaseClient {
    pub fn new(base_url: &str, service_key: &str) -> Result<Self, String>;
    pub async fn find_active_device(&self, device_token_hash: &str)
        -> Result<Option<DeviceRow>, SupabaseError>;
    /// Best-effort `PATCH .../devices` setting `last_seen_at = now` for the hash.
    pub async fn touch_device(&self, device_token_hash: &str) -> Result<(), SupabaseError>;
    pub async fn revoke_device(&self, device_token_hash: &str) -> Result<(), SupabaseError>;
}
```

- [ ] **Step 1: Write failing tests** using a local stub: spawn `axum::Router` on `127.0.0.1:0` (tokio) serving `GET /rest/v1/devices` (returns `[]` or `[{"telegram_user_id":42,"telegram_username":"alice"}]` depending on a query param) and `PATCH /rest/v1/devices` (records the body in a `Mutex<Vec<...>>` shared with the test). Tests:

```rust
// unknown_hash_returns_none            → find_active_device → Ok(None)
// active_device_returns_row            → Ok(Some(DeviceRow { telegram_user_id: 42, .. }))
// rest_error_status_is_reported        → stub returns 401 → Err(SupabaseError::Status(401))
// unreachable_base_url_is_http_error   → base_url "http://127.0.0.1:1" → Err(Http(_))
// touch_device_sends_patch             → touch_device; stub recorded last_seen_at update + filter query
// revoke_device_sends_patch            → revoke_device; stub recorded {"revoked": true} + filter query
```

- [ ] **Step 2: Run** `cargo test supabase` — expected: FAIL (module missing).
- [ ] **Step 3: Implement.** `find_active_device`: `GET {base}/rest/v1/devices?select=telegram_user_id,telegram_username&device_token_hash=eq.{hash}&revoked=eq.false` with headers `apikey: {service_key}`, `Authorization: Bearer {service_key}`; 200 + `[]` → `None`, 200 + row → `Some`, other → `Status(code)`; network error → `Http`. `revoke_device`: `PATCH` same filter, JSON body `{"revoked": true}`, ignore response body, non-2xx → `Status`.
- [ ] **Step 4: Add to `Cargo.toml` [dependencies]:** `rand = "0.8"`, `sha2 = "0.10"`, `hex = "0.4"`, `chrono = "0.4"`, `reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }`.
- [ ] **Step 5: Run** `cargo test` — expected: PASS.
- [ ] **Step 6: Commit**

```bash
git add src/supabase.rs src/lib.rs Cargo.toml Cargo.lock
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: supabase device lookup and revoke client (#5)"
```

---

### Task 4: Session store and token primitives

**Files:**
- Create: `src/auth.rs`
- Modify: `src/lib.rs` (add `pub mod auth;`)
- Test: `#[cfg(test)] mod tests` inside `src/auth.rs`

**Interfaces:**
- Consumes: `persistence::Db`, migration 002 schema.
- Produces:

```rust
pub const SESSION_COOKIE: &str = "xba_session";
pub const CSRF_COOKIE: &str = "xba_csrf";
pub const CSRF_HEADER: &str = "x-csrf-token";
pub fn generate_token() -> String;                      // 32 OsRng bytes → 64 hex chars
pub fn hash_token(token: &str) -> String;               // sha256 → 64 hex chars
pub fn upsert_telegram_user(db: &Db, telegram_user_id: i64, telegram_username: &str)
    -> rusqlite::Result<i64>;
pub fn create_session(db: &Db, user_id: i64, device_token_hash: &str, ttl_hours: u32)
    -> rusqlite::Result<String>;                        // returns the raw session token
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSession {
    pub user_id: i64, pub telegram_username: String, pub device_token_hash: String,
}
pub fn valid_session(db: &Db, raw_token: &str) -> Option<StoredSession>;
pub fn delete_session(db: &Db, raw_token: &str) -> rusqlite::Result<()>;
```

- [ ] **Step 1: Write failing tests** (in-memory `Db`):

```rust
// generate_token_is_64_hex_and_unique
// hash_token_is_sha256_hex                     → hash_token("abc") == expected 64-char vector
// upsert_telegram_user_inserts_then_updates    → same id twice → one row, username updated
// create_session_roundtrip_via_valid_session   → valid_session returns StoredSession with matching
//                                                device_token_hash and username
// expired_session_is_rejected_and_deleted      → insert with ttl, UPDATE expires_at to past strftime,
//                                                valid_session → None; SELECT COUNT(*) FROM sessions → 0
// delete_session_removes_row
// unknown_token_returns_none
```

- [ ] **Step 2: Run** `cargo test auth::` — expected: FAIL.
- [ ] **Step 3: Implement.** `create_session`: token = `generate_token()`, store `hash_token(token)` as `id`, `expires_at = (chrono::Utc::now() + Duration::hours(ttl)).format("%Y-%m-%dT%H:%M:%S%.3fZ")` (matches SQLite's `strftime('%Y-%m-%dT%H:%M:%fZ')` lexicographic order). `valid_session`: lookup by `hash_token(raw)` joined with users; validity test in SQL: `WHERE s.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ','now')`; on miss, `DELETE FROM sessions WHERE expires_at <= strftime(...)` (lazy cleanup) before returning None.
- [ ] **Step 4: Run** `cargo test` — expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add src/auth.rs src/lib.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: sqlite session store and token primitives (#5)"
```

---

### Task 5: AppState, session routes and auth extractor

**Files:**
- Modify: `src/auth.rs` (add `AppState`, `AuthUser`, handlers)
- Modify: `src/server.rs` (`build_router` signature, `run`, tests' helpers)

**Interfaces:**
- Consumes: Task 3 `SupabaseClient`, Task 4 store functions.
- Produces:

```rust
#[derive(Clone)]
pub struct AppState {
    pub config: crate::server::Config, pub db: crate::persistence::Db,
    pub supabase: crate::supabase::SupabaseClient, pub limiter: std::sync::Arc<crate::auth::LoginLimiter>,
}
pub struct AuthUser { pub user_id: i64, pub telegram_username: String }
// impl FromRequestParts<AppState> for AuthUser — reads SESSION_COOKIE, valid_session; 401 otherwise
// Routes (wired in build_router): GET /api/auth/config, POST /auth/session, GET /api/me
```

Response contract: `GET /api/auth/config` → `200 {"supabase_url": ..., "anon_key": ...}`. `POST /auth/session` body `{"device_token": "..."}` → hash it, `find_active_device`; `Ok(None)`/`Err(Status(_))` → `401 {"detail":"invalid device token"}`; `Err(Http(_))` → `503 {"detail":"login service unavailable"}`; success → `upsert_telegram_user` + `create_session`, respond `200 {"telegram_username": ...}` with two `Set-Cookie` headers: `xba_session={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={ttl*3600}` and `xba_csrf={token2}; Secure; SameSite=Lax; Path=/`. `GET /api/me` → `200 {"telegram_username": ...}` or 401.

- [ ] **Step 1: Write failing tests** in `src/server.rs` tests. Replace `test_config`-based `build_router(&config)` calls with a `test_state()` helper: `AppState { config: test_config(...), db: Arc::new(Db::open_in_memory().unwrap().migrated), supabase: SupabaseClient::new(stub_url, "svc"), limiter: Arc::new(LoginLimiter::default()) }` — store functions from Task 4 take `&Db`, so handlers call them as `valid_session(&app.db, ...)` (deref coercion). Tests:

```rust
// post_auth_session_sets_secure_cookie_attributes  → stub supabase returns device row for the
//   hashed token; assert 200, Set-Cookie strings contain "HttpOnly", "Secure", "SameSite=Lax"
// post_auth_session_rejects_unknown_device         → stub returns [] → 401
// post_auth_session_maps_supabase_errors           → stub 401 → 401; unreachable stub URL → 503
// get_api_me_requires_session                      → no cookie → 401
// get_api_me_returns_username_with_valid_session   → create session via store API, send cookie → 200
// auth_config_returns_supabase_url_and_anon_key    → 200 JSON matches config values
```

Stub supabase helper: reuse Task 3's stub-server pattern (move it to a shared `fn stub_supabase()` in `src/supabase.rs` tests if needed — keep it accessible via `pub(crate) fn` under `#[cfg(test)]`).

- [ ] **Step 2: Run** `cargo test` — expected: FAIL (`build_router` still takes `&Config`).
- [ ] **Step 3: Implement** `AppState` (`db: Arc<Db>`), `AuthUser` extractor, the three handlers, and change `build_router(app: &AppState) -> Router` to route through them (`.with_state(app.clone())`); `run()` constructs `AppState` from `config` + `init_db` and calls `build_router(&app)`. On `POST /auth/session` success, spawn `touch_device` best-effort (log `warn` on failure). Logging: rejection responses (401/403/429) are logged at `debug` level; token values never logged (spec §Axum side, Logging).
- [ ] **Step 4: Run** `cargo test` — expected: PASS (update every existing router test to `test_state()`).
- [ ] **Step 5: Commit**

```bash
git add src/auth.rs src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: session routes, auth extractor and app state (#5)"
```

---

### Task 6: Logout — DELETE /auth/session

**Files:**
- Modify: `src/auth.rs` (handler), `src/server.rs` (route + tests)

**Interfaces:**
- Consumes: Task 4 `delete_session`, Task 3 `revoke_device`.
- Produces: `DELETE /auth/session` — requires valid session cookie; deletes the SQLite row, revokes the device via `revoke_device(session.device_token_hash)` **best-effort** (log at `warn` on failure, never block logout), responds `204` with expiring cookies: both cookies re-sent with `Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT`.

- [ ] **Step 1: Write failing tests**:

```rust
// delete_auth_session_deletes_row_and_clears_cookies  → 204, session lookup now None, both
//   Set-Cookie headers present with Max-Age=0
// delete_auth_session_requires_session                → no cookie → 401
// delete_auth_session_best_effort_device_revoke       → stub supabase DOWN → still 204, row deleted
```

- [ ] **Step 2: Run** `cargo test delete_auth_session` — expected: FAIL.
- [ ] **Step 3: Implement** the handler + route.
- [ ] **Step 4: Run** `cargo test` — expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add src/auth.rs src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: logout deletes session and revokes device (#5)"
```

---

### Task 7: CSRF middleware (double-submit)

**Files:**
- Modify: `src/auth.rs` (middleware), `src/server.rs` (layer wiring + tests)

**Interfaces:**
- Produces: `pub async fn csrf_middleware(State<AppState>, Request, Next) -> Response` applied to the API routes: for methods `POST|PATCH|DELETE`, compare header `x-csrf-token` to cookie `xba_csrf` (exact string equality); mismatch/missing → `403 {"detail":"csrf validation failed"}`. Exempt: `POST /auth/session` (pre-auth handshake; device-token possession is the proof). GET/HEAD unaffected.

- [ ] **Step 1: Write failing tests**:

```rust
// csrf_rejects_missing_and_mismatched_header  → POST (dummy in-test route) + DELETE /auth/session
//                                               with session: no header → 403; wrong value → 403
// csrf_accepts_matching_header                → correct header → proceeds (200/204)
// csrf_exempts_post_auth_session              → POST /auth/session without csrf header → not 403
// csrf_middleware_default_denies_any_state_change → direct middleware test with dummy POST/PATCH/DELETE
//                                               handler → 403 without header (Review Focus pin)
```

- [ ] **Step 2: Run** `cargo test csrf` — expected: FAIL.
- [ ] **Step 3: Implement** via `axum::middleware::from_fn_with_state`; cookie parsing: reuse a tiny internal `fn cookie_value(headers, name) -> Option<String>` (split on `; `) — no cookie crate.
- [ ] **Step 4: Run** `cargo test` — expected: PASS (Task 5/6 tests gain the csrf header where they mutate state — update them).
- [ ] **Step 5: Commit**

```bash
git add src/auth.rs src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: double-submit csrf protection on state-changing routes (#5)"
```

---

### Task 8: Login rate limiting

**Files:**
- Modify: `src/auth.rs` (`LoginLimiter`, handler wiring), `src/server.rs` (tests)

**Interfaces:**
- Produces: `#[derive(Default)] pub struct LoginLimiter { /* Mutex<HashMap<String, (u64 window, u32 count)>> */ }` with `pub fn check(&self, key: &str, limit_per_min: u32) -> bool` (`false` = over limit; fixed 60-second wall-clock window, old windows evicted lazily). `POST /auth/session` handler: key = `Option<ConnectInfo<SocketAddr>>` → ip string, else `"unknown"`; over limit → `429 {"detail":"too many login attempts"}` + `Retry-After: 60`.

- [ ] **Step 1: Write failing tests**:

```rust
// login_limiter_caps_within_window        → limit 2: check ok, ok, then false; new window → ok
// login_rate_limit_enforced_without_connect_info  → POST /auth/session ×(limit+1) via oneshot
//                                                   → last response 429 (Review Focus pin)
// login_rate_limit_allows_after_window    → unit: advance window key (different minute bucket) → ok
```

- [ ] **Step 2: Run** `cargo test limiter\|rate_limit` — expected: FAIL.
- [ ] **Step 3: Implement.** Tests must not depend on wall-clock sleeps: inject the window index — `check_with_now(key, limit, now_unix: u64)` public for tests, `check()` delegates with `SystemTime::now()`.
- [ ] **Step 4: Run** `cargo test` — expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add src/auth.rs src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: per-ip login rate limiting (#5)"
```

---

### Task 9: Ownership route — GET /api/browser-sessions

**Files:**
- Modify: `src/auth.rs` (handler), `src/server.rs` (route + tests)

**Interfaces:**
- Consumes: `AuthUser` extractor, `browser_sessions` table (migration 001).
- Produces: `GET /api/browser-sessions` — requires `AuthUser`; `200 [{"id": i64, "display_name": String, "status": String, "created_at": String}]` filtered `WHERE user_id = auth.user_id ORDER BY id` (empty array in M1 — browser sessions arrive in M2).

- [ ] **Step 1: Write failing tests**:

```rust
// browser_sessions_requires_auth              → no cookie → 401 (unauthenticated rejection pin)
// browser_sessions_returns_only_caller_rows   → seed users A,B + two browser_sessions rows for A,
//   one for B (SQL inserts); A's cookie → 200 with exactly A's rows; B's cookie → exactly B's
//   (cross-user authorization denial pin)
```

- [ ] **Step 2: Run** `cargo test browser_sessions` — expected: FAIL.
- [ ] **Step 3: Implement** the handler (plain SQL via `db`).
- [ ] **Step 4: Run** `cargo test` — expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add src/auth.rs src/server.rs
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: user-scoped browser-sessions route with ownership check (#5)"
```

---

### Task 10: supabase/ directory — migration and edge functions

**Files:**
- Create: `supabase/config.toml` (via `supabase init`, functions entries `verify_jwt = false`), `supabase/migrations/0001_telegram_auth.sql`, `supabase/functions/_shared/auth_db.ts`, `supabase/functions/telegram-webhook/{index.ts,messages.ts,secret.ts}`, `supabase/functions/login-start/index.ts`, `supabase/functions/login-poll/index.ts`
- Modify: `.gitignore` (add `supabase/.temp/`)

**Interfaces:**
- Produces: Supabase schema (`allowed_users`, `login_requests`, `devices` — RLS on, no public policies; **no** one-device dedupe migration); functions contract: `login-start` → `{"request_id", "bot_username", "deep_link"}` (429 over 5 pending/IP); `login-poll` → `{status: pending|approved|denied|expired, device_token?, telegram_username?}`; `telegram-webhook` validates `X-Telegram-Bot-Api-Secret-Token`, checks `allowed_users` **before approving** (new logic — BE never calls `isAllowed`), denies non-allowlisted users with a polite message.

- [ ] **Step 1: Port** `_shared/auth_db.ts` from BacktestEngine minus billing imports; keep `LOGIN_TTL_MINUTES = 10`, `MAX_PENDING_PER_IP = 5`, `randomDeviceToken()`, `issueDevice()` (no dedupe call), add `isAllowed()` into the webhook approve path (it exists in BE's shared module — call it).
- [ ] **Step 2: Port** the three functions; strip billing (`consumeCheckoutToken` etc.); webhook keeps `/start <request_id>` parsing, approve/deny flow, Telegram reply via Bot API.
- [ ] **Step 3: Write migration SQL** adapted from BE `20261018120000_telegram_auth.sql` minus the dedupe migration and billing tables.
- [ ] **Step 4: Verify:** `supabase init` (accept, keep repo's config), then `deno check supabase/functions/*/index.ts supabase/functions/_shared/*.ts` — expected: no type errors. Port BE's runnable Deno tests (`supabase/functions/telegram-webhook/secret.test.ts`, `_shared/*.test.ts` where present) and run `deno test supabase/functions/` — expected: PASS. (If `deno` is absent locally, record that in the commit's Verification block with the reason; CI does not run Deno.)
- [ ] **Step 5: Commit**

```bash
git add supabase .gitignore
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: supabase telegram auth migration and edge functions (#5)"
```

---

### Task 11: Frontend — login view and app state machine

**Files:**
- Create: `frontend/src/lib/auth.ts` (API client), `frontend/src/components/auth/LoginCard.tsx`
- Modify: `frontend/src/App.tsx` (state machine), `frontend/src/App.test.tsx`
- Test: `frontend/src/lib/auth.test.ts`, `frontend/src/App.test.tsx`

**Interfaces:**
- Consumes: Task 5/6/7 routes; Supabase functions contract (Task 10).
- Produces: `App` states `checking → unauthenticated → pending-login → authenticated` (component state only); `lib/auth.ts` exports:

```ts
export async function getAuthConfig(): Promise<{ supabase_url: string; anon_key: string }>
export async function startLogin(cfg): Promise<{ request_id: string; deep_link: string }>
export async function pollLogin(cfg, requestId): Promise<{ status: 'pending'|'approved'|'denied'|'expired';
  device_token?: string; telegram_username?: string }>
export const LOGIN_POLL_INTERVAL_MS = 2000; export const LOGIN_POLL_ATTEMPTS = 30;
export async function createSession(deviceToken: string): Promise<void>       // POST /auth/session
export async function fetchMe(): Promise<{ telegram_username: string } | null> // GET /api/me, null on 401
export async function logout(): Promise<void>                                  // DELETE + x-csrf-token
export function csrfHeader(): Record<string, string>  // reads xba_csrf cookie, document.cookie parse
```

- [ ] **Step 1: Write failing tests** (vitest, mocked `fetch`): `auth.test.ts` — `createSession posts device token`, `fetchMe returns null on 401`, `logout sends csrf header`, `csrfHeader parses cookie`; `App.test.tsx` — renders login card when unauthenticated, `Sign in with Telegram` starts polling flow (mock: pending → approved → createSession → fetchMe), shows telegram username after sign-in, `Sign out` returns to login card.
- [ ] **Step 2: Run** `cd frontend && npm test` — expected: FAIL.
- [ ] **Step 3: Implement** `lib/auth.ts`, `LoginCard.tsx` (shadcn `Card`/`Button`; deep link opens in new tab; polling every 2s max 30 attempts; expired/denied → message + back to login), `App.tsx` (on mount: `fetchMe()` → authenticated or unauthenticated; header shows username + `Sign out`).
- [ ] **Step 4: Run** `cd frontend && npm run build && npm test` — expected: build clean, tests PASS.
- [ ] **Step 5: Commit**

```bash
git add frontend/src
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "feat: telegram login view and auth state machine (#5)"
```

---

### Task 12: PRD amendment and setup documentation

**Files:**
- Modify: `xba_prd.md` (section 5 auth row; section 11 auth routes), `docs/development.md` (setup walkthrough), `.env.example` — if absent, document vars in development.md instead (repo has no .env.example idiom — check first)

**Interfaces:** none (docs only).

- [ ] **Step 1: Amend PRD section 5** auth row to: `| Authentication | Telegram identity via Supabase bot-code login | Axum session cookies; no passwords |`. **Section 11:** add `POST /auth/session`, `DELETE /auth/session`, `GET /api/me`, `GET /api/auth/config`, `GET /api/browser-sessions`.
- [ ] **Step 2: development.md** gains "Telegram authentication setup": BotFather bot creation, `supabase link`/`db push`/`functions deploy`, secrets commands (`supabase secrets set TELEGRAM_BOT_TOKEN …` — values never committed), `setWebhook` with `?secret_token=`, seeding `allowed_users` (owner's numeric Telegram ID), local `XBA_SUPABASE_*` exports, unpause free-tier note, e2e-on-localhost browser note (Chrome/Firefox; Safari unsupported).
- [ ] **Step 3: Verify:** `cargo test && (cd frontend && npm test)` — expected: PASS (docs-only change; run the suites once more as the gate).
- [ ] **Step 4: Commit**

```bash
git add xba_prd.md docs/development.md
git -c user.name=YodHeVauHe -c user.email=mugharold@gmail.com commit -m "docs: telegram auth setup and PRD amendment (#5)"
```

---

## Verification contract (from issue #5, for the PR body)

The PR lists commands run and their real output for:
1. `cargo test` — login/logout/expiry, CSRF rejection, login rate limiting, cross-user authorization denial, unauthenticated rejection.
2. `cd frontend && npm test` — UI auth flow tests.
3. End-to-end against the real server (after one-time setup): sign-in from the built UI on `http://localhost`, owner taps bot approval, authenticated view, sign out — commands/evidence up to the Telegram tap; the tap itself is the owner's.
4. Explicit mapping of the issue's superseded argon2/register checkboxes to the owner's Telegram decision (spec: `docs/superpowers/specs/2026-11-29-issue-5-telegram-auth-design.md`).
