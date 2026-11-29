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

## Backend (Rust, repo root)

```sh
cargo test                 # unit tests
cargo fmt --check --all    # formatting check (rustfmt)
cargo build --release      # release build
cargo clippy -- -D warnings  # lints; note the `--` separator (required by
                           # current clippy versions)
cargo run                  # run the placeholder binary (prints XBA 0.1.0)
```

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
