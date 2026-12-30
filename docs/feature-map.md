# DuDuClaw Feature & Entry-Point Map

> Concise, code-verified navigation index for developers and AI agents.
> Workspace baseline: `v1.89.0` (`Cargo.toml`). Keep this map high-signal and update only when routes, entry points, or guard CLIs change. For deep subsystem history, see `wiki/duduclaw-kb/architecture/subsystem-reference.md`; for architecture rules, see `CLAUDE.md` and `AGENTS.md`.

---

## 1. Dashboard UI (`web/src/` + `crates/duduclaw-dashboard/src/`)

The Dashboard is a React 19 + TypeScript + Vite SPA in `web/src/`, compiled into `crates/duduclaw-dashboard/dist/` and served embedded inside the gateway binary by `crates/duduclaw-dashboard/src/lib.rs` (`dashboard_router_at`, gzip/identity negotiation, CSP/security headers, base-path HTML rewriting, `/web-push-sw.js`, `/web-push.webmanifest`).

### Route Map (`web/src/App.tsx`, nav definitions in `web/src/components/layout/nav-model.ts`)

| Zone / Access | Routes | Page Components (`web/src/pages/`) | Notes |
|---|---|---|---|
| **Public / Pre-auth** | `/login`, `/invite`, `/mascot-overlay`, `/gateway-picker` | `LoginPage`, `InvitePage`, `MascotOverlayPage`, `GatewayPickerPage` | `/mascot-overlay` and `/gateway-picker` are Tauri desktop windows (no shell). `/wizard` → `/welcome`. |
| **Onboarding & Deep Links** | `/welcome`, `/app/:appId/*`, `/launcher` | `WelcomePage`, `AppRouteRedirect`, `LauncherPage` | Mounted outside `FirstRunGate` (except `/launcher`) to prevent zero-agent redirect loops. |
| **Daily & Messaging** | `/` (`HomeLanding`), `/workspace`, `/chat`, `/inbox`, `/conversations`, `/meeting-transcripts`, `/console` (Admin) | `HomePage`, `WebChatPage`, `InboxPage`, `ConversationsPage`, `MeetingTranscriptsPage`, `OperatorConsolePage` | On appliances (`useIsAppliance`), Admin `/` redirects to `/console`. `/webchat` → `/chat`; `/approvals` → `/inbox`. |
| **Work & Automation** | `/tasks`, `/tasks/:id`, `/goals`, `/my-tasks`, `/assign`, `/responsibilities`, `/foresight`, `/plans`, `/runs`, `/canvas`, `/files`, `/routines` | `TaskBoardPage`, `TaskDetailPage`, `GoalsPage`, `MyTasksPage`, `AssignPage`, `ResponsibilitiesPage`, `ForesightPage`, `PlansPage`, `RunsPage`, `CanvasPage`, `FilesPage`, `RoutinesPage` | `/setup` is Admin + Enterprise (`SetupChecklistPage`). `/approvals/confirm` is Enterprise (`ApprovalConfirmPage`). |
| **Staff, Skills & Knowledge** | `/agents`, `/agents/new`, `/agents/:id[/:tab]`, `/agents/:id/edit`, `/world`, `/computer/:agentId`, `/memory`, `/growth`, `/pet-studio`, `/skills`, `/skills/new`, `/skills/custom/:id`, `/widgets`, `/widgets/new`, `/widgets/:id/edit`, `/knowledge-base`, `/knowledge-base/:id`, `/experts`, `/org`, `/mail`, `/about` | `AgentsPage`, `CreateAgentPage`, `EditAgentPage`, `AgentDetailPage`, `WorldPage`, `ComputerWatchPage`, `MemoryPage`, `GrowthPage`, `PetStudioPage`, `SkillMarketPage`, `SkillNewPage`, `SkillCustomDetailPage`, `WidgetsPage`, `WidgetComposerPage`, `KnowledgeBasePage`, `CollectionDetailPage`, `ExpertsPage`, `OrgChartPage`, `MailPage`, `AboutPage` | `/knowledge` → `/memory?tab=wiki`; `/wiki` (`KnowledgeHubPage`), `/shared-wiki` (`SharedWikiPage`). |
| **Self-Service (`/me/*`)** | `/me/self-create`, `/me/account`, `/me/external-access`, `/me/memory`, `/me/connections` (Ent), `/me/google/authorize` (Ent), `/my/history-views` (Ent) | `SelfCreatePage`, `AccountPage`, `ExternalAccessPage`, `MyMemoryPage`, `MyConnectionsPage`, `GoogleAuthorizationPage`, `MyHistoryViewsPage` | Enterprise routes wrapped in `EditionGuard enterprise`. |
| **Manager+** | `/forks`, `/timeline`, `/reports`, `/employee-health`, `/team` (Ent), `/team/conversations` (Ent) | `ForkPage`, `TimelinePage`, `ReportPage`, `EmployeeHealthPage`, `TeamPage`, `TeamHistoryPage` | Guarded by `RoleGuard minRole="manager"`. |
| **Admin Standalone** | `/templates`, `/os`, `/presets`, `/gallery` | `TemplatesPage`, `OSPage`, `PresetsPage`, `GalleryPage` | Guarded by `RoleGuard minRole="admin"`. |
| **System Settings App (`/app/system/*`)** | `/app/system` (index), `device`, `updates`, `migration`, `protected`, `protected/restore`, `accounts`, `security`, `causal`, `decision-lab`, `ccr`, `settings`, `settings/advanced`, `settings/company`, `license` (Manager+) | `SystemHomePage`, `DevicePage`, `SystemUpdatePage`, `MigrationConfirmationsPage`, `ProtectedModePage`, `AdminRestorePage`, `AccountsPage`, `SecurityPage`, `CausalCurationPage`, `DecisionLabPage`, `CcrDashboardPage`, `SettingsPage`, `LicenseShell` | Canonical home for relocated `/manage/*` and `/device` routes; legacy URLs redirect via `LegacyRouteRedirect`. |
| **Manage Shell (`/manage/*`)** | **Manager+**: `billing`, `migrate`, `secaudit`, `advanced`; **Admin**: `logs`, `channels`, `tools`, `inference`, `local-models`, `finetune`, `reliability`; **Admin + Enterprise**: `wiki-trust`, `users`, `departments`, `model-tiers`, `distributors` | `ManageShell`, `BillingShell`, `MigratePage`, `SecauditPage`, `ManageAdvancedPage`, `LogsPage`, `ChannelsPage`, `CompanyToolsPage`, `InferencePage`, `LocalModelsPage`, `FineTunePage`, `ReliabilityPage`, `WikiTrustPage`, `UsersPage`, `DepartmentsPage`, `ModelTiersPage`, `DistributorsPage` | `/manage/integrations`, `/marketplace`, `/mcp`, `/mcp-keys`, `/odoo` redirect to `/manage/tools` tabs (`CompanyToolsRedirect`). |

### Core Frontend Architecture, Stores & Transport

- **Shells & Guards**: `web/src/components/layout/{MainLayout,ManageShell}.tsx`, `web/src/components/{AuthGuard,FirstRunGate}.tsx`, `web/src/components/step-up/BreakGlassPromptHost.tsx`, `web/src/apps/registry.ts`.
- **Primary Zustand Stores (`web/src/stores/`)**:
  - Transport & Session: `connection-store.ts`, `auth-store.ts`, `system-store.ts`, `brand-store.ts`, `company-store.ts`, `update-store.ts`, `maintenance-store.ts`, `restart-required-store.ts`.
  - Chat & Inbox: `chat-store.ts` (with `chat-frames.ts`, `chat-answer-stream.ts`, `chat-thinking.ts`, `chat-owner-ask.ts`, `chat-timeline.ts`, `chat-history-poller.ts`), `conversations-store.ts`, `approvals-store.ts`.
  - Agents & Work: `agents-store.ts`, `callable-agents-store.ts`, `agent-activity-store.ts`, `agent-avatar-store.ts`, `tasks-store.ts`, `plans-store.ts`, `autopilot-store.ts`, `mcp-store.ts`, `org-chart-store.ts`, `growth-store.ts`, `logs-store.ts`, `mascot-store.ts`.
- **API & WebSocket Clients (`web/src/lib/`)**:
  - `ws-client.ts`: `DuDuClawClient` speaking `WsFrame` (`{type:"req"|"res"|"event"}`) on `/ws` with JWT/token `connect` handshake, `boot_id` drift handling, 25s heartbeat, visibility reconnect, and `must_change_password` enforcement.
  - `api.ts`: typed RPC method wrappers over `ws-client`.
  - Dedicated HTTP clients: `knowledge-api.ts` (`/api/knowledge/*`), `task-rpc.ts` (`/api/tasks/rpc`), `meeting/{api,drive}.ts` (`/api/meeting-*`), `causal-api.ts` (`/api/causal/*`), `decision-api.ts` (`/api/decision/*`), `ccr-api.ts` (`/api/ccr/*`), `channel-identity-api.ts` (`/api/channel-identity/*`), `google-authorization.ts`, `data-exports.ts`, `web-push.ts`.

---

## 2. Gateway Core Subsystems & API Groups (`crates/duduclaw-gateway/src/`)

### HTTP & WebSocket Endpoints (`server.rs` and merged sub-routers)

| Group | Endpoints | Implementation Entry Points |
|---|---|---|
| **WebSockets & AG-UI** | `GET /ws` (RPC), `GET /ws/chat` (WebChat), `GET /ws/computer-view` (VNC ticket), AG-UI HTTP/SSE | `server.rs`, `protocol.rs` (`WsFrame`), `webchat.rs`, `webchat/ag_ui/`, `computer_use_sessions/view_ws.rs` |
| **Health & Telemetry** | `GET /health`, `GET /healthz`, `GET /metrics` | `server.rs`, `metrics.rs` |
| **Auth, MFA, Sessions & OOBE** | `/api/login`, `/api/login/methods`, `/api/login/google/{start,callback,complete}`, `/api/invite/{check,redeem}`, `/api/otp/{request,verify}`, `/api/mfa/{verify,enroll/*,email/*,passkey/*}`, `/api/refresh`, `/api/session/{remember,refresh,logout,devices,revoke,local}`, `/api/me`, `/api/change-password`, `/api/owner/verify`, `/api/first-run/{status,claim,network/*}`, `/api/migration/setup[/claim]`, `/api/brand`, `/api/company[/logo]`, `/api/channel-identity/{bind,unbind,list}` | `server.rs`, `auth.rs`, `server_mfa*.rs`, `server_invites.rs`, `server_company.rs`, `server_migration_bootstrap.rs`, `google_signin/`, `remembered_sessions.rs`, `network.rs` |
| **Push, Approvals & OAuth Callbacks** | `POST /api/web-push`, `/api/me/google/authorization-request`, `/api/me/approvals/step-up`, `/api/mcp/oauth/callback`, remote/company MCP & personal Google OAuth callbacks | `web_push/mod.rs`, `remote_mcp/{connect,company_connect}.rs`, `google_personal/flow.rs` |
| **Files, Knowledge, Tasks, Meetings & Voice** | `/api/files`, `/api/files/{download,preview}`, `/api/chat/attachments`, `/api/data-exports/{id}/download`, `/api/knowledge/upload`, `/api/knowledge/sources/{id}/original`, `POST /api/tasks/rpc`, `/api/experts/upload`, `/api/device/{backup-upload,backups/download}`, `/api/stt`, `/api/tts`, `/api/voice/config`, `/api/meeting-*` | `server.rs`, `server/data_exports_http.rs`, `knowledge/`, `handlers/task_attachments.rs`, `meeting_uploads/`, `meeting_jobs/`, `meeting_links/`, `backup_restore.rs` |
| **Analytics, Causal, Decision & CCR** | `/api/reliability/summary`, `/api/ccr/{dashboard,replay}`, `/api/causal/*`, `/api/decision/*` | `server.rs`, `ccr_{dashboard,replay,runtime}.rs`, `decision_*.rs`, `causal_*.rs` |
| **External Protocols & Control Plane** | `POST /a2a`, `/.well-known/{agent-card.json,agent.json,mcp-server.json,jwks.json}`, `GET /api/v1/status/employees`, `POST /api/v1/wiki_trust/federation`, `POST /v1/license/refresh`, `GET /v1/license/crl` | `server/a2a_http.rs`, `a2a_signing.rs`, `external_status.rs`, `wiki_trust_federation.rs`, `license_serve.rs` |
| **Inbound Webhooks & Mini App** | `/webhook/line`, `/webhook/{whatsapp,feishu,googlechat,teams,wecom,dingtalk}`, `/webhook/odoo` (+ `/webhook/odoo/assignee`), MCP Events receiver, Telegram Mini App | `line.rs`, `webhook_slots.rs`, `googlechat_agents.rs`, `odoo_events.rs`, `mcp_events/receiver.rs`, `miniapp/` |
| **Signed Loopback Internal Routes** | `POST /api/internal/{computer-use,sysd,knowledge,google-token,...}` + on-behalf-of, model-tier, admin-ai, egress-guard, credential-declaration, conversation-ledger, owner-ask, person-key, odoo-identity | `computer_use_sessions/auth.rs` (HMAC-SHA256 + `identity.key` + replay/rate guards), `sysd_route.rs`, `knowledge/route.rs`, `google_identity/{route,execute}.rs`, `on_behalf_of/route.rs`, `model_tier/remote.rs`, `egress_guard/`, `owner_ask/route.rs` |

### WebSocket RPC Dispatch Groups (`crates/duduclaw-gateway/src/handlers/`)

Requests enter `MethodHandler` (`handlers/mod.rs`) and dispatch through six domain routers enforcing fail-closed ACLs (`require_admin!`, `require_manager!`, `check_agent!`, live DB rechecks):

- **`dispatch_core.rs`**: `connect*`, `ping`, `tools.*`, `agents.*`, `autonomy.*`, `presets.*`, `templates.*`, `contract.*`, `redaction.*`, `identity.*`, `inference.*`, `localmodels.*`, `killswitch.*`, `wiki_scope.*`, `channels.*`.
- **`dispatch_kb.rs` / `dispatch_kb_agent.rs`**: `knowledge.*` (document collections, ACLs, principals, denied access logs, agent tab bindings).
- **`dispatch_knowledge.rs`**: `accounts.*`, `auth.cli_login.*`, `memory.*`, `my_memory.*`, `wiki.*`, `shared_wiki.*`, `skills.*`, `cron.*`, `reminders.*`, `mcp.*`, `mcp_oauth_grants.*`, `company_tools.*`, `me_tools.*`, `google.*`, `odoo.*`, `db_sources.*`, `marketplace.*`, `search.query`.
- **`dispatch_system.rs`**: `system.*`, `compliance.*`, `credentials.*`, `data_exports.*`, `finetune.*`, `security.*`, `audit.*`, `secaudit.*`, `analytics.*`, `evolution.*`, `playbook.*`, `belief.*`, `cost.*`, `billing.*`, `budget.*`, `model_tiers.*`, `delegation.*`, `experts.*`, `admin_ai.*`, `runtime.*`, `models.*`, `voice.*`, `migrate.*`, `task_forward_model.*`, `logs.*`, `heartbeat.*`, `status_tokens.*`, `member_keys.*`, `website_credentials.*`.
- **`dispatch_org.rs`**: `users.*`, `mfa.*`, `me.*`, `departments.*`, `org.*`, `team.*`, `invitation.*`, `onboarding.*`, `company.*`, `tasks.*`, `plans.*`, `responsibilities.*`, `workflow_drafts.*`, `workflow_runs.*`, `runs.*`, `timeline.*`, `activity.*`, `approvals.*`, `decisions.*`, `owner_asks.*`, `chat_*`, `mail.*`, `discovery.*`, `fork.*`, `widgets.*`, `digest.*`, `topology.*`, `takeover.*`, `notify.*`, `standing_send.*`, `canvas.*`.
- **`dispatch_ops.rs`**: `autopilot.*`, `ticks.*`, `tick.*`, `channel_ingress.*`, `computer_profiles.*`, `computer_sessions.*`, `computer_workspaces.*`, `os.*`, `device.*` (appliance-gated), `network.*`, `maintenance.*`, `distributor.*`, `skill_trust.*`, `growth.*`, `gallery.*`, `about.*`, `isolation_*`.

### Key Gateway Runtime & Background Engines

- **Dispatch & Execution**: `dispatcher.rs` (polls `bus_queue.jsonl` + SQLite `message_queue`, hop/delegation depth guards, `TaskSpec` & ephemeral GC), `claude_runner.rs`, `failover.rs` (3-layer Account → Model → Runtime failover), `task_sandbox.rs` + `task_sandbox/container.rs` (hardened Docker/Podman tmpfs sandbox).
- **Governance & Guardrails**: `approval/` (`ApprovalBroker`), `budget.rs` (rolling 24h/30d circuit breaker), `model_tier/` (tier policy + `75112` reverse security primitive inventory), `egress_guard/`, `agent_hook_installer.rs`.
- **Outbound Relay & Licensing**: `relay_client.rs`, `relay_config.rs`, `relay_device.rs` (Ed25519 `<home>/relay_device_key`, TOFU register, WSS challenge-response to `duduclaw-relay`), `distributor_store.rs`, `license_serve.rs`.

---

## 3. Desktop, System Daemon (`duduclaw-sysd`) & Companion Binaries

| Component | Entry Points | Responsibility & Trust Boundary |
|---|---|---|
| **Desktop Shell (Tauri 2)** | `src-tauri/src/main.rs`, `sidecar.rs`, `gateway_picker.rs`, `updater.rs`, `mascot_window.rs`, `pet_gen.rs`, `distributor_brand.rs`, `lifecycle.rs` | Single-instance native window + tray; preheats local gateway sidecar or connects to LAN/remote gateway via `/gateway-picker` (`mdns-sd` + `/healthz`); `open_external_url` restricted to `http`/`https`; hot-stages updates on owned sidecars. Excluded from root Cargo workspace (built from `src-tauri/`). |
| **Desktop Capture Crate** | `crates/duduclaw-desktop/src/{lib,controller,capture,activity_monitor}.rs` | Cross-platform desktop perception/activity hooks. |
| **Root Appliance Daemon (`duduclaw-sysd`)** | `crates/duduclaw-sysd/src/{main,server,protocol,dispatch,staged_update,rollback_floor,ssh_key}.rs`, `maint_ssh/` | Root-only UDS server at `/run/duduclaw/sysd.sock` (parent `0711`, socket `0600` chown'd to allowed uid). Fail-closed auth: `SO_PEERCRED` UID + Linux `SO_PEERPIDFD` + systemd `MainPID` + cgroup v2 check (`cgroup_is_unit` accepts `/system.slice/duduclaw-gateway.service` and `DelegateSubgroup=gateway` at `.../gateway`). Closed 20-verb JSON-line protocol (`SysdRequest`), UKI rollback floor (`--min-rollback-version`), time-bounded maintenance SSH (`duduclaw-maint`). |
| **CLI & MCP/TUI Front Doors** | `crates/duduclaw-cli/src/bin/duduclaw.rs`, `crates/duduclaw-cli/src/lib.rs`, `crates/duduclaw-tui/src/` | Single `duduclaw` binary (32 MiB stack thread + Linux PID-1 reaper): runs gateway, `mcp-server` (stdio), `http-server` (HTTP/SSE + OAuth), `mcp-proxy`, `mcp-remote-bridge`, `tui`, `secaudit`, `eval`, `pack`, `preset`, `license`, `os`, `service`. |
| **Cloud Webhook Relay** | `crates/duduclaw-relay/src/{lib,device_register,device_ws,hook,crypto,registry,queue,find}.rs` | Standalone Cloud Run service: `/v1/device/register` (Ed25519 TOFU), `/v1/device/ws` (Ed25519 challenge-response, 30s/60s ping/pong, single-session eviction), `/v1/hook/{channel}/{device_id}` (opaque bytes, 2 MiB cap, FIFO offline queue), `/v1/find`. |
| **Native Linux Isolation Crates** | `crates/duduclaw-{isolation,execution,spawnd,run,egress,parse-worker,api-worker,updated,mcp-boundary}/src/` | Per-employee Linux isolation line (in tree, not yet enabled in production): `duduclaw-spawnd` root helper cgroups (`helper_cgroup.rs`), detached mount clones (`bootstrap_mounts.rs`), `duduclaw-egress` DNS/HTTP policy daemon, `duduclaw-execution` `ExecutionBackend` seam. |
| **Local Inference & Hardware** | `crates/duduclaw-inference/src/{hardware,appliance,router,ucci,openai_compat,types}.rs` | OpenAI-compatible HTTP client (`llama-server` on `127.0.0.1:8080/v1` on appliance), hardware probe (Apple Silicon / NVIDIA / AMD / RAM), UCCI calibrated cascade. |

---

## 4. Reusable Verification & Release Guard CLI Inventory

All required PR checks in `.github/workflows/ci.yml`: **Rust ubuntu-latest**, **Dashboard**, **Python**, **Security Audit**.

### Static Security & Boundary Guards

| Tool / Test | Command | What It Guards |
|---|---|---|
| **Process Spawn Inventory** | `python3 -m unittest discover -s scripts/ci -p 'test_spawn_inventory.py' -v && python3 scripts/ci/check_spawn_inventory.py --require-migrated` | Ensures every process spawn/exec/PTY site across `crates/*/src/**/*.rs` is explicitly classified in `scripts/ci/privileged_effects.json` with 0 pending entries. |
| **Isolation Tool Matrix** | `python3 -m unittest discover -s scripts/ci -p 'test_isolation_tool_matrix.py' -v && python3 scripts/ci/check_isolation_tool_matrix.py` | Prevents duplicate rows or refusal drift between `docs/architecture/native-linux-isolation-tools.md` and `duduclaw-mcp-boundary` / `duduclaw-cli`. |
| **75112 Reverse Primitive Inventory** | `cargo test --locked -p duduclaw-gateway --no-default-features --lib model_tier::primitive_parity_tests` | Pins FNV-1a token hashes of all transport, raw process, syscall, authority-mint, and publication sites in `crates/duduclaw-gateway/src/model_tier/primitive_{allowlist,non_security}.txt`. |
| **Security Backport Provenance** | `python3 scripts/verify_security_vendor.py` | Verifies vendored security patches and backport provenance. |
| **Embedded Docker Path Guard** | `python3 scripts/check_embedded_paths.py . container/Dockerfile.server --web-stage frontend-builder` | Verifies every Rust `include_str!`/`include_bytes!` and relative web import is copied into the Docker build stage. |

### Release Asset & Packaging Guards (`scripts/`)

| Script | Key Subcommands / Purpose |
|---|---|
| `scripts/release_asset_guards.py` | `guarded-tag`, `archives`, `inventory [--minisign]`, `npm-pack`, `npm-registry`, `image-digests` — exact byte/SHA-256/Minisign/test-license/version-marker validation before publish. |
| `scripts/refuse-test-license-build.py` | Blocks release artifacts containing test license keys. |
| `scripts/verify_release_marker.py` | Confirms embedded binary version markers match the release tag. |
| `scripts/check_glibc.py`, `scripts/check_portable_binary.py`, `scripts/check_update_archive_size.py` | Enforces Linux glibc baseline, portable dynamic linkage, and updater archive size budget (< 200 MiB legacy cap). |
| `scripts/release_delivery.py`, `scripts/release_platform_ci.py`, `scripts/release.sh` | Enforces two-manual / three-website sync, native CI legs, and signed delivery gates across `minor`/`major`/`hotfix` lanes. |

### Python CI Contract Tests, Dashboard & Live-Test Commands

```sh
# Python lint + CI & release contract tests (no Cargo required)
ruff check python/
python3 -m unittest discover -s scripts/tests -p 'test_ci*.py' -v
python3 -m unittest discover -s scripts/tests -p 'test_release*.py' -v
python3 -m unittest discover -s scripts/tests -p 'test_check_*.py' -v
bash -n scripts/release.sh && bash -n scripts/googlechat/bootstrap.sh

# Dashboard typecheck, unit tests, and production bundle
(cd web && npm ci --legacy-peer-deps && npx tsc --noEmit && npm test && npm run build)

# Isolated live-test harness (see scripts/live-test/README.md)
scripts/live-test/make-home.sh
scripts/live-test/mcp-probe.sh
```
