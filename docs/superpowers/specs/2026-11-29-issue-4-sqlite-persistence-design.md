# Design — Issue #4: Phase 3 SQLite persistence and migrations (M1)

Date: 2026-11-29 · Branch: `issue-4-sqlite-persistence` · Status: awaiting approval

## Intent and why

Issue #4 (M1, tracks #1): turn the `src/persistence.rs` placeholder into real
SQLite persistence — a small, migrated schema matching PRD section 10, using
exactly one database library. This is the substrate auth (issue #5), sessions
(issue #6) and every later milestone write to.

## Goals

- One database library, chosen and documented in `docs/development.md`.
- Simple, ordered migrations; re-running them is idempotent; an empty DB
  upgrades cleanly to the full schema.
- Exactly six tables from PRD section 10 — `users`, `browser_sessions`,
  `tasks`, `task_events`, `providers`, `models` — no extra tables.
- Credentials are referenced, never stored raw: `browser_sessions`
  .profile_storage_reference and `providers.credential_reference` hold opaque
  references into secure storage (PRD section 10, section 12).
- Migration tests run on a temp DB; they pass in CI.
- PR lists commands run and real output for every Done-when item.

## Non-goals

- No auth, sessions, tasks or provider rows being written yet — later phases
  own the data-access layer; this milestone delivers schema + migration + a
  minimal handle to open/migrate.
- No ORM, query builder, connection pool, or migration framework crate
  (anti-goals per PRD section 13/17: no unnecessary infrastructure, no
  dependencies without a specific requirement).
- No WAL tuning or index additions; schema stays minimal (PRD section 13:
  measure before optimizing).
- No encrypted-at-rest credential storage yet — references only; secure
  storage lands with the provider/auth milestones.

## Constraints

- PRD section 17.8/17.9: no dependency without a specific requirement; select
  one database library.
- PRD section 10: field lists per table; plan/result bounded; credentials
  referenced not stored.
- PRD section 12: credentials never in plain-text logs or model context.
- CI runs `cargo fmt --check --all`, `cargo build --release`,
  `cargo clippy -- -D warnings`, `cargo test`; edition 2021, stable toolchain
  pinned in `rust-toolchain.toml`.

## Approaches considered

1. **rusqlite (chosen)** — synchronous bindings, minimal footprint, no
   build-time DB setup. Local SQLite calls are sub-millisecond, so async
   plumbing buys nothing at this scale. Migrations are a small ordered module
   over `PRAGMA user_version`. Trade-off: sync calls in async handlers (fine
   for local SQLite; revisit only if profiling says otherwise).
2. **SQLx (SQLite)** — async-native, built-in migrations, but a heavy
   dependency tree and compile-time query checking that needs an offline
   cache or live DB in CI. More machinery than this milestone warrants.
   Rejected.

The human partner picked rusqlite (2026-11-29).

## Design

### Library

`rusqlite` with the `bundled` feature (compiles SQLite from source — no
system libsqlite3 dependency, deterministic CI builds). Choice documented in
`docs/development.md` with the reasoning above.

### Migrations

- An ordered list of SQL strings in `src/persistence.rs` (migration 001
  creates all six tables in one transaction; later changes append new
  entries).
- `PRAGMA user_version` tracks the applied count. It is SQLite-native, stored
  in the DB header — no tracking table, honoring "no extra tables".
- `Db::migrate()`: read `user_version`, apply every migration after it in one
  transaction each, bump `user_version`. Re-running when `user_version` equals
  the migration count is a no-op → idempotent. Empty/zero-byte file → full
  schema → upgrade path.

### Schema (PRD section 10)

All `id` columns are `INTEGER PRIMARY KEY`; timestamps are TEXT (UTC,
RFC 3339-ish, DB-level defaults); booleans are `INTEGER 0/1` with CHECK.

- `users(id, email NOT NULL UNIQUE, password_hash NULL when identity-provider
  auth is used, created_at)`
- `browser_sessions(id, user_id FK users ON DELETE CASCADE, status NOT NULL,
  profile_storage_reference NULL (ephemeral sessions have no persistent
  profile), display_name NOT NULL, created_at, updated_at)`
- `tasks(id, user_id FK users ON DELETE CASCADE, browser_session_id NULL FK
  browser_sessions ON DELETE SET NULL, instruction NOT NULL, status NOT NULL,
  plan NULL CHECK length <= 65536, result NULL CHECK length <= 65536, error
  NULL, created_at, updated_at)`
- `task_events(id, task_id FK tasks ON DELETE CASCADE, event_type NOT NULL,
  summary NOT NULL CHECK length <= 1024, timestamp NOT NULL)`
- `providers(id, user_id FK users ON DELETE CASCADE, provider_type NOT NULL,
  display_name NOT NULL, endpoint NULL (URL or JSON configuration),
  credential_reference NULL (present once credentials are configured),
  created_at)`
- `models(id, provider_id FK providers ON DELETE CASCADE, model_identifier
  NOT NULL, capabilities NOT NULL DEFAULT '{}' (JSON; only needed fields),
  enabled NOT NULL DEFAULT 1 CHECK in (0,1), UNIQUE(provider_id,
  model_identifier))`

`PRAGMA foreign_keys = ON` on every connection (SQLite default is off).

### Handle and wiring

- `pub struct Db(Mutex<Connection>)` — rusqlite `Connection` is not `Sync`;
  a single mutex-guarded connection fits SQLite's single-writer model without
  a pool dependency. Methods return `rusqlite::Result` — no custom error
  hierarchy (PRD section 17.10: small, concrete abstractions).
- Startup wiring: `server::run` opens the DB at `config.db_path`, runs
  migrations, logs the resulting schema version, and fails fast on any error
  (same shape as the `XBA_SECRET_KEY` startup check). This makes
  `XBA_DB_PATH` real; `./data` is created on demand.
- Router state stays untouched this milestone — Phase 4 (auth) will mount
  `Arc<Db>` into an AppState when it needs queries. (Tighter alternative —
  no server wiring at all — rejected: an unopened milestone module is not
  "done"; the config comment says `XBA_DB_PATH` is "unused until the
  persistence milestone".)

### Tests (TDD; temp DBs follow the repo's hand-rolled temp-dir idiom — no
`tempfile` dep)

- fresh temp DB migrates → `user_version == 1`; `sqlite_master` lists exactly
  the six tables; `PRAGMA table_info` per table matches the field lists above.
- migrate twice → still version 1, no error (idempotent).
- zero-byte file migrates → full schema (upgrade path from empty DB).
- foreign keys enforced: inserting `tasks`/`task_events`/`models` rows with
  missing parents fails when `foreign_keys` is on.
- server startup: config with a temp `db_path` yields an initialized DB after
  `run`'s setup path (wiring test at the `run`/open level, or a
  `Db::open_and_migrate` helper tested directly plus a thin call site).

### Docs

`docs/development.md`: new "Persistence" section documenting the rusqlite
choice and migration mechanism; `XBA_DB_PATH` row updated from "unused" to
"database created and migrated at startup".

## What's left to the builder

- Exact rusqlite version (current stable), crate feature list beyond
  `bundled` if tests need them.
- SQL formatting of the migration strings, module file layout
  (`persistence.rs` stays the single module).
- Log-line wording at startup.
