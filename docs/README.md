# DuDuClaw Documentation

> Public documentation for the DuDuClaw Multi-Runtime AI Agent Platform. What shipped in each version is in [CHANGELOG.md](../CHANGELOG.md).

---

Native Linux personal accounts: [Protected system service](guides/linux-protected-service.md) · [繁體中文](guides/zh-TW/linux-protected-service.md) · [日本語](guides/ja-JP/linux-protected-service.md)

Release maintainers, native Linux isolation (planned for a later release; not available in the current release): [Acceptance runbook (G1, G2, G3, H15)](guides/linux-protected-acceptance.md) · [繁體中文](guides/zh-TW/linux-protected-acceptance.md) · [日本語](guides/ja-JP/linux-protected-acceptance.md)

Developer implementation notes: [Native Linux isolation](architecture/native-linux-isolation.md) (planned for a later release; not active product behavior in the current release).

Privacy & outbound network endpoints: [Privacy and Outbound Network Endpoints](PRIVACY_AND_NETWORK_ENDPOINTS.md) — OpenSource zero phone-home guarantee, paid control-plane endpoints and cadences, managed MFA email relay, macOS legacy migration `auto_binding_update` opt-out, and desktop updater feed.

## Dashboard API

- [Member-facing RPC compatibility contract (draft)](api/member-contract.md) — JWT transport and renewal, member methods, key fields and the two-minor-version compatibility promise; distributor inventory pending.
- [API reference index](api/README.md) — scope of the partial historical OpenAPI reference.
- [RPC deprecation policy](guides/deprecations.md#rpc-methods).

## Feature Highlights

Release maintainers: [Release documentation and website synchronization](guides/release-delivery-sync.md)
describes the mandatory two-manual / three-website delivery gate.

Detailed introductions to DuDuClaw's standout features, with metaphors and flow diagrams for developers.

| Document | Description |
|----------|-------------|
| [AI accounts, model lists and model tiers](features/81-ai-accounts-and-model-tiers.md) · [繁體中文](features/zh-TW/81-ai-accounts-and-model-tiers.md) · [日本語](features/ja-JP/81-ai-accounts-and-model-tiers.md) | Accounts grouped by vendor with per-account models, monthly usage and budgets, vendor budgets, Codex on company API keys, account-aware model pickers, Enterprise model tiers and member/department caps |
| [AI replies that appear as they are written](features/85-answer-streaming.md) · [繁體中文](features/zh-TW/85-answer-streaming.md) · [日本語](features/ja-JP/85-answer-streaming.md) | Reply streaming in web chat and the Console, the work process area, supported engines, company and per-employee switches, fallback resets, limits |
| [AI asks you when it is unsure](features/84-owner-ask.md) · [繁體中文](features/zh-TW/84-owner-ask.md) · [日本語](features/ja-JP/84-owner-ask.md) | `ask_owner` question cards in chat and messaging apps, options with a default, timeout handling, admin settings, home page statistics, `goal_ask` deprecation |
| [Company tools](features/82-company-tools.md) · [繁體中文](features/zh-TW/82-company-tools.md) · [日本語](features/ja-JP/82-company-tools.md) | One list of built-in integrations and third-party tools: enable, assign to AI employees, company or per-member accounts, Tool accounts in My connections, third-party rows in the permission table; replaces Integrations and the marketplace |
| [Native conversation resume](features/83-native-session-resume.md) · [繁體中文](features/zh-TW/83-native-session-resume.md) · [日本語](features/ja-JP/83-native-session-resume.md) | Codex and Grok employees continue their own CLI session and send only the new turn; sandboxed employees only, encrypted records, when the full context is resent, deletion, old Grok data cleanup |
| [features/README.md](features/README.md) | Feature index + full inventory |
| [Channel conversation records](features/80-channel-conversation-record.md) · [繁體中文](features/zh-TW/80-channel-conversation-record.md) · [日本語](features/ja-JP/80-channel-conversation-record.md) | Personal-channel history, v1.88 member threads across verified DMs and the workbench, and summary continuation |
| [features/feature-inventory.md](features/feature-inventory.md) | Complete feature inventory — one table row per shipped capability, grouped by area (also in `zh-TW/` and `ja-JP/`) |
| [features/01-prediction-driven-evolution.md](features/01-prediction-driven-evolution.md) | Prediction-driven evolution — 90% zero-cost conversations |
| [features/03-confidence-router.md](features/03-confidence-router.md) | Confidence router & local inference — smart model selection |
| [features/04-file-based-ipc.md](features/04-file-based-ipc.md) | File-based IPC — zero-dependency agent communication |
| [features/05-security-defense.md](features/05-security-defense.md) | Security defense — the four live guards and what none of them covers |
| [features/07-account-rotation.md](features/07-account-rotation.md) | Multi-account rotation — intelligent credential scheduling |
| [features/08-browser-automation.md](features/08-browser-automation.md) | Browser automation & computer use — two fetch tools, an optional browser server and computer-use sessions driven through eight `computer_*` MCP tools; no auto-router |
| [features/09-behavioral-contracts.md](features/09-behavioral-contracts.md) | Behavioral contracts — machine-enforceable agent boundaries, red-team coverage ledger (11 techniques, `--emit-evals`) |
| [features/10-cognitive-memory.md](features/10-cognitive-memory.md) | Cognitive memory — human-inspired memory with forgetting |
| [features/11-token-compression.md](features/11-token-compression.md) | Prompt budget enforcement — estimate, three stages, or refuse |
| [features/12-industry-templates.md](features/12-industry-templates.md) | Industry templates & Odoo ERP bridge |
| [guides/member-self-create.md](guides/member-self-create.md) · [繁體中文](guides/zh-TW/member-self-create.md) · [日本語](guides/ja-JP/member-self-create.md) | Create and delete your own AI employee (Enterprise members and managers) |
| [features/13-multi-runtime.md](features/13-multi-runtime.md) | Multi-runtime agent execution — Claude / Codex / Grok / OpenAI-compatible (Gemini CLI removed) |
| [features/14-voice-pipeline.md](features/14-voice-pipeline.md) | Voice pipeline — STT/TTS over two separately-wired paths |
| [features/15-skill-lifecycle.md](features/15-skill-lifecycle.md) | Skill lifecycle engine — 6-stage automated extraction |
| [features/16-session-memory-stack.md](features/16-session-memory-stack.md) | Session memory stack — pinned instructions + snowball recap + key facts |
| [features/17-wiki-knowledge-layer.md](features/17-wiki-knowledge-layer.md) | Wiki knowledge layer — L0-L3 trust-weighted auto-injection |
| [features/19-agent-client-protocol.md](features/19-agent-client-protocol.md) | Agent Client Protocol — `duduclaw acp` (ACP v1 for IDE panels: Zed / JetBrains / nvim) + `duduclaw acp server` (A2A over stdio) |
| [features/20-memory-intelligence.md](features/20-memory-intelligence.md) | Memory intelligence — temporal facts + reflexion loop + batch fetch |
| [features/23-autopilot-engine.md](features/23-autopilot-engine.md) | Autopilot rule engine — event-driven automation + circuit breaker |
| [features/24-task-board.md](features/24-task-board.md) | Task Board & Activity Feed — agent-as-teammate task management |
| [features/25-identity-resolution.md](features/25-identity-resolution.md) | Identity resolution — WikiCache / Notion / Chained providers |
| [features/26-mcp-http-sse.md](features/26-mcp-http-sse.md) | MCP HTTP/SSE transport — Bearer-authed REST + SSE |
| [features/27-pty-pool-runtime.md](features/27-pty-pool-runtime.md) | One-shot PTY invocation — give a CLI a real terminal (session pool removed 2026-09) |
| [features/28-live-forking.md](features/28-live-forking.md) | Live run forking — parallel branches, AI judge, filtered copies and actual adoption of retained branches |
| [features/29-evolution-events.md](features/29-evolution-events.md) | Evolution events — black-box recorder with batch+retry delivery |
| [features/30-custom-widgets.md](features/30-custom-widgets.md) | Custom dashboard widgets — sandboxed HTML cards, AI-guided authoring, instance sharing |
| [features/31-office-document-suite.md](features/31-office-document-suite.md) | Office document suite — real docx/xlsx/pptx/pdf output, DELIVER protocol, archive + preview |
| [features/32-expert-packs.md](features/32-expert-packs.md) | Expert packs — installable AI teams, built-in catalog, LLM-guided authoring, org placement |
| [features/33-os-native-perception.md](features/33-os-native-perception.md) | OS-native perception & proactive care — sensing, footprint memory, care checks, automations |
| [features/34-goal-loop.md](features/34-goal-loop.md) | Autonomous goal loop — MAV acceptance, round state and cost ledger, weekly survival report with sample limits |
| [features/35-photo-desktop-pet.md](features/35-photo-desktop-pet.md) | Photo → desktop pet — local pixel-art pipeline + wander engine |
| [features/36-recording-to-skill.md](features/36-recording-to-skill.md) | Recording → skill — approval-gated skill drafts from browser/desktop recordings |
| [features/37-delegation-isolation.md](features/37-delegation-isolation.md) | Delegation isolation — who can hand work to whom, decided by the reports_to tree, departments, and a white-list |
| [features/38-aee-playbook-evolution.md](features/38-aee-playbook-evolution.md) | Agentic Evolution Engine + playbook — SOUL.md becomes read-only; the playbook learns and retires rule by rule |
| [features/39-calibrated-forward-model.md](features/39-calibrated-forward-model.md) | Calibrated forward model + held-out learning gate — Brier/RPS scoring, Murphy decomposition, luck-vs-skill labels |
| [features/40-notification-governance.md](features/40-notification-governance.md) | Notification governance — four-level escalation ladder, quiet-hour deferral, daily digest, action-rate metrics |
| [features/41-resident-sensing.md](features/41-resident-sensing.md) | Resident sensing — external data streams (http_poll / command / file_tail / websocket) wake agents only on rule hits |
| [features/42-human-takeover.md](features/42-human-takeover.md) | Human takeover — an admin speaking in a channel silences the AI for that conversation until hand-back (`/takeover` lifecycle) |
| [features/43-telegram-miniapp.md](features/43-telegram-miniapp.md) | Telegram Mini App approval card — full approval details + decision inside Telegram, HMAC-verified `initData` (spike, off by default) |
| [features/44-working-state.md](features/44-working-state.md) | Working state — authoritative cross-wake state per agent; tool-only writes with reasons, CAS protection, TTL rules |
| [features/45-local-model-marketplace.md](features/45-local-model-marketplace.md) | Local model marketplace — purpose-based picker, hardware-fit lights, one-click install |
| [features/46-belief-loop.md](features/46-belief-loop.md) | Belief loop — structured predictions about the outside world, deterministically scored against reality |
| [features/47-agent-mail.md](features/47-agent-mail.md) | Agent Mail — per-agent inbox (Gmail / drop folder); outbound mail always requires human confirmation |
| [features/48-goal-intent-router.md](features/48-goal-intent-router.md) | Goal intent router — chat channels notice task delegation and offer to create a goal; never auto-created |
| [features/49-code-security-audit.md](features/49-code-security-audit.md) | Code security audit — `duduclaw secaudit`: static scanners + AI deep audit with threat model and pre-check + adversarial review + coverage ledger + report validator + sandboxed PoC |
| [features/50-duduclaw-os-appliance.md](features/50-duduclaw-os-appliance.md) | DuDuClaw OS appliance — bootable image, LAN dashboard onboarding, device page, sysd privilege separation, webhook relay |
| [features/51-os-keyboard-shortcuts.md](features/51-os-keyboard-shortcuts.md) | DuDuClaw OS keyboard shortcuts — global compositor bindings, shell UI, first-run setup, lock screen |
| [features/52-desktop-edition.md](features/52-desktop-edition.md) | DuDuClaw OS desktop edition — one machine shared by a person and the AI: shadow workspace, human input always wins, explicit hand-back, off-by-default co-driving |
| [features/53-local-models.md](features/53-local-models.md) | Local models on the device — six verified GGUFs served by the image's llama.cpp `llama-server`, one click to download and one to switch on; hybrid by default |
| [features/54-finetune.md](features/54-finetune.md) | Fine-tuning and post-training — curate the dataset from stored conversations/tasks/approvals here, train on a remote GPU host or Together, import the GGUF/LoRA back into the local models directory; never trains locally |
| [features/55-data-sources.md](features/55-data-sources.md) | Data sources & native DB connector — a registry any `db_field` rule can bind to, an MCP proxy that redacts a customer's own external MCP servers, and a first-party read-only PostgreSQL/MySQL/SQLite connector (`duduclaw-db`) with four MCP tools; custom rule sets (keyword list or pattern, no regex required, importable TOML rule packs, paste-examples-to-pattern) and on-device AI detection of names / addresses / dates / account numbers (OpenAI Privacy Filter via ONNX Runtime, opt-in model download) |
| [features/56-team-as-agent.md](features/56-team-as-agent.md) | Team as employee — four roles (規劃/執行/審核/合成) inside one AI employee, each bound to its own `(runtime, model, effort)`; `[team] enabled` is on by default, but an unconfigured `[team.roles]` still runs Solo because executor and verifier cascade onto one model and the "verifier must not share the executor's model family" rule refuses it. Zero-LLM decomposability gate, first-batch runtime allowlist, `TaskPacket` as the only cross-role handoff, and the measured role×model matrix read as a prior for an unset role model |
| [features/57-ucci-calibrated-cascade.md](features/57-ucci-calibrated-cascade.md) | UCCI calibrated cascade — experimental, opt-in local-routing tier: an isotonic-calibrated router (top-2 token margin uncertainty) can replace the legacy post-hoc `g = sigmoid(α·p̄+β)` gate for LocalFast/LocalStrong; fitted offline by `scripts/ucci_fit.py`/`ucci_pair.py`, off by default |
| [features/58-night-engine.md](features/58-night-engine.md) | Night engine — idle-window memory tidy-up (N1 sleep-time compute / N2 prefetch on the utility model, N3 schema induction / N4 recurrence-gated consolidation deterministic); per-agent enablement, plus global `[night] llm_enabled` for N1/N2, per-pass spend cap + daily circuit breaker; productive passes appear in Activity Feed |
| [features/59-local-proxy.md](features/59-local-proxy.md) | `duduclaw proxy` — OpenAI-compatible localhost endpoint lending the account pool to Aider / Cline / Codex; Bearer key mandatory, loopback default, per-IP rate limit, OAuth subscription seats explicitly not forwardable |
| [features/60-discovery.md](features/60-discovery.md) | Discovery — approved workspace IDs, approval, tree/cost evidence, verified downloads and zero-LLM held-out replay; [繁體中文](features/zh-TW/60-discovery.md) / [日本語](features/ja-JP/60-discovery.md) |
| [features/61-odoo-livechat.md](features/61-odoo-livechat.md) | Odoo website live chat — AI employees answer visitors as a Live Chat operator, audience rules (分眾) pick the employee, Odoo-native human takeover and handoff; [繁體中文](features/zh-TW/61-odoo-livechat.md) / [日本語](features/ja-JP/61-odoo-livechat.md) |
| [features/62-calling-ai-staff.md](features/62-calling-ai-staff.md) | Calling AI staff with `@` — per-message routing limited to the employees the sender may call, `@` list (WebChat popup, LINE quick replies, Telegram buttons), one-shot call, mention-only groups, `[channels] public_trigger`; [繁體中文](features/zh-TW/62-calling-ai-staff.md) / [日本語](features/ja-JP/62-calling-ai-staff.md) |
| [features/63-knowledge-base.md](features/63-knowledge-base.md) | Document knowledge base — collections with per-collection permissions, sandboxed document extraction, keyword and meaning-based (vector) search with page / row locations, pinned local embedding models and opt-in cloud embeddings, read-only `knowledge_*` MCP tools, `duduclaw knowledge eval`; [繁體中文](features/zh-TW/63-knowledge-base.md) / [日本語](features/ja-JP/63-knowledge-base.md) |
| [features/64-thinking-display.md](features/64-thinking-display.md) | Thinking display — live "thinking… N s" timer in WebChat for every runtime, masked thinking summaries for signed-in users only, `[thinking]` and `[model] show_thinking`; [繁體中文](features/zh-TW/64-thinking-display.md) / [日本語](features/ja-JP/64-thinking-display.md) |
| [features/65-thinking-sources.md](features/65-thinking-sources.md) | Where thinking comes from — which runtimes report thinking and when a request changes; [繁體中文](features/zh-TW/65-thinking-sources.md) / [日本語](features/ja-JP/65-thinking-sources.md) |
| [features/66-thinking-in-messaging-apps.md](features/66-thinking-in-messaging-apps.md) | Thinking display in messaging apps — timer and masked summary per platform, who sees what; [繁體中文](features/zh-TW/66-thinking-in-messaging-apps.md) / [日本語](features/ja-JP/66-thinking-in-messaging-apps.md) |
| [features/67-assigning-tasks.md](features/67-assigning-tasks.md) | Assigning tasks from a chat — `/交辦 @employee task` (`/assign`, `／交辦`) creates a goal task with `on_behalf_of`, who may assign to whom, the one-message wait after `/交辦 @name`, `/交辦 狀態`, progress back to the chat, "Assigned by me" on the Goals page, scheduled and recurring assignments (`|| 時間:每週一 9:00`, `/交辦 排程`, re-checked at every run), the dashboard 交辦任務 page (`/assign`, `tasks.skill_assign`, attachments), audit events; [繁體中文](features/zh-TW/67-assigning-tasks.md) / [日本語](features/ja-JP/67-assigning-tasks.md) |
| [features/live-forking.md](features/live-forking.md) | Live forking usage scenarios — when to use, when not to, vs `duduclaw eval` |
| [features/68-manager-team-history.md](features/68-manager-team-history.md) | Read-only team conversations — Enterprise backend API (v1.76.0), live reporting-line checks, masked external conversations, activation window, mandatory audit and limits; [繁體中文](features/zh-TW/68-manager-team-history.md) / [日本語](features/ja-JP/68-manager-team-history.md) |
| [features/69-egress-guard.md](features/69-egress-guard.md) | per-turn outgoing data guard for platform and third-party MCP tools; [繁體中文](features/zh-TW/69-egress-guard.md) / [日本語](features/ja-JP/69-egress-guard.md) |
| [features/70-credential-audit.md](features/70-credential-audit.md) | conversation credential metadata and masking; [繁體中文](features/zh-TW/70-credential-audit.md) / [日本語](features/ja-JP/70-credential-audit.md) |
| [features/71-control-room.md](features/71-control-room.md) | Terminal control room — what `duduclaw tui` is for, the three ways to stop work, trust boundaries, verified terminals |
| [features/72-group-context.md](features/72-group-context.md) | Opt-in group context and Discord employee choices ([繁體中文](features/zh-TW/72-group-context.md), [日本語](features/ja-JP/72-group-context.md)) |
| [features/73-meeting-transcripts.md](features/73-meeting-transcripts.md) | Meeting recordings to Taiwan Traditional Chinese transcripts, timestamps, provider privacy and limits; [繁體中文](features/zh-TW/73-meeting-transcripts.md) / [日本語](features/ja-JP/73-meeting-transcripts.md) |
| [features/74-ag-ui.md](features/74-ag-ui.md) | AG-UI 1.0 HTTP/SSE frontend endpoint, account-bound conversations and approval interrupts; [繁體中文](features/zh-TW/74-ag-ui.md) / [日本語](features/ja-JP/74-ag-ui.md) |
| [features/75-compliance-reports.md](features/75-compliance-reports.md) | Enterprise Admin compliance reports: recorded outbound decisions, approvals, action reviews and data-source accesses; [繁體中文](features/zh-TW/75-compliance-reports.md) / [日本語](features/ja-JP/75-compliance-reports.md) |
| [features/77-protected-mode.md](features/77-protected-mode.md) | Native Linux protected mode (planned for a later release): Personal and Shared employees, connectors, retire/restore/adopt/purge rules, recording gate, what still needs a real host. Not available in v1.82.0, where the protected service runs as in v1.80; [繁體中文](features/zh-TW/77-protected-mode.md) / [日本語](features/ja-JP/77-protected-mode.md) |
| [features/78-action-claim-check.md](features/78-action-claim-check.md) | Action claim check: mail / calendar / sheets / docs / tasks completion claims in chat replies checked against the same conversation's tool records, the two notice texts, who sees them, `[action_claims] mode` (default `notice`) and known limits; [繁體中文](features/zh-TW/78-action-claim-check.md) / [日本語](features/ja-JP/78-action-claim-check.md) |
| [features/79-admin-ai-settings.md](features/79-admin-ai-settings.md) | Administrator AI settings — bulk everyday settings with proposer-only dashboard confirmation |
| [features/79-department-managers.md](features/79-department-managers.md) | Enterprise department grants for schedules, automation rules, skills and usage; main AI employee access list, protected-mode requirement and current limits; [繁體中文](features/zh-TW/79-department-managers.md) / [日本語](features/ja-JP/79-department-managers.md) |
| [features/80-channel-conversation-record.md](features/80-channel-conversation-record.md) | Personal messaging history and member threads — verified DM bindings, time cutoffs, audit, workbench live updates and new-WebChat summary/transcript continuation; [繁體中文](features/zh-TW/80-channel-conversation-record.md) / [日本語](features/ja-JP/80-channel-conversation-record.md) |
| [features/82-company-tools.md](features/82-company-tools.md) | Company tools — one list for built-in integrations and third-party tools, assignment to AI employees, company vs per-member accounts, Tool accounts, permission-table rows, old-link redirects, Personal edition; [繁體中文](features/zh-TW/82-company-tools.md) / [日本語](features/ja-JP/82-company-tools.md) |
| [features/83-native-session-resume.md](features/83-native-session-resume.md) | Codex / Grok native conversation resume — admin-only per-employee switch, sandbox requirement, plaintext-window risk, resend reasons, deletion and retention, old Grok data cleanup; [繁體中文](features/zh-TW/83-native-session-resume.md) / [日本語](features/ja-JP/83-native-session-resume.md) |
| [features/84-owner-ask.md](features/84-owner-ask.md) | AI asks the owner — `ask_owner` question cards, defaults and timeouts, admin settings, home page statistics, `goal_ask` deprecation; [繁體中文](features/zh-TW/84-owner-ask.md) / [日本語](features/ja-JP/84-owner-ask.md) |
| [features/85-answer-streaming.md](features/85-answer-streaming.md) | AI replies that appear as they are written — web chat and Console streaming, work process area, engine support (Grok per official format, not live-tested), `[webchat] stream_reply` and per-employee opt-out, fallback and safety resets, `assistant_chunk` / `assistant_stream_reset`; [繁體中文](features/zh-TW/85-answer-streaming.md) / [日本語](features/ja-JP/85-answer-streaming.md) |
| [features/87-google-auto-setup.md](features/87-google-auto-setup.md) | Google Account Auto-Setup & Step-Card Guided Onboarding (planned for `v1.90.0`; not available in `v1.89.0`) — headed browser `RM-247` setup with 3 human checkpoints, Zero-Exposure JSON capture and dual-side redaction, closed `BrowserFamily` Tauri native launcher (`google_headed_browser_*`, `main`-window-only ACL, Unix `O_NOFOLLOW`), and fail-closed Personal vs. Enterprise handoff; [繁體中文](features/zh-TW/87-google-auto-setup.md) / [日本語](features/ja-JP/87-google-auto-setup.md) |
| [features/erp-support-matrix.md](features/erp-support-matrix.md) | ERP / CRM support matrix — sales-facing coverage table |

---

## Format Specifications

Open standards that define the DuDuClaw agent ecosystem.

| Document | Description | Status |
|----------|-------------|--------|
| [spec/agent-file-spec.md](spec/agent-file-spec.md) | DuDuClaw Agent File v1: schema, portability, preview, export and privacy | Draft |
| [spec/soul-md-spec.md](spec/soul-md-spec.md) | SOUL.md agent identity format v1.0 | Draft |
| [spec/contract-toml-spec.md](spec/contract-toml-spec.md) | CONTRACT.toml behavioral boundary format v1.0 | Draft |
| [spec/contract-toml-schema.json](spec/contract-toml-schema.json) | CONTRACT.toml JSON Schema | Draft |
| [spec/skill-md-spec.md](spec/skill-md-spec.md) | SKILL.md format — YAML frontmatter fields parsed into `SkillMeta`, the `<skill-name>/SKILL.md` and flat `<skill>.md` layouts | Draft |
| [spec/expert-pack-spec.md](spec/expert-pack-spec.md) | Expert Pack format v1.0 — 可攜「完整 AI 員工/團隊」單位：layout、expert.toml 欄位、安裝語意（拓撲/深合併/hooks 隔離）、與 SKILL.md/AGENTS.md/.af/agent card 的互補定位與映射 | Draft |
| [spec/task-packet.md](spec/task-packet.md) | TaskPacket format v1.0 — the only cross-role handoff type inside a team-as-employee: field table, caps (12×200-char constraints, 16 KB whole-packet reject-never-truncate), the deliberately-absent field list, a worked JSON example, the `team_handoff` MCP tool (params, refusal codes, on-disk path, audit/provenance side effects) and the never-trim section headers | Draft |
| [spec/reversible-context-ccr.md](spec/reversible-context-ccr.md) | Reversible context retrieval (CCR) — scope/lease model for compressing a tool result into a preview while the original stays retrievable only to the same principal, until the bound source is revoked | Draft |
| [spec/support-pilot-data-contract.md](spec/support-pilot-data-contract.md) | Support-queue pilot data contract — the ticket/staffing export shape the decision twin and its synthetic/operator-upload validation paths both consume | Draft |
| [spec/causal-evidence-graph.md](spec/causal-evidence-graph.md) | Scoped causal claims, reviewed DAGs, estimator gates, and observational limits | Draft |
| [spec/support-decision-twin.md](spec/support-decision-twin.md) | Support queue pilot data dictionary, transition model, and calibration gates | Draft |

## Architecture & Technical Reference

| Document | Description | Status |
|----------|-------------|--------|
| [architecture/overview.md](architecture/overview.md) | System architecture overview | Current |
| [architecture/native-linux-isolation.md](architecture/native-linux-isolation.md) | Native Linux isolation implementation: egress and DNS, execution backends and spawn inventory, package boundaries, integration status and pending acceptance | Planned for a later release; not enabled in v1.82.0 |
| [architecture/native-linux-isolation-security-fixes-2026-11-05.md](architecture/native-linux-isolation-security-fixes-2026-11-05.md) | Security review fixes for the native Linux isolation components (2026-11-05) | Planned for a later release; not enabled in v1.82.0 |
| [architecture/native-linux-isolation-tools.md](architecture/native-linux-isolation-tools.md) | Package D: exact tool routes and intentional restrictions | Planned for a later release; not live acceptance |
| [architecture/extension-gates.md](architecture/extension-gates.md) | Extension RPC/HTTP and third-party MCP boundaries; Odoo Live Chat and voice entry-point inventory; pilot entry-point inventory and unwired ModuleLease core spike | Current (v1.81.0 spike) |
| [architecture/evolution-engine.md](architecture/evolution-engine.md) | Evolution Engine — Prediction + AEE/Playbook (the only evolution path; the legacy SOUL.md rewrite path was removed) + Cognitive Memory | Current |

## Design Proposals (RFC / ADR)

| Document | Description |
|----------|-------------|
| [rfc/RFC-21-identity-credential-isolation.md](rfc/RFC-21-identity-credential-isolation.md) | Identity resolution & per-agent credential isolation |
| [rfc/RFC-21-operator-guide.md](rfc/RFC-21-operator-guide.md) | RFC-21 operator migration playbook |
| [rfc/RFC-22-multi-agent-coordination-principles.md](rfc/RFC-22-multi-agent-coordination-principles.md) | Multi-agent coordination principles |
| [rfc/RFC-24-decision-continuity.md](rfc/RFC-24-decision-continuity.md) | Cross-session decision/proposal durability (fixes session-chain breakage) |
| [rfc/RFC-26-deep-agents-alignment.md](rfc/RFC-26-deep-agents-alignment.md) | Deep-agents / live-forking alignment |
| [rfc/RFC-27-personal-edition-concurrency-cap.md](rfc/RFC-27-personal-edition-concurrency-cap.md) | Personal-edition concurrency cap — cross-process limit on in-flight goal dispatches |
| [rfc/RFC-28-duduclaw-tui.md](rfc/RFC-28-duduclaw-tui.md) | DuDuClaw control room (`duduclaw tui`) — terminal client for autonomous employees, autonomy pause, live events |
| [adr/ADR-002-x-duduclaw-capability-negotiation.md](adr/ADR-002-x-duduclaw-capability-negotiation.md) | ACP capability negotiation decision |
| [adr/ADR-003-excluded-channels.md](adr/ADR-003-excluded-channels.md) | Excluded channels (Signal / personal WeChat / Viber) |
| [adr/ADR-004-erp-connector-abstraction.md](adr/ADR-004-erp-connector-abstraction.md) | ERP connector abstraction (`trait ErpConnector`) |
| [adr/ADR-005-document-export.md](adr/ADR-005-document-export.md) | Document export selection (md → Slide / Word / PPT / PDF) |
| [adr/ADR-006-local-ocr.md](adr/ADR-006-local-ocr.md) | Local OCR for sensitive images — measure before choosing |
| [adr/ADR-007-board-governance-mode.md](adr/ADR-007-board-governance-mode.md) | CEO/Board governance mode — opt-in, off by default |

## Planning (TODO)

| Document | Description |
|----------|-------------|
| [todo/TODO-reversible-context-causal-simulation.md](todo/TODO-reversible-context-causal-simulation.md) | Reversible context retrieval, causal evidence graph, and versioned strategy simulation implementation checklist |
| [todo/TODO-client-ws-protocol-mismatch.md](todo/TODO-client-ws-protocol-mismatch.md) | 🟠 VS Code / Chrome / Stream Deck send JSON-RPC 2.0 frames the gateway's `WsFrame` protocol rejects — every dashboard RPC dies as a misleading "connection closed" |
| [todo/TODO-agent-toml-silent-skip.md](todo/TODO-agent-toml-silent-skip.md) | 🟠 One missing `agent.toml` field drops the whole agent with a single WARN — `agents.list` goes empty and `FirstRunGate` shows a working install as brand-new |
| [todo/TODO-agent-honesty.md](todo/TODO-agent-honesty.md) | Agent honesty / anti-hallucination tasks |
| [todo/TODO-agent-cross-invocation-continuity.md](todo/TODO-agent-cross-invocation-continuity.md) | Agent 跨 invocation 行動連續性（否認/遺忘自己排程時的行動）修復 |
| [todo/TODO-dispatch-run-visibility.md](todo/TODO-dispatch-run-visibility.md) | 排程／派工執行紀錄可觀測性——cron 路徑不落 run 紀錄，RunsPage 只看得到頻道對話 |
| [todo/TODO-skill-extraction-cron-path.md](todo/TODO-skill-extraction-cron-path.md) | 技能萃取的排程路徑——cron 場景無使用者回饋，成功訊號分級（判官 accept/成功 run）替代方案已定向 |
| [todo/TODO-cron-scheduler-sleep-drift.md](todo/TODO-cron-scheduler-sleep-drift.md) | CronScheduler 宿主睡眠後永久停擺（monotonic 漂移、健康檢查測不到的靜默失效）——wall-clock 對齊修法定向 |
| [todo/TODO-rfc24-decision-continuity.md](todo/TODO-rfc24-decision-continuity.md) | RFC-24 decision-continuity implementation tracking |
| [todo/TODO-rfc26-live-forking.md](todo/TODO-rfc26-live-forking.md) | RFC-26 live-forking implementation tracking |
| [todo/TODO-telegram-reply-context.md](todo/TODO-telegram-reply-context.md) | Telegram 回覆/引用訊息內容遺失（reply_to_message 未解析）修復 |
| [todo/TODO-channel-quote-context-remaining.md](todo/TODO-channel-quote-context-remaining.md) | 其餘通道引用/回覆上下文缺口（全通道掃描結果）追蹤 |
| [todo/TODO-gateway-store-reopen-per-rpc.md](todo/TODO-gateway-store-reopen-per-rpc.md) | gateway 三個 SQLite store 每次 dashboard RPC 都重開（日誌噪音；已排除洩漏嫌疑） |
| [todo/TODO-ai-runtimes-2026-09.md](todo/TODO-ai-runtimes-2026-09.md) | 全 runtime 開箱即用、本地模型、微調介面（2026-09）：決策紀錄與 WP-A～WP-F 工作單元規格／完成狀態 |
| [todo/TODO-genspark-workspace-shell.md](todo/TODO-genspark-workspace-shell.md) | 「工作空間」雙層體驗（消費級外殼＋進階儀表板）與桌面 app 的實作追蹤 |

## User & Developer Guides

New: [Add teammates and first login](guides/user-management-and-first-login.md) · [繁體中文](guides/zh-TW/user-management-and-first-login.md) · [日本語](guides/ja-JP/user-management-and-first-login.md).

| Document | Description | Status |
|----------|-------------|--------|
| [guides/tui.md](guides/tui.md) | Terminal control room with decision cards and streaming inbox; password or OTP login, SSH, security limits, settings and keys ([zh-TW](guides/zh-TW/tui.md), [ja-JP](guides/ja-JP/tui.md)) | Current |
| [guides/memory-and-knowledge.md](guides/memory-and-knowledge.md) | 記憶與知識庫完整使用說明（兩者差異、知識庫寫入/分類/L0–L3 層級、自動帶入 vs 主動搜尋、記憶刪除、FAQ） | Current |
| [guides/memory-convert-script.md](guides/memory-convert-script.md) | Converting existing Simplified-Chinese memories to Traditional Chinese with `duduclaw memory convert-script` (v1.84.0): preview, `--yes`, `--agent`/`--all`, restore file and `--restore`, what is and is not converted ([zh-TW](guides/zh-TW/memory-convert-script.md), [ja-JP](guides/ja-JP/memory-convert-script.md)) | Current |
| [guides/memory-vs-knowledge.html](guides/memory-vs-knowledge.html) | 記憶 vs 知識庫（終端使用者版，自包含 HTML，可直接寄給客戶；WP5c 全自動分流上線後改寫） | Current |
| [guides/goal-loop.md](guides/goal-loop.md) | 自主目標迴圈（`/goal` 入口、AutonomyLevel 五級、`[goal_loop]`/`[dispatch]`/`[dispatch_guard]` 設定、needs_human 按鈕） | Current |
| [guides/reviewable-workflow-drafts.md](guides/reviewable-workflow-drafts.md) | 審查證據與工作流程草稿（擷取快照、接受最新快照、五種試跑與負面案例規則、送審與管理者核准、私有任務的可見對象與通知、啟用後的執行與暫停；另有 [zh-TW](guides/zh-TW/reviewable-workflow-drafts.md)、[ja-JP](guides/ja-JP/reviewable-workflow-drafts.md)） | Current |
| [guides/topology-evolution.md](guides/topology-evolution.md) | 半自動拓撲演化（D5，human-gated 路由改派提案、`[topology_evolution]` 設定、觀察期自動回滾、`topology.list` RPC） | Current |
| [guides/line-touch-nfc.md](guides/line-touch-nfc.md) | 實體觸點：QR 桌牌列印、自製 NFC 桌牌（NTAG213 寫入/鎖定）、LINE Touch readiness 檢查清單（藍盾認證＋OA Shop 標籤時程） | Current |
| [guides/agent-config-import.md](guides/agent-config-import.md) | 從其他平台匯入 AI 員工（豆包夥伴安裝包、OpenClaw、Hermes、AGENTS.md／CLAUDE.md／GEMINI.md、Claude Code／Copilot 子代理、Dify 應用 .yml）：支援格式、每個檔案的去處、技能停用與核准、安全措施、復原；另有 [zh-TW](guides/zh-TW/agent-config-import.md)、[ja-JP](guides/ja-JP/agent-config-import.md) | Current |
| [guides/build-your-own-pack.md](guides/build-your-own-pack.md) | Expert pack 創作教學（最小可用包 10 分鐘、本機測試迴路、團隊/wiki/requires 進階、convert-teams/claude-plugin 轉出、品質建議） | Current |
| [guides/shortcuts-and-wearables.md](guides/shortcuts-and-wearables.md) | 手腕與穿戴：Apple Watch 捷徑打 HTTP API、Bee=外部 MCP 純設定、Omi/Plaud webhook→`/ingest/transcript` 直灌記憶 | Current |
| [guides/remote-mcp.md](guides/remote-mcp.md) | Remote MCP：claude.ai 自訂連接器直連自家 DuDuClaw（標準 `/mcp` 端點＋OAuth 2.1 流程、scope 收斂模型、tunnel 部署與撤銷） | Current |
| [guides/hardware-requirements.md](guides/hardware-requirements.md) | DuDuClaw OS 硬體需求與相容性指南（硬性條件 x86-64+AVX2／UEFI／SSD、最低/建議/舒適配置表、自組 PC 相容性檢查清單、x86 筆電評估、推薦迷你主機 N100/N305/8845HS、驅動缺口 MT7927/RTL8125、樹莓派/Arduino/ESP32 為何跑不了 OS＋作為 resident sensing 感測端點的接入方式、兩層總矩陣、為何不能用 ARM/Mac 模擬、燒 USB 而非光碟） | Current |
| [guides/remote-gpu-host.md](guides/remote-gpu-host.md) | 遠端 GPU 主機準備指南（Ubuntu + CUDA 驅動、venv 安裝 LLaMA-Factory、工作目錄、選用 llama.cpp 轉 GGUF、SSH 金鑰授權與 `BatchMode` 驗證、表單欄位對照、先跑乾跑、template 對照表、故障排除） | Current |
| guides/app-compat.md | 已移至 DuDuClaw-OS repo `docs/guides/app-compat.md`（2026-09-29） | Moved |
| [guides/deprecations.md](guides/deprecations.md) | 棄用與移除總表（v1.69.0 已移除：`shared_wiki_*`→`wiki_* scope`、`schedule_task`→`tasks_create schedule`、`skill_bank_search`→`skill_search source`、舊 CLI 拼法與 `expert install`、`[dispatch] judge` 的 `evaluator_only`／`human_only`；Gemini CLI runtime 已移除；仍在棄用期：板模舊格式（未訂版號）；v1.84.0 沒有棄用期的行為變更：Grok／CLI 員工背景工作不再自動交給 Claude、逾時不再換引擎） | Current |
| [guides/desktop-build.md](guides/desktop-build.md) | Desktop app — local build guide (Tauri 2 shell running the gateway as a sidecar) | Current |
| [guides/desktop-release.md](guides/desktop-release.md) | Desktop app — release, signing and auto-update pipeline | Current |
| [guides/desktop-unblock.md](guides/desktop-unblock.md) | Desktop app — what the remaining blocked items need (toolchain, credentials, a second machine) | Current |
| [guides/workforce-analytics.md](guides/workforce-analytics.md) | Workforce analytics — per-user and per-channel AI usage and cost | Current |
| [guides/editions.md](guides/editions.md) | Personal vs Enterprise edition comparison (limits, management surfaces, what decides the edition, how to upgrade; [zh-TW](guides/zh-TW/editions.md), [ja-JP](guides/ja-JP/editions.md)) | Current |
| [guides/deployment-guide.md](guides/deployment-guide.md) | Production deployment (Tailscale/ngrok/Docker/systemd) | Current |
| [guides/macos-folder-access.md](guides/macos-folder-access.md) | macOS folder access (privacy consent) after an update: the signed `DuDuClaw Gateway.app` (v1.81.0) keeps grants across updates, moving a bare-binary gateway into the app, why macOS asks again, how to re-grant, where to keep work files and `DUDUCLAW_HOME`, Full Disk Access trade-offs, enterprise PPPC profile, install.sh vs npm ([zh-TW](guides/zh-TW/macos-folder-access.md), [ja-JP](guides/ja-JP/macos-folder-access.md)) | Current |
| [guides/development-guide.md](guides/development-guide.md) | Developer setup, agent development, browser automation | Current |
| [guides/mcp-call-lifetimes.md](guides/mcp-call-lifetimes.md) | Host API reference for scoped MCP HTTP authority and operation lifetime ([zh-TW](guides/zh-TW/mcp-call-lifetimes.md), [ja-JP](guides/ja-JP/mcp-call-lifetimes.md)); Gateway/provider integration is separate | Current (v1.76.0) |
| [guides/custom-mcp-tool.md](guides/custom-mcp-tool.md) | Extending MCP tools — step-by-step guide | Current |
| [guides/dashboard-settings.md](guides/dashboard-settings.md) | 儀表板設定對照（v1.68.0）：每個開關的頁面位置、寫入的設定鍵、是否需要重啟；AI 員工編輯頁欄位與管理員限定欄位；`[permissions]` 生效與開機遷移；「設定檔進階編輯」（遮罩、驗證、備份、稽核、衝突偵測）（also in `zh-TW/` and `ja-JP/`） | Current |
| [guides/mcp-standalone.md](guides/mcp-standalone.md) | 單獨使用 MCP server（不裝 gateway）：`duduclaw mcp init` 為 Claude Code／Codex／Cursor 簽發金鑰並寫好設定、24 個記憶與 wiki 工具、實測的 scope 對照表、升級到完整平台、MCP Registry 上架（also in `zh-TW/` and `ja-JP/`） | Current |
| [guides/mcp-tools.md](guides/mcp-tools.md) | `tools/list` 宣告面（O7）：依呼叫者能力裁剪的規則表、`notifications/tools/list_changed`、200-byte 說明預算與唯一例外，以及從說明搬出的長版細節（`codrive_run` 三段階梯、`working_state_handoff` 結構化模式、`skill_search` source、`evolution_toggle` 停滯子欄位） | Current |
| [guides/mcp-ecosystem.md](guides/mcp-ecosystem.md) | More MCP tools: official MCP Registry search and install, native remote MCP servers with OAuth 2.1 / bearer sign-in (`duduclaw mcp-remote-bridge`, encrypted token store, replaces `npx mcp-remote`), Zapier / Composio aggregator cards (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/mcp-bridge.md](guides/mcp-bridge.md) | Mounting external MCP servers (`[[mcp.external]]`, stdio + Streamable HTTP `url` mounts) + `secret://`/`bearer_token` credentials + per-SaaS recipes (Gmail/Plane/Chatwoot/Invoice Ninja/WooCommerce) | Current |
| [guides/google-setup.md](guides/google-setup.md) · [繁中](guides/zh-TW/google-setup.md) · [日本語](guides/ja-JP/google-setup.md) | Google 連線權威 SOP：四種情況、三條路徑、精靈、逐服務驗證、Testing 到期與遠端 SSH 轉送 | Current |
| [guides/google-mcp.md](guides/google-mcp.md) | Google 官方 remote MCP 掛載（**進階選項**：`preset = "google:<svc>"`、preview 資格與不可出貨條款、與原生工具的覆蓋對照） | Current |
| [guides/docuseal.md](guides/docuseal.md) | DocuSeal 簽署工作流（掛載 DocuSeal 官方 MCP server、cloud 走 REST、webhook 驗簽） | Current |
| [guides/professional-software.md](guides/professional-software.md) | 專業軟體整合（Photoshop / AutoCAD 社群 MCP）：支援矩陣、per-agent `.mcp.json` 安裝、capability 治理、ezdxf 降級、RCE 風險聲明 | Current |
| [guides/google-workspace.md](guides/google-workspace.md) · [繁中](guides/zh-TW/google-workspace.md) · [日本語](guides/ja-JP/google-workspace.md) | Google 八服務、十九工具的參考與安全模型，含公司委派與 OS 原生信件實測 | Current |
| [guides/google-personal-connections.md](guides/google-personal-connections.md) · [繁中](guides/zh-TW/google-personal-connections.md) · [日本語](guides/ja-JP/google-personal-connections.md) | Enterprise personal Google connections, self-consent, primary Owner, protected storage, exact-session completion, chat authorization confirmation and safe disconnect | Current (v1.85.0) |
| [guides/external-status.md](guides/external-status.md) · [繁中](guides/zh-TW/external-status.md) · [日本語](guides/ja-JP/external-status.md) | 外部系統查詢 AI 員工狀態：`[external_status]` 開關、每人自建的唯讀 `ddc_status_` 憑證、`GET /api/v1/status/employees`（curl 範例、欄位、錯誤碼、頻率限制）、Odoo 注意事項 | Current |
| [guides/notion.md](guides/notion.md) | Native Notion integration (search / page read / page append, four MCP tools, OAuth setup, external-knowledge-source boundary) | Current |
| [guides/github.md](guides/github.md) | Native GitHub integration (issue/PR search + read + comment, five MCP tools, OAuth App setup, public-comment safety) | Current |
| [guides/evals.md](guides/evals.md) | Agent behavior evals / regression suite (`duduclaw eval`), CI gate, GVU/AEE yardstick (`--case`/`--exclude-dir`/`--report`) | Current |
| [guides/evolution-switches.md](guides/evolution-switches.md) | Evolution switches — master kill-switch, per-feature toggles, AEE vs legacy SOUL.md path, `strategy`/`noise_band`, freeze/unfreeze | Current |
| [guides/docker.md](guides/docker.md) | Docker build & run | Current |
| [guides/durable-channel-decisions.md](guides/durable-channel-decisions.md) | Approvals and answers in chat channels — only "verb + full request ID" is a decision, who may decide (the person who triggered the turn, a verified Admin/Manager once dashboard users exist), channels that cannot ask or decide, dashboard-only kinds, Slack `users:read`, execution ledger (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/durable-line-ingress.md](guides/durable-line-ingress.md) | LINE durable ingress — acknowledge only after the event is stored, per-conversation order, `line_late_reply` (Push or fail), event states and alerts, operator actions in the dashboard and `duduclaw channel-ingress` (dashboard-approved), the stop switch, relay limits (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/task-sandbox.md](guides/task-sandbox.md) | Task sandbox how-to — run an agent's delegated tasks in a locked-down Docker container: prerequisites, `[container.sandbox]` settings, credentials per runtime, fail-closed behaviour, `duduclaw doctor` check (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/computer-workspaces.md](guides/computer-workspaces.md) | Computer-use workspaces how-to — keep an AI employee's files across computer-use sessions: `[computer_use.workspaces]` settings, the three `computer_workspace_*` tools, quotas and retention, the one-session lease, `duduclaw computer-workspaces` and its dashboard approval, `duduclaw doctor` row, known limitations (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/browser-login-state.md](guides/browser-login-state.md) | Optional encrypted container login snapshots, reset, ownership changes and validation boundaries (also in `zh-TW/` and `ja-JP/`) | Current (v1.76.0) |
| [guides/continuous-responsibilities.md](guides/continuous-responsibilities.md) | Continuous responsibilities (an AI employee wakes on a schedule or an event for bounded runs), mid-run directions and stopping a task: `[responsibilities]` / `[goal_loop] steering_enabled` switches, the `duduclaw responsibility` CLI with dashboard approval, spend and run limits, what `cancel_pending` / `stopped` / `stopped_uncertain` mean, security model and known limits (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/multi-instance.md](guides/multi-instance.md) | Running multiple instances on one machine (DUDUCLAW_HOME / PORT / INSTANCE) | Current |
| [guides/isolated-validation.md](guides/isolated-validation.md) | 驗證帳號來源限制：停用主機 OAuth 自偵測與環境金鑰備援；三語指南與隔離邊界 | Current |
| [guides/observability.md](guides/observability.md) | OpenTelemetry GenAI tracing + OTLP export (`--features otel`, `[telemetry]` config) | Current |
| [guides/personal-edition-portability.md](guides/personal-edition-portability.md) | 個人版資料可攜：自架 ↔ 代管互轉 | Current |
| [guides/channels-googlechat-teams.md](guides/channels-googlechat-teams.md) | Google Chat & Microsoft Teams channel setup + per-channel formatting/typing matrix | Current |
| [guides/per-employee-channels.md](guides/per-employee-channels.md) | 讓 AI 員工有自己的 Telegram Bot 與 Google Chat 應用程式（設定步驟、權限、驗證方式；另有 [zh-TW](guides/zh-TW/per-employee-channels.md)、[ja-JP](guides/ja-JP/per-employee-channels.md)） | Current |
| [guides/migrate-from.md](guides/migrate-from.md) | 從 OpenClaw / Hermes / paperclip 無痛轉移（`duduclaw migrate from`，預設 dry-run） | Current |
| [guides/white-label.md](guides/white-label.md) | v1.78.0 distributor branding: automatic name/logo updates, fixed vendor information, compile-time desktop installer assets and read-only integration (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/distributor-notice.md](guides/distributor-notice.md) | Distributor information on the About page — kept by the distributor in the license console, delivered as a signed runtime copy every 6 hours and compiled into the distributor build (`DUDUCLAW_DISTRIBUTOR_NOTICE_PATH`), the HTML allowlist, the sandboxed iframe, how to check `about.get` (also in `zh-TW/` and `ja-JP/`) | Current |
| [guides/recording-to-skill.md](guides/recording-to-skill.md) | 錄製 → 技能：瀏覽器/桌面示範錄製、HAR 脫敏、蒸餾成 SKILL.md 草稿＋審批安裝（`[capabilities] recording`） | Current |
| [guides/feedback-page.md](guides/feedback-page.md) | 問題回報與建議網頁（GitHub Pages 表單 → issue 預填 → Actions + Haiku 自動分類/格式化/上標籤） | Current |
| [guides/appliance-build.md](guides/appliance-build.md) | Getting / building the DuDuClaw OS image — entry point to the standalone DuDuClaw-OS repo (signed releases, `kas` build pipeline); the Debian/mkosi line is frozen there | Current |
| [guides/support-shadow-synthetic-validation.md](guides/support-shadow-synthetic-validation.md) | One `cargo test` command for the C7 synthetic backlog/ticket-SLA shadow-forecast harness — deterministic 21-day sequence, content-free JSON summary, test-only time staging | Current |

## API Reference

| Document | Description | Status |
|----------|-------------|--------|
| [api/README.md](api/README.md) | WebSocket RPC protocol, JSON-RPC 2.0 interface | Current |
| [api/openapi.yaml](api/openapi.yaml) | OpenAPI specification | Current |

---

## Directory Structure

```
docs/                                  # L1 PUBLIC — product & developer documentation
├── README.md                          # This index
├── PRIVACY_AND_NETWORK_ENDPOINTS.md   # Outbound network endpoints & privacy reference
├── assets/brand/                      # Brand mark, icons, banner (© Dudu Technology Ltd.; see its README)
├── assets/screenshots/                # Dashboard screenshots shown in the READMEs (demo data)
├── architecture/                      # System architecture & engine design (+ ja-JP, zh-TW)
│   ├── overview.md                    #   Architecture overview
│   └── evolution-engine.md            #   Evolution Engine spec (legacy GVU + v3 AEE/Playbook)
├── rfc/                               # Request-for-Comments design proposals
│   ├── RFC-21-identity-credential-isolation.md
│   ├── RFC-21-operator-guide.md
│   ├── RFC-22-multi-agent-coordination-principles.md
│   ├── RFC-24-decision-continuity.md
│   └── RFC-26-deep-agents-alignment.md
├── adr/                               # Architecture Decision Records (+ ja-JP, zh-TW)
│   ├── ADR-002-x-duduclaw-capability-negotiation.md
│   ├── ADR-003-excluded-channels.md
│   ├── ADR-004-erp-connector-abstraction.md
│   ├── ADR-005-document-export.md
│   ├── ADR-006-local-ocr.md
│   └── ADR-007-board-governance-mode.md
├── todo/                              # Public planning / tracking docs
│   ├── TODO-agent-honesty.md
│   └── TODO-rfc26-live-forking.md
├── features/                          # Feature highlight articles (+ ja-JP, zh-TW)
│   ├── README.md
│   ├── feature-inventory.md
│   └── 01-…-57-…                      #   57 feature deep-dives
├── spec/                              # Open format specifications
│   ├── agent-file-spec.md             #   Agent File interchange v1
│   ├── soul-md-spec.md                #   SOUL.md format v1.0
│   ├── contract-toml-spec.md          #   CONTRACT.toml format v1.0
│   ├── contract-toml-schema.json
│   ├── task-packet.md                 #   TaskPacket format v1.0 (team handoff)
│   ├── reversible-context-ccr.md      #   CCR scope/lease model
│   ├── support-pilot-data-contract.md #   Support-queue pilot export shape
│   ├── causal-evidence-graph.md       #   Scoped causal claims & DAGs
│   └── support-decision-twin.md       #   Support queue decision twin
├── guides/                            # User & developer guides (+ ja-JP, zh-TW)
│   ├── deployment-guide.md
│   ├── development-guide.md
│   ├── custom-mcp-tool.md
│   ├── mcp-tools.md
│   ├── mcp-standalone.md
│   ├── mcp-ecosystem.md
│   ├── evals.md
│   ├── observability.md
│   ├── docker.md
│   └── appliance-build.md
├── examples/                          # Copy-by-hand reference files (nothing
│   │                                  #   here is compiled into the binary)
│   ├── KILLSWITCH.toml                #   → ~/.duduclaw/KILLSWITCH.toml
│   ├── orchestrator/                  #   → ~/.duduclaw/agents/<id>/
│   └── redaction-sample*.{csv,json}   #   redaction dry-run fixtures
└── api/
    ├── README.md                      # WebSocket RPC protocol
    └── openapi.yaml                   # OpenAPI spec
```

> **Confidentiality tiers** — `docs/` is **Public**. Internal operational reports (daily/sprint/eval) live under `wiki/` and `reports`-style trees; commercial plans, competitive analysis, and research notes are **Confidential** and kept in the gitignored `commercial/` and `research/` trees. See the project root `CLAUDE.md` → "Documentation Classification & Placement" for the full rule.

- [頻道核准、問題回答與執行核對](guides/durable-channel-decisions.md)（[繁中](guides/zh-TW/durable-channel-decisions.md)、[日本語](guides/ja-JP/durable-channel-decisions.md)）
