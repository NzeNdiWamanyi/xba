# Design — Issue #3: Phase 2 Axum server skeleton, configuration and health check

Date: 2026-11-29 · Branch: `issue-3-axum-server` · Status: approved approach (ServeDir-from-disk)

## Intent and why

Issue #3 (M1, tracks #1): turn the `src/server.rs` placeholder into a runnable
Axum server with environment-based configuration, structured logging, a health
check, and the built frontend served at `/`. This is the foundation every later
milestone (auth, SQLite, sessions) mounts onto.

## Goals

- Server starts from env config alone; `GET /health` returns 200 with a real JSON body.
- Built UI (`frontend/dist/`) served at `/`, SPA fallback to `index.html`.
- Structured `tracing` request lines without page or credential content (PRD §12).
- Tests cover config parsing and the health route; CI commands stay green.
- PR lists commands run and real output for every Done-when item.

## Non-goals

- No auth, no SQLite wiring/migrations, no rate-limiting enforcement, no provider
  credentials handling — later milestones. Config only defines their knobs.
- No HTTPS (deployment environment's job, PRD §14), no Docker.
- No config files: env vars only (anti-goal: config file sprawl).

## Constraints

- PRD §5: Tokio "required features only"; Axum; tracing.
- PRD §14: env-based config for host, port, DB path, secret keys, limits.
- CI runs `cargo fmt --check --all`, `cargo build --release`,
  `cargo clippy -- -D warnings`, `cargo test`; toolchain pinned via
  `rust-toolchain.toml` (stable, 1.95.0); edition 2021.

## Approaches considered

1. **ServeDir from disk (chosen)** — `tower-http` `ServeDir` rooted at a
   configurable dist directory with SPA fallback to `index.html`. Binary stays
   slim, matches the deployable-plus-assets shape, frontend rebuilds don't
   recompile the server. Trade-off: the dist directory must ship alongside the
   binary. Embedding can be layered on later without touching routes.
2. **Embed dist in binary (`rust-embed`)** — one self-contained file, but every
   frontend change forces a server recompile; rejected for now.
3. **Hand-rolled static handler** — duplicates tower-http; rejected.

## Design

### Dependencies (required features only)

`axum` (default features), `tokio` (`macros`, `rt-multi-thread`, `net`,
`signal`), `tower-http` (`fs`, `trace`), `tracing` + `tracing-subscriber`
(`env-filter`), `serde` + `serde_json` for the health body. No DB, auth or
limit crates in this phase.

### Configuration (`Config`, plain `std::env`)

| Variable | Default | Meaning |
|---|---|---|
| `XBA_HOST` | `127.0.0.1` | Bind address |
| `XBA_PORT` | `8080` | Bind port |
| `XBA_DB_PATH` | `./data/xba.db` | Stored for the SQLite milestone, not opened yet |
| `XBA_SECRET_KEY` | — | **Required**; startup fails fast if unset or empty |
| `XBA_STATIC_DIR` | `./frontend/dist` | Root for serving the built UI |
| `XBA_MAX_BODY_BYTES` | `1048576` | Applied via axum's built-in `DefaultBodyLimit` |
| `XBA_MAX_BROWSER_SESSIONS` | `4` | Stored for the browser-session milestone |

Invalid values (bad port/limit numbers) fail fast with an error naming the
variable. Parsing lives in a pure function over `(name, value)` pairs; a thin
reader maps `std::env` onto it — that keeps tests free of global env mutation.

### Logging

`tracing_subscriber` with `env-filter`; `RUST_LOG` defaults to `info`.
Request lines come from tower-http `TraceLayer`: method, path, status, duration
— never bodies, headers, or credentials.

### Routes

- `GET /health` → 200 JSON `{"status":"ok","version":"0.1.0"}`.
- Everything else → `ServeDir` with fallback to `dist/index.html` (SPA routing).

### Binary and shutdown

`main.rs`: build `Config` from env, init the tracing subscriber, run the server.
Graceful shutdown on Ctrl-C / SIGTERM via tokio `signal`.

### Tests

- Config: defaults, full parse, invalid port error, missing secret error.
- Health: in-process `tower::ServiceExt::oneshot` against the router —
  200 + correct body.
- Static fallback: `ServeDir` against a temp dir returns `index.html` for
  unknown paths.

### Docs

`docs/development.md` gets the real run commands (env vars, `cargo run`);
repo-layout table entry for `src/server.rs` stops being a placeholder note.

## Left to the builder

- Exact code organization within `src/server.rs` (single file vs submodule) —
  builder's call, layout table binds the responsibility to `src/server.rs`.
- Crate versions compatible with Rust 1.95.0 / edition 2021.
