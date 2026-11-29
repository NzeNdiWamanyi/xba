# XBA — X Browser Assistant

[![CI](https://github.com/NzeNdiWamanyi/xba/actions/workflows/ci.yml/badge.svg)](https://github.com/NzeNdiWamanyi/xba/actions/workflows/ci.yml)

XBA is a lightweight, general-purpose AI browser agent: the user chooses or
opens a browser session, gives the agent a task, and the agent handles browser
work within user permissions and safeguards. The "X" represents anything the
user needs assistance with in a browser.

- Product requirements: [`xba_prd.md`](./xba_prd.md)
- Build, test and run commands: [`docs/development.md`](./docs/development.md)
- Build order and milestones: [tracking issue #1](https://github.com/NzeNdiWamanyi/xba/issues/1)

**Stack:** Rust (Axum, tokio, SQLite) backend · React + TypeScript + shadcn/ui
frontend · provider-agnostic AI layer · real browser automation via CDP.
