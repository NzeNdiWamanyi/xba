# Phase 1: Repository Scaffold and CI — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stand up the XBA repo layout — Rust crate, React frontend, docs, CI — so every later phase lands on a green pipeline.

**Architecture:** One Rust binary+lib crate `xba` with empty module placeholders for the PRD subsystems, a Vite + React + TypeScript frontend with shadcn/ui and one smoke test, and a GitHub Actions workflow running the exact commands documented in `docs/development.md`.

**Tech Stack:** Rust 1.95.0 (pinned), Axum-ready (no server code yet), Vite + React 19 + TypeScript + shadcn/ui (Tailwind v4), Vitest, GitHub Actions.

**Spec:** [xba_prd.md](../../../xba_prd.md) (section 5 stack, section 14, milestone M1) and [issue #2](https://github.com/NzeNdiWamanyi/xba/issues/2).

## Global Constraints

- Rust is the only backend language; no Python backend runtime (PRD section 17.4).
- Single crate `xba`; no microservices (PRD section 17.5).
- No dependencies without a specific requirement (PRD section 17.8).
- Frontend is React + TypeScript + shadcn/ui, built with Vite (PRD section 5).
- Rust pinned by `rust-toolchain.toml` to exactly `1.95.0`; Node pinned to major 22 in CI and `package.json` `engines`.
- Package manager: npm (no yarn/pnpm).
- Commit messages follow subject + `Changes:` + `Verification:`; never vague; no co-author trailers; author is the repo-local identity `NzeNdiWamanyi <356921008+NzeNdiWamanyi@users.noreply.github.com>`.
- Commits happen on branch `issue-2-repo-scaffold-ci`, never on `main`.

## Review Focus

- **Fresh-machine setup:** a clean clone must build with only the documented commands — CI runs exactly the commands `docs/development.md` lists, so a doc/CI mismatch breaks CI (pinned by Task 3's docs step listing identical commands).
- **Node version drift:** a wrong Node major should fail fast, not produce broken builds later — pinned by `engines` in `package.json` + `setup-node` major-22 pin in CI (Task 2/3).
- **Rust toolchain drift:** builds must use the pinned toolchain everywhere — `rust-toolchain.toml` governs rustup locally and in CI (Task 1/3).
- **Watch-mode tests in CI:** vitest must run once and exit, not hang — `"test": "vitest run"` (Task 2).
- **Accidental `main` commits:** all work stays on the issue branch — each task commits on `issue-2-repo-scaffold-ci` (every task).

---

### Task 1: Rust crate scaffold with placeholder modules

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `src/lib.rs`, `src/main.rs`, `src/server.rs`, `src/persistence.rs`, `src/browser.rs`, `src/agent.rs`, `src/providers.rs`, `.gitignore`

**Interfaces:**
- Consumes: nothing (first task).
- Produces: crate `xba` v0.1.0 with `pub const VERSION: &str` (equals the crate version); public modules `server`, `persistence`, `browser`, `agent`, `providers`. Later tasks and CI rely on `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` passing at repo root.

- [ ] **Step 1: Write the failing test** — in `src/lib.rs`:

```rust
#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_cargo_manifest() {
        assert_eq!(super::VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(super::VERSION, "0.1.0");
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test`
Expected: FAIL — crate/lib.rs does not exist yet (or `VERSION` undefined).

- [ ] **Step 3: Implement the scaffold**

`Cargo.toml`:

```toml
[package]
name = "xba"
version = "0.1.0"
edition = "2021"

[dependencies]
```

`rust-toolchain.toml`:

```toml
[toolchain]
channel = "1.95.0"
```

`src/lib.rs` with `pub const VERSION: &str = env!("CARGO_PKG_VERSION");` and one-line `pub mod` declarations for `server`, `persistence`, `browser`, `agent`, `providers`; each module file starts as an empty placeholder with a doc comment naming its PRD responsibility. `src/main.rs` is a minimal binary printing `XBA {}` with `VERSION`. `.gitignore` covers `/target`, `node_modules`, `dist`, editor junk.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test && cargo fmt --check && cargo clippy -D warnings`
Expected: PASS, clean.

- [ ] **Step 5: Commit** (subject: `feat: Rust crate scaffold with pinned toolchain (#2)`)

---

### Task 2: Frontend scaffold with render smoke test

**Files:**
- Create: `frontend/` (Vite react-ts template), `frontend/src/App.tsx`, `frontend/src/App.test.tsx`, `frontend/package.json` engines field
- Modify: `frontend/package.json` (add vitest, @testing-library/react, @testing-library/jest-dom, jsdom, `"test": "vitest run"`)

**Interfaces:**
- Consumes: nothing from Task 1 (independent tree).
- Produces: `frontend/` with npm scripts `dev`, `build`, `test`, `preview`; `npm test` runs once and exits; `App` renders the text `XBA`; `engines.node: ">=22 <23"`.

- [ ] **Step 1: Scaffold the Vite app**

Run: `npm create vite@latest frontend -- --template react-ts` then `cd frontend && npm install`
Expected: dev server deps installed, `npm run build` passes on the template.

- [ ] **Step 2: Add Tailwind v4 + shadcn/ui**

Install tailwind per shadcn's Vite guide, run `npx shadcn@latest init` (non-interactive defaults, base color neutral). No components added yet — later phases add what they need.

- [ ] **Step 3: Write the failing smoke test** — `frontend/src/App.test.tsx`:

```tsx
import { render, screen } from "@testing-library/react";
import App from "./App";

test("renders XBA shell", () => {
  render(<App />);
  expect(screen.getByText("XBA")).toBeInTheDocument();
});
```

- [ ] **Step 4: Run test to verify it fails**

Run: `npm test`
Expected: FAIL — template `App` does not render `XBA`.

- [ ] **Step 5: Implement the minimal shell** — `App.tsx` renders an empty shadcn-styled page whose heading text is exactly `XBA` (no routing, no dashboard — later phases).

- [ ] **Step 6: Run tests and builds to verify they pass**

Run: `npm test && npx tsc -b && npm run build`
Expected: PASS — smoke test green, typecheck clean, production build emitted.

- [ ] **Step 7: Commit** (subject: `feat: Vite + React + TypeScript + shadcn/ui frontend scaffold (#2)`)

---

### Task 3: CI workflow, development docs, README

**Files:**
- Create: `.github/workflows/ci.yml`, `docs/development.md`, `README.md`

**Interfaces:**
- Consumes: Task 1's cargo commands (`fmt --check`, `clippy -D warnings`, `test`) and Task 2's npm scripts (`test`, `build`) — CI runs exactly these; docs list exactly these.
- Produces: green CI on the PR; `docs/development.md` as the from-clean-clone setup path.

- [ ] **Step 1: Write the CI workflow**

One workflow, two jobs:
- `rust`: `ubuntu-latest`, checkout, `dtolnay/rust-toolchain@stable` (rustup honors `rust-toolchain.toml`), `Swatinem/rust-cache@v2`, then `cargo fmt --check --all`, `cargo clippy -D warnings`, `cargo test`.
- `frontend`: `ubuntu-latest`, checkout, `actions/setup-node@v4` with `node-version: 22` and `cache: npm` (`cache-dependency-path: frontend/package-lock.json`), then `npm ci`, `npm test`, `npx tsc -b`, `npm run build` — all with `working-directory: frontend`.

- [ ] **Step 2: Write `docs/development.md`**

Exact commands from a clean clone: prerequisites (rustup, Node 22, npm), `cargo test`, `cargo fmt --check`, `cargo clippy -D warnings`, frontend `npm install`/`npm test`/`npm run build`, and a short "repo layout" section naming the placeholder modules and their PRD sections. No step that CI does not also run.

- [ ] **Step 3: Write `README.md`** — one paragraph: what XBA is (from PRD section 18), pointer to the PRD, pointer to `docs/development.md`, build status badge for the CI workflow.

- [ ] **Step 4: Verify locally that every CI command passes**

Run: all commands from Steps 1–2 exactly as documented.
Expected: PASS everywhere; documented commands identical to CI commands.

- [ ] **Step 5: Commit** (subject: `feat: CI workflow, development docs and README (#2)`)

---

## Done-when mapping (issue #2)

- `cargo build --release` / `cargo test` pass locally and in CI → Task 1 Step 4, Task 3 Step 1.
- frontend `tsc` + `vite build` pass → Task 2 Step 6.
- CI green on the PR → verified when the PR opens (final workflow step, outside tasks).
- `docs/development.md` enables a fresh machine → Task 3 Step 2, Review Focus item 1.
