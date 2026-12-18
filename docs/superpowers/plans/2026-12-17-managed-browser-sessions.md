# Managed Browser Sessions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox syntax for tracking.

**Goal:** Implement authenticated, persistent, isolated managed Chromium sessions for issue #6.

**Architecture:** Add a concrete Chromiumoxide runtime and session manager in `src/browser.rs`. Persist session metadata and owner-scoped state transitions through the existing SQLite `browser_sessions` table, then expose the manager through authenticated Axum routes. Run a real browser per session with a unique persistent profile and a process-wide Tokio semaphore for the configured capacity.

**Tech Stack:** Rust 2021, Axum 0.8, Tokio, rusqlite 0.43, Chromiumoxide 0.9.1, futures 0.3, Google Chrome or Chromium.

**Spec:** `docs/superpowers/specs/2026-12-17-issue-6-managed-browser-sessions-design.md`

## Global Constraints

- Keep the service single-process and use the existing SQLite database.
- Launch one Chromium process per running session with a server-generated, per-user, per-session profile directory.
- Keep the CDP endpoint private; never return profile paths, browser process details, cookies, or credentials in API responses or logs.
- Enforce owner-scoped reads and mutations with `AuthUser`; state-changing routes remain behind the existing CSRF middleware.
- Treat `XBA_MAX_BROWSER_SESSIONS` as a global running-browser limit and reject zero at startup.
- Use Chromiumoxide 0.9.1 behind the runtime adapter; drive its handler stream and record the documented upstream caveats.
- Run acceptance tests against a real Chrome or Chromium executable; no fake browser is shipped as completed functionality.
- Profile files are sensitive and are not encrypted by this design; restrict them to the service account and document the limitation.
- Do not build a browser viewer or remote-desktop stack in issue #6.

## Review Focus

- Two simultaneous starts for one row, starts at the global limit, or a delete racing with start must not create duplicate/orphaned or over-capacity browsers. Task 3 tests same-session and capacity contention plus a delete reservation that blocks a new start.
- A caller guessing another user's integer ID must not read, start, stop, or delete that session. Task 4 covers each route with two authenticated users and asserts the other user's row is unchanged.
- A handler error or process exit during startup, running, or stop must not leave a permanently running row or consume/release a capacity permit before process cleanup. Tasks 1 and 3 exercise handler termination during stop, failed kill cleanup, failed launch, and stop fallback with a real process.
- Profile paths must not be client-controlled, symlink components must not redirect writes, and cleanup must not escape the server-owned root. Tasks 2 and 3 assert generated references, symlink rejection, and deletion behavior using temporary directories.
- A graceful service restart must stop child processes, preserve profiles, and reconcile stale persisted states. Task 5 verifies manager shutdown and recovery using file-backed SQLite.

---

### Task 1: Add the real Chromiumoxide runtime adapter

**Files:**
- Modify: `Cargo.toml`
- Modify: `Cargo.lock`
- Modify: `src/browser.rs`

**Interfaces:**
- Produces `BrowserRuntime::launch(profile_dir: &Path) -> Result<BrowserRuntime, BrowserError>`.
- Uses a 30-second total launch deadline that covers Chromiumoxide's DevTools WebSocket connection, not only its built-in URL-discovery timeout.
- Bounds the entire Chromiumoxide launch, including the DevTools WebSocket connection, and aborts/awaits its task on timeout so the spawned child is killed.
- Produces `BrowserRuntime::close(&mut self) -> Result<(), BrowserError>`.
- Keeps `close_with_timeout(&mut self, Duration)` private so tests can exercise the forced-kill path with a real child and production uses a fixed bounded timeout.
- Defines `BrowserError` variants for launch, handler, timeout, and close failures; public HTTP responses never include the underlying browser output.
- `BrowserRuntime` owns the Chromiumoxide `Browser` handle and the Tokio task driving its `Handler`.
- In test builds only, configure Chromium with `no_sandbox()` only when the `USER` environment variable is `root`; otherwise use Chromium's sandbox. Production builds always retain Chromium's sandbox and must run the service as a non-root account.

- [ ] **Step 1: Write the failing real-browser lifecycle test**

Add this test under a `#[cfg(test)] mod tests` in `src/browser.rs`, beginning the module with `use super::*;`:

```rust
fn temporary_profile(tag: &str) -> std::path::PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "xba-browser-{}-{nonce}-{tag}",
        std::process::id(),
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

#[tokio::test]
async fn runtime_launches_and_closes_chromium_with_its_profile() {
    let profile = temporary_profile("runtime");
    let launch_started = std::time::Instant::now();

    let mut runtime = BrowserRuntime::launch(&profile).await.unwrap();
    let launch_time = launch_started.elapsed();
    assert!(profile.is_dir());

    #[cfg(target_os = "linux")]
    if let Some(pid) = runtime
        .browser
        .get_mut_child()
        .and_then(|child| child.as_mut_inner().id())
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let rss = status
            .lines()
            .find(|line| line.starts_with("VmRSS:"))
            .unwrap_or("VmRSS: unavailable");
        println!("Chromium main pid={pid} {rss}");
    }

    let close_started = std::time::Instant::now();
    runtime.close().await.unwrap();
    let close_time = close_started.elapsed();

    assert!(launch_time < std::time::Duration::from_secs(45));
    assert!(close_time < std::time::Duration::from_secs(20));
    println!("Chromium launch={launch_time:?} close={close_time:?}");
    let _ = std::fs::remove_dir_all(profile);
}
```

Also add `runtime_profiles_isolate_and_persist_cookies`: launch profile A, set a persistent cookie with `Browser::set_cookies`, close it, launch profile B and prove the cookie name is absent, close B, relaunch A and prove the cookie name remains. Use `CookieParam::builder()` with a fixed test URL, a future `TimeSinceEpoch`, and a cookie name; never print the cookie value. Chromiumoxide treats cookies without an expiry as session cookies, so the test must set one. This exercises real profile behavior without relying on external sites.

Add `runtime_close_timeout_kills_and_reaps_chromium`: launch a real browser, call the private close helper with a zero-duration timeout, assert it returns successfully after Chromiumoxide's `kill` and child `wait`, and assert `Browser::try_wait()` reports the child exited.

Add Linux-only `launch_timeout_kills_child_when_websocket_connect_stalls`: use a test-only executable that emits a DevTools WebSocket URL, accept the TCP connection without completing the handshake, start with a short deadline, and verify the launch times out and the child PID exits. This fake executable is only a failure fixture; successful browser acceptance tests use real Chrome.

- [ ] **Step 2: Run the new test and verify the expected red**

Run: `cargo test runtime_launches_and_closes_chromium_with_its_profile -- --nocapture`
Expected: compile failure because `BrowserRuntime` does not yet exist.

- [ ] **Step 3: Add the minimal runtime implementation**

Add `chromiumoxide = "0.9.1"` and `futures = "0.3"` to `Cargo.toml`, and add Tokio's `time` feature for bounded close and launch operations. Implement a focused runtime wrapper in `src/browser.rs`:

```rust
pub struct BrowserRuntime {
    browser: chromiumoxide::Browser,
    handler: tokio::task::JoinHandle<()>,
    termination: tokio::sync::watch::Receiver<Option<Result<(), BrowserError>>>,
}
```

Build the browser config with `user_data_dir(profile_dir)`, launch using `Browser::launch` inside a 30-second Tokio timeout that covers the entire CDP connection, and abort/await that task on timeout. Chromiumoxide's child uses `kill_on_drop`; the Linux failure fixture verifies that the PID exits when WebSocket setup stalls. Continuously poll the returned `Handler` with `futures::StreamExt` and publish its terminal result through the watch channel. On close, call `Browser::close`, wait for the child to exit, and join the handler task under a bounded timeout. If graceful close fails, call Chromiumoxide's `Browser::kill`, await the child and handler, and treat the expected websocket reset as a successful close only after the child is confirmed exited. Return a shutdown error if kill, child wait, or handler join fails. Convert errors to a typed internal error without copying browser stderr into API-facing messages.

- [ ] **Step 4: Run all real-browser runtime tests**

Run: `cargo test browser::tests -- --nocapture`
Expected: PASS for launch/close timing and RSS output, cookie isolation and persistence across profile relaunch, and bounded forced termination.

- [ ] **Step 5: Commit the runtime adapter**

```text
feat: add Chromiumoxide runtime adapter for issue #6

Changes:
- Add Chromiumoxide 0.9.1 and the direct futures dependency.
- Add a real-browser runtime wrapper that drives and closes Chromium safely.

Verification:
- `cargo test browser::tests -- --nocapture`: passed
```

### Task 2: Add owner-scoped browser-session persistence

**Files:**
- Modify: `src/persistence.rs`

**Interfaces:**
- Produces `BrowserSessionStatus` with variants `Stopped`, `Starting`, `Running`, `Stopping`, `Failed`, and `Crashed`, deriving `Copy`, `Clone`, `PartialEq`, `Eq`, and snake-case `Serialize`.
- Produces `BrowserSessionRecord { id: i64, user_id: i64, display_name: String, status: BrowserSessionStatus, profile_storage_reference: Option<String>, created_at: String, updated_at: String }`, deriving `Debug`, `Clone`, `PartialEq`, and `Eq`.
- Adds `Db::create_browser_session(user_id, display_name) -> rusqlite::Result<BrowserSessionRecord>`.
- Adds `Db::list_browser_sessions(user_id) -> rusqlite::Result<Vec<BrowserSessionRecord>>`.
- Adds `Db::get_browser_session(id, user_id) -> rusqlite::Result<Option<BrowserSessionRecord>>`.
- Adds `Db::transition_browser_session(id, user_id, expected: &[BrowserSessionStatus], next, profile_reference: Option<&str>) -> rusqlite::Result<Option<BrowserSessionRecord>>`. It updates only a row matching both IDs and one of the expected states; `None` preserves the stored profile reference.
- Adds `Db::delete_browser_session(id, user_id) -> rusqlite::Result<bool>`.
- Adds `Db::recover_browser_sessions() -> rusqlite::Result<usize>` to mark persisted transitional or running states as failed after a process restart.

- [ ] **Step 1: Write failing persistence tests**

In the existing persistence test module, import `BrowserSessionStatus` and `Db` from `super`. Add:

```rust
fn migrated_db() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.migrate().unwrap();
    db
}

fn insert_user(db: &Db, telegram_id: i64, username: &str) -> i64 {
    crate::auth::upsert_telegram_user(db, telegram_id, username).unwrap()
}

#[test]
fn create_browser_session_is_stopped_and_owned_by_creator() {
    let db = migrated_db();
    let user_id = insert_user(&db, 101, "alice");
    let session = db.create_browser_session(user_id, "Research").unwrap();

    assert_eq!(session.user_id, user_id);
    assert_eq!(session.display_name, "Research");
    assert_eq!(session.status, BrowserSessionStatus::Stopped);
    assert_eq!(db.get_browser_session(session.id, user_id).unwrap(), Some(session));
}
```

Also test that one user's list excludes another user's rows, wrong-owner transitions return `None`, invalid source states do not change rows, owner-scoped deletion leaves a foreign row intact, and restart recovery changes only active states.

- [ ] **Step 2: Run the persistence tests and verify the expected red**

Run: `cargo test persistence::tests::create_browser_session_is_stopped_and_owned_by_creator`
Expected: compile failure because the record, status, and persistence methods are not defined.

- [ ] **Step 3: Implement the data model and SQL operations**

Use the existing schema; do not add a migration. Convert legacy `ready` rows to `Stopped` and normalize them to `stopped` during recovery; convert other unknown values to a database conversion error. Keep SQL parameterized. Use a transaction for state compare-and-set and profile-reference updates. Represent only known statuses with the enum; do not silently treat unknown values as running.

- [ ] **Step 4: Run all persistence tests**

Run: `cargo test persistence::tests`
Expected: existing migration tests and all new owner/state tests pass.

- [ ] **Step 5: Commit persistence operations**

```text
feat: add owner-scoped browser session persistence (#6)

Changes:
- Add typed browser-session states and database records.
- Add owner-filtered CRUD, conditional transitions, and restart recovery.

Verification:
- `cargo test persistence::tests`: passed
```

### Task 3: Implement the session manager, capacity control, and profile isolation

**Files:**
- Modify: `src/browser.rs`
- Modify: `src/persistence.rs` only if a focused SQL operation is missing

**Interfaces:**
- Produces `BrowserSessionManager::new(db: Arc<Db>, profile_root: PathBuf, max_sessions: u32) -> Result<Self, BrowserSessionError>`. `profile_root` is the database parent joined with `browser-profiles`.
- Adds async methods `create(user_id, display_name) -> Result<BrowserSessionRecord, BrowserSessionError>`, `list(user_id) -> Result<Vec<BrowserSessionRecord>, BrowserSessionError>`, `get(user_id, id) -> Result<BrowserSessionRecord, BrowserSessionError>`, `start(user_id, id) -> Result<BrowserSessionRecord, BrowserSessionError>`, `stop(user_id, id) -> Result<BrowserSessionRecord, BrowserSessionError>`, `delete(user_id, id) -> Result<(), BrowserSessionError>`, and `shutdown() -> Result<(), BrowserSessionError>`.
- Adds `#[cfg(test)]` helpers that kill a managed browser process or abort its CDP handler so the real crash monitor can be tested without a fake browser.
- `profile_reference(user_id, id)` returns the relative value `browser-profiles/{user_id}/{id}`. The filesystem path is always derived from the configured root and integer IDs, never from a request.
- A private `profile_path(user_id, id)` derives the concrete directory and is directly testable from the module's child test module.
- Errors distinguish `NotFound`, `Conflict`, `CapacityReached`, and internal launch, close, and filesystem failures.

- [ ] **Step 1: Write failing manager tests**

In `src/browser.rs`'s child test module, import `BrowserSessionManager`, `BrowserRuntime`, and the persistence types from their parent modules. Define the browser-specific in-memory database and user helpers below, then add tests proving:

```rust
fn browser_test_db() -> Arc<Db> {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.migrate().unwrap();
    db
}

fn insert_browser_user(db: &Db, telegram_id: i64, username: &str) -> i64 {
    crate::auth::upsert_telegram_user(db, telegram_id, username).unwrap()
}

async fn manager_with_capacity(
    max_sessions: u32,
) -> (BrowserSessionManager, Arc<Db>) {
    let db = browser_test_db();
    let profile_root = temporary_profile("manager").join("browser-profiles");
    let manager =
        BrowserSessionManager::new(db.clone(), profile_root, max_sessions).unwrap();
    (manager, db)
}

#[tokio::test]
async fn start_stop_reuses_the_same_persistent_profile() {
    let (manager, db) = manager_with_capacity(1).await;
    let user_id = insert_browser_user(&db, 201, "alice");
    let created = manager.create(user_id, "Research").await.unwrap();
    let profile_path = manager.profile_path(user_id, created.id);

    let running = manager.start(user_id, created.id).await.unwrap();
    assert_eq!(running.status, BrowserSessionStatus::Running);
    let stopped = manager.stop(user_id, created.id).await.unwrap();
    assert_eq!(stopped.status, BrowserSessionStatus::Stopped);

    let restarted = manager.start(user_id, created.id).await.unwrap();
    assert_eq!(restarted.status, BrowserSessionStatus::Running);
    manager.stop(user_id, created.id).await.unwrap();
    manager.delete(user_id, created.id).await.unwrap();
    assert!(!profile_path.exists());
    assert!(manager.get(user_id, created.id).await.is_err());
}
```

The profile cookie persistence and cross-profile isolation test is owned by Task 1's runtime adapter test. Here add manager-level tests that assert each owner/session pair resolves to a distinct profile path, that stop/start reuses the saved relative reference, and that delete removes only that session's directory.

Add a capacity test with `max_sessions = 1`: start two different sessions concurrently using `tokio::join!`, assert exactly one starts, assert the other returns `CapacityReached`, then stop the running session. Add a same-session concurrent-start test and assert no duplicate browser is launched.

Add `unexpected_browser_exit_marks_crashed_and_releases_capacity`: start a real session, use the test-only process-kill helper, wait under a five-second timeout for the persisted state to become `Crashed`, then prove another session can start with capacity one.

Add `unexpected_handler_exit_kills_browser_and_releases_capacity`: start a real session, abort only its CDP handler through the test-only helper, wait for `Crashed`, assert the Chromium child exited, then prove another session can start with capacity one.

Add `handler_exit_during_stop_keeps_capacity_until_child_is_reaped`: place a live row in `stopping`, abort its real handler, wait for the monitor to finish, and assert a second start still gets `CapacityReached` until the first session is stopped and its child is reaped.

Add `failed_browser_kill_keeps_capacity_reserved`: set up a row in `stopping` with a held semaphore permit, run the unexpected-exit finalizer with a simulated kill error, assert the row is `failed`, and prove the permit remains held for a later stop retry.

Add `profile_creation_failure_sets_failed_and_releases_capacity`: create a session, make its derived profile path a regular file, assert start returns the typed filesystem failure and the row is `Failed`, then create a second session with a different valid profile path and prove it can start with the same one-slot manager.

Add `delete_reservation_blocks_a_new_start_before_cleanup`: reserve a stopped row for deletion, assert it becomes `Stopping`, and prove a concurrent `start` returns `Conflict`. Add a Unix-only helper test with symlinks at the profile root, user-directory, and session-directory components; assert profile creation rejects each and writes nothing outside the root.

- [ ] **Step 2: Run manager tests and verify the expected red**

Run: `cargo test browser::tests::start_stop_reuses_the_same_persistent_profile -- --nocapture`
Expected: compile failure because the manager type and methods are not defined.

- [ ] **Step 3: Implement manager state transitions**

Use a Tokio semaphore with one shared owned permit per live Chromium process. First return the current record for an already running session; then acquire a permit before changing an eligible row to `starting`. Return `CapacityReached` without a database state change when full. Use conditional SQLite transitions so competing starts cannot both reserve the same session. Store live runtime handles in a Tokio-protected map keyed by session ID, but do not hold the SQLite mutex or map lock across browser launch/close awaits.

On launch success, insert the runtime while the row remains `starting`, conditionally transition `starting` to `running`, then start the monitor before returning. This ordering prevents a stop request from seeing `running` before the runtime is available. On launch failure, persist `failed` and release the permit. The runtime's handler task publishes its terminal result through a Tokio watch channel. A manager monitor waits on that channel, conditionally transitions `running` to `stopping`, kills any still-live browser child, then transitions to `crashed` and releases the semaphore permit only after the child is reaped. A shared permit lease remains with the managed session when the row is already `stopping` or kill fails; the stop/delete path releases it only after successful child cleanup. The monitor checks an already-published result before waiting so an immediate crash is not missed. Retain a crashed or failed runtime handle for cleanup and retry; a subsequent start removes it through stop before relaunching. Repeated start on `running` and stop on `stopped` return the current record without creating another process.

If profile-directory creation fails before launch, persist `failed` and release the permit. Do not include the path or OS error text in the HTTP response.

Before deletion, conditionally transition any stable state to `stopping` as a reservation. This blocks start and other delete/stop operations while cleanup is in progress. Close and reap any live browser, then remove the server-derived profile at `<database-parent>/browser-profiles/<user_id>/<session_id>` only after verifying it is beneath the canonical `profile_root`. Finally delete the owner-scoped row. If profile cleanup fails, restore `stopped` and retain the row.

- [ ] **Step 4: Run the complete backend library test suite**

Run: `cargo test --lib`
Expected: all real Chrome lifecycle, profile isolation/persistence, capacity, owner-scoped persistence, and existing backend tests pass.

- [ ] **Step 5: Commit the session manager**

```text
feat: manage isolated Chromium sessions (#6)

Changes:
- Add server-owned profile paths, a real-browser session registry, and lifecycle supervision.
- Enforce owner-scoped transitions and the configured running-session limit.

Verification:
- `cargo test --lib`: passed
```

### Task 4: Expose authenticated session lifecycle routes

**Files:**
- Modify: `src/auth.rs`
- Modify: `src/browser.rs`
- Modify: `src/server.rs`

**Interfaces:**
- Add `pub browser_sessions: Arc<BrowserSessionManager>` to `AppState`.
- Add handlers for `POST /sessions`, `GET /sessions`, `GET /sessions/:id`, `POST /sessions/:id/start`, `POST /sessions/:id/stop`, and `DELETE /sessions/:id`.
- JSON session responses contain only `id`, `display_name`, `status`, `created_at`, and `updated_at`.
- `POST /sessions` accepts optional `{ "display_name": "..." }`; when omitted or blank, use `"Browser session"`.
- Return 201 for create, 200 for list/get/start/stop, and 204 for successful delete. Return 404 for both absent and foreign-owned IDs, 409 for invalid transitions, 429 for capacity, and a safe 503 for browser process failures.
- Axum 0.8 route declarations use `/sessions/{id}` and `/sessions/{id}/start`; clients still request the normal `/sessions/123` URL path.

- [ ] **Step 1: Write failing route tests**

In `src/server.rs` tests, add helpers with these exact signatures: `session_test_state() -> (AppState, i64, String, String, String, String)` returns the app, Alice's user ID, Alice and Bob session cookies, and Alice and Bob CSRF tokens; `create_session_via_api(&AppState, &str, &str) -> i64` creates one session and parses its ID; `request_session(&AppState, &str, &str, &str, &str) -> Response` sends a method/path with the matching auth and CSRF cookies/header. Build the state from the existing in-memory `test_state`, add Alice and Bob through `auth::upsert_telegram_user`, and create their session tokens with `auth::create_session`.

Then add:

```rust
#[tokio::test]
async fn session_routes_require_authentication_and_owner_scope() {
    let (app, alice_user_id, alice_cookie, bob_cookie, alice_csrf, bob_csrf) =
        session_test_state();
    let alice_session_id = create_session_via_api(&app, &alice_cookie, &alice_csrf).await;

    let response = request_session(
        &app,
        &bob_cookie,
        &bob_csrf,
        "GET",
        &format!("/sessions/{alice_session_id}"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        app.browser_sessions
            .get(alice_user_id, alice_session_id)
            .await
            .unwrap()
            .status,
        crate::persistence::BrowserSessionStatus::Stopped
    );
}
```

Also test a successful real-browser HTTP flow: create, POST start, POST stop, DELETE, then verify the owner-scoped row is absent. Acquire `crate::browser::BROWSER_TEST_LOCK` so this server test serializes with the module's other real-Chrome tests. Test unauthenticated GET, CSRF rejection for create/start/stop/delete, caller-only listing, owner-only single-session reads and mutations, invalid IDs, and response omission of `user_id`, profile reference, and CDP details. For unauthenticated state-changing requests, provide a matching CSRF cookie/header so the auth rejection is what the assertion measures.

- [ ] **Step 2: Run the route tests and verify the expected red**

Run: `cargo test server::tests::session_routes_require_authentication_and_owner_scope`
Expected: compile failure because `AppState` and the router do not yet expose the manager/routes.

- [ ] **Step 3: Wire handlers and router**

Implement handlers in `src/browser.rs` using `State<AppState>`, `AuthUser`, `Path<i64>`, and `Json`. Keep ownership checks in the manager/database boundary rather than trusting a client-supplied user ID. Add the routes to `build_router` before the existing route layer so all state changes receive CSRF validation. Keep `/api/browser-sessions` compatible with the existing frontend. Add the manager field to `AppState` and construct a manager in production `run` and in both router test-state constructors; Task 5 adds recovery and shutdown around that construction.

- [ ] **Step 4: Run authenticated route tests**

Run: `cargo test server::tests -- --nocapture`
Expected: all existing auth/CSRF tests and new lifecycle route tests pass.

- [ ] **Step 5: Commit the HTTP API**

```text
feat: add authenticated browser session routes (#6)

Changes:
- Expose create, list, inspect, start, stop, and destroy endpoints.
- Enforce auth, CSRF, owner-scoped 404 behavior, and safe error responses.

Verification:
- `cargo test server::tests -- --nocapture`: passed
```

### Task 5: Integrate configuration, restart recovery, and graceful shutdown

**Files:**
- Modify: `src/server.rs`
- Modify: `src/auth.rs`
- Modify: `src/browser.rs`
- Modify: `src/persistence.rs`

**Interfaces:**
- `run` constructs the manager from the migrated database, `XBA_DB_PATH`'s parent joined with `browser-profiles`, and `max_browser_sessions`.
- Configuration rejects `XBA_MAX_BROWSER_SESSIONS=0` with an error naming the variable.
- `BrowserSessionManager::recover()` marks persisted `starting`, `running`, or `stopping` rows as `failed`, and legacy `ready` rows as `stopped`, before accepting requests.
- After Axum graceful shutdown completes, `run` calls `BrowserSessionManager::shutdown()` to close each browser and persist `stopped`.

- [ ] **Step 1: Write failing configuration and recovery tests**

Add a config test with `XBA_MAX_BROWSER_SESSIONS=0` and assert the result is an error naming that variable. Add a file-backed SQLite test that inserts one row in each lifecycle state, invokes manager `recover`, and proves only active/transitional states change to `failed` while legacy `ready` changes to `stopped`. Add a real-browser manager restart test: start with manager A and file-backed SQLite, call `shutdown`, drop manager A, reopen the database and manager B with the same paths, run recovery, start the same session from its existing profile, then stop it. Assert the row and profile survive the manager restart. Add a server test that starts a managed browser, serves a health request through Axum, triggers the graceful-shutdown future, and verifies the session is stopped while its profile reference remains.

- [ ] **Step 2: Run the tests and verify the expected red**

Run: `cargo test server::tests::zero_browser_limit_fails`
Expected: FAIL because configuration currently accepts zero.

Run: `cargo test browser::tests::manager_recover_marks_stale_states_and_normalizes_legacy_ready`
Expected: compile failure because the manager does not yet have a recovery method.

- [ ] **Step 3: Wire manager startup and shutdown**

Reject zero during `config_from_pairs`. Derive the profile root as `config.db_path.parent().unwrap_or(".").join("browser-profiles")`. Construct `AppState.browser_sessions`, run recovery before serving requests, and call manager shutdown after `axum::serve(...).with_graceful_shutdown(...)` returns. Continue closing every live browser even if one close fails; return or log the first safe error after all cleanup attempts.

- [ ] **Step 4: Run startup and shutdown tests**

Run: `cargo test --lib`
Expected: config, stale-state, manager restart, graceful server shutdown, and existing backend tests pass.

- [ ] **Step 5: Commit lifecycle recovery**

```text
feat: recover and shut down browser sessions safely (#6)

Changes:
- Validate a nonzero session limit and reconcile stale persisted states.
- Close managed browsers during graceful Axum shutdown while retaining profiles.

Verification:
- `cargo test --lib`: passed
```

### Task 6: Document runtime requirements, CI, and measured evaluation

**Files:**
- Modify: `.github/workflows/ci.yml`
- Modify: `.gitignore` to keep the local Graphify output out of commits.
- Modify: `docs/development.md`
- Modify: `docs/superpowers/specs/2026-12-17-issue-6-managed-browser-sessions-design.md`
- Modify: `src/browser.rs` only to keep test-only sandbox disabling limited to root-run tests.

**Interfaces:**
- CI verifies `google-chrome --version` before `cargo test`; if the runner does not provide Chrome, add a pinned setup step rather than skipping real-browser tests.
- Development docs state that production must have Chrome or Chromium on `PATH`, run the service as a non-root account with the browser sandbox enabled, and persist/protect the database-adjacent `browser-profiles/` directory.
- Unit tests use Chromium's sandbox unless `USER=root`; production builds always use the default sandbox configuration.
- The design spec records the actual Chrome version, real test results, launch/stop timing, the measured process memory scope, source links, upstream issues #346 and #347, and the interactive-viewing limitation.

- [ ] **Step 1: Add the CI and documentation changes**

Update the Rust CI job with a Chrome version check before `cargo test`. Update the prerequisites and `XBA_MAX_BROWSER_SESSIONS` row in `docs/development.md`. Replace the spec's pending performance statement with measured results only after collecting them; state the environment and any measurement limitations.

- [ ] **Step 2: Run the real-browser evaluation**

Run:

```sh
google-chrome --version
cargo test browser::tests::runtime_launches_and_closes_chromium_with_its_profile -- --nocapture
```

Record browser version and the launch/stop timings emitted by the real-browser test. On Linux, the test reads `/proc/<pid>/status` for the PID returned by Chromiumoxide and prints `VmRSS`; document that this is the main browser process only and excludes renderer subprocesses. Do not present that sample as total session memory.

- [ ] **Step 3: Run full verification**

Run:

```sh
cargo fmt --check --all
cargo build --release
cargo clippy -- -D warnings
cargo test
```

Expected: all four commands pass, including real-browser lifecycle tests; no browser tests are skipped.

- [ ] **Step 4: Update the knowledge graph**

Run: `graphify update .` from the repository root after verification.

- [ ] **Step 5: Review the complete diff and commit documentation**

Run `git diff --check`, inspect `git diff --stat`, and review every changed file. Confirm `graphify-out/` is ignored, and no CDP endpoint, profile path, cookie, or credential was added to any API response or log.

```text
docs: record managed browser runtime evaluation (#6)

Changes:
- Document Chrome installation, non-root runtime, and persistent profile storage.
- Record measured Chromiumoxide results, tested version, and known limitations.
- Require a real Chrome binary in CI before browser acceptance tests.

Verification:
- `cargo fmt --check --all`: passed
- `cargo build --release`: passed
- `cargo clippy -- -D warnings`: passed
- `cargo test`: passed
- `graphify update .`: completed
```

## Final Acceptance Checklist

- [ ] All six issue routes are authenticated, owner-scoped, and CSRF-protected for state changes.
- [ ] A real Chromium process starts, stops, restarts with its profile, and is destroyed with its profile.
- [ ] Profiles do not share cookies or storage across users or sessions.
- [ ] Startup failures, unexpected browser exits, stale database states, and graceful shutdown are handled.
- [ ] The configured global running-session limit holds under concurrent starts.
- [ ] CI runs real-browser tests against a known Chrome binary.
- [ ] Chromiumoxide 0.9.1 evaluation includes observed results and limitations; interactive viewing is documented as a follow-up, with no public CDP endpoint.
- [ ] Full verification and graph update results are recorded before creating the PR.
