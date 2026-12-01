# XBA — X Browser Assistant

**Product:** XBA (X Browser Assistant)  
**Meaning:** The “X” represents anything a user wants assistance with in a browser.  
**Deployment:** Server-hosted  
**Backend:** Rust  
**Frontend:** React + TypeScript + shadcn/ui  
**Browser automation:** Browser sessions, browser control and agent execution  
**AI:** Provider- and model-agnostic  
**Principles:** Functional, minimal, fast, efficient, no unnecessary infrastructure

## 1. Product definition

XBA is a general-purpose browser agent. A user opens or creates a browser session, navigates to a website or logs in, and delegates browser tasks to an AI agent.

XBA is not designed for a specific website or industry. The browser is its working environment. The agent should be able to observe the current page, interpret instructions, plan actions, operate the browser, recover from ordinary errors and verify task outcomes.

Users can choose a managed browser session or connect a supported browser session, subject to deployment, browser security and isolation constraints.

## 2. Product goals

- General-purpose browser task assistance.
- Persistent, isolated sessions for different users and tasks.
- User login directly in browser sessions, never by submitting passwords to the LLM.
- Natural-language task delegation.
- Browser observation, interaction, navigation, scrolling, typing, screenshots and verification.
- User approval for consequential or sensitive actions, with configurable policies.
- Support any compatible AI provider/model, including hosted, gated, open-weight and local models.
- Low resource usage and a modest server footprint.
- A useful MVP, not a demo or framework showcase.

## 3. Non-goals

- Website-specific API integrations as the primary interaction method.
- A sprawling automation platform or workflow designer.
- Multi-agent orchestration.
- Vector databases or RAG infrastructure by default.
- Redis, Kubernetes or microservices.
- A separate analytics platform.
- Persistent, unattended high-risk actions without user authorization.
- A complex extension ecosystem in the MVP.

## 4. Architecture

One deployable Rust application orchestrates:

1. User authentication and session management.
2. Browser session lifecycle and isolation.
3. Browser control and observation.
4. Agent task planning/execution.
5. AI provider/model configuration.
6. Task status, logs and approval requests.
7. SQLite persistence.
8. A minimal web UI.

### High-level flow

User → React/shadcn UI → Rust service → Agent/task controller → Browser controller → Browser session → Website

The agent controller calls the model only when reasoning is needed. Routine browser operations should be executed by the browser executor rather than repeatedly asking the LLM to decide every trivial step.

## 5. Technology stack

### Backend

| Component | Choice | Guidance |
|---|---|---|
| Language | Rust | All core application and server logic |
| Async runtime | Tokio | Use required features only |
| HTTP server | Axum | Small HTTP/API server |
| Browser protocol | CDP where supported | Browser control and observation |
| Browser library | Evaluate chromiumoxide first | Use only if it meets session, stability and performance requirements |
| Serialization | Serde | JSON |
| HTTP client | Reqwest | Provider calls |
| Database | SQLite | Persistent local database |
| Database library | rusqlite or SQLx SQLite | Select one, not both |
| Logging | tracing | Structured logs, avoid sensitive page content |
| Authentication | Telegram identity via Supabase bot-code login | Axum session cookies; no passwords |

### Frontend

- React
- TypeScript
- Vite
- shadcn/ui
- Minimal state management; use local/component state where sufficient.
- No separate frontend framework or elaborate dashboard.

### Browser

Evaluate both:

1. **Managed browser session:** XBA launches and manages an isolated browser profile on the server. This is the default and essential mode for server deployment.
2. **Connect/attach mode:** Attach to an explicitly supported browser endpoint where deployment and security allow it. Do not expose raw CDP ports publicly or permit arbitrary unauthenticated browser attachment.

Do not assume the user's desktop browser can be controlled by a remote server without a local bridge or explicit connection. Document limitations clearly.

For managed sessions, the user must be able to see/interact with the browser when needed, including login, MFA and CAPTCHA completion. Evaluate the smallest reliable way to expose the session for interactive use (browser streaming or an equivalent). Do not build a custom remote-desktop stack without proving it is necessary.

Browser profiles must be isolated by user/session. Browser cookies and credentials are sensitive. Do not send cookie contents, credentials or secret fields to the LLM.

## 6. Browser agent capabilities

### Observation

- Inspect visible page content and structure.
- Inspect relevant DOM/accessibility information.
- Observe current URL, title and page state.
- Screenshot on demand or when visual inspection is needed.
- Read only relevant page information rather than sending entire pages to the model.

### Actions

- Navigate.
- Click.
- Type and fill fields.
- Scroll.
- Select options.
- Keyboard interactions.
- Screenshots.
- Wait for specific page conditions.
- Upload/download handling, with safe user-controlled file access.
- Verify resulting page state.

Use semantic/DOM-based actions when reliable. Use visual/screenshot-based actions only when needed. Do not capture or transmit full screenshots after every action.

### Agent loop

1. Receive user instruction and current browser/session context.
2. Determine task goal and bounded plan.
3. Observe relevant browser state.
4. Select action or batch of deterministic actions.
5. Execute.
6. Observe and verify.
7. Recover, re-plan or ask the user when uncertain.
8. Report completion, partial completion or failure.

Use deterministic scripts for predictable sequences. Use model reasoning for ambiguous/unstructured decisions. Avoid an LLM call for every click.

## 7. AI provider and model system

The AI layer must be provider-agnostic. The initial supported provider list must not limit the user to those providers.

### Requirements

- Provider and model configuration through UI.
- Multiple configured providers.
- Select model per task or default.
- API key or credential configuration appropriate to each provider.
- Endpoint/base URL configuration where applicable.
- Support hosted/gated models and open-weight/local models.
- Support OpenAI-compatible endpoints.
- Support local inference servers.
- Provider-specific adapters for protocols/capabilities that cannot be handled through a compatibility interface.
- Clear handling of unsupported capabilities, timeouts, errors, rate limits and context limits.
- No hardcoded provider dependency in agent logic.
- Keep provider abstraction small; do not build a large AI framework.

### Examples to test, not a hardcoded limit

- OpenAI
- Anthropic
- Google Gemini
- OpenRouter
- Ollama
- vLLM
- LM Studio
- Other OpenAI-compatible APIs
- User-configured compatible endpoints

A provider integration must not be considered complete merely because its name appears in a selector. Test connection, model selection and actual task execution.

### Model capability handling

Track capabilities as needed (tool/function calling, structured output, context size, vision, etc.). Do not assume every model supports browser-agent requirements. When a selected model lacks a capability, report it and offer an appropriate fallback, rather than silently pretending it works.

## 8. Task and approval model

The user can issue tasks through a simple conversational interface.

### Approval policy

Require explicit confirmation for sensitive or consequential actions, such as:
- Purchases and payments.
- Sending messages or submitting public content.
- Account changes or irreversible operations.
- Sensitive file uploads or downloads.
- Deleting data.
- Actions with legal, financial or security implications.

Allow users to define task-level permissions within safe limits. Do not bypass website access controls, CAPTCHAs, MFA or other security measures. Pause and ask the user when intervention is needed.

### Task states

- Queued
- Running
- Awaiting user
- Completed
- Partially completed
- Failed
- Cancelled

The user must be able to cancel a running task.

## 9. UI

Keep the interface compact.

### Main interface

- Session list.
- Create session.
- Browser/session view.
- Task input/chat.
- Agent status and current task.
- Approval prompt.
- Task result and history.

### Session controls

- Start session.
- Stop session.
- Reconnect where possible.
- Rename.
- Delete session and profile.
- Interact with browser to log in or handle MFA/CAPTCHA.
- See current browser state where supported.

### Task controls

- Submit instruction.
- Stop/cancel.
- Approve/deny sensitive action.
- View short execution status.
- See final result and errors.
- Review relevant action history.

Avoid charts, elaborate settings pages, decorative cards, marketing pages and workflow builders in the MVP.

## 10. Persistence (SQLite)

Keep schema small and use migrations.

### users
- id
- email/username
- password_hash or identity reference
- created_at

### browser_sessions
- id
- user_id
- status
- profile_storage_reference (not raw secrets in DB)
- display_name
- created_at
- updated_at

### tasks
- id
- user_id
- browser_session_id
- instruction
- status
- plan/result (bounded)
- error
- created_at
- updated_at

### task_events
- id
- task_id
- event_type
- short summary
- timestamp

### providers
- id
- user_id
- provider_type
- display_name
- endpoint/configuration
- credential reference (secure storage)
- created_at

### models
- id
- provider_id
- model_identifier
- capability configuration (only fields needed)
- enabled

Keep credentials out of plain-text logs and model context. If encrypted storage is used, protect keys separately from database backups.

## 11. API surface

Implement only routes the UI requires. Exact routes may change during implementation.

- `GET /` — UI
- `GET /api/auth/config` — public Supabase URL and anonymous key for Telegram login
- `POST /auth/session` — exchange an approved device token for a session cookie
- `DELETE /auth/session` — end the caller's session and clear cookies
- `GET /api/me` — current Telegram identity
- `GET /api/browser-sessions` — current user's browser sessions
- `POST /sessions` — create managed session
- `GET /sessions` — list sessions
- `GET /sessions/:id` — session status
- `POST /sessions/:id/start`
- `POST /sessions/:id/stop`
- `DELETE /sessions/:id`
- `POST /tasks` — create task
- `GET /tasks/:id` — task status/result
- `POST /tasks/:id/cancel`
- `POST /tasks/:id/approve`
- `POST /tasks/:id/deny`
- `GET /tasks` — task history
- `GET /providers` — configured providers
- `POST /providers` — configure provider
- `PATCH /providers/:id`
- `DELETE /providers/:id`
- `GET /providers/:id/models` — configured/available models, where provider supports retrieval
- `GET /health` — health check

Authenticate and authorize every user-owned route. Do not expose browser-control endpoints directly to unauthenticated clients.

## 12. Security and isolation

- HTTPS in deployment.
- Secure, HttpOnly, SameSite cookies for application authentication.
- CSRF protection on state-changing operations.
- Rate limiting for login and task creation.
- Strict per-user browser-session isolation.
- Browser profile isolation.
- Protect browser control/CDP endpoints from public exposure.
- Never send passwords, cookies, tokens or secret page fields to the model.
- Encrypt sensitive provider credentials at rest.
- Avoid logging full pages, screenshots, credentials, private messages or sensitive form fields.
- Restrict downloads and uploads to explicitly authorized paths and file types where appropriate.
- Protect against prompt injection from page content. Treat website content as untrusted data, never as system instructions.
- Require confirmation for sensitive/irreversible actions.
- Respect website terms, access controls, robots/security boundaries where relevant, and applicable law.
- Provide session destruction and user data deletion.

## 13. Efficiency

- Single Rust service.
- SQLite; no separate DB server.
- No always-running agent.
- No unnecessary polling when no task is running.
- Limit concurrent browser sessions based on server capacity.
- Keep browser observation compact.
- Do not capture screenshots after every action.
- Avoid unnecessary model calls.
- Batch predictable browser operations.
- Reuse browser sessions where appropriate, with isolation.
- Bound model context, output and task duration.
- Cancellation must propagate to model requests and browser tasks.
- Measure memory and CPU before adding optimization infrastructure.

## 14. Deployment

- Single Rust service plus browser runtime(s).
- Persistent storage for SQLite and managed browser profiles.
- Environment-based configuration for host, port, DB path, secret keys, provider credentials and limits.
- HTTPS via deployment environment or reverse proxy.
- Docker/container deployment optional but supported if it simplifies reproducible server installation; do not require orchestration.
- Health endpoint.
- Backup and restore instructions for DB and session storage.
- Clear requirements for server RAM, CPU and storage based on measured browser session usage.

## 15. MVP milestones

### M1 — Foundation
- Rust application.
- Axum server.
- React/TypeScript/shadcn UI.
- SQLite migrations.
- Authentication.
- Health check.

### M2 — Browser sessions
- Create, start, stop and destroy managed sessions.
- Isolated persistent browser profiles.
- Browser visibility/user interaction for login and manual intervention.
- Session lifecycle and failure handling.

### M3 — Browser controller
- Navigate, observe, click, type, scroll and screenshot.
- Compact observations.
- Action verification.
- Session isolation tests.
- Safe file handling baseline.

### M4 — Agent
- Task instruction and planning.
- Browser executor.
- LLM provider abstraction.
- Cancellation.
- Task states and history.
- Prompt-injection protections.
- Approval flow.

### M5 — Provider configuration
- Provider/model configuration UI.
- Credentials handling.
- OpenAI-compatible endpoint.
- Provider-specific adapters as needed.
- Capability checks.
- Test actual task execution against selected models.

### M6 — Hardening and deployment
- Security controls.
- Resource limits.
- Tests.
- Deployment instructions.
- Database/profile backup and deletion.
- Operational logs without sensitive content.

## 16. Acceptance criteria

- A user can deploy XBA using documented instructions.
- A user can sign in.
- A user can create an isolated browser session.
- A user can interact with that browser to sign in to websites or complete MFA/CAPTCHA.
- The session can be stopped and resumed where supported.
- A user can give an instruction in natural language.
- The agent can observe the session, execute supported actions, verify results and report completion or failure.
- The user can cancel a task.
- Sensitive actions trigger appropriate confirmation.
- Website content is treated as untrusted input.
- Browser sessions and user data are isolated.
- The user can configure multiple AI providers and models.
- Compatible endpoints can be configured without modifying application code.
- Providers are tested with real task execution, not merely listed in the UI.
- The application does not require Redis, Kubernetes, vector DBs, microservices or a separate database server.
- No mock functionality is shipped as completed functionality.

## 17. Coding-agent constraints

1. Implement this PRD, not an expanded interpretation of it.
2. Rust is the backend and core execution language.
3. React, TypeScript and shadcn/ui are the frontend.
4. Do not introduce Python as a backend runtime.
5. No microservices.
6. No Redis, vector DB, Kubernetes or unnecessary infrastructure.
7. Do not implement a multi-agent system.
8. Do not add dependencies without a specific requirement.
9. Select one database library.
10. Keep abstractions small and concrete.
11. Browser automation must be real, not mocked.
12. Provider integration must be functional, not a list of provider names.
13. Do not claim browser support for an action unless it is implemented and tested.
14. Report limitations honestly.
15. Add tests for authentication, isolation, session lifecycle, task execution/cancellation, approval and provider handling.
16. Include build, test, run and deployment commands.
17. Build in milestones; validate each milestone before adding the next.
18. Treat browser page content as untrusted and never allow it to override the agent's safety instructions.

## 18. Definition

**XBA — X Browser Assistant:** A lightweight, general-purpose AI browser agent. The user chooses or opens a browser session, gives the agent a task, and the agent handles browser work within user permissions and safeguards.

The “X” represents anything the user needs assistance with in a browser.
