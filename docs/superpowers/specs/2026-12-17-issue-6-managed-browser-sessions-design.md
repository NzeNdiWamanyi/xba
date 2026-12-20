# Issue #6: Managed Browser Session Lifecycle

**Date:** 2026-12-17

**Status:** Approved for implementation
**Issue:** [NzeNdiWamanyi/xba#6](https://github.com/NzeNdiWamanyi/xba/issues/6)

## Goal and constraints

Implement real server-managed browser sessions: create, list, inspect, start,
stop, and destroy isolated Chromium instances with persistent profiles. Every
session belongs to its authenticated user. The implementation stays within the
existing Rust, Axum, Tokio, and SQLite service.

The PRD also requires private browser-control endpoints, profile isolation,
capacity-based concurrency, honest reporting of browser-library limitations,
and an evaluation of the smallest viable interactive-viewing approach. This
issue will assess and document interactive viewing, but will not build a
streaming or remote-desktop stack. Chromium DevTools Protocol endpoints will
not be exposed to clients.

## Repository baseline

- `src/browser.rs` is currently a placeholder.
- `src/persistence.rs` already creates `browser_sessions` with an integer ID,
  owner ID, status, profile-storage reference, display name, and timestamps.
  The table has a foreign key to users with cascade deletion.
- `src/auth.rs` provides `AuthUser` and an existing browser-session listing
  query that filters by the authenticated user ID.
- `src/server.rs` configures `XBA_MAX_BROWSER_SESSIONS` with a default of four
  and applies authentication and CSRF middleware to the application routes.
- The merged main branch includes issue #5 authentication. No session
  lifecycle routes or running-browser manager exist yet.

## Chromiumoxide evaluation

The current latest listed Chromiumoxide release is 0.9.1, dated 2026-02-25.
Its documented API launches headless Chrome or Chromium, supports CDP control,
and exposes `BrowserConfig.user_data_dir` for a persistent profile directory.
The API example also requires continuously driving the asynchronous browser
handler.

Sources:

- [Chromiumoxide 0.9.1 API documentation](https://docs.rs/chromiumoxide/0.9.1/chromiumoxide/browser/struct.BrowserConfig.html)
- [Chromiumoxide repository and usage documentation](https://github.com/mattsse/chromiumoxide)
- [Chromiumoxide release history](https://github.com/mattsse/chromiumoxide/releases)

Two current upstream limitations are relevant:

- [Issue #347](https://github.com/mattsse/chromiumoxide/issues/347), opened
  2026-12-12, reports that `Page::goto` can hang after a same-document
  navigation. The report reproduces this with Chromiumoxide 0.9.1 and Chrome
  156. The issue is about navigation handling rather than process launch, but
  it is a material reliability caveat for later browser-control work.
- [Issue #346](https://github.com/mattsse/chromiumoxide/issues/346), opened
  2026-12-10, reports authentication-challenge handling that can race custom
  handlers and can send credentials set with `Page::authenticate` to a
  website's challenge. XBA will not configure proxy credentials or log browser
  credentials as part of this session-lifecycle milestone.

The implementation was exercised with Google Chrome 158.0.8127.107 on Linux
with Chromium's sandbox enabled. One real-browser runtime test measured a
6.73-second launch and a 10.47-second close. Chromiumoxide's `Browser.close`
returned, but the child did not exit within the 10-second wait bound, so XBA
used `Browser::kill` and reaped it. The observed main browser process RSS was
181348 KiB; this excludes renderer and other Chrome subprocesses and is not a
total per-session memory figure. These are single-run environment measurements,
not a deployment benchmark or a capacity recommendation. Operators must size
`XBA_MAX_BROWSER_SESSIONS` for their host. Do not claim broad navigation or
authentication reliability from lifecycle tests.

**Decision:** Use Chromiumoxide 0.9.1 for this milestone, subject to passing
real-browser lifecycle tests. Its launch API and persistent profile support fit
the required work without implementing CDP. Keep all Chromiumoxide operations
behind the concrete session manager so a future library change does not
rewrite the HTTP API or persistence layer.

Alternatives considered:

| Approach | Benefits | Costs and decision |
| --- | --- | --- |
| Chromiumoxide-managed launch, one Chromium process per session | Existing async Rust API, managed launch, persistent profile path, typed CDP | Recommended. Must drive and supervise each handler and document upstream caveats. |
| Spawn Chromium directly and implement CDP transport in XBA | Full process and protocol control | Duplicates CDP transport and lifecycle work; not justified for this milestone. |
| Add a separate XBA worker process per browser | Stronger failure isolation between browser handlers | Adds IPC, supervision, and operational complexity to a single-service product. Defer unless real tests show the in-process manager is insufficient. |

## Architecture

### Session manager

Implement the lifecycle in `src/browser.rs` as a concrete
`BrowserSessionManager`. Add a shared manager handle to `AppState` in
`src/auth.rs`, wire route handlers in `src/server.rs`, and add focused
owner-scoped persistence operations in `src/persistence.rs`.

The manager owns:

- A registry of live Chromiumoxide browser handles and their handler tasks,
  keyed by the database session ID.
- A Tokio semaphore configured from `XBA_MAX_BROWSER_SESSIONS`. A permit is
  held for the lifetime of each running browser, making the limit global to
  this server process and preventing concurrent starts from exceeding it.
- The shared database handle and the server-controlled profile root.

Reserve and persist lifecycle transitions before awaiting browser startup or
shutdown. Do not hold a database mutex while launching or stopping a process.
The manager must prevent concurrent start and stop requests from creating
duplicate processes for the same session.

Validate that `XBA_MAX_BROWSER_SESSIONS` is greater than zero at startup. A
full semaphore returns a capacity error without changing the session state.

### Persistence and profiles

Use the existing `browser_sessions` schema unless implementation discovers a
required field that cannot be represented safely. Do not store browser
cookies, credentials, CDP endpoints, or raw profile contents in SQLite.

Derive a server-controlled profile root from the directory containing the
configured SQLite database, under `browser-profiles/`. Construct each path
from the authenticated owner ID and session ID. Store only the relative
profile reference in `profile_storage_reference`; never accept a filesystem
path from the API. Reuse the same path after a service restart so Chromium can
reuse the persisted profile.

Profile files contain sensitive cookies and web storage even though the
database contains only a reference. Restrict filesystem access to the service
account, do not log profile contents, and remove the profile when its session
is destroyed. The files are not encrypted by this design; this limitation
must be documented.

### HTTP API and ownership

Add the issue's routes:

- `POST /sessions`
- `GET /sessions`
- `GET /sessions/:id`
- `POST /sessions/:id/start`
- `POST /sessions/:id/stop`
- `DELETE /sessions/:id`

Keep the existing `GET /api/browser-sessions` route for the current frontend.
Lifecycle handlers use `AuthUser`. Every row read or mutation filters by both
session ID and authenticated user ID. Return the same not-found response for
an absent session and a session owned by someone else. Return only public
session metadata; do not expose the profile reference, browser process
details, or a CDP address. Existing CSRF middleware protects state-changing
routes.

Create a session in the stopped state. Allow a caller-provided display name
and provide a stable default when omitted. Session IDs remain the existing
SQLite integer IDs. Use clear conflict and capacity errors for invalid
transitions and full capacity; do not silently start, stop, or destroy a
session owned by another user.

### Lifecycle and recovery

Represent persisted lifecycle states as `stopped`, `starting`, `running`,
`stopping`, `failed`, and `crashed`.

1. **Create:** Insert an owner-scoped row in `stopped`.
2. **Start:** Verify ownership and state, reserve a capacity permit, construct
   the profile path, persist its relative reference, launch headless Chromium
   through Chromiumoxide, and drive its handler task. Persist `running` only
   after successful startup. On failure, persist `failed`, release the permit,
   and return a safe error. Starting an already running session is idempotent;
   starting or stopping transitional sessions returns a conflict.
3. **Monitor:** If the browser handler or process ends unexpectedly, mark the
   row `crashed` and release its permit. Do not expose raw process output in
   the API or logs.
4. **Stop:** Request a graceful close, wait with a bound, and terminate the
   process if graceful shutdown fails. Persist `stopped` and release the
   permit. Repeated stop requests on an already stopped session should be
   safe. Do not classify an expected exit during stop as a crash.
5. **Destroy:** Stop first, remove the profile directory only after validating
   it is beneath the server-controlled root, then delete the owner-scoped row.
   If profile cleanup fails, retain the stopped row and report the failure.
6. **Restart and shutdown:** Gracefully stop managed browsers during normal
   service shutdown. On startup, reconcile persisted transitional or running
   rows as recoverable failures because browser processes are not restored by
   the database. Keep profile directories so a subsequent start can reuse
   them.

The process manager owns the lifecycle; API handlers must not spawn or kill
Chromium directly. Bound the complete launch, including CDP connection, to
30 seconds. Bound the CDP close request and child-process wait to 10 seconds
each, then kill and reap the child if needed. Use typed internal errors for
launch, handler, shutdown, and filesystem failures. Never include cookies,
tokens, credentials, or profile data in error messages.

The shutdown guarantee is graceful termination and persisted-state recovery.
After SIGKILL, power loss, or another ungraceful host failure, XBA does not
persist Chromium process IDs or discover orphan processes; startup marks stale
rows failed but an orphan may still hold a profile lock. Operators must use a
process supervisor that cleans up child processes or verify the host is clean
before restarting an affected profile. Durable orphan discovery is a separate
hardening task.

## Interactive viewing boundary

Chromiumoxide supplies CDP control, not a ready-made interactive browser
viewer. The sessions in this milestone are headless; users cannot view a page
or complete login, MFA, or CAPTCHA in the browser through XBA yet.

The smallest supportable follow-up is an XBA-owned, authenticated viewer relay
that streams browser frames and sends only the required input events for the
authorized user/session. Keep the CDP endpoint on the server side and never
proxy its raw WebSocket to a client. This relay is not part of issue #6; it
needs a separate design for frame transport, access lifetime, and viewer
authorization. Do not add a custom remote-desktop stack unless that smaller
relay is proven insufficient.

## Verification plan

Use real Chrome for acceptance tests; do not report a mock browser as
completed functionality.

- Exercise create, start, stop, restart, and destroy through the session
  manager and HTTP routes.
- Prove profiles persist across manager or service restart and remain isolated
  across users and sessions, including cookies or storage written by one
  session not appearing in another.
- Prove unauthenticated requests fail, every operation is owner-scoped, and
  state-changing routes require valid CSRF headers.
- Prove the configured running-session limit is enforced under overlapping
  start requests.
- Exercise missing-browser, launch-failure, unexpected-exit, stop-timeout,
  and profile-cleanup errors without leaking internal details.
- Measure startup and shutdown behavior and per-session resource use on the
  recorded Chrome version and environment. Record exact conditions rather
  than asserting a universal performance guarantee.
- Include the Chromiumoxide decision, source links, tested version, observed
  results, and known limitations in the PR description and relevant project
  documentation.
- Ensure CI installs or selects a known Chrome binary before running the real
  browser tests; the current Rust job does not explicitly set up a browser.

This maps to the issue's done criteria: real lifecycle, profile persistence
and isolation, authenticated ownership, concurrent capacity, and an honest
Chromiumoxide evaluation. Any limitation that prevents a criterion from
passing must be reported rather than marked complete.
