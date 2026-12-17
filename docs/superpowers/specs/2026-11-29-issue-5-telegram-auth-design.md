# Design: Phase 4 — Authentication via Telegram + Supabase (issue #5)

Date: 2026-11-29
Status: approved direction, pending implementation plan
Owner decisions recorded in brainstorming on 2026-11-29 (all GitHub/Git identity: YodHeVauHe).

## Intent and why

Issue #5 (Phase 4, milestone M1) calls for minimal session-based authentication
protecting every user-owned route. During brainstorming the owner decided to
replace the issue's original email/password + argon2 scope with **Telegram as
the identity provider**, using the same proven pattern as the owner's
BacktestEngine project: a bot-code login flow served by Supabase edge
functions, adapted to XBA's web (non-desktop) shape.

- **Supabase is identity only.** XBA's own data stays in SQLite (PRD section 13
  — "no separate DB server" — remains true for application data). No app tables
  move to Supabase.
- **No passwords anywhere.** Registration is replaced by the Telegram handshake:
  a user exists the first time an allowlisted Telegram account approves a login
  request. Issue #5's argon2/register tasks are superseded by this decision; the
  PR body will state the deviation and the issue gets a comment linking the PR.
- The PR title follows the issue's verification contract:
  `Phase 4: Authentication (issue #5)`, branch `issue-5-authentication` (cut).

## Goals

1. Telegram bot-code login: UI shows a deep link to XBA's own bot; user sends
   `/start <request_id>`; webhook approves; UI polls and receives a device
   token.
2. Axum validates the device token against Supabase, upserts the Telegram user
   into SQLite, and issues an opaque session cookie (HttpOnly, Secure,
   SameSite=Lax) backed by a SQLite session store with expiry.
3. CSRF protection on state-changing routes.
4. Rate limiting for login at both layers (Supabase per-IP pending cap; Axum
   in-memory per-IP fixed window on the session endpoint).
5. Auth middleware: user-owned routes require a valid session; resource routes
   scope queries by `user_id` (ownership).
6. Minimal login view + signed-in state in the React frontend.
7. Tests cover: login/logout/expiry, CSRF rejection, login rate limiting,
   cross-user authorization denial, unauthenticated rejection.
8. UI sign-in flow works end to end against the real server (see Verification).

## Non-goals

- Passwords, argon2, email registration (superseded by owner decision).
- Billing/subscription logic from BacktestEngine (not ported).
- Task/browser-session product features (M2+ phases; this issue only adds the
  ownership proving-ground route below).
- HTTPS termination (deployment environment provides it; cookie is always set
  `Secure`).
- Multi-device management UI (one active device per user, as BacktestEngine).
- Rewriting the PRD beyond the one-line tech-stack amendment and auth route
  notes.

## Anti-goals (failure even if it works)

- Any secret (bot token, service role key, session/device tokens) in logs, repo
  files, or error messages. `Config` Debug stays redacted; new secrets follow
  the `XBA_SECRET_KEY` pattern.
- Open signup: accounts are created only for Telegram IDs present in the
  `allowed_users` gate.
- Privacy leaks through Supabase: login flow stores Telegram user id/username
  and token hashes only — never page content, task data, or app data.

## Constraints

- Rust/Axum single service; SQLite via rusqlite single mutex-guarded
  connection (`persistence::Db`); migrations are append-only (001 is frozen;
  this work adds 002).
- Same-origin SPA served by Axum (`ServeDir` fallback) — cookies need no CORS
  story.
- Config discipline: required `XBA_*` vars fail fast at startup with named
  variables; secrets never echoed (existing `config_from_pairs` idiom).
- Frontend: React + TypeScript + Vite + shadcn/ui already scaffolded; vitest +
  testing-library for component tests; no router added in this phase.
- Supabase CLI 2.115.0 installed and logged in; project created under the
  owner's org; `supabase/.temp` link state gitignored.
- Commits authored as `YodHeVauHe <mugharold@gmail.com>` (never the repo
  default identity); commit messages follow the repo's
  subject + `Changes:` + `Verification:` standard.

## Approaches considered

### A. BacktestEngine shape: Supabase edge functions + token handoff (CHOSEN)

Port `login-start`, `login-poll`, `telegram-webhook`, `device-revoke` (minus
billing) into XBA's `supabase/` directory and deploy to a dedicated Supabase
project. The React login view calls the edge functions directly (URL + anon key
served by Axum), polls for approval, then POSTs the device token to Axum's
`POST /auth/session`, which validates it against Supabase and sets the session
cookie.

- Matches the owner's reference implementation exactly; proven code to adapt.
- Telegram's webhook targets Supabase, so local development works without
  exposing the developer's machine.
- Cost: one token-for-cookie handoff step; frontend needs Supabase URL + anon
  key (served from the backend, see Frontend).

### B. Axum-centric proxy (rejected)

Axum would own `/auth/telegram/start` + `/auth/telegram/poll` against Supabase
tables with a service key, and Telegram's webhook would hit Axum directly.

- Single origin, no handoff — but deviates from the proven pattern and makes
  local end-to-end testing hard (webhook needs a public URL; dev requires a
  tunnel or relay).
- Owner chose A ("like the backtest engine").

## The decided how

### Supabase project (identity side)

- New dedicated Supabase project (e.g. `xba-auth`) created with the CLI under
  the owner's org; repo gets a committed `supabase/` directory (init, config,
  migrations, functions) mirroring BacktestEngine's layout, with
  `supabase/.temp/` gitignored.
- Schema migration (adapted from BacktestEngine, billing-free):
  - `allowed_users(telegram_user_id bigint pk, telegram_username text default
    '', added_at timestamptz default now())` — the access gate. No open
    signup: the webhook only approves users in this table.
  - `login_requests(request_id uuid pk, ip_hash text default '',
    telegram_user_id bigint, telegram_username text default '', status text
    check in ('pending','approved','denied'), created_at, expires_at default
    now() + interval '10 minutes')` — 10-minute TTL, max 5 pending per IP
    hash.
  - `devices(device_token_hash text pk, telegram_user_id bigint,
    telegram_username text default '', created_at, last_seen_at, revoked
    boolean default false)` — multiple concurrent devices allowed (XBA is a
    web app, not a one-client desktop app; BacktestEngine's one-device dedupe
    is deliberately NOT ported). `last_seen_at` is touched on validation.
  - RLS enabled on all three; no public policies — reachable only by edge
    functions with the service role, and by Axum with the service key.
- Edge functions ported (Deno): `telegram-webhook` (validates webhook secret,
  parses `/start <request_id>`, checks `allowed_users`, approves/denies,
  replies via Bot API), `login-start` (creates request, returns deep link,
  rate-limits by hashed IP), `login-poll` (returns pending/denied/expired, on
  approval mints device token once and deletes request). `device-revoke` is
  not ported: the web client never holds the raw device token after the
  cookie exchange, so revocation happens server-side from Axum (below).
  Function secrets: `TELEGRAM_BOT_TOKEN`, `TELEGRAM_BOT_USERNAME`,
  `TELEGRAM_WEBHOOK_SECRET` set via `supabase secrets set` (never committed).
- Allowlist note (from builder review): BacktestEngine's webhook never
  actually calls its `isAllowed` helper — the gate must be written fresh for
  XBA (webhook checks `allowed_users` before approving) and its deny path is
  tested, not assumed "ported".
- Telegram side: owner creates a dedicated bot via BotFather;
  `setWebhook` points at `https://<project-ref>.supabase.co/functions/v1/telegram-webhook`
  with the shared secret.

### Axum side (sessions, controls)

- **Config additions** (same fail-fast/redaction discipline as existing):
  `XBA_SUPABASE_URL` (required), `XBA_SUPABASE_SERVICE_ROLE_KEY` (required,
  redacted in Debug and errors), `XBA_SUPABASE_ANON_KEY` (required; served to
  the frontend), `XBA_SESSION_TTL_HOURS` (default 168), `XBA_LOGIN_RATE_LIMIT_PER_MIN`
  (default 10).
- **Device token validation**: sha256 the presented token, query
  `devices` via Supabase REST (PostgREST, service key):
  `device_token_hash=eq.<hash>&revoked=eq.false`; touch `last_seen_at`.
  No `device-validate` function needed — Axum owns validation.
- **SQLite migration 002** (append-only):
  - `users`: add `telegram_user_id INTEGER UNIQUE`, `telegram_username TEXT`;
    `email` becomes nullable (Telegram identities have no email;
    `password_hash` stays, unused).
  - `sessions(id TEXT PK` — sha256 hex of the session token, `user_id INTEGER
    NOT NULL REFERENCES users(id) ON DELETE CASCADE`, `device_token_hash TEXT`
    — sha256 hex of the device that created the session (hash only, never the
    raw token), `created_at TEXT NOT NULL DEFAULT now-iso8601`,
    `expires_at TEXT NOT NULL)`; index on `user_id`, index on `expires_at`.
- **Routes**:
  - `GET /api/auth/config` — public; returns `{supabase_url, anon_key}` for
    the login view (mirrors BacktestEngine's desktop `auth_config`).
  - `POST /auth/session` — body `{device_token}`; validates against Supabase;
    upserts user keyed by `telegram_user_id`; creates a 32-byte random token,
    stores its sha256 in `sessions`; responds `Set-Cookie: xba_session=<token>;
    HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=<ttl>` and
    `Set-Cookie: xba_csrf=<random>; Secure; SameSite=Lax; Path=/` (not
    HttpOnly — the double-submit token the JS must read). CSRF-exempt by
    design: possession of a fresh device token is the proof; attackers cannot
    obtain one cross-site.
  - `GET /api/me` — requires session; `{telegram_username}` or 401.
  - `DELETE /auth/session` — requires session + CSRF header; deletes the
    session row, expires both cookies, and best-effort revokes the device
    directly via Supabase REST with the service key: `PATCH /rest/v1/
    devices?device_token_hash=eq.<hash>` set `revoked=true`. Best-effort:
    logout succeeds even if Supabase is unreachable.
  - **Session/device posture** (builder-review decision): sessions are
    independent of device state — a second login neither invalidates the
    first browser's session nor requires dedupe; each session dies by
    expiry, logout, or user-row deletion. This matches the web shape (two
    browsers, two live sessions) and keeps revocation scoped to logout.
  - `GET /api/browser-sessions` — requires session; rows from
    `browser_sessions` filtered by `user_id` (empty in M1). This is the
    ownership proving ground for the cross-user denial test and the seed of
    PRD's `GET /sessions` (M2 grows it).
- **Auth middleware/extractor**: reads `xba_session`, looks up the session row
  (`expires_at > now`), attaches `AuthUser { user_id, telegram_username }`;
  missing/invalid/expired → 401 (and lazy-delete expired rows on lookup).
- **CSRF**: all state-changing routes (POST/PATCH/DELETE) except
  `POST /auth/session` require header `X-CSRF-Token` equal to the `xba_csrf`
  cookie; mismatch/missing → 403.
- **Rate limiting**: in-memory fixed window keyed by client IP on
  `POST /auth/session`; over limit → 429 with `Retry-After`. (No new
  dependency; hand-rolled, mutex-guarded, testable.) Supabase's `login-start`
  cap (5 pending per hashed IP) is the outer layer.
- **Logging**: 401/403/429 at debug level, no token values ever logged.

### Frontend (minimal)

- App state machine: `checking → unauthenticated → pending-login →
  authenticated` (local state only; no router).
- Login card (shadcn): on mount `GET /api/auth/config`; "Sign in with
  Telegram" → `POST <supabase>/functions/v1/login-start` → render the deep
  link as a button (`https://t.me/<bot>?start=<request_id>`, opens in new
  tab) → poll `login-poll` every 2s, max 30 attempts (expired → back to
  login card with a message) → on `approved` → `POST /auth/session
  {device_token}` → `GET /api/me` → authenticated view.
- Authenticated view: header with Telegram username + "Sign out" (DELETE
  `/auth/session` with `X-CSRF-Token` read from the `xba_csrf` cookie), main
  area shows the placeholder app shell.
- Vitest + testing-library: mocked fetch covering login success, denied,
  expired, sign-out.

### PRD amendment (one commit, minimal)

- Section 5 auth row: "Telegram identity via Supabase bot-code login; Axum
  session cookies" replacing "Minimal secure session-based auth / no
  unnecessary auth framework".
- Section 11 API surface: add the four auth routes and `GET /sessions`
  (already listed) note that it is user-owned.

## Verification

- **Automated (CI-relevant)**: `cargo test` covers session issue/validate/
  expiry/logout, CSRF rejection, rate limit 429, unauthenticated 401,
  cross-user denial on `/api/browser-sessions`, config fail-fast + redaction;
  device-token validation against Supabase is tested against a local stub
  HTTP server (no live Supabase in unit tests). Frontend: `npm test` (vitest).
- **End to end (owner in the loop)**: with the linked Supabase project,
  deployed functions, bot webhook live and the owner's Telegram ID seeded in
  `allowed_users`: sign in from the built UI served by the real Axum server,
  tap the bot approval in Telegram, land authenticated; sign out. Browser
  note: verification runs on `http://localhost` in Chrome or Firefox — both
  accept `Secure` cookies on localhost; Safari does not, and LAN-IP origins
  reject them in every browser, so e2e is documented for localhost only. The
  builder verifies every step up to the Telegram tap with curl/browser
  evidence; the final approval tap is the owner's (Telegram is a human
  channel).
- **PR verification contract** (reproduced from issue #5's Done-when list, so
  it binds without leaving this repo): the PR body lists the commands run and
  their real output for (1) tests covering login/logout/expiry, CSRF
  rejection, login rate limiting, and cross-user authorization denial;
  (2) unauthenticated access to a user-owned route being rejected; (3) the
  UI sign-in flow working end to end against the real server — and explicitly
  maps the issue's superseded argon2/register checkboxes to the owner's
  Telegram decision recorded in this design.

## One-time setup checklist (owner + builder, documented in docs/development.md)

Ownership of steps 2–5 (builder-run vs owner-run, and what credentials the
builder receives) is decided by the owner at setup time; the plan sequences
them after all code-side work so nothing blocks on them.

1. Owner creates the bot with BotFather and shares the **bot username** (not
   the token) for deep-link verification; owner sets the token, bot username
   and a generated webhook secret as Supabase secrets (commands documented;
   values never pasted into chat or files).
2. `supabase projects create` (or dashboard) → `supabase link` in-repo →
   `supabase db push` → `supabase functions deploy`.
3. `setWebhook` against the new project's `telegram-webhook` URL with the
   secret.
4. Seed `allowed_users` with the owner's numeric Telegram ID (documented SQL
   via CLI or dashboard; the builder cannot discover this ID).
5. Export `XBA_SUPABASE_URL`, `XBA_SUPABASE_SERVICE_ROLE_KEY`,
   `XBA_SUPABASE_ANON_KEY` for the local server. Note: a paused free-tier
   project silently breaks login — unpause before e2e.

## Left to the builder

- Exact crate choices for randomness, sha256, HTTP client to Supabase (PRD
  stack lists Reqwest), and cookie handling (hand-set headers vs a small
  cookie crate).
- Test-stub shape for the Supabase REST endpoints.
- How much of BacktestEngine's Deno test suite ports cleanly; port what runs
  under `deno test`, don't force the rest.
- UI polish details (copy, spacing) within the shadcn idiom.
