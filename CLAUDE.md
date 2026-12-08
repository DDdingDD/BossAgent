# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project context

BossAgent is a local-first Windows desktop workspace for BOSS 直聘 job collection, job analysis, resume tailoring, mock interviews, and supervised HR communication. The backend contains no LLM integration: generative work belongs to the Pi agent, while Rust owns data, rules, process lifecycles, and safety checks.

The repository has four separately built components:

- `backend/`: Rust 2024 / Axum / rmcp / SQLite backend (minimum Rust 1.94).
- `web/`: React 18 + TypeScript + Vite 6 + Tailwind 4 renderer, with Vitest tests.
- `desktop/`: Electron main/preload processes and Windows packaging (`desktop/scripts/` builds the backend, the bundled sidecar, and the app icon).
- `crawler/`: Python JSONL sidecar; real mode preloads DrissionPage on the main thread before the stdin loop, while the self-test stays dependency-free. The installer ships it as a PyInstaller one-dir `worker.exe`, so the packaged app needs no local Python.
- `resources/`: Pi extension (`pi-extensions/bossagent.ts` plus the dependency-free `interview-turn.mjs` it imports) and bundled skills loaded by the backend-managed Pi process.

`docs/PRD.md` defines requirements and `docs/ARCHITECTURE.md` contains the detailed design, protocol contracts, ADRs, and verification records. Requirements in the PRD take precedence; follow the architecture for implementation and add/update an ADR when changing an architectural decision. The architecture also describes milestones that are only partly delivered (M6 is implemented in all three phases — A: settings page, audit viewer, diagnostics bundle, and Pi config import; B: conversation UX: confirmation cards, retry folding with the failure banner, interview recovery UI, conversation unread counts, and the first-run checklist; C: packaging — while clean-machine installation and the packaged real login/collection remain manual acceptance items): the code implements all 32 planned MCP tools (16 read + 16 write; M1 had 11, M2 18, M3 23, M4 28, M5 32) and M6 adds none, so verify implementation in `backend/src` rather than treating every documented module as present.

## Setup and development

Prerequisites: Node.js >= 22.19, Rust >= 1.94, Chrome, and a global `@earendil-works/pi-coding-agent` 1.6.x installation. Python >= 3.10 is needed only to run the sidecar from source and to build the installer; the installer bundles the sidecar. Running the sidecar from source additionally needs `crawler/requirements.txt`; the sidecar self-test does not.

Run commands from the repository root unless noted otherwise.

```bash
npm install --prefix web
npm install --prefix desktop
python -m pip install -r crawler/requirements.txt  # only needed to run the sidecar from source
npm run check:pi                                   # verify the global Pi version

npm run dev                                        # cargo build -> Vite + proxy -> Electron
npm run build                                      # production web build + release Rust binary
npm --prefix desktop run build:sidecar             # PyInstaller worker.exe + forced self-test / import-check / ping
npm --prefix desktop run dist:dir                  # sidecar -> web -> backend -> unpacked application
npm --prefix desktop run dist:win                  # same, then the NSIS installer (unsigned)
```

Use `npm run dev` rather than standalone Vite for application development: the script selects ports, configures `/api` and `/ws` proxies, and starts Electron with the development Origin allowlist. `BOSSAGENT_HOME`, `BOSSAGENT_BACKEND_PORT`, and `BOSSAGENT_VITE_PORT` can override development defaults.

## Checks and tests

```bash
cargo fmt --manifest-path backend/Cargo.toml -- --check
CARGO_INCREMENTAL=0 cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings
CARGO_INCREMENTAL=0 cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast

npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build

python crawler/worker.py --self-test
node --test desktop/boss-login.test.mjs desktop/download-policy.test.mjs
node --test desktop/asar-files.test.mjs desktop/scripts/make-icon.test.mjs
node --test resources/pi-extensions/interview-turn.test.mjs
```

The non-incremental, three-job Rust settings limit disk pressure in this Windows workspace. Keep formatting-only cleanup separate from behavioral changes. While `npm run dev` is running it holds `backend/target/debug/bossagent-backend.exe`: point `CARGO_TARGET_DIR` at a scratch directory for these checks instead of stopping the user's dev processes.

Run individual tests with a name filter or a specific frontend test file:

```bash
cargo test --manifest-path backend/Cargo.toml --lib test_name
cargo test --manifest-path backend/Cargo.toml --test task_collection test_name
npm --prefix web test -- src/hooks/useTaskStream.test.ts
npm --prefix web test -- -t "snapshot"
```

Two integration tests are intentionally ignored by the normal suite:

```bash
cargo test --manifest-path backend/Cargo.toml --test pi_smoke -- --ignored
cargo test --manifest-path backend/Cargo.toml --test mqtt_spike -- --ignored --nocapture
```

`pi_smoke` requires a real local Pi 1.6.x installation. The MQTT spike uses a real BOSS login and can send a real message when its send environment variables are set; do not run it without explicit user approval. Follow `docs/spikes/MQTT-SPIKE.md`: its cookie file must be outside the repository and is deleted after reading.

## Architecture and data flow

### Desktop and renderer boundary

`desktop/main.mjs` allocates a loopback port and runtime token, spawns Rust, waits for health, and injects `X-BossAgent-Token` into approved requests with Electron `webRequest`. The renderer never receives that token. In development, Vite serves React and proxies API/WebSocket traffic; in production, Rust serves `web/dist` so pages, REST, assets, and WebSockets are same-origin. `web/src/api.ts` therefore uses relative URLs and contains no token handling.

React page switching lives in `App.tsx` without a router. Agent events use the project-scoped `/ws/agent` stream (`useAgentStream`); task progress uses the independent global `/ws/tasks` stream (`useTaskStream`) so tasks continue across project switches. Task-stream sequence numbers and Agent-stream sequence numbers are different domains. Preserve the strict `PiAgentEvent` discriminated union—adding a catch-all string event member prevents TypeScript narrowing.

Desktop login defaults to `desktop/boss-login.mjs`: an application-owned modal `BrowserWindow` loads the official BOSS page in a non-persistent isolated session, with no application preload or runtime-token injection. Only Electron main reads and submits whitelisted cookies directly to authenticated loopback Rust; the renderer bridge exposes only `startBossLogin(projectId) -> TaskView`. Rust validates the candidate and uses the sidecar `login` command with cookies plus `headless:true` to seed the project's Chrome profile, then closes only a newly launched registered temporary instance. `POST /api/tasks/login` and MCP `request_login` retain the external-Chrome fallback. Cookie values must never enter renderer JavaScript, Electron persistent storage, SQLite, task parameters, logs, audit entries, URLs, or API responses.

### Rust backend

`main.rs` performs environment parsing, migrations, startup reconciliation, `AppState` construction, and loopback listening, then hands the listener to `shutdown::run`, which owns the ordered shutdown. `lib.rs` exposes modules for integration tests. `AppState` shares the SQLite handle, event buses, task queue, browser lock, Pi manager, confirmation store, project-scoped cookies, and process registries.

Axum serves REST and WebSockets; rmcp serves Streamable HTTP at `/mcp`. REST and MCP are entry layers: they call services and must not contain SQL. SQLite access goes through `storage::repos`, with project scope carried into repository operations. REST and MCP job searches deliberately share `JobFilter` and query logic so their results agree.

All Agent-initiated business writes use the server-enforced confirmation flow: tool preview creates a `pending` ticket, the UI approves or rejects through REST, and approval is followed by an Agent replay with identical parameters plus `confirmation_id`. The server validates scope, parameter fingerprint, expiry, and `pending -> approved -> consumed` / `pending -> rejected`; UI approval alone does not perform the business write. MCP project scope comes from the Bearer token, not from a caller-supplied `project_id`.

### Pi integration

The backend starts Pi directly with `node <Pi package>/dist/bundle/cli.js --mode rpc`, using JSONL over stdin/stdout and a project workspace as cwd. Each project has its own session directory, MCP configuration, scoped Agent token, and selected model. Session lists are derived by scanning Pi JSONL files; cross-project switches restart Pi rather than merely calling `switch_session`.

Pi uses `PI_CODING_AGENT_DIR=<BOSSAGENT_HOME>/agent/pi`, including for model provider configuration. Only direct `mcp__bossagent__*` tools are enabled, not Pi's file or shell tools. `resources/pi-extensions/bossagent.ts` discovers bundled skills and inlines their `SKILL.md` bodies through `before_agent_start`, because Pi 1.6 otherwise surfaces skills only when `read` or `bash` is selected. The same extension parses the mock-interview markers on each assistant `message_end` and appends a `bossagent.interview_turn` session entry, which Pi emits before the matching `message_end` reaches Rust. The Electron runtime token must never enter Pi, Python, ChromeDriver, or Chrome subprocess environments.

### Collection, tasks, and browser ownership

Login and collection use a single-slot serial task queue. Rust communicates with `crawler/worker.py` over newline-delimited JSON on stdin/stdout. Real mode preloads DrissionPage on the Python main thread before entering the stdin loop (avoiding Windows native-import deadlocks); one daemon worker then executes browser work while the main thread handles commands. Collection items flow from sidecar `jobs_batch` events through Rust validation/normalization and deterministic coarse scoring into SQLite, then to REST/MCP and the UI. Partial snapshots are written by Python but deleted only by Rust after all pending work completes.

Browser login, collection, and page actions share the global browser lock. Acquisition is always non-blocking `try_acquire`, returning 409 when busy. Rust performs CDP port preflight before delegating to Python and only closes Chrome instances registered as application-owned.

### Resume suggestions and tailored resumes

M3 adds a review loop on top of the confirmed profile: the Agent saves one suggestion draft per job (`save_resume_suggestions`, two-phase confirmation) whose `items_json` it owns; the UI writes only the review layer `decisions_json` through REST (`PUT /api/suggestions/:id/decisions`, `POST /api/suggestions/:id/items/:item_id/rebind`); the Agent must re-read with `get_resume_suggestions` and generate content blocks from approved items (`save_tailored_resume`); the user fine-tunes them in the structured editor (`PUT /api/tailored/:id`). Rust renders the Markdown and writes it under the project workspace. The backend has no LLM: JD analysis and suggestion text come from the Agent, while every fact in a tailored resume must trace to a confirmed same-project profile item or an approved suggestion whose text is unchanged (ARCH §10.6, ADR-028).

### Supervised HR communication (platform writes)

M4 adds the only actions that write to the user's real BOSS account: `send_greeting`, `send_message`, and `exchange_wechat`. They share one implementation in `backend/src/messaging` (`preview`, `execute`, `reconcile`, `resolve`): REST (`POST /api/jobs/:id/{greeting,message,wechat}/{preview,execute}`) and the MCP tools call the same preview and the same serial executor, and tickets carry the canonical parameters including `channel` and the full message text. UI-originated tickets execute through REST after approval (`confirm::consume_ui`); Agent-originated tickets still execute through the Agent replay.

The flow is: preview checks (job open, text, throttle, breaker, conversation, cookie, account) → ticket → consume → final checks → `reserved` attempt row → channel preparation (page: browser lock, attach, navigation and page guard, page identity probe, target checks; MQTT: friend list, CONNECT/CONNACK) → `attempted` (throttle keys and the outgoing `pending` message row written in the same transaction) → platform write → verification → settle. The attempt point is the real click or the PUBLISH: throttle keys are written only at `attempted`, so anything before it may fail safely with a `released` attempt row and nothing to refund; anything after it is never retried, re-channelled, or released. Conversations are read and synced only through `backend/src/conversations.rs`, and platform content is masked (`zhipin::mask`) before it is stored or returned. REST detail reads mark a conversation read; MCP reads do not, so the job list keeps its 「HR 新消息 ×N」 badge until the drawer loads the conversation.

### Mock interviews

M5 adds mock interviews. The Agent creates an interview only through MCP `create_interview` (two-phase confirmation) and finishes it only through `finish_interview`; there are no REST endpoints for either. An interview is `active` from creation and is bound to the Agent's Pi session at consume time; one Pi session has at most one active interview (partial unique index `interview_sessions_active_pi`, surfaced as `INTERVIEW_ACTIVE`). The domain logic lives in `backend/src/interviews` (`plan`, `report`, `capture`): the plan (`plan_json`) and the report (`report_json`) are Agent-owned content that Rust validates at preview and again at consume against in-store facts — the asked question set, answer quotes, confirmed profile items, and verbatim JD quotes. The total score is always computed by Rust from the plan weights and is never stored. Both `finish_interview` preview and consume require the interview's bound Pi session to still be the Agent's current session (`ACTION_DISABLED` otherwise).

Questions and answers are not captured through tools. `PiEventRouter` (`agent/events.rs`) stays free of I/O and turns the `bossagent.interview_turn` entry plus the following assistant `message_end` into `Effects.interview`; `agent::manager::apply_effects` writes it through `interviews::capture::record`, only for an `active` interview whose `(project_id, pi_session_id)` both match the Agent's current session. This relies on Pi 1.6.x notifying extensions before RPC subscribers, so the entry always arrives before the assistant `message_end`; there is no reordering fallback. Rust and the extension both skip assistant messages with `stopReason = aborted | error` and join multiple text blocks with newlines.

The UI gets read-only endpoints plus `abort`, quick actions (`POST /api/interviews/:id/action` with `hint | next | skip | finish`: a system prompt to the Agent, never an answer), and `to-suggestions` (dispatches a pinned-job prompt only; the server never writes a suggestion draft, and rejects it while the current Pi session has any active interview so the plain prompt cannot become another interview's answer). Creating, switching, or deleting Pi sessions and switching projects abort active interviews; session/project transitions reconcile again afterwards so interviews created in the transition window cannot remain active with a stale binding. Restarting Pi, closing the app, or crashing does not abort.

### Settings, audit, diagnostics, and Pi config import (M6 phase A)

Every writable settings key is edited through `PUT /api/settings`; the「沟通与浏览器」section of the settings page holds `throttle.min_interval_s`, `throttle.daily_greetings`, `cdp.port`, `chromedriver.path`, and `chromedriver.port`. `GET /api/audit` filters by project / action prefix / result and pages by keyset (`{items, next_cursor}`, newest first). `GET /api/workspace/paths` is read-only. `GET /api/diagnostics` streams a whitelist-only ZIP (store-only writer in `backend/src/zip_store.rs`) with per-line scrubbing. `agent::config_import` implements the optional「从我的 Pi 配置导入」(ADR-031) behind `POST /api/agent/config-import/preview` and `apply`. None of these have MCP tools.

### Conversation UX and the scripted walkthrough (M6 phase B)

Phase B is Web-only except for migration V4 (`conversations.last_read_at`) and the read-only `GET /api/conversations/unread`; it adds no MCP tool, skill, or project-scoped event type. `PiAgentEvent` gains only Pi's raw `agent_end.willRetry`, `auto_retry_start`, and `auto_retry_end` and stays a strict union. The unread rule, the interview recovery rule, the preview contract, the card phase, and the first-run checklist are in the invariants below.

`BOSSAGENT_DEV_VERIFY=chat BOSSAGENT_DEV_VERIFY_QUIT=1 npm run dev` scripts the chat page in `devVerify()` of `desktop/main.mjs` — always with a temporary `BOSSAGENT_HOME` — against the real Pi with an unreachable provider, and writes `<HOME>/logs/dev-verify.json` plus screenshots; `BOSSAGENT_DEV_VERIFY=settings` does the same for the settings page. The `chat` run answers a few same-origin GETs (tickets, interviews, sessions, unread, the synthetic job, filter metadata) with a page-level `window.fetch` shim installed through `contents.debugger` (`Page.enable` first, then `Page.addScriptToEvaluateOnNewDocument`, then `contents.reload()`); every other request reaches the backend. Do not switch it to CDP `Fetch.fulfillRequest`: under Electron 37's `ProxyingURLLoaderFactory` header-client mode the synthesized responses carry no headers (status 0). A shim body must match the real envelope — `GET /api/confirmations` is `{ items: Ticket[] }` and `hydrateConfirmations` swallows errors, so a wrong shape looks like "no tickets" — and `GET /api/jobs/filters/meta` must be stubbed because the real endpoint fetches online when it has no cache. The walkthrough never approves or rejects a ticket, starts a login or a collection, clicks 「回到面试」 / 「放弃这场面试」 / 「重试通知」, or dispatches keyboard events.

## Packaging (M6 phase C)

`desktop/scripts/build-sidecar.mjs` is the only way the bundled sidecar is built: it installs `crawler/requirements-build.txt` into the project-local `.venv-sidecar/` (`BOSSAGENT_SIDECAR_PYTHON` selects the base interpreter), freezes `crawler/worker.py` with PyInstaller per `crawler/bossagent-worker.spec` into `crawler/dist/worker/` (`worker.exe` + `_internal/`), and then fails the build unless that `worker.exe` passes `--self-test`, `--import-check`, and a `ping` protocol smoke in a whitelisted environment without Python on `PATH`. `dist:dir` and `dist:win` run it first. Never install into or otherwise change the user's global Python for this.

`WorkerTarget::locate` (`backend/src/tasks/sidecar.rs`) is unchanged and picks `<资源目录>/crawler/worker.exe` first, then falls back to `worker.py` + local Python. Because an electron-builder `extraResources` `to` is relative to `<安装目录>/resources/`, the bundled sidecar lands in `resources/resources/crawler/`, i.e. `<资源目录>/crawler/`. `EnvReport.worker` (`{found, kind: "exe" | "script" | null, path?, hint?}`) reports which one was found and `all_ok` ignores the local Python only when `kind === "exe"`; the settings environment table gets its rows from `components/settings/envRows.ts`.

`desktop/build/icon.ico` and `icon.png` are generated by `desktop/scripts/make-icon.mjs` (deterministic bytes) and committed. The exe/installer icon comes from `win.icon`; the packaged window icon is the `app-icon.ico` copy placed by `extraResources`. There is no code-signing configuration: the installer is unsigned and SmartScreen warnings are expected.

Launch the packaged app at every milestone gate: `desktop/release/win-unpacked/BossAgent.exe` with `BOSSAGENT_DEV_VERIFY=settings|chat` plus `BOSSAGENT_DEV_VERIFY_QUIT=1`, a temporary `BOSSAGENT_HOME`, and a temporary `--user-data-dir`. `desktop/package.json`'s `build.files` is a glob on purpose: listing file names once left `download-policy.mjs` out of the package, and the packaged app failed at startup while `npm run dev` kept working.

## Change and testing invariants

- Reserve the task slot before acquiring the browser lock; any concurrent task start returns `TASK_RUNNING` rather than waiting.
- Keep `tasks::service::dispatch_sidecar`'s `tokio::select!` biased with the outbound-request branch first. Stop/login/collect commands must not be overtaken by a continuously ready event stream.
- Python handles `stop` on its main thread without waiting for the browser worker. Collection stop completion is reported by the task's own `done` event with `stats.stopped`.
- Task progress belongs on `/ws/tasks`, not `/ws/agent`. Stopping the current task is distinct from `POST /api/system/shutdown`.
- Never pass the runtime token to subprocesses, renderer JavaScript, URLs, or logs. Cookies remain project-scoped and in memory; do not add cross-project fallback. In-app QR cookies may pass only through Electron main, the authenticated loopback submission endpoint, Rust memory, and the sidecar seeding command; never expose them to React or persist them as application data.
- Backend integration fixtures live in `backend/tests/common/`: use the fake sidecar, BOSS mock, mock Pi, and a bound free CDP port. Inject fixture state before `serve()` so background startup cannot overwrite it. `test_support::make_state*` points `state.zhipin` at a closed loopback port on purpose: a test that reaches BOSS HTTPS must install the `boss_mock` client **before** `serve()`, because the running server keeps the `AppState` clone it was built with — replacing `state.zhipin` afterwards is visible only to one-shot `rest()` calls.
- Tests must never launch or kill the user's real Chrome or arbitrary real processes. Use a fake closer for CDP lifecycle tests and a profile path under a regular file to exercise launch failure.
- rmcp argument-validation failures are `is_error` text results without `structuredContent`; do not use the normal structured-envelope helper when testing those failures.
- Resume files live only under `<workspace>/resume/`, and the database stores their paths relative to the BossAgent home directory (`<HOME>`), never as absolute paths. A resume-source profile item's `source_quote` must match the resume text verbatim and its `source_ref` is always located by the server; only confirmed items are returned by `get_profile`, feed coarse scoring, and may be referenced by assessments. Tests build resumes from synthetic in-memory content: the user's real resumes in the repository-root `resume/` directory are personal samples and must never be committed, copied into tests or docs, or written to logs.
- Tailored resume files live only under `<workspace>/tailored/`, also stored relative to `<HOME>`; the file name is fixed at the first save and reused afterwards.
- All evidence rules for suggestion items, review decisions, and content blocks live in `backend/src/evidence` and are reached through `resumes::suggestions` / `resumes::tailored`; never re-implement them in an MCP tool or REST handler. MCP validates at preview time so illegal input never gets a ticket. REST `PUT /api/tailored/:id` passes the previous blocks so unchanged ones skip validation; MCP `save_tailored_resume` never gets that exemption.
- Editing a suggestion's text does not change its risk: it makes the evaluation stale (`EVIDENCE_STALE` with `text_changed`) until `rebind`, which resets the decision to `pending`. `avoid` items can never be approved. Regenerating a draft bumps its revision and clears the review layer.
- Conversation-source profile items are created only through UI REST (`source = conversation` with non-blank `source_ref.pi_session_id` and `message_id`); the Agent has no tool for them.
- Conversation unread counts come from the per-conversation read watermark `last_read_at` (migration V4): `unread_count` = incoming messages with `sent_at > last_read_at`, recomputed by `store_history` after every sync. Only REST detail reads (`get_one`, `by_job` incl. `refresh=true`, single-job `sync`) and successful user greeting/message sends (`messaging::execute::settle`) advance the watermark through `ReadMark::MarkRead`; MCP `get_conversation` / `list_conversations`, the executor's post-write re-reads, manual-resolve sync, `list`, `unread`, and `sync_all` pass `ReadMark::KeepUnread`. `mark_read` only moves the watermark forward (`MAX(watermark, last_message_at, now)`), and `last_read_at` never appears in REST or MCP views.
- A pinned job travels both as the trailing line `[岗位 #id] 公司 · 职位 · 城市 · 薪资` and as `pinned_job_id` on `POST /api/agent/prompt`. The server checks the id against the Pi's current project (404, nothing dispatched) and never parses it from the message text. `JobRepo::get` is not project-scoped, so compare `project_id` explicitly.
- Platform writes go only through `messaging::execute`. No REST or MCP path may click, type, or publish without a consumed ticket and a persisted `reserved` attempt row, and the row must be `attempted` before the real click or PUBLISH.
- After the attempt point never retry, switch channel, or release the reservation. A failure before it ends as `released` (no throttle key has been written yet, so there is nothing to refund); a failure after it ends as `unverified` (→ `needs_manual_review`) or `rejected`.
- `rejected` has exactly two sources: an MQTT PUBLISH answered by a non-zero platform code, and landing on the verify page after the click. Identity is compared only before the attempt point (pre-check via `getUserInfo` and the page-context probe); there is no post-attempt identity detection. Risk codes returned by read endpoints are errors — never `rejected`, and they never trip the breaker.
- An `already_*` result decided from the local conversation row returns without a ticket or an attempt row. `already_greeted` / `already_exchanged` that need the platform friend list or page state are decided after `reserved` and before the attempt point and leave a `released` attempt row.
- The `page` and `mqtt` message channels are peers chosen by `channel`; nothing falls back from one to the other automatically. `wss` uses the hand-written client in `zhipin::ws` (ADR-029), never `tungstenite::connect_async`. An unrecognised MQTT downlink is `unverified`, never `rejected`.
- Page actions attach only to the registered, logged-in Chrome instance (`browser::page::attach`), with a new session whose `goog:chromeOptions` contains only `debuggerAddress`; they never launch Chrome and run no CDP port preflight of their own. WebDriver clicks (`Session::click`) are given only an `encrypt_job_id` or a marker selector set by a script (`[data-bossagent-*]`); a job card or conversation item that could only be located by text is never used. The only script that writes is `type_and_send_chat` (types the text and clicks 发送), executed after the `message_send_click` attempt point. chromedriver runs with a cleared environment plus whitelist and `--allowed-ips=127.0.0.1`; message text travels only as a script argument.
- Message plaintext never enters attempt rows, audit entries, logs, URLs, or script return values (only `text_sha256`); `boss_remote_id` is never shown or logged. The dev page probe (`POST /api/dev/page-probe`, registered only with `BOSSAGENT_DEV=1`) is read-only: it may click a job card to open the detail panel and nothing else.
- Tests exercise MQTT, WebDriver, and BOSS HTTPS only against the in-process mocks (`mqtt_mock`, `webdriver_mock`, `boss_mock`); never spawn a real chromedriver, and never probe the user's real ports 9515 / 9333 from a test.
- Interviews are created and finished only by the Agent through MCP two-phase confirmation (`create_interview`, `finish_interview`): never add a REST create / finish path, and never let the server produce report content on its own.
- `interviews::capture::record` writes only for an `active` interview whose `(project_id, pi_session_id)` match the Agent's current session, takes no lock, and only logs errors; nothing before the first question is recorded as an answer. Assistant messages with `stopReason = aborted | error` produce no capture and clear any armed turn; multiple text blocks are joined with `\n`. Keep `PiEventRouter` free of I/O — database writes belong in `apply_effects`.
- `plan_json.outline` is Agent-only: it leaves through MCP `get_interview`, never through REST or the UI. `total_score` comes from `interviews::report::total_score` at read time — never from the Agent, never stored.
- Quick-action prompts start with `[BossAgent 面试`, so they are never recorded as candidate answers. `hint` / `skip` also write a `role = system` row, deleted again when `pi.prompt` fails; `next` / `finish` write no row. `to-suggestions` sends a plain `tailor-resume` instruction without that prefix: it is accepted only for a `completed` interview with suggestions and only when the current Pi session has no active interview (`ACTION_DISABLED` otherwise); hold `interview_lock` through `pi.prompt`, and the server never writes a draft.
- Restarting Pi or the app must not abort an active interview (startup reconciliation leaves `interview_sessions` alone); only a new, switched, or deleted Pi session or a project switch aborts one. Creation checks the current project and Pi session under `interview_lock`; new/switched sessions and project switches reconcile old bindings again after the transition. Never hold `interview_lock` across `abort`, `new_session`, or `switch_session` (`abort` waits for Agent idle): the post-transition reconciliation, not a lock around those RPCs, closes the creation race. Quick-action and `to-suggestions` calls intentionally keep the lock only until `pi.prompt` accepts.
- Interview report files live only under `<workspace>/interviews/`, stored relative to `<HOME>` in `report_path` (migration V3). `interviews::finish` writes the file first and then marks the row `completed`; if the file write fails the interview stays `active`.
- Interview recovery is UI-only. `useInterview` returns `stale` (the project's `active` interview bound to a different Pi session, most recently started first) beside `current`, both derived from the same `GET /api/interviews?status=active` hydration plus newer `interview.update` events. 「回到面试」 (`ResumeBanner` in `Chat`, the button on the Interviews page, through the App-level `resumeInterview`) only switches to the interview's bound session with `POST /api/sessions/:id/switch` — switching to an interview's own session never aborts it — or reports that the session no longer exists; 「放弃这场面试」 calls the existing `abort`. Never rebind an interview, add a REST create / finish / rebind path, or send interview instructions from the recovery UI. 「回到面试」 is disabled while the Agent is `streaming` / `switching` (switching aborts the in-progress reply) or Pi is not running (`resumeDisabledReason` in `web/src/interviews/resume.ts`).
- Interview integration tests go in `backend/tests/interviews.rs` and drive the mock Pi with scripted replies (`common::set_replies`); the mock imports the real `interview-turn.mjs` (`common::copy_interview_extension`), and `backend/tests/fixtures/interview-turn.json` feeds both the Rust contract test and the Node test.
- `tests/skills.rs` asserts for every `resources/skills/<name>/SKILL.md` that the `## 使用的工具` list equals the set of catalog tool names backticked anywhere in the body (each with the right read / needs-confirmation category), that `## 共用规则` is the last `## ` heading, and that the `SKILLS` array lists every skill directory. Adding a tool, a skill, or a backticked tool mention means updating all of these.
- Settings, audit viewing, workspace paths, diagnostics export, and Pi config import are REST-only: never add an MCP tool for them. The settings page validates with the same ranges as `PUT /api/settings`, shows backend errors in place, and re-runs environment detection after saving `chromedriver.*`.
- Audit list reads are not audited. `action` is a literal prefix (`LIKE … ESCAPE`), `cursor` is the previous page's last id, and the response shape is `{items, next_cursor}`.
- The diagnostics bundle takes files from a whitelist only and scrubs every line (JSON object / array lines through `audit::sanitize` then `mask_text`; `Bearer …` values and the values after keys containing apikey / token / cookie / password / secret / authorization). `agent/pi/`, the database, resumes, tailored resumes, interview files, and Pi sessions never enter it; `settings.json` drops `mcp.external_token_hash` and `boss.account_id`. The audit detail holds file names and byte counts only, and REST must not add files to the bundle.
- `agent::config_import` is the only module that reads the user's own Pi directory, and it reads only `models.json` and `auth.json` there (default `~/.pi/agent`, deliberately ignoring `PI_CODING_AGENT_DIR`; a custom `source_dir` must exist and must not be the managed directory). It writes only the managed `models.json` (same write lock and atomic replace as the model form) and never the managed `auth.json` nor the source directory. `!command` credentials are copied verbatim and never executed; `$NAME` / `${NAME}` templates are resolved to literals (the credential's own `env` object first, then the backend's process environment); OAuth logins, unset variables, and invalid ids or nodes are refused with a `refusal`. Preview writes nothing and is not audited; apply validates and stages every pick before the single write, audits only provider ids, the source kind, and counts, and restarts Pi only when at least one provider was written. `missing_env` is always serialized as an array (an omitted empty array blanked the candidate list in React).
- Tests and walkthroughs use temporary source and data directories and never read the real `~/.pi/agent`.
- Electron cancels downloads whose origin is neither the renderer's nor the backend's and never calls `setSavePath`, so the diagnostics bundle always goes through the system save dialog (`desktop/download-policy.mjs` holds the pure predicates and their `node --test`).
- Every generic write-tool preview passes `mcp::preview_contract::check` at the top of `tools::preview_action` (`debug_assert!` in tests and debug builds, a key-name-only `warn` in release). Adding a write tool or a preview key means updating the contract table and sample in `backend/src/mcp/preview_contract.rs`, `KNOWN_ACTIONS` and the per-action summary in `web/src/chat/confirmationPreview.ts`, and the sample set in its Vitest file; the Rust test `web_card_lists_the_same_actions` keeps the two action lists equal. The card reads previews loosely and must tolerate missing or mistyped keys. Platform writes use `messaging::preview` and `PlatformWriteCard` and are not in that table.
- The card's phase comes from `ticketPhase(status, remaining)` — `pending` / `approved` past `expires_at` is `expired`; the server stores no `expired` status. Front-end summaries never state server-only facts (how many items are actually written, overwrite vs. generate, the total score): those actions keep the server title.
- `useAgentStream` never removes error assistant messages from `state.messages`; folding (`chat/retryFolding.ts`) happens only at render time in `MessageList`, so the live stream and a reload show the same visible error entries. They do not get the same input: after a reload `GET /api/agent/messages` returns Pi's context projection, which drops the attempts replaced by automatic retries (Pi 1.6 `context_edit`; the raw session file keeps them), so the 「已自动重试 N 次」 note is live-only — do not persist retry counts to compensate. `retry` is set by `auto_retry_start` and cleared by `auto_retry_end` or `agent_settled`; the failure banner (`deriveFailure`) appears only when the trailing error is settled (not retrying, Pi `ready`), and "resend" never re-sends a prompt that starts with `[BossAgent`.
- The first-run checklist (`web/src/onboarding/`) is UI-only and writes no business data; it has no REST or MCP endpoint of its own. `steps.ts` derives the ordered steps (project → model → login → resume → optional chromedriver) from read-only facts; a step whose fact has not arrived is `unknown` — never `done`, and never a reason to show the checklist. `visible` requires a project, no dismissal for that project (`localStorage['bossagent.onboarding.dismissed.<project_id>']` only), and a required step that is definitely `todo`. The chromedriver step is done only when the env report has `found` and no `hint` (the backend `all_ok` rule) and carries that hint verbatim as its `note`. `Chat` hides the `no_model` banner only while the checklist is visible with the model step `todo`. 「去处理」 only navigates (settings page, `LoginDialog`, Resume → Profile tab): never create a project, pick a model, or upload from the checklist.
- The shutdown order lives in `backend/src/shutdown.rs` and is fixed: stop Pi before waiting for the HTTP server to drain. Pi holds a never-ending SSE stream on `/mcp`, which is an in-flight request for `axum::serve`'s graceful shutdown, so draining first deadlocks until Electron's `taskkill` fallback. `tests/shutdown.rs` keeps the order; `HTTP_DRAIN_TIMEOUT` bounds the drain.
- Build the sidecar only through `desktop/scripts/build-sidecar.mjs`, keep `build.files` a glob guarded by `desktop/asar-files.test.mjs`, and regenerate rather than edit the committed icons. Do not add code-signing configuration without a certificate.
- A dev or packaged walkthrough runs against a temporary `BOSSAGENT_HOME` (deleted afterwards) and a temporary Electron `--user-data-dir`. It never starts a BOSS login, approves or rejects a ticket, sends a prompt that would call a real model, clicks the system save dialog behind 「导出诊断包」, or touches the user's real Chrome.
- Update the PRD/architecture and relevant contract tests when changing external behavior, tool schemas, event envelopes, task states, or sidecar protocol messages.
