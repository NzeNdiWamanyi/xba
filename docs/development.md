# Development

Setup and commands for working on XBA from a clean clone. CI
(`.github/workflows/ci.yml`) runs exactly the build/check commands listed
here; the run commands are for local use.

## Prerequisites

- **Rust** via [rustup](https://rustup.rs). The repo pins the toolchain through
  `rust-toolchain.toml` (`channel = "stable"`; current development and testing
  done on Rust 1.95.0) — rustup resolves it automatically on first `cargo`
  command.
- **Node.js 22** and npm. `frontend/package.json` declares
  `"engines": { "node": ">=22 <23" }`; CI runs Node 22.
- **Google Chrome or Chromium** on `PATH` for real managed-session tests and
  runtime. Production must run XBA as a non-root service account so Chromium's
  sandbox remains enabled.

## Backend (Rust, repo root)

```sh
cargo test                 # unit tests
cargo fmt --check --all    # formatting check (rustfmt)
cargo build --release      # release build
cargo clippy -- -D warnings  # lints; note the `--` separator (required by
                           # current clippy versions)
XBA_SECRET_KEY=dev-only-secret cargo run   # run the Axum server (defaults
                                           # to http://127.0.0.1:8080, serves
                                           # frontend/dist at /)
```

### Server environment variables

| Variable | Default | Meaning |
|---|---|---|
| `XBA_HOST` | `127.0.0.1` | Bind address |
| `XBA_PORT` | `8080` | Bind port |
| `XBA_DB_PATH` | `./data/xba.db` | SQLite database path (file and parent directory created and migrated at startup) |
| `XBA_SECRET_KEY` | — | **Required**; the server fails fast when unset or empty |
| `XBA_STATIC_DIR` | `./frontend/dist` | Directory of the built frontend served at `/` |
| `XBA_MAX_BODY_BYTES` | `1048576` | Request body size limit |
| `XBA_MAX_BROWSER_SESSIONS` | `4` | Maximum concurrent managed browser processes; must be greater than zero |
| `XBA_SUPABASE_URL` | — | **Required**; Supabase project URL used by the Telegram login flow |
| `XBA_SUPABASE_SERVICE_ROLE_KEY` | — | **Required secret**; server-side device token validation |
| `XBA_SUPABASE_ANON_KEY` | — | **Required**; public key served to the login UI |
| `XBA_SESSION_TTL_HOURS` | `168` | Application session lifetime |
| `XBA_LOGIN_RATE_LIMIT_PER_MIN` | `10` | Per-IP login exchange limit |

### Managed browser sessions

XBA launches one headless Chrome or Chromium process per session. The
Chromiumoxide 0.9.1 runtime discovers the browser executable on `PATH`; CI
checks the selected binary with `google-chrome --version` before running the
real-browser tests. Do not run the production service as root or disable the
Chromium sandbox.

Profiles are stored under `browser-profiles/<user_id>/<session_id>` beside the
configured SQLite database. They contain cookies and web storage, are
restricted to the service account on Unix, and are not encrypted by XBA.
Protect this directory like other credential-bearing data, include it in
backups only when appropriate, and remove it when a browser session is
destroyed. Do not expose the browser's CDP endpoint to clients.

`XBA_MAX_BROWSER_SESSIONS` is a process-wide limit, not a per-user quota. The
default of four is configurable; choose a lower value for hosts with limited
memory. In the measured environment, Chrome 158.0.8127.107's main browser
process used about 181348 KiB RSS in one sandbox-enabled sample. That
measurement excludes renderer subprocesses and is not a total per-session
memory estimate.
The CDP close request and child-process wait each have a 10-second bound. If
either deadline expires, XBA kills and reaps the browser process.
Browser launch, including the DevTools WebSocket connection, has a 30-second
total deadline; Chromiumoxide's own launch timeout alone does not cover that
connection step.

Managed sessions are headless and XBA does not yet provide a browser viewer
for login, MFA, or CAPTCHA. A follow-up should use an authenticated XBA-owned
frame-and-input relay while keeping the raw CDP WebSocket private.

Recovery after SIGKILL or host failure is not guaranteed: XBA reconciles stale
database states but does not persist child PIDs or discover orphaned Chrome
processes. Use a process supervisor that cleans up service children, and verify
no orphan is holding a profile before restarting a session after an ungraceful
shutdown.

### Login rate limiting behind a reverse proxy

`POST /auth/session` keys its in-memory login limit on the TCP peer address
Axum sees (`ConnectInfo`). When TLS is terminated by a reverse proxy, that peer
is the proxy, so every client shares one bucket and
`XBA_LOGIN_RATE_LIMIT_PER_MIN` becomes a site-wide limit. XBA does not trust
`X-Forwarded-For` for this key because no trusted-proxy allowlist is
configured. Either give Axum the client address directly (terminate TLS in
Axum, or use a proxy protocol integration that preserves it) or accept the
site-wide limit for the proxy deployment; the Supabase `login-start` cap is
still per client IP and remains the outer layer.

### Telegram authentication setup

1. Create a Telegram bot with BotFather and note its username and bot token.
2. Link the Supabase project, apply the schema and deploy the functions:

   ```sh
   supabase link --project-ref <project-ref>
   supabase db push
   supabase secrets set TELEGRAM_BOT_TOKEN="$TELEGRAM_BOT_TOKEN" TELEGRAM_BOT_USERNAME="$TELEGRAM_BOT_USERNAME" TELEGRAM_WEBHOOK_SECRET="$TELEGRAM_WEBHOOK_SECRET"
   supabase functions deploy login-start
   supabase functions deploy login-poll
   supabase functions deploy telegram-webhook
   ```

3. Configure Telegram's webhook for the deployed function and use the same secret as `TELEGRAM_WEBHOOK_SECRET`:

   ```sh
   curl --fail-with-body --request POST "https://api.telegram.org/bot${TELEGRAM_BOT_TOKEN}/setWebhook" \
     --data-urlencode "url=https://${SUPABASE_PROJECT_REF}.supabase.co/functions/v1/telegram-webhook" \
     --data-urlencode "secret_token=${TELEGRAM_WEBHOOK_SECRET}"
   ```

   Seed the `allowed_users` table with the owner's numeric Telegram user ID; accounts outside that allowlist cannot sign in. Store the token and secret in a secure environment or secret manager rather than committing them or placing literal values in shell history.
4. Set `XBA_SUPABASE_URL`, `XBA_SUPABASE_SERVICE_ROLE_KEY`, and `XBA_SUPABASE_ANON_KEY` in the server environment. Keep the service role key and bot token out of source control and logs.
5. Build the UI with `cd frontend && npm run build`, then run the server with the required `XBA_*` settings. For local end-to-end login use a browser on the same machine at `http://localhost`; cookies are marked `Secure`, so use HTTPS when testing from other origins or browsers that reject Secure cookies on localhost.

## Persistence

SQLite via **rusqlite** with the `bundled` feature (PRD section 17.9: exactly
one database library). rusqlite was chosen over SQLx for its minimal footprint:
no build-time database setup, no compile-time query checking or offline cache
machinery, and synchronous calls are fine for a local SQLite file (PRD section
13: no unnecessary infrastructure).

The schema is created by simple, ordered migrations held as SQL strings in
`src/persistence.rs`. The applied count is tracked by `PRAGMA user_version`
(stored in the database header — no tracking table). Migrations are idempotent:
each runs in its own transaction with the version bump inside it, so an
interrupted run leaves either the old or the new version, never partial DDL,
and re-running against a fully migrated database is a no-op. The server opens
and migrates the database at `XBA_DB_PATH` during startup and fails fast on
error.

## Frontend (`frontend/`)

```sh
cd frontend
npm ci          # reproducible install from package-lock.json (what CI runs);
                # use `npm install` instead when adding dependencies
npm test        # vitest run (single pass, no watch)
npx tsc -b      # typecheck (also part of npm run build)
npm run build   # tsc -b && vite build -> dist/
npm run dev     # vite dev server with HMR (http://localhost:5173)
```

## Supabase functions (`supabase/functions/`)

```sh
cd supabase/functions
deno check --frozen login-start/index.ts login-poll/index.ts telegram-webhook/index.ts
deno check --frozen _shared/cors.ts _shared/auth_db.ts
deno test --allow-env
```

`deno check` type-checks the deployed entrypoints; `--frozen` refuses to update
`deno.lock`, so a dependency change must be committed alongside the code. CI runs
both commands.

## Repo layout

| Path | Responsibility | PRD section |
|---|---|---|
| `src/server.rs` | HTTP server: config, routing, auth surface, health | 4, 5, 11 |
| `src/persistence.rs` | SQLite schema and migrations | 10 |
| `src/browser.rs` | Managed browser sessions, isolation, CDP control | 5, 6 |
| `src/agent.rs` | Agent loop: planning, execution, verification, approvals | 6, 8 |
| `src/providers.rs` | AI provider abstraction, capabilities, credentials | 7 |
| `frontend/` | React + TypeScript + shadcn/ui web UI | 5, 9 |
| `xba_prd.md` | Product requirements document | all |

The module files are placeholders until their milestone lands (M1–M6; see the
[tracking issue](https://github.com/NzeNdiWamanyi/xba/issues/1)). The product
requirements are in `xba_prd.md`; its coding-agent constraints (section 17)
bind every change.
