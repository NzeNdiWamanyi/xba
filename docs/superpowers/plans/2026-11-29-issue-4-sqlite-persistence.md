# Issue #4 SQLite Persistence and Migrations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn `src/persistence.rs` into real SQLite persistence — ordered, idempotent migrations building exactly the six PRD section 10 tables — wired into server startup.

**Architecture:** rusqlite with the `bundled` feature behind a `Db(Mutex<Connection>)` handle. Migrations are an ordered SQL list tracked by `PRAGMA user_version` (no tracking table); each migration runs in its own transaction with the version bump inside it, so a crash leaves either the old or the new version, never partial DDL. `server::run` opens and migrates the database at startup and fails fast on error.

**Tech Stack:** Rust 2021 edition, rusqlite (bundled), existing axum/tokio server.

**Spec:** `docs/superpowers/specs/2026-11-29-issue-4-sqlite-persistence-design.md`

## Global Constraints

- One database library only: rusqlite. Never add sqlx or any other database crate (PRD section 17.9).
- No dependency additions beyond rusqlite. Tests reuse the repo's hand-rolled temp-dir idiom — no `tempfile` crate.
- Exactly six tables: `users`, `browser_sessions`, `tasks`, `task_events`, `providers`, `models`. No extra tables, no extra indexes.
- Credential fields (`browser_sessions.profile_storage_reference`, `providers.credential_reference`) hold opaque references, never raw secrets (PRD section 12).
- CI runs exactly: `cargo fmt --check --all`, `cargo build --release`, `cargo clippy -- -D warnings`, `cargo test`.
- The section sign character is banned in all output — code, comments, docs, commit messages. Write "section N".
- Commit and push via the `push-and-commit-changes-to-github` skill standard; push with `env -u GH_TOKEN -u GITHUB_TOKEN git push` (invalid token env vars are set in this shell profile).

## Review Focus

1. Re-running migrations on an already-migrated database must be a clean no-op — no error, schema unchanged. Pinned by `migrate_is_idempotent` (Task 1).
2. A zero-byte database file (e.g. created by `touch`) must migrate cleanly to the full schema. Pinned by `empty_file_upgrades_to_full_schema` (Task 1).
3. An unusable `XBA_DB_PATH` (parent path is a regular file, or otherwise unopenable) must fail server startup with a clear error naming the path — never a half-started server. Pinned by `init_db_fails_fast_on_unusable_path` (Task 2).
4. Foreign-key integrity must be enforced: child rows with missing parents are rejected, and deleting a user cascades to their rows. Pinned by `foreign_keys_enforced` (Task 1).
5. Schema must match PRD section 10 exactly — column lists per table, including the two credential-reference columns and no raw-secret columns anywhere. Pinned by `schema_columns_match_prd_section_10` (Task 1).

---

### Task 1: Migration system and PRD schema in `src/persistence.rs`

**Files:**
- Modify: `Cargo.toml` (add rusqlite to `[dependencies]`)
- Modify: `src/persistence.rs` (replace placeholder with the full module and its tests)
- Modify: `docs/development.md` (add a "Persistence" section documenting the library choice)

**Interfaces:**
- Consumes: nothing (first persistence task).
- Produces (Task 2 and later phases rely on these exact signatures):
  - `pub struct persistence::Db` (not `Clone`; internally `Mutex<rusqlite::Connection>`)
  - `pub fn Db::open(path: &std::path::Path) -> rusqlite::Result<Db>` — opens/creates the file, creates missing parent directories, enables `PRAGMA foreign_keys = ON`
  - `pub fn Db::open_in_memory() -> rusqlite::Result<Db>` — same pragmas
  - `pub fn Db::migrate(&self) -> rusqlite::Result<i64>` — applies pending migrations, returns the resulting schema version (`PRAGMA user_version`)
  - `pub fn Db::schema_version(&self) -> rusqlite::Result<i64>`
  - `const MIGRATIONS: &[&str]` (private; ordered, `MIGRATIONS[n]` upgrades version n to n+1)

- [ ] **Step 1: Write the failing tests**

In `src/persistence.rs`, a `#[cfg(test)] mod tests` with a temp-dir helper following the repo idiom in `src/server.rs` (`std::env::temp_dir()` joined with `xba-persist-test-`, process id, and subsec nanos). Tests, all against the exact expected values below:

1. `fresh_db_migrates_to_full_schema` — open a temp file DB, `migrate()` returns `Ok(1)`, and `SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name` yields exactly `["browser_sessions", "models", "providers", "task_events", "tasks", "users"]`.
2. `schema_columns_match_prd_section_10` — after migrating, `PRAGMA table_info(<t>)` name lists are exactly, in order:
   - `users`: `[id, email, password_hash, created_at]`
   - `browser_sessions`: `[id, user_id, status, profile_storage_reference, display_name, created_at, updated_at]`
   - `tasks`: `[id, user_id, browser_session_id, instruction, status, plan, result, error, created_at, updated_at]`
   - `task_events`: `[id, task_id, event_type, summary, timestamp]`
   - `providers`: `[id, user_id, provider_type, display_name, endpoint, credential_reference, created_at]`
   - `models`: `[id, provider_id, model_identifier, capabilities, enabled]`
3. `migrate_is_idempotent` — migrate twice: second call returns `Ok(1)`, table list unchanged.
4. `empty_file_upgrades_to_full_schema` — write a zero-byte file, open, migrate returns `Ok(1)`, `users` exists.
5. `foreign_keys_enforced` — after migrating: insert `users(email)` then a `tasks` row referencing that user succeeds; a `tasks` row with `user_id = 999` errors; a `models` row with `provider_id = 999` errors; deleting the user removes their task row (cascade).
6. `open_creates_missing_parent_directories` — `Db::open` on `<temp>/nested/data/xba.db` where neither directory exists succeeds.
7. `in_memory_db_migrates` — `open_in_memory()`, migrate returns `Ok(1)`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test persistence`
Expected: compile error — `Db`, `MIGRATIONS` not defined (placeholder module has no items).

- [ ] **Step 3: Implement the module**

Replace the placeholder in `src/persistence.rs`:

- Doc comment: SQLite persistence — schema migrations for the six PRD section 10 tables; credentials referenced, never stored raw (PRD section 12).
- `const MIGRATIONS: &[&str]` with exactly one entry, this SQL (spec-fixed):

```sql
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    email         TEXT NOT NULL UNIQUE,
    password_hash TEXT,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE TABLE browser_sessions (
    id                        INTEGER PRIMARY KEY,
    user_id                   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status                    TEXT NOT NULL,
    profile_storage_reference TEXT,
    display_name              TEXT NOT NULL,
    created_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE TABLE tasks (
    id                 INTEGER PRIMARY KEY,
    user_id            INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    browser_session_id INTEGER REFERENCES browser_sessions(id) ON DELETE SET NULL,
    instruction        TEXT NOT NULL,
    status             TEXT NOT NULL,
    plan               TEXT CHECK (plan IS NULL OR length(plan) <= 65536),
    result             TEXT CHECK (result IS NULL OR length(result) <= 65536),
    error              TEXT,
    created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE TABLE task_events (
    id         INTEGER PRIMARY KEY,
    task_id    INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    summary    TEXT NOT NULL CHECK (length(summary) <= 1024),
    timestamp  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE TABLE providers (
    id                   INTEGER PRIMARY KEY,
    user_id              INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider_type        TEXT NOT NULL,
    display_name         TEXT NOT NULL,
    endpoint             TEXT,
    credential_reference TEXT,
    created_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE TABLE models (
    id               INTEGER PRIMARY KEY,
    provider_id      INTEGER NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    model_identifier TEXT NOT NULL,
    capabilities     TEXT NOT NULL DEFAULT '{}',
    enabled          INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    UNIQUE (provider_id, model_identifier)
);
```

- `Db(Mutex<Connection>)`; `open` creates missing parent dirs (map the io error to `rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN), Some(message))` naming the path), then enables `PRAGMA foreign_keys = ON` via `execute_batch`.
- `migrate` — the one algorithm whose semantics the tests don't determine (per-migration transaction, version bump inside it):

```rust
pub fn migrate(&self) -> rusqlite::Result<i64> {
    let mut conn = self.0.lock().expect("persistence mutex poisoned");
    let current: i64 =
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for (index, sql) in MIGRATIONS
        .iter()
        .enumerate()
        .skip(current.max(0).min(MIGRATIONS.len() as i64) as usize)
    {
        let version = (index + 1) as i64;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(MIGRATIONS.len() as i64)
}
```

- Add to `Cargo.toml` via `cargo add rusqlite --features bundled` (picks current stable; commit whatever it pins in `Cargo.toml`/`Cargo.lock`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test persistence`
Expected: all 7 tests pass.

- [ ] **Step 5: Lint**

Run: `cargo fmt --check --all && cargo clippy -- -D warnings`
Expected: clean.

- [ ] **Step 6: Document the library choice**

`docs/development.md`: add a `## Persistence` section after the Backend section — rusqlite with the `bundled` feature chosen over SQLx (minimal footprint, no build-time DB setup or query-cache machinery, synchronous calls fine for local SQLite per PRD section 13); migrations are an ordered SQL list in `src/persistence.rs` tracked by `PRAGMA user_version`, idempotent, applied per-migration in a transaction.

- [ ] **Step 7: Commit**

```bash
git add Cargo.toml Cargo.lock src/persistence.rs docs/development.md
git commit  # subject: "feat: sqlite migrations and PRD schema in persistence (#4)"
```

Message body per the commit standard: Changes bullets (library choice + migration system + schema + docs), Verification bullets (`cargo test persistence`: pass; `cargo fmt --check --all && cargo clippy -- -D warnings`: clean).

---

### Task 2: Startup wiring — server opens and migrates the database

**Files:**
- Modify: `src/server.rs` (add private `init_db`, call from `run`, two tests)
- Modify: `docs/development.md` (update the `XBA_DB_PATH` row)

**Interfaces:**
- Consumes: `persistence::Db::open`, `persistence::Db::migrate` (Task 1 signatures).
- Produces: server startup behavior — database opened and migrated at `XBA_DB_PATH` before listening; any failure aborts startup with a clear I/O error. No new public API (`init_db` stays private).

- [ ] **Step 1: Write the failing tests**

In `src/server.rs` tests module (reuse its `test_config`-style construction):

1. `init_db_creates_and_migrates_database` — config with `db_path` inside a temp dir: `init_db(&config)` returns `Ok((db, 1))`; reopening via `Db::open` gives `schema_version() == 1`.
2. `init_db_fails_fast_on_unusable_path` — config with `db_path = <temp>/file.txt/xba.db` where `file.txt` is a regular file: `init_db` returns `Err`, and the error message names the path.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test init_db`
Expected: compile error — `init_db` not defined.

- [ ] **Step 3: Implement `init_db` and wire it into `run`**

```rust
/// Open and migrate the database at `config.db_path`; failures abort startup
/// with a clear I/O error (fail fast, PRD section 14).
fn init_db(config: &Config) -> std::io::Result<(crate::persistence::Db, i64)> {
    let db = crate::persistence::Db::open(&config.db_path).map_err(|err| {
        std::io::Error::other(format!(
            "open database {}: {err}",
            config.db_path.display()
        ))
    })?;
    let schema_version = db
        .migrate()
        .map_err(|err| std::io::Error::other(format!("migrate database: {err}")))?;
    Ok((db, schema_version))
}
```

In `run`, before binding the listener: `let (db, schema_version) = init_db(&config)?;` then log `db_path` and `schema_version` with the message "database ready"; keep `db` alive (rename to `_db` if the compiler wants it silent) until shutdown. No router or state changes.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all tests pass (persistence + server + lib).

- [ ] **Step 5: Full CI verification**

Run: `cargo fmt --check --all && cargo build --release && cargo clippy -- -D warnings && cargo test`
Expected: all four clean.

- [ ] **Step 6: Update docs**

`docs/development.md` `XBA_DB_PATH` row: replace "SQLite database path (unused until the persistence milestone)" with "SQLite database path (file and parent directory created and migrated at startup)".

- [ ] **Step 7: Commit**

```bash
git add src/server.rs docs/development.md
git commit  # subject: "feat: server opens and migrates sqlite database at startup (#4)"
```

Message body per the commit standard; Verification bullets carry the real results of all four CI commands from Step 5.
