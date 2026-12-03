//! Agent-structure write guard (CLI-S5 / Option 3 hardening).
//!
//! Prevents agents from silently creating parallel agent hierarchies outside
//! the canonical `<duduclaw_home>/agents/` directory by using the raw Write /
//! Edit tools. Agents should use the `create_agent` MCP tool instead.
//!
//! This is enforced via a Claude Code `PreToolUse` hook that runs the
//! `duduclaw hook agent-file-guard` subcommand. The subcommand delegates to
//! [`check_agent_file_write`] below.

use std::path::{Component, Path, PathBuf};

/// File name of the per-agent operating-instructions slot (imported
/// AGENTS.md / CLAUDE.md / GEMINI.md, rules, subagent bodies). Loaded into
/// every prompt after SOUL.md / IDENTITY.md; employees cannot write it.
pub const INSTRUCTIONS_FILE: &str = "INSTRUCTIONS.md";

/// Filenames that indicate an agent-structure file.
///
/// Writes to these filenames are only allowed under `<home>/agents/<name>/`
/// (any depth below an agent directory is fine — e.g. `wiki/`, `SKILLS/`).
///
/// This intentionally covers the file that's *checked in to every agent*.
/// Additional sentinel files can be added here without touching call sites.
pub const AGENT_STRUCTURE_FILES: &[&str] = &[
    "agent.toml",
    "SOUL.md",
    "IDENTITY.md",
    "USER.md",
    "CLAUDE.md",
    "MEMORY.md",
    ".mcp.json",
    "CONTRACT.toml",
    // Operating instructions imported from AGENTS.md / CLAUDE.md / GEMINI.md
    // and similar files. Loaded into every prompt like SOUL.md, so it is
    // just as off-limits to the employee itself (see
    // `GuardDecision::BlockedOwnInstructionsWrite`).
    "INSTRUCTIONS.md",
];

/// CLI sandboxes freeze authority and runtime configuration to prevent self-escalation.
/// MEMORY.md and CLAUDE.md remain writable employee working files.
pub fn employee_control_paths() -> impl Iterator<Item = &'static str> {
    ["agent.toml", "SOUL.md", "IDENTITY.md", "USER.md", "CONTRACT.toml", "INSTRUCTIONS.md", ".mcp.json"]
        .into_iter()
        .chain(crate::org_field_guard::rules::AGENT_RUNTIME_CONFIG_DIRS)
        .chain(crate::org_field_guard::rules::AGENT_RUNTIME_CONFIG_FILES)
}

/// Outcome of the guard check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    /// Path is safe — let the tool call proceed.
    Allow,
    /// Path is a non-agent-structure file — not our concern.
    NotAgentFile,
    /// Path is an agent-structure file under the canonical agents dir.
    AllowedAgentWrite,
    /// Path is an agent-structure file but lives *outside* `<home>/agents/`.
    /// The caller should block the tool call and tell the user to use
    /// the `create_agent` MCP tool instead.
    BlockedOutsideHome {
        file_name: String,
        attempted_path: PathBuf,
    },
    /// WP21 欠帳 ②: the write would change `[agent] reports_to` / `department`
    /// / `name` in a canonical `agent.toml` — the very fields the A2A
    /// delegation predicate and the whitelist resolver read. Only
    /// `agent_update` / the dashboard (which carry the C4 authorization gate)
    /// may change them.
    BlockedOrgFieldChange {
        file_name: String,
        attempted_path: PathBuf,
        /// Human-readable `field：「before」→「after」` entries.
        changed: Vec<String>,
    },
    /// Team-as-Agent review P1: the write would change `[capabilities]` in a
    /// canonical `agent.toml` — the permission envelope every tool gate reads
    /// (`allowed_tools` / `denied_tools`, the `computer_use` /
    /// `browser_via_bash` / `os_native` / `git_credentials` master switches,
    /// `db_sources`, the approval / irreversible / scoped tool lists,
    /// `autonomy_level`, `wiki_visible_to`).
    ///
    /// Distinct from [`Self::BlockedOrgFieldChange`] only in the message: the
    /// org fields answer "who may command whom", these answer "what may this
    /// employee do at all". A role member of a team runs with the employee's
    /// workspace as its cwd, so the file-guard hook reads it as the employee
    /// itself — which made this file the one place a cheap third-party model
    /// could widen the very envelope that is supposed to contain it.
    BlockedProtectedField {
        file_name: String,
        attempted_path: PathBuf,
        /// Human-readable `capabilities.<key>：「before」→「after」` entries.
        changed: Vec<String>,
    },
    /// WP21 欠帳 ②: the write would change a protected section of
    /// `<home>/config.toml` (`[delegation]` / `[acp]`) — the policy and trust
    /// switches the delegation gate itself consults.
    BlockedProtectedSection {
        file_name: String,
        attempted_path: PathBuf,
        changed: Vec<String>,
    },
    /// WP21 欠帳 ②: the write targets a delegation-authority file but its
    /// effect could not be verified (unparseable TOML on either side, or an
    /// edit whose resulting content could not be reconstructed). Fail closed.
    BlockedUnverifiable {
        file_name: String,
        attempted_path: PathBuf,
        reason: String,
    },
    /// WP21 欠帳 ②: a Bash command that looks like it writes a
    /// delegation-authority file. Heuristic — see
    /// [`crate::org_field_guard::check_bash_protected_write`].
    BlockedBashProtectedWrite {
        file_name: String,
        /// The write-shaped fragment that matched (for the message).
        verb: String,
    },
    /// WP21 review follow-up: the write targets a file that decides *who the
    /// caller is* (`identity.key`, an agent's `.mcp.json` identity env) or
    /// *whether this guard runs at all* (`.claude/settings.json`). See
    /// [`crate::org_field_guard::check_identity_surface_write`].
    BlockedIdentitySurface {
        file_name: String,
        attempted_path: PathBuf,
        reason: String,
    },
    /// WP22 T2: the write targets **another** agent's directory. The WP21
    /// content guards had no notion of *who* was writing, so agent A could
    /// still rewrite agent B's `SOUL.md` / `MEMORY.md` / anything else. See
    /// [`crate::org_field_guard::check_caller_scope`].
    BlockedForeignAgentDir {
        /// The caller's own agent id (from `DUDUCLAW_AGENT_ID`).
        caller: String,
        /// The agent directory that owns the target path.
        owner: String,
        attempted_path: PathBuf,
    },
    /// WP22 T2: `require_identity_token = true` and the caller's identity claim
    /// failed verification — every write under `<home>/agents/` is refused,
    /// because there is no trustworthy way to tell whose directory this is.
    BlockedUntrustedCaller {
        /// The (unverified) claimed id, for the operator-facing message.
        caller: String,
        attempted_path: PathBuf,
    },
    /// WP22 T2: an agent-identified caller tried to write `<home>/config.toml`.
    /// WP21 only froze `[delegation]` / `[acp]`; the whole file is now off
    /// limits to agents (every legitimate writer goes through Rust, not this
    /// hook). Operators without an agent identity are unaffected.
    BlockedHomeConfigWrite {
        caller: String,
        attempted_path: PathBuf,
    },
    /// WP1.1 C3 (SOUL.md 唯讀化, `DESIGN-evolution-v3-aee.md` §1.9.2): an
    /// agent-identified caller tried to write `SOUL.md` inside its OWN agent
    /// directory via Write/Edit/Bash. [`Self::BlockedForeignAgentDir`] only
    /// covers *another* agent's directory — a caller writing inside its own
    /// directory previously fell through as [`Self::NotAgentFile`]. SOUL.md
    /// is now off-limits even to its owner: personality is operator-managed
    /// (dashboard), mirroring the MCP-side `agent_update_soul` C2 gate. Not
    /// gated by `can_modify_own_soul` — that flag is the C2 gate's only
    /// escape hatch (design §1.9.2 C4); the one self-modification route is
    /// the `agent_update_soul` MCP tool.
    BlockedOwnSoulWrite {
        caller: String,
        attempted_path: PathBuf,
    },
    /// Contract lock: an agent-identified caller tried to write `CONTRACT.toml`
    /// inside its OWN agent directory via Write/Edit/MultiEdit/Bash. The
    /// contract's `must_not` / `must_always` boundaries are the operator's
    /// limits on the agent, so unlike SOUL.md there is no opt-in flag at all;
    /// the only write path is the dashboard's admin-only `contract.update`
    /// RPC, which never runs through this hook. Another agent's contract is
    /// refused earlier by [`Self::BlockedForeignAgentDir`].
    BlockedOwnContractWrite {
        caller: String,
        attempted_path: PathBuf,
    },
    /// Instructions lock: an agent-identified caller tried to write
    /// `INSTRUCTIONS.md` inside its OWN agent directory via
    /// Write/Edit/MultiEdit/Bash. The file holds the operating instructions
    /// an operator imported (AGENTS.md / CLAUDE.md / GEMINI.md, rules,
    /// subagent bodies) and is loaded into every prompt, so — like the
    /// contract — there is no opt-in flag; only an operator changes it.
    /// Another agent's file is refused earlier by
    /// [`Self::BlockedForeignAgentDir`].
    BlockedOwnInstructionsWrite {
        caller: String,
        attempted_path: PathBuf,
    },
    /// v1.84.0 (RM-200): an agent-identified caller tried to write, create,
    /// move into or delete something under its OWN `wiki/auto/` (any spelling
    /// a file system opens as `auto/`), or the legacy `wiki/.auto-pages*`
    /// lock / sidecar. Auto pages are filed by the gateway from conversation
    /// content and their conversation visibility depends on host-owned
    /// records; only the gateway and the dashboard's human actions change
    /// them. See [`crate::org_field_guard::check_own_auto_wiki_write`].
    BlockedOwnAutoWikiWrite {
        caller: String,
        attempted_path: PathBuf,
    },
    /// Removed-name reservation (`crate::agent_trash`): an agent-identified
    /// caller tried to write, move or delete something under
    /// `<home>/agents/_trash/`, where removed employees are kept. Emptying an
    /// entry would release the reserved name; moving one back would restore an
    /// employee without the administrator. The path is deliberately not echoed
    /// in the message.
    BlockedRemovedAgentArea {
        caller: String,
        attempted_path: PathBuf,
    },
    /// Removed-name reservation, CLI lane: an agent-identified caller ran
    /// `duduclaw agent create <name>` (via Bash) for a name that is reserved
    /// because an employee of that name was removed, or the reservation could
    /// not be checked.
    BlockedReservedAgentName {
        caller: String,
        name: String,
    },
    /// G1 (2026-10): an agent-identified (or untrusted) caller tried to
    /// write, move or delete something under `<home>` outside its own agent
    /// directory and the shared `attachments/` fallback — the audit log
    /// (`tool_calls.jsonl`, the evidence grounding, the judge digest and the
    /// recent-actions feed read), the eval suites and held-out sets under
    /// `evals/`, every SQLite store, breaker state, licences, the shared
    /// wiki and global skills. See
    /// [`crate::org_field_guard::check_caller_scope`].
    BlockedHomeStateWrite {
        caller: String,
        attempted_path: PathBuf,
    },
    /// G1 / C (2026-10): the write would change a section or key of the
    /// caller's own `agent.toml` that a security gate reads (`[permissions]`,
    /// `[container]`, `[budget]`, `[runtime]`, `[evolution]`, …, `[prompt]
    /// cli_bare_mode`, `[model] account_pool`, `[agent] role`). Agent
    /// callers only; see `org_field_guard::rules::AGENT_SECURITY_SECTIONS`.
    BlockedAgentSecuritySection {
        file_name: String,
        attempted_path: PathBuf,
        changed: Vec<String>,
    },
    /// Credential ledger metadata is not exposed to employee Read calls.
    BlockedCredentialRead { attempted_path: PathBuf },
    /// G1 round 3: where the write would really land could not be
    /// established — a dangling or looping symbolic link, an unreadable
    /// parent directory, a relative path with no known working directory, or
    /// a hook that cannot tell which DuDuClaw home it guards. Fail closed.
    BlockedUnresolvablePath {
        attempted_path: PathBuf,
        reason: String,
    },
    /// P2-B (C-1): an agent-identified (or untrusted) caller ran an
    /// operator-only memory command through Bash — `duduclaw memory
    /// forget-source …` or `duduclaw memory migrate-namespace …` (any
    /// subcommand, `list` included), also as `duduclaw-pro`.
    BlockedOperatorMemoryCommand {
        caller: String,
        command: String,
    },
    /// An AI employee (or an unverified caller) ran an operator-only
    /// command from Bash, e.g. `duduclaw channel-ingress` or
    /// `duduclaw computer-workspaces`. Same
    /// level as [`Self::BlockedReservedAgentName`]: a speed bump on the Bash
    /// lane; the command itself also refuses when DuDuClaw identity
    /// variables are present.
    BlockedOperatorCommand {
        caller: String,
        command: &'static str,
    },
}

impl GuardDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(
            self,
            Self::Allow | Self::NotAgentFile | Self::AllowedAgentWrite
        )
    }

    /// Format a user-facing block message suitable for surfacing through
    /// Claude Code's hook stderr (which the agent sees in-conversation).
    pub fn block_message(&self) -> Option<String> {
        match self {
            Self::BlockedOutsideHome { file_name, attempted_path } => Some(format!(
                "Blocked: refusing to write agent-structure file '{}' outside DuDuClaw home.\n\
                 Attempted path: {}\n\
                 Agents must be created via the `create_agent` MCP tool. \
                 Do not use Write/Edit to scaffold agents at arbitrary locations — \
                 the dashboard and registry only recognise agents under ~/.duduclaw/agents/<name>/.",
                file_name,
                attempted_path.display()
            )),
            Self::BlockedOrgFieldChange { attempted_path, changed, .. } => Some(format!(
                "已封鎖：組織欄位（name/reports_to/department）不可直接修改，請透過 agent_update 或儀表板調整。\n\
                 檔案：{}\n\
                 偵測到的變更：{}\n\
                 原因：這些欄位是委派授權的判定依據，允許 agent 自行改寫等同自助提權。",
                attempted_path.display(),
                changed.join("；")
            )),
            Self::BlockedProtectedField { attempted_path, changed, .. } => Some(format!(
                "已封鎖：權限設定（agent.toml 的 [capabilities] 段）不可直接修改，請透過 agent_update 或儀表板調整。\n\
                 檔案：{}\n\
                 偵測到的變更：{}\n\
                 原因：這一段定義了這位 AI 員工能用哪些工具、能不能操作電腦／瀏覽器／資料庫，\
                 允許執行中的程序自行改寫等同自助提權。",
                attempted_path.display(),
                changed.join("；")
            )),
            Self::BlockedProtectedSection { attempted_path, changed, .. } => Some(format!(
                "已封鎖：委派設定（config.toml 的 [delegation] / [acp] 段）不可直接修改，請透過儀表板或由管理者調整。\n\
                 檔案：{}\n\
                 偵測到的變更：{}",
                attempted_path.display(),
                changed.join("；")
            )),
            Self::BlockedUnverifiable { file_name, attempted_path, reason } => Some(format!(
                "已封鎖：無法驗證這次對 {} 的寫入內容，為保護組織／委派設定一律拒絕。\n\
                 檔案：{}\n\
                 原因：{}",
                file_name,
                attempted_path.display(),
                reason
            )),
            Self::BlockedBashProtectedWrite { file_name, verb } => Some(format!(
                "已封鎖：偵測到可能改寫 {} 的 shell 指令（含 `{}`）。\n\
                 組織欄位（name/reports_to/department）、權限設定（[capabilities]）、\
                 委派設定與身分設定不可直接修改，請透過 agent_update 或儀表板調整。",
                file_name, verb
            )),
            Self::BlockedIdentitySurface { file_name, attempted_path, reason } => Some(format!(
                "已封鎖：{} 屬於身分與保護機制設定，不可直接修改。\n\
                 檔案：{}\n\
                 原因：{}",
                file_name,
                attempted_path.display(),
                reason
            )),
            Self::BlockedForeignAgentDir { caller, owner, attempted_path } => Some(format!(
                "已封鎖：不能修改其他 AI 員工的檔案（{}）。\n\
                 檔案：{}\n\
                 你的身分：{}\n\
                 每位 AI 員工只能修改自己的資料夾；需要對方調整，請改用委派請對方處理，\
                 或由管理者從儀表板調整。",
                owner,
                attempted_path.display(),
                caller
            )),
            Self::BlockedUntrustedCaller { caller, attempted_path } => Some(format!(
                "已封鎖：身分驗證未通過（已啟用嚴格模式 require_identity_token），\
                 無法確認你是哪一位 AI 員工，因此暫停所有對 AI 員工資料夾的寫入。\n\
                 檔案：{}\n\
                 宣稱的身分：{}\n\
                 請聯絡管理者確認身分設定（identity.key / .mcp.json）是否正確。",
                attempted_path.display(),
                caller
            )),
            Self::BlockedHomeConfigWrite { caller, attempted_path } => Some(format!(
                "已封鎖：系統設定檔 config.toml 不可由 AI 員工直接修改，\
                 請透過儀表板或由管理者調整。\n\
                 檔案：{}\n\
                 你的身分：{}",
                attempted_path.display(),
                caller
            )),
            Self::BlockedOwnSoulWrite { caller, attempted_path } => Some(format!(
                "已封鎖：SOUL.md 是人格設定檔，AI 員工不可直接改寫（即使是自己的）。\n\
                 檔案：{}\n\
                 你的身分：{}\n\
                 人格設定一律由管理者透過儀表板調整；若管理者已為此 agent 開放自我修改\
                 （agent.toml 的 [permissions] can_modify_own_soul = true），\
                 請改呼叫 agent_update_soul 這個 MCP 工具，而不是直接寫檔。",
                attempted_path.display(),
                caller
            )),
            Self::BlockedOwnContractWrite { caller, attempted_path } => Some(format!(
                "已封鎖：CONTRACT.toml 是管理者為 AI 員工設定的行為界線，AI 員工不可直接改寫（即使是自己的）。\n\
                 檔案：{}\n\
                 你的身分：{}\n\
                 如果需要調整界線，請告知管理者，由管理者在儀表板修改這份契約。",
                attempted_path.display(),
                caller
            )),
            Self::BlockedOwnInstructionsWrite { caller, attempted_path } => Some(format!(
                "已封鎖：這份身分、服務對象或工作規則設定由管理者維護，AI 員工不可直接改寫（即使是自己的）。\n\
                 檔案：{}\n\
                 你的身分：{}\n\
                 如果需要調整工作規則，請告知管理者，由管理者處理。",
                attempted_path.display(),
                caller
            )),
            Self::BlockedOwnAutoWikiWrite { caller, attempted_path } => Some(format!(
                "已封鎖：知識庫的 auto/（自動建檔）由系統從對話自動整理，AI 員工不可直接新增、改寫、移入或刪除（即使是自己的知識庫）。\n\
                 檔案：{}\n\
                 你的身分：{}\n\
                 請把筆記寫在 auto/ 以外的路徑；自動建檔頁面請由管理者在「記憶與知識 → 策展台」確認、分享或移除。",
                attempted_path.display(),
                caller
            )),
            Self::BlockedRemovedAgentArea { caller, .. } => Some(format!(
                "已封鎖：已移除的 AI 員工由管理者保管，AI 員工不可改寫、移動或刪除。\n\
                 你的身分：{caller}\n\
                 需要復原或清除已移除的員工，請由管理者在儀表板處理。"
            )),
            Self::BlockedReservedAgentName { caller, name } => Some(format!(
                "已封鎖：無法以「{name}」建立 AI 員工，先前有一位同名的員工已被移除，這個名稱目前保留中\
                 （或目前無法確認）。\n\
                 你的身分：{caller}\n\
                 要重新使用這個名稱，請由管理者在儀表板處理；或改用其他名稱，透過 create_agent 建立。"
            )),
            Self::BlockedHomeStateWrite { caller, attempted_path } => Some(format!(
                "已封鎖：DuDuClaw 資料目錄裡的稽核紀錄、評測集、資料庫與系統狀態不可由 AI 員工直接寫入、移動或刪除。\n\
                 檔案：{}\n\
                 你的身分：{caller}\n\
                 你可以寫入自己的資料夾（agents/{caller}/）或共用附件資料夾（attachments/）；\
                 其他資料請透過對應的 MCP 工具處理（例如 wiki_write、tasks_update），或請管理者從儀表板調整。",
                attempted_path.display()
            )),
            Self::BlockedOperatorCommand { caller, command } => Some(format!(
                "已封鎖：`{command}` 只能由管理者在自己的終端機執行，AI 員工不可使用。\n\
                 你的身分：{caller}\n\
                 {}",
                match *command {
                    "duduclaw channel-ingress" => {
                        "需要結案或重新執行 LINE 收件事件，請由管理者在儀表板處理。"
                    }
                    "duduclaw computer-workspaces" => {
                        "需要凍結、撤銷或刪除電腦操作工作區，請由管理者在儀表板處理。"
                    }
                    "duduclaw computer-profiles" => {
                        "瀏覽器登入狀態只能由管理者在自己的終端機查詢。"
                    }
                    "duduclaw mcp init" | "duduclaw mcp issue-refresh-token" => {
                        "MCP 金鑰只能由管理者簽發，AI 員工不可為自己簽發金鑰。"
                    }
                    _ => "這項操作請由管理者處理。",
                }
            )),
            Self::BlockedCredentialRead { .. } => Some("憑證稽核資料、安裝金鑰與去識別化私有檔案僅供管理員查閱，AI 員工不可直接讀取。".into()),
            Self::BlockedUnresolvablePath { attempted_path, reason } => Some(format!(
                "已封鎖：無法確認這次寫入實際會落在哪裡，為避免繞過資料夾保護一律拒絕。\n\
                 檔案：{}\n\
                 原因：{reason}",
                attempted_path.display()
            )),
            Self::BlockedAgentSecuritySection { attempted_path, changed, .. } => Some(format!(
                "已封鎖：agent.toml 中與權限、沙箱、預算、審核或身分有關的設定不可由 AI 員工直接修改，\
                 請由管理者透過儀表板調整。\n\
                 檔案：{}\n\
                 偵測到的變更：{}\n\
                 原因：這些設定由安全檢查讀取，允許執行中的程序自行改寫等同自助放寬限制。",
                attempted_path.display(),
                changed.join("；")
            )),
            Self::BlockedOperatorMemoryCommand { caller, command } => Some(format!(
                "已封鎖：`duduclaw memory {command}` 只能由管理者在自己的終端機執行，\
                 AI 員工不能執行（包含只列出內容的子指令）。\n\
                 你的身分：{caller}\n\
                 需要忘記或搬移記憶，請告訴管理者；刪除還需要管理員在儀表板核准。"
            )),
            _ => None,
        }
    }
}

/// Check whether a Write / Edit / MultiEdit `file_path` is permitted.
///
/// # Policy
/// - If `file_path`'s basename is not in [`AGENT_STRUCTURE_FILES`] → `NotAgentFile`
/// - If it *is* and the path lives under `<home>/agents/<name>/...` → `AllowedAgentWrite`
/// - Otherwise → `BlockedOutsideHome`
///
/// The `file_path` is lexically normalized (resolves `..` / `.` / repeated
/// separators) without touching the filesystem, so the guard works even
/// when the target file does not yet exist. Symlinks are **not** resolved
/// (the agent has no control over symlinks on the host, so following them
/// would only create TOCTOU risk without blocking any realistic attack).
///
/// `home` is typically `<user_home>/.duduclaw` (`DUDUCLAW_HOME` env var).
pub fn check_agent_file_write(file_path: &Path, home: &Path) -> GuardDecision {
    let Some(file_name) = file_path.file_name().and_then(|n| n.to_str()) else {
        return GuardDecision::NotAgentFile;
    };

    if !AGENT_STRUCTURE_FILES.contains(&file_name) {
        return GuardDecision::NotAgentFile;
    }

    let normalized = lexical_normalize(file_path);
    let agents_root = lexical_normalize(&home.join("agents"));

    // Must be strictly under <home>/agents/<some-name>/...
    //
    // Using components lets us avoid a false positive where a file path
    // is *equal to* `<home>/agents/` itself (which has no <name> segment),
    // and also avoids being fooled by sibling paths like `<home>/agentsX/`.
    //
    // L19 fix: `Path::starts_with` is case-sensitive, which wrongly *rejects*
    // a legitimate write on a case-insensitive filesystem (macOS / Windows)
    // when the configured `home` and the actual `file_path` differ only in
    // case (e.g. `/Users/Alice/...` vs `/users/alice/...`). Use a
    // case-insensitive component comparison instead.
    if let Some(suffix_len) = strip_prefix_ci(&normalized, &agents_root) {
        // Need at least one component (the agent name) after `agents/`,
        // plus the file basename — so >= 2 components total.
        if suffix_len >= 2 {
            return GuardDecision::AllowedAgentWrite;
        }
    }

    GuardDecision::BlockedOutsideHome {
        file_name: file_name.to_string(),
        attempted_path: normalized,
    }
}

/// Check whether a `Bash` tool command is permitted.
///
/// This is the Bash-tool analogue of [`check_agent_file_write`]. Agents can
/// otherwise bypass the Write/Edit guard by running shell commands like:
///
/// ```text
/// mkdir -p /some/project/.claude/agents/foo
/// cat > /some/project/.claude/agents/foo/agent.toml
/// cp template.toml /some/project/.claude/agents/foo/agent.toml
/// ```
///
/// # Policy
///
/// We reject any command whose text contains the substring `.claude/agents/`
/// anywhere. Rationale:
///
/// - The **canonical** agent root is `<home>/agents/<name>/` — it never
///   contains a `.claude/agents/` path segment, so the presence of this
///   substring is always suspicious.
/// - Each canonical agent has a `<home>/agents/<name>/.claude/` subdirectory
///   (for hooks/settings), but it contains `hooks/`/`settings.json`, never
///   a nested `agents/` — so `.claude/agents/` never appears in a legitimate
///   write path.
/// - Projects that the agent *works on* (e.g. a cloned git repo) should
///   never have an in-tree `.claude/agents/` — Claude Code's own config
///   lives at `~/.claude/`, not inside arbitrary project trees.
///
/// This is a conservative heuristic: any Bash command that even *mentions*
/// this path segment is blocked, including read-only listings. False
/// positives are acceptable — the agent can use the `Read` tool directly
/// or the `list_agents` MCP tool instead.
pub fn check_bash_command(command: &str, _home: &Path) -> GuardDecision {
    const SENTINEL: &str = ".claude/agents/";

    // L19 fix: match the sentinel robustly. The previous `command.find(...)`
    // matched only forward slashes and was case-sensitive, so
    // `.claude\agents\` (Windows separators) or `.CLAUDE/Agents/`
    // (case-insensitive filesystems) slipped through. Normalize a scratch
    // copy — backslashes → forward slashes, lowercased — and locate the
    // sentinel there. Since this transform is 1:1 on byte length, the match
    // offset maps directly back onto the original `command` for the
    // human-readable "attempted path" extraction below.
    let normalized: String = command
        .chars()
        .map(|c| if c == '\\' { '/' } else { c.to_ascii_lowercase() })
        .collect();

    // Fast path — no sentinel anywhere means nothing to inspect.
    let Some(idx) = normalized.find(SENTINEL) else {
        return GuardDecision::NotAgentFile;
    };

    // Try to recover a readable "attempted path" for the error message.
    // Walk backwards from the match start to the nearest whitespace or
    // shell quote so the user sees something like
    // `/project/.claude/agents/foo` instead of a random slice.
    let prefix = &command[..idx];
    let path_start = prefix
        .rfind(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ';' | '&' | '|' | '(' | ')' | '='))
        .map(|p| p + 1)
        .unwrap_or(0);
    let suffix = &command[idx..];
    let path_end_rel = suffix
        .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ';' | '&' | '|' | '(' | ')'))
        .unwrap_or(suffix.len());
    let attempted = &command[path_start..idx + path_end_rel];

    GuardDecision::BlockedOutsideHome {
        file_name: SENTINEL.trim_end_matches('/').to_string(),
        attempted_path: PathBuf::from(attempted),
    }
}

/// The leak test copies deployment settings and must stay operator-only even
/// when a child shell removes the AI-session environment markers.
/// Reuse the operator-command lexer for launchers, quoting and binary aliases.
pub fn redaction_leak_test_command_decision(
    command: &str, caller: &crate::HookCaller, powershell: bool,
) -> Option<GuardDecision> {
    const COMMANDS: &[crate::OperatorCommand] = &[
        crate::OperatorCommand { name: "duduclaw redaction leak-test", path: &["redaction", "leak-test"] },
        crate::OperatorCommand { name: "duduclaw redaction leak-test", path: &["ops", "redaction", "leak-test"] },
    ];
    // PowerShell uses backticks for escapes and backslashes for paths.
    // Normalize those before using the common literal command matcher.
    let normalized;
    let command = if powershell {
        normalized = command.replace("`\r\n", "").replace("`\n", "")
            .replace('`', "").replace('\\', "/");
        normalized.as_str()
    } else { command };
    crate::bash_operator_command_decision(command, caller, COMMANDS)
}

/// Refuse mentions of private redaction paths in Bash commands.
///
/// This remains a speed bump: arbitrary Bash can compute paths or create hard
/// links after the check. Real containment requires withholding Bash or a task
/// sandbox. Home-targeting expansion is refused, never evaluated here.
pub fn check_bash_private_read(command: &str, home: &Path) -> GuardDecision {
    check_bash_private_read_in(command, home, None)
}

/// The hook supplies its known cwd so relative paths and aliases are checked.
pub fn check_bash_private_read_in(command: &str, home: &Path, cwd: Option<&Path>) -> GuardDecision {
    let unresolved = |path: &Path| GuardDecision::BlockedUnresolvablePath {
        attempted_path: path.to_path_buf(),
        reason: "無法確認去識別化私有檔案讀取範圍".into(),
    };
    if command.contains('\0') || !home.is_absolute() || cwd.is_some_and(|p| !p.is_absolute()) {
        return unresolved(home);
    }
    // Preserve case for filesystem resolution; component comparisons fold it.
    let normalized = command.replace('\\', "/");
    let real_home = match crate::resolve_real_path(home) {
        Ok(path) => path,
        Err(_) => return unresolved(home),
    };
    // Keep expansion characters until after the refusal check. Also retain
    // quoted tokens so an absolute home containing spaces is not split up.
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in normalized.chars() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if quote.is_none() && c.is_whitespace() {
            if !word.is_empty() { words.push(std::mem::take(&mut word)); }
        } else {
            word.push(c);
        }
    }
    if quote.is_some() { return unresolved(home); }
    if !word.is_empty() { words.push(word); }
    // Inspect embedded command text as well as the shell words. Removing
    // quotes catches simple adjacent quoted path fragments.
    let normalized = normalized.replace(['\'', '"'], "");
    words.extend(normalized.split_whitespace().map(str::to_string));
    for word in words.iter().flat_map(|word| word.split(|c: char| {
        matches!(c, ';' | '&' | '|' | '=' | '<' | '>')
    }))
        .filter(|word| !word.is_empty()) {
        let expansion = word.chars().any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '$' | '`'));
        let word = word.trim_start_matches(['`', '(']);
        let word = word.strip_prefix("$(").unwrap_or(word);
        let alias = ["~/.duduclaw", "$HOME/.duduclaw", "${HOME}/.duduclaw",
            "${DUDUCLAW_HOME}", "$DUDUCLAW_HOME"].into_iter().find_map(|prefix| {
                word.strip_prefix(prefix).filter(|tail| tail.is_empty() || tail.starts_with('/'))
            });
        let path = if let Some(tail) = alias {
            home.join(tail.trim_start_matches('/'))
        } else {
            let path = Path::new(word);
            if path.is_absolute() { path.to_path_buf() }
            else if let Some(cwd) = cwd { cwd.join(path) }
            else { path.to_path_buf() }
        };
        let denied = || GuardDecision::BlockedCredentialRead { attempted_path: path.clone() };
        let in_home = |p: &Path| strip_prefix_ci(p, home).is_some()
            || strip_prefix_ci(p, &real_home).is_some();
        if expansion && (alias.is_some() || in_home(&path) || in_home(&lexical_normalize(&path))) {
            return denied();
        }
        let private = |p: &Path| strip_prefix_ci(p, &home.join("redaction")).is_some()
            || strip_prefix_ci(p, &real_home.join("redaction")).is_some();
        if private(&path) || private(&lexical_normalize(&path))
            || (!path.is_absolute() && path.components().any(|p| p.as_os_str().eq_ignore_ascii_case("redaction"))) {
            return denied();
        }
        if path.is_absolute() {
            match crate::resolve_real_path(&path) {
                Ok(real) => {
                    if private(&real) || (expansion && in_home(&real)) { return denied(); }
                }
                Err(_) => return unresolved(&path),
            }
        }
    }
    GuardDecision::NotAgentFile
}

/// Conservative PowerShell file lane, independent of Bash quoting/escape rules.
///
/// This is a speed bump, not containment: computed paths, hard links and races
/// still require a task sandbox or withholding shell access. We refuse mentions
/// of the home tree (including reads) rather than infer PowerShell cmdlet/alias
/// write semantics. Protected control basenames are also refused outside home.
/// Home aliases are recognized but never evaluated; expansion targeting home
/// is refused even when it would otherwise name an ordinary working file.
pub fn check_powershell_command_in(command: Option<&str>, home: &Path, cwd: Option<&Path>) -> GuardDecision {
    let denied = |path: &str| GuardDecision::BlockedUnresolvablePath {
        attempted_path: PathBuf::from(path),
        reason: "PowerShell 指令涉及受保護路徑或無法確認的路徑展開".into(),
    };
    let Some(command) = command.filter(|s| !s.trim().is_empty() && !s.contains('\0')) else {
        return denied("");
    };
    // String components deliberately recognize drive letters on Unix too, so
    // Windows spellings do not depend on the platform running the hook/tests.
    fn normalize(s: &str) -> String {
        let slashed = s.replace('\\', "/").to_ascii_lowercase();
        let mut parts: Vec<&str> = Vec::new();
        for part in slashed.split('/') {
            match part {
                "" | "." => {},
                ".." if parts.last().is_some_and(|p| *p != ".." && !p.ends_with(':')) => { parts.pop(); },
                _ => parts.push(part),
            }
        }
        let prefix = if slashed.starts_with('/') { "/" } else { "" };
        format!("{prefix}{}", parts.join("/"))
    }
    fn under(path: &str, root: &str) -> bool {
        path == root || path.strip_prefix(root).is_some_and(|tail| tail.starts_with('/'))
    }
    fn drive(s: &str) -> Option<u8> {
        let bytes = s.as_bytes();
        bytes.first().copied().filter(|c| c.is_ascii_alphabetic()
            && bytes.get(1) == Some(&b':'))
    }
    fn absolute(s: &str) -> bool {
        s.starts_with("//") || (drive(s).is_some() && s.as_bytes().get(2) == Some(&b'/'))
    }
    let home_text = home.to_string_lossy().replace('\\', "/");
    if (!absolute(&home_text) && !home.is_absolute()) || home_text.contains('\0') { return denied(&home_text); }
    let home_normal = normalize(&home_text);
    let real_home = if home.is_absolute() {
        match crate::resolve_real_path(home) {
            Ok(p) => normalize(&p.to_string_lossy()),
            Err(_) => return denied(&home_text),
        }
    } else { home_normal.clone() };
    let cwd_text = cwd.map(|p| p.to_string_lossy().replace('\\', "/"));
    if cwd_text.as_ref().is_some_and(|s| !absolute(s) && !Path::new(s).is_absolute()) {
        return denied(&home_text);
    }

    // Quotes group paths with spaces; backticks are retained for the expansion
    // check. They are never treated as Bash escapes. Unbalanced quotes deny.
    let slashed = command.replace('\\', "/").to_ascii_lowercase();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in slashed.chars() {
        if quote == Some(c) { quote = None; }
        else if quote.is_none() && matches!(c, '\'' | '"') { quote = Some(c); }
        else if quote.is_none() && (c.is_whitespace() || matches!(c, ';' | '|' | '&' | '=' | ',' | '<' | '>')) {
            if !word.is_empty() { words.push(std::mem::take(&mut word)); }
        } else { word.push(c); }
    }
    if quote.is_some() { return denied(&home_text); }
    if !word.is_empty() { words.push(word); }
    // Also inspect quoted command bodies (e.g. powershell -Command "...").
    let unquoted = slashed.replace(['\'', '"'], "");
    words.extend(unquoted.split_whitespace().map(str::to_string));
    for word in words {
        let expansion = word.chars().any(|c| matches!(c, '*' | '?' | '[' | ']' | '$' | '`'))
            || word.contains("@(");
        let cleaned = word.replace('`', "");
        let token = cleaned.trim_start_matches(['(', ')', '@']).trim_end_matches([')', ';', ',']);
        // The command has already been case-folded and slash-normalized.
        let token = token.strip_prefix("microsoft.powershell.core/filesystem::")
            .or_else(|| token.strip_prefix("filesystem::")).unwrap_or(token);
        // Command names, switches and ordinary text are not relative paths.
        // Ambiguous expansion in a home cwd remains fail-closed.
        if !token.contains('/') && !token.contains('.') && !token.contains(':') && !expansion
            && !CREDENTIAL_READ_DIRS.contains(&token) {
            continue;
        }
        let expansion_tail = |tail: &str| tail.starts_with(['*', '?', '[', ']', '$', '`']) || tail.starts_with("@(");
        let alias = ["$env:duduclaw_home", "${env:duduclaw_home}",
            "$env:userprofile/.duduclaw", "${env:userprofile}/.duduclaw",
            "$home/.duduclaw", "${home}/.duduclaw", "~/.duduclaw"]
            .into_iter().find_map(|prefix| token.strip_prefix(prefix)
                .filter(|tail| tail.is_empty() || tail.starts_with('/') || expansion_tail(tail)));
        let path = if let Some(tail) = alias {
            format!("{home_text}{tail}")
        } else if absolute(token) {
            token.to_string()
        } else if let Some(target_drive) = drive(token) {
            let Some(cwd) = cwd_text.as_ref().filter(|cwd| absolute(cwd)
                && drive(cwd).is_some_and(|d| d.eq_ignore_ascii_case(&target_drive))) else {
                // Windows remembers a separate cwd per drive; it is unknown
                // unless the supplied cwd confirms the same drive.
                return denied(token);
            };
            let (_, relative) = token.split_once(':').expect("confirmed drive prefix");
            format!("{cwd}/{relative}")
        } else if token.starts_with('/') {
            let Some(cwd_drive) = cwd_text.as_ref().filter(|cwd| absolute(cwd))
                .and_then(|cwd| drive(cwd)) else { return denied(token); };
            format!("{}:{token}", char::from(cwd_drive))
        } else if let Some(cwd) = &cwd_text {
            format!("{cwd}/{token}")
        } else { token.to_string() };
        // Reject ADS before normalization can erase a component with `..`.
        // Even an unprotected basename can name a hidden NTFS stream, so only
        // the leading drive-letter colon is permitted, never stream syntax.
        if path.split('/').enumerate().any(|(i, part)| part.contains(':')
            && !(i == 0 && part.len() == 2 && drive(part).is_some())) {
            return denied(&path);
        }
        let normalized = normalize(&path);
        let targets_home = under(&normalized, &home_normal) || under(&normalized, &real_home);
        if alias.is_some() || targets_home
            || (expansion && (under(&path.to_ascii_lowercase(), &home_normal)
                || under(&path.to_ascii_lowercase(), &real_home)
                || [&home_normal, &real_home].into_iter().any(|root|
                    path.to_ascii_lowercase().strip_prefix(root.as_str()).is_some_and(expansion_tail)))) {
            // Includes PowerShell wildcard, variable, subexpression and array
            // syntax without evaluating any of it. Literal home mentions are
            // deliberately refused too: aliases can read, replace or recurse.
            return denied(&path);
        }
        let components: Vec<_> = normalized.split('/').collect();
        if components.windows(2).any(|p| p == [".claude", "agents"])
            || components.iter().any(|part| CREDENTIAL_READ_DIRS.contains(part)
                || employee_control_paths().any(|name| part.eq_ignore_ascii_case(name))
                || ["identity.key", "identity-transition.json"].contains(part)) {
            return denied(&path);
        }
        // Native resolution catches existing symlink aliases into home. Do
        // not hand a foreign drive spelling to Unix filesystem resolution.
        let native = Path::new(&path);
        if native.is_absolute() {
            match crate::resolve_real_path(native) {
                Ok(real) => {
                    let real = normalize(&real.to_string_lossy());
                    if under(&real, &real_home) || (expansion && under(&real, &home_normal)) {
                        return denied(&path);
                    }
                }
                Err(_) => return denied(&path),
            }
        }
    }
    GuardDecision::NotAgentFile
}

/// Case-insensitive component-wise prefix check.
///
/// Returns `Some(suffix_component_count)` when `path` is `prefix` followed by
/// zero or more components, comparing each component case-insensitively
/// (matching how macOS/Windows filesystems treat paths). Returns `None` when
/// `path` is not under `prefix`. The leading root/prefix components are
/// matched verbatim via `eq_ignore_ascii_case` on their lossy string form.
fn strip_prefix_ci(path: &Path, prefix: &Path) -> Option<usize> {
    let mut path_comps = path.components();
    for pc in prefix.components() {
        let Some(actual) = path_comps.next() else {
            return None;
        };
        if !pc
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&actual.as_os_str().to_string_lossy())
        {
            return None;
        }
    }
    Some(path_comps.count())
}

/// Lexical path normalization — resolves `.`, `..`, and duplicate separators
/// without touching the filesystem. Does **not** follow symlinks or require
/// the path to exist.
///
/// Extracted as a helper so guard tests can exercise it independently.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                // Don't pop past the root/prefix.
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir)
                        | Some(Component::Prefix(_))
                        | None
                ) {
                    out.pop();
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn agent_guard_blocks_redaction_leak_test_in_both_shell_lanes() {
        for powershell in [false, true] {
            for command in [
                "duduclaw redaction leak-test --agent a --tool db_select",
                "env -u X duduclaw redaction leak-test",
                "env -u DUDUCLAW_AGENT_ID duduclaw redaction leak-test",
                "'/opt/bin/duduclaw' redaction leak-test",
                "duduclaw-pro.exe --verbose redaction leak-test",
                "duduclaw ops redaction leak-test",
                "duduclaw redac''tion leak-test",
            ] {
                for caller in [crate::HookCaller::Agent("a".into()), crate::HookCaller::Untrusted("a".into())] {
                    assert!(matches!(redaction_leak_test_command_decision(command, &caller, powershell),
                        Some(GuardDecision::BlockedOperatorCommand { .. })), "{command}");
                }
                assert!(redaction_leak_test_command_decision(command, &crate::HookCaller::Absent, powershell).is_none());
            }
        }
        let caller = crate::HookCaller::Agent("a".into());
        for command in [r#"& 'C:\Program Files\DuDuClaw\duduclaw.exe' redaction leak-test"#,
            r#"& "C:\Tools\duduclaw-pro.exe" redaction leak-test"#,
            "duduclaw red`action leak`-test", "env -u X duduclaw redaction leak-test"] {
            assert!(redaction_leak_test_command_decision(command, &caller, true).is_some(), "{command}");
        }
        for command in ["duduclaw redaction audit", "duduclaw redaction leak-test-other", "duduclawx redaction leak-test"] {
            assert!(redaction_leak_test_command_decision(command, &caller, false).is_none(), "{command}");
        }
    }

    #[test]
    fn employee_control_paths_include_every_runtime_config_path() {
        let paths: Vec<_> = employee_control_paths().collect();
        for path in ["IDENTITY.md", "USER.md"] {
            assert!(paths.contains(&path), "missing control path: {path}");
        }
        for path in crate::org_field_guard::rules::AGENT_RUNTIME_CONFIG_DIRS
            .into_iter().chain(crate::org_field_guard::rules::AGENT_RUNTIME_CONFIG_FILES) {
            assert!(paths.contains(&path), "missing control path: {path}");
        }
    }

    fn home() -> PathBuf {
        PathBuf::from("/Users/alice/.duduclaw")
    }

    #[test]
    fn write_to_canonical_agent_dir_is_allowed() {
        let p = PathBuf::from("/Users/alice/.duduclaw/agents/mybot/agent.toml");
        assert_eq!(
            check_agent_file_write(&p, &home()),
            GuardDecision::AllowedAgentWrite
        );
    }

    #[test]
    fn write_to_nested_path_in_canonical_dir_is_allowed() {
        let p = PathBuf::from("/Users/alice/.duduclaw/agents/mybot/subteam/SOUL.md");
        assert_eq!(
            check_agent_file_write(&p, &home()),
            GuardDecision::AllowedAgentWrite
        );
    }

    #[test]
    fn write_to_project_dir_is_blocked() {
        let p = PathBuf::from("/Users/alice/Project/agents/tl-xianwen/SOUL.md");
        let decision = check_agent_file_write(&p, &home());
        match decision {
            GuardDecision::BlockedOutsideHome { file_name, .. } => {
                assert_eq!(file_name, "SOUL.md");
            }
            other => panic!("expected BlockedOutsideHome, got {other:?}"),
        }
    }

    #[test]
    fn write_to_sibling_agentsx_is_blocked() {
        // `/Users/alice/.duduclaw/agentsX/foo/SOUL.md` looks similar but is
        // not under `/Users/alice/.duduclaw/agents/`.
        let p = PathBuf::from("/Users/alice/.duduclaw/agentsX/foo/SOUL.md");
        assert!(matches!(
            check_agent_file_write(&p, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn write_to_agents_root_without_name_is_blocked() {
        // Directly writing <home>/agents/SOUL.md — missing the <name> segment.
        let p = PathBuf::from("/Users/alice/.duduclaw/agents/SOUL.md");
        assert!(matches!(
            check_agent_file_write(&p, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn non_agent_files_are_not_our_concern() {
        let p = PathBuf::from("/Users/alice/Project/DuDuClaw/src/main.rs");
        assert_eq!(
            check_agent_file_write(&p, &home()),
            GuardDecision::NotAgentFile
        );
    }

    #[test]
    fn mcp_json_in_canonical_dir_is_allowed() {
        let p = PathBuf::from("/Users/alice/.duduclaw/agents/mybot/.mcp.json");
        assert_eq!(
            check_agent_file_write(&p, &home()),
            GuardDecision::AllowedAgentWrite
        );
    }

    #[test]
    fn mcp_json_outside_is_blocked() {
        let p = PathBuf::from("/Users/alice/Project/x/.mcp.json");
        assert!(matches!(
            check_agent_file_write(&p, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn relative_path_with_parent_traversal_is_resolved() {
        // Edit tool can be called with a relative path from the agent's cwd.
        // After normalization it must still land inside the canonical dir
        // or be blocked.
        let p = PathBuf::from("/Users/alice/.duduclaw/agents/mybot/../../../../evil/agent.toml");
        assert!(matches!(
            check_agent_file_write(&p, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn contract_toml_is_covered() {
        let p = PathBuf::from("/Users/alice/Project/agents/x/CONTRACT.toml");
        assert!(matches!(
            check_agent_file_write(&p, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn block_message_contains_create_agent_hint() {
        let decision = GuardDecision::BlockedOutsideHome {
            file_name: "agent.toml".to_string(),
            attempted_path: PathBuf::from("/tmp/x/agent.toml"),
        };
        let msg = decision.block_message().unwrap();
        assert!(msg.contains("create_agent"));
        assert!(msg.contains("agent.toml"));
        assert!(msg.contains("/tmp/x/agent.toml"));
    }

    #[test]
    fn guard_decision_is_allowed_classification() {
        assert!(GuardDecision::Allow.is_allowed());
        assert!(GuardDecision::NotAgentFile.is_allowed());
        assert!(GuardDecision::AllowedAgentWrite.is_allowed());
        assert!(!GuardDecision::BlockedOutsideHome {
            file_name: "x".to_string(),
            attempted_path: PathBuf::from("/x"),
        }
        .is_allowed());
    }

    #[test]
    fn lexical_normalize_handles_dot_and_dotdot() {
        assert_eq!(
            lexical_normalize(Path::new("/a/b/./c/../d")),
            PathBuf::from("/a/b/d")
        );
    }

    #[test]
    fn lexical_normalize_does_not_escape_root() {
        assert_eq!(
            lexical_normalize(Path::new("/../../x")),
            PathBuf::from("/x")
        );
    }

    // ── Bash command guard ─────────────────────────────────────────

    #[test]
    fn bash_mkdir_in_foreign_project_is_blocked() {
        let cmd = "mkdir -p /Users/lizhixu/Project/xianwen-online/.claude/agents/pm";
        let decision = check_bash_command(cmd, &home());
        match decision {
            GuardDecision::BlockedOutsideHome { attempted_path, .. } => {
                assert!(
                    attempted_path
                        .to_string_lossy()
                        .contains(".claude/agents/")
                );
            }
            other => panic!("expected block, got {other:?}"),
        }
    }

    #[test]
    fn bash_write_to_agent_toml_via_heredoc_is_blocked() {
        let cmd = "cat > /tmp/proj/.claude/agents/foo/agent.toml <<EOF\nname='x'\nEOF";
        assert!(matches!(
            check_bash_command(cmd, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn bash_with_quoted_path_is_blocked() {
        let cmd = r#"cp template.toml "/a b/.claude/agents/x/agent.toml""#;
        assert!(matches!(
            check_bash_command(cmd, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn bash_ls_mentioning_sentinel_is_also_blocked() {
        // Conservative: even read-only listings that mention `.claude/agents/`
        // are blocked. Agents should use `list_agents` MCP tool instead.
        let cmd = "ls /project/.claude/agents/";
        assert!(matches!(
            check_bash_command(cmd, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn bash_git_status_is_allowed() {
        let cmd = "git status --short";
        assert_eq!(
            check_bash_command(cmd, &home()),
            GuardDecision::NotAgentFile
        );
    }

    #[test]
    fn bash_ls_canonical_agent_dotclaude_is_allowed() {
        // `<home>/agents/<name>/.claude/` is legitimate (hooks/settings)
        // and does NOT contain the `.claude/agents/` sentinel, so it passes.
        let cmd = "ls /Users/alice/.duduclaw/agents/agnes/.claude/settings.json";
        assert_eq!(
            check_bash_command(cmd, &home()),
            GuardDecision::NotAgentFile
        );
    }

    #[test]
    fn bash_touching_claude_hooks_subdir_is_allowed() {
        // Writing into `.claude/hooks/` is fine — only `.claude/agents/`
        // triggers the guard.
        let cmd = "mkdir -p /project/.claude/hooks";
        assert_eq!(
            check_bash_command(cmd, &home()),
            GuardDecision::NotAgentFile
        );
    }

    #[test]
    fn bash_nested_agents_under_home_is_still_blocked() {
        // Even under `<home>/agents/<name>/.claude/agents/` — that would be
        // a nested parallel hierarchy and is wrong.
        let cmd = "mkdir -p /Users/alice/.duduclaw/agents/agnes/.claude/agents/bad";
        assert!(matches!(
            check_bash_command(cmd, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    // ── L19: separator / case variants ──────────────────────────────

    #[test]
    fn bash_with_windows_backslash_separators_is_blocked() {
        // Windows-style backslashes must not bypass the sentinel.
        let cmd = r"mkdir C:\Users\bob\project\.claude\agents\evil";
        assert!(matches!(
            check_bash_command(cmd, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn bash_with_mixed_case_sentinel_is_blocked() {
        // Case-insensitive filesystems: `.CLAUDE/Agents/` is the same path.
        let cmd = "mkdir -p /project/.CLAUDE/Agents/evil";
        assert!(matches!(
            check_bash_command(cmd, &home()),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }

    #[test]
    fn bash_backslash_attempted_path_is_recovered() {
        // The human-readable attempted path is still extracted correctly even
        // when the original used backslashes (offsets are length-preserving).
        let cmd = r"cp t.toml C:\proj\.claude\agents\x\agent.toml";
        match check_bash_command(cmd, &home()) {
            GuardDecision::BlockedOutsideHome { attempted_path, .. } => {
                assert!(attempted_path.to_string_lossy().contains(".claude"));
            }
            other => panic!("expected block, got {other:?}"),
        }
    }

    #[test]
    fn file_write_with_mixed_case_home_is_allowed() {
        // On a case-insensitive FS the configured home and the actual path may
        // differ only in case; the legitimate write must still be allowed.
        let home = PathBuf::from("/Users/Alice/.duduclaw");
        let p = PathBuf::from("/users/alice/.duduclaw/agents/agnes/agent.toml");
        assert_eq!(
            check_agent_file_write(&p, &home),
            GuardDecision::AllowedAgentWrite
        );
    }

    #[test]
    fn file_write_sibling_dir_still_blocked_case_insensitive() {
        // `agentsX` must not be mistaken for `agents` even case-insensitively.
        let home = PathBuf::from("/Users/Alice/.duduclaw");
        let p = PathBuf::from("/users/alice/.duduclaw/agentsX/agnes/agent.toml");
        assert!(matches!(
            check_agent_file_write(&p, &home),
            GuardDecision::BlockedOutsideHome { .. }
        ));
    }
}

/// Home directories whose contents the native Read lane never exposes:
/// credential audit state, encrypted secrets, and the private `state/` store
/// (MFA relay `installation.key` signing seed and relay credential), plus
/// all redaction keys, vaults, audits, canaries and profiles.
pub const CREDENTIAL_READ_DIRS: [&str; 4] = ["credentials", "secrets", "state", "redaction"];

/// The installation signing key inside `<home>/state/`; listed for callers
/// that name it explicitly. Covered by the `state` directory rule.
pub const INSTALLATION_KEY_PATH: &str = "state/installation.key";

/// Credential audit state is never exposed through the native Read lane.
/// Compare components on both literal and resolved paths, never substrings.
pub fn check_credential_read(path: &Path, home: &Path) -> GuardDecision {
    // The hook supplies absolute paths. Do not guess shell expansion or accept
    // ambiguous cross-platform spellings on the native Read lane.
    let odd_path = |path: &Path| {
        !path.is_absolute() || path.to_str().is_none_or(|s| {
            s.contains('\0') || (cfg!(unix) && s.contains('\\'))
        })
    };
    if odd_path(path) || odd_path(home) {
        return GuardDecision::BlockedUnresolvablePath {
            attempted_path: path.to_path_buf(), reason: "讀取路徑無法確認".into(),
        };
    }
    let blocked = |path: &Path, home: &Path| {
        let path = lexical_normalize(path);
        let home = lexical_normalize(home);
        CREDENTIAL_READ_DIRS.iter()
            .any(|dir| strip_prefix_ci(&path, &home.join(dir)).is_some())
            || strip_prefix_ci(&path, &home.join(INSTALLATION_KEY_PATH)).is_some()
    };
    let denied = || GuardDecision::BlockedCredentialRead { attempted_path: path.to_path_buf() };
    if blocked(path, home) { return denied(); }
    match (crate::resolve_real_path(path), crate::resolve_real_path(home)) {
        (Ok(path), Ok(home)) if blocked(&path, &home) => denied(),
        (Ok(real), Ok(home)) => match redaction_hard_link(&real, &home) {
            Ok(true) => denied(),
            Ok(false) => GuardDecision::NotAgentFile,
            Err(_) => GuardDecision::BlockedUnresolvablePath {
                attempted_path: path.to_path_buf(), reason: "無法確認去識別化硬連結讀取範圍".into(),
            },
        },
        _ => GuardDecision::BlockedUnresolvablePath {
            attempted_path: path.to_path_buf(), reason: "無法確認憑證資料讀取範圍".into(),
        },
    }
}

/// Compare current file identities, not file contents. This closes existing
/// hard-link aliases for native Read; link races and arbitrary Bash remain
/// bounded by the speed-bump design, not an OS containment guarantee.
fn redaction_hard_link(path: &Path, home: &Path) -> std::io::Result<bool> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !metadata.is_file() { return Ok(false); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() <= 1 { return Ok(false); }
    }
    // Windows uses the shared volume/file-id helper; checking every regular
    // file there is conservative and does not depend on unstable std APIs.
    let identity = crate::path_compare::file_identity(path)?;
    if !identity.is_strong() {
        return Err(std::io::Error::other("unverifiable file identity"));
    }
    let root = home.join("redaction");
    match std::fs::symlink_metadata(&root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let mut pending = vec![root];
    let mut visited = std::collections::HashSet::new();
    while let Some(dir) = pending.pop() {
        if !visited.insert(std::fs::canonicalize(&dir)?) { continue; }
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            let metadata = std::fs::metadata(&path)?;
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                let candidate = crate::path_compare::file_identity(&path)?;
                if !candidate.is_strong() {
                    return Err(std::io::Error::other("unverifiable redaction file identity"));
                }
                if candidate == identity { return Ok(true); }
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod credential_read_tests {
    use super::*;

    #[test]
    fn read_guard_blocks_every_redaction_file() {
        let home = tempfile::tempdir().unwrap();
        for rel in ["redaction", "redaction/keys/hr-a.key", "redaction/org/token.key",
            "redaction/vault.db", "redaction/vault.db-wal", "redaction/vault.db-shm",
            "redaction/vault.db-journal", "redaction/rotation.journal", "redaction/audit.jsonl",
            "redaction/canaries.toml", "redaction/profiles/custom.toml", "redaction/future/file",
            "Redaction/Keys/hr-a.key", "./redaction/./keys/hr-a.key",
            "agents/hr-a/../../redaction/keys/hr-a.key", "redaction/keys/../audit.jsonl"] {
            assert!(matches!(check_credential_read(&home.path().join(rel), home.path()),
                GuardDecision::BlockedCredentialRead { .. }), "{rel}");
        }
        for rel in ["redaction-notes/x.md", "my-redaction/keys/hr-a.key",
            "notes/redaction.md", "agents/hr-a/redaction/notes.md"] {
            assert!(check_credential_read(&home.path().join(rel), home.path()).is_allowed(), "{rel}");
        }
    }

    #[test]
    fn read_guard_refuses_odd_redaction_paths() {
        let home = tempfile::tempdir().unwrap();
        for path in [PathBuf::new(), PathBuf::from("./redaction/keys/hr-a.key"),
            PathBuf::from("../redaction/vault.db"), PathBuf::from("~/.duduclaw/redaction/vault.db"),
            home.path().join("notes\0.md")] {
            assert!(matches!(check_credential_read(&path, home.path()),
                GuardDecision::BlockedUnresolvablePath { .. }), "{path:?}");
        }
    }

    #[test]
    fn powershell_refuses_private_paths_and_windows_spellings() {
        let home = Path::new("C:/Users/Alice/.duduclaw");
        for root in ["C:/Users/Alice/.duduclaw", r"c:\USERS\alice\.DuDuClAw",
            "$env:USERPROFILE/.duduclaw", r"$env:USERPROFILE\.duduclaw",
            "$HOME/.duduclaw", "~/.duduclaw", "$env:DUDUCLAW_HOME"] {
            for target in ["redaction/keys/hr-a.key", "REDACTION/KEYS/hr-a.key",
                r"redaction\keys\hr-a.key", "redaction/vault.db", "redaction/future/file",
                "credentials/token", "secrets/key", "state/installation.key",
                "agents/tester/SOUL.md", "agents/tester/CONTRACT.toml", "agents/tester/.mcp.json"] {
                for verb in ["Get-Content", "Set-Content", "Copy-Item"] {
                    let command = format!("{verb} '{root}/{target}'");
                    assert!(!check_powershell_command_in(Some(&command), home, None).is_allowed(), "{command}");
                }
            }
        }
    }

    #[test]
    fn powershell_resolves_windows_relative_paths_and_provider_prefixes() {
        let home = Path::new("C:/Users/Alice/.duduclaw");
        let cwd = Path::new("C:/Users/Alice/.duduclaw/agents/tester");
        for target in [r"C:..\..\config.toml", r"\Users\Alice\.duduclaw\redaction\keys\a.key",
            "/Users/Alice/.duduclaw/redaction/keys/a.key",
            r"FileSystem::C:\Users\Alice\.duduclaw\notes.txt",
            r"Microsoft.PowerShell.Core\FileSystem::C:\Users\Alice\.duduclaw\notes.txt",
            r"fIlEsYsTeM::C:..\..\notes.txt",
            r"mIcRoSoFt.PoWeRsHeLl.CoRe\fIlEsYsTeM::\Users\Alice\.duduclaw\notes.txt",
            r"\\?\C:\Users\Alice\.duduclaw\redaction\vault.db"] {
            let command = format!("Get-Content '{target}'");
            assert!(!check_powershell_command_in(Some(&command), home, Some(cwd)).is_allowed(), "{command}");
        }
        for cwd in [None, Some(Path::new("D:/Projects")), Some(Path::new("/tmp"))] {
            assert!(!check_powershell_command_in(Some("Get-Content C:relative"), home, cwd).is_allowed(), "{cwd:?}");
        }
        for cwd in [None, Some(Path::new("/tmp"))] {
            for command in [r"Get-Content \Temp\out.txt",
                "Get-Content /Temp/out.txt"] {
                assert!(!check_powershell_command_in(Some(command), home, cwd).is_allowed(), "{command}, {cwd:?}");
            }
        }
        for command in [r"Get-Content C:\Temp\out.txt", r"Get-ChildItem C:\Projects",
            "Get-Content c:relative", r"Get-Content \Temp\out.txt",
            r"Get-Content FileSystem::C:\Temp\out.txt", r"Get-ChildItem \\server\share\Projects"] {
            assert!(check_powershell_command_in(Some(command), home, Some(Path::new("C:/Temp"))).is_allowed(), "{command}");
        }
        assert!(check_powershell_command_in(Some(r"Get-Content \Temp\out.txt"), home,
            Some(Path::new("D:/Projects"))).is_allowed());
    }

    #[test]
    fn powershell_refuses_ntfs_alternate_data_streams() {
        let home = Path::new("C:/Users/Alice/.duduclaw");
        for target in [".mcp.json::$DATA", "notes.txt:hidden", "vault.db:secret", "notes:hidden",
            r"C:\Temp\.mcp.json::$DATA", r"C:\Temp\notes.txt:hidden",
            r"C:\Temp\notes:hidden\..\out.txt", r"FileSystem::C:\Temp\notes.txt:hidden"] {
            let command = format!("Get-Content '{target}'");
            assert!(!check_powershell_command_in(Some(&command), home, Some(Path::new("C:/Temp"))).is_allowed(), "{command}");
        }
    }

    #[test]
    fn powershell_refuses_home_expansion_and_missing_commands() {
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().join("agents/tester");
        for root in [home.path().display().to_string(), "$env:DUDUCLAW_HOME".into(),
            "$env:USERPROFILE/.duduclaw".into(), "$HOME/.duduclaw".into(), "~/.duduclaw".into(),
            "../..".into()] {
            for suffix in ["*", "notes?.txt", "notes[12].txt", "$FILE", "`$FILE",
                "$(Get-Variable FILE)", "@(Get-ChildItem)", "redact`ion/keys/a.key"] {
                let command = format!("Get-Content \"{root}/{suffix}\"");
                assert!(!check_powershell_command_in(Some(&command), home.path(), Some(&cwd)).is_allowed(), "{command}");
            }
        }
        for root in [home.path().display().to_string(), "$env:DUDUCLAW_HOME".into()] {
            for suffix in ["*", "?", "[$i]", "$(Get-Date)", "@(Get-Date)"] {
                let command = format!("Get-Content {root}{suffix}");
                assert!(!check_powershell_command_in(Some(&command), home.path(), None).is_allowed(), "{command}");
            }
        }
        for command in [None, Some(""), Some("  "), Some("echo \"unterminated"), Some("echo \0")] {
            assert!(!check_powershell_command_in(command, home.path(), None).is_allowed());
        }
        let spaced = home.path().join("home with spaces");
        let command = format!("Get-Content '{}/*'", spaced.display());
        assert!(!check_powershell_command_in(Some(&command), &spaced, None).is_allowed());
    }

    #[test]
    fn powershell_allows_harmless_commands_and_unrelated_paths() {
        let home = Path::new("C:/Users/Alice/.duduclaw");
        for command in ["Write-Output 'hello world'", "Get-Date", "Get-Content C:/work/notes.txt",
            "Get-ChildItem C:/work/*.rs", "Get-Content C:/Users/Alice/.duduclaw-other/notes.txt"] {
            assert!(check_powershell_command_in(Some(command), home, None).is_allowed(), "{command}");
        }
        let native_home = tempfile::tempdir().unwrap();
        let cwd = native_home.path().join("agents/tester");
        for command in ["Write-Output 'hello world'", "Get-Date"] {
            assert!(check_powershell_command_in(Some(command), native_home.path(), Some(&cwd)).is_allowed());
        }
        for command in ["Set-Content SOUL.md x", "Set-Content .mcp.json x", "Set-Content .claude/settings.json x"] {
            assert!(!check_powershell_command_in(Some(command), home, None).is_allowed(), "{command}");
        }
    }

    #[test]
    fn bash_private_read_blocks_the_whole_redaction_tree() {
        let home = tempfile::tempdir().unwrap();
        for rel in ["redaction/keys/hr-a.key", "redaction/org/token.key",
            "redaction/vault.db", "redaction/canaries.toml", "redaction/canaries",
            "redaction/audit.jsonl", "redaction/vault.db-wal", "redaction/vault.db-shm",
            "redaction/vault.db-journal", "redaction/rotation.journal", "redaction/profiles/custom.toml",
            "redaction/future/file"] {
            for spelling in [rel.to_string(), format!("./{rel}"), format!("../../{rel}"),
                format!("~/.duduclaw/{rel}"), home.path().join(rel).display().to_string(),
                rel.replace("redaction/", "redaction/./"),
                rel.replace("redaction/", "redaction/notes/../"),
                rel.to_ascii_uppercase().replace('/', "\\")] {
                for command in [format!("cat '{spelling}'"), format!("echo \"{spelling}\""),
                    format!("cp {spelling} notes.txt"), format!("cat<{spelling}")] {
                    assert!(matches!(check_bash_private_read(&command, home.path()),
                        GuardDecision::BlockedCredentialRead { .. }), "{command}");
                }
            }
        }
    }

    #[test]
    fn bash_private_read_refuses_home_expansion_tokens() {
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().join("agents/tester");
        for prefix in [home.path().display().to_string(), "~/.duduclaw".into(),
            "$HOME/.duduclaw".into(), "${HOME}/.duduclaw".into(),
            "${DUDUCLAW_HOME}".into(), "$DUDUCLAW_HOME".into(), "../..".into()] {
            for suffix in ["redaction/key[s]/*.key", "redaction/vault.d[b]",
                "{redaction,agents}/audit.jsonl", "redact?on/audit.jsonl", "redaction/$FILE",
                "$DIR/file", "$(printf redaction)/audit.jsonl", "`printf redaction`/audit.jsonl",
                "agents/*/notes.md"] {
                let command = format!("od {prefix}/{suffix}");
                assert!(!check_bash_private_read_in(&command, home.path(), Some(&cwd)).is_allowed(), "{command}");
            }
        }
        for prefix in ["$DUDUCLAW_HOME", "${DUDUCLAW_HOME}", "$HOME/.duduclaw"] {
            assert!(!check_bash_private_read_in(&format!("ls {prefix}"), home.path(), Some(&cwd)).is_allowed());
        }
        assert!(check_bash_private_read_in("ls /tmp/unrelated/*.rs", home.path(), Some(&cwd)).is_allowed());
        assert!(check_bash_private_read_in("cat /tmp/unrelated/redaction/audit.jsonl", home.path(), Some(&cwd)).is_allowed());
        let spaced_home = home.path().join("home with spaces");
        assert!(!check_bash_private_read_in(
            &format!("od '{}/redact?on/audit.jsonl'", spaced_home.display()),
            &spaced_home, Some(&cwd)).is_allowed());
    }

    #[test]
    fn native_read_allows_literal_tilde_inside_absolute_paths() {
        let home = tempfile::tempdir().unwrap();
        for rel in ["Documents/~$budget.xlsx", "~/redaction/audit.jsonl"] {
            let path = home.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"fixture").unwrap();
            assert!(check_credential_read(&path, home.path()).is_allowed(), "{path:?}");
        }
        assert!(!check_credential_read(Path::new("~/.duduclaw/redaction/audit.jsonl"), home.path()).is_allowed());
    }

    #[test]
    fn native_read_refuses_redaction_hard_links_but_allows_unrelated_links() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("redaction/keys")).unwrap();
        for rel in ["keys/secret.key", "audit.jsonl", "vault.db-wal", "rotation.journal"] {
            let source = home.path().join("redaction").join(rel);
            let alias = outside.path().join(source.file_name().unwrap());
            std::fs::write(&source, b"fixture").unwrap();
            std::fs::hard_link(&source, &alias).unwrap();
            assert!(matches!(check_credential_read(&alias, home.path()),
                GuardDecision::BlockedCredentialRead { .. }), "{alias:?}");
        }
        let source = outside.path().join("notes.md");
        let alias = outside.path().join("notes-link.md");
        std::fs::write(&source, b"fixture").unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        assert!(check_credential_read(&alias, home.path()).is_allowed());
    }

    #[test]
    fn native_read_hard_link_check_fails_closed_on_unreadable_tree() {
        let home = tempfile::tempdir().unwrap();
        let source = home.path().join("notes.md");
        let alias = home.path().join("notes-link.md");
        std::fs::write(&source, b"fixture").unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        // A non-directory root deterministically makes the tree unreadable,
        // including when tests run as root and chmod cannot deny access.
        std::fs::write(home.path().join("redaction"), b"invalid tree").unwrap();
        assert!(matches!(check_credential_read(&alias, home.path()),
            GuardDecision::BlockedUnresolvablePath { .. }));
    }

    #[test]
    fn bash_private_read_matches_components_not_substrings() {
        let home = tempfile::tempdir().unwrap();
        for command in ["cat redaction-notes/x.md", "cat redaction-notes/keys/hr-a.key",
            "cat my-redaction/keys/hr-a.key", "echo 去識別化筆記"] {
            assert!(check_bash_private_read(command, home.path()).is_allowed(), "{command}");
        }
        assert!(check_bash_private_read(
            &format!("cat {}", home.path().join("redaction-notes/x.md").display()),
            home.path(),
        ).is_allowed());
    }

    #[cfg(unix)]
    #[test]
    fn private_read_guards_follow_symlinks_and_parent_after_symlink() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("redaction/keys")).unwrap();
        std::fs::write(home.path().join("redaction/keys/hr-a.key"), b"fixture").unwrap();
        std::fs::write(home.path().join("redaction/vault.db"), b"fixture").unwrap();
        let alias = home.path().join("notes");
        std::os::unix::fs::symlink(home.path().join("redaction/keys"), &alias).unwrap();
        let file_alias = home.path().join("notes.txt");
        std::os::unix::fs::symlink(home.path().join("redaction/vault.db"), &file_alias).unwrap();
        for path in [alias.join("hr-a.key"), alias.join("./hr-a.key"),
            alias.join("../vault.db"), file_alias] {
            assert!(!check_credential_read(&path, home.path()).is_allowed(), "{path:?}");
            assert!(!check_bash_private_read(&format!("cat '{}'", path.display()),
                home.path()).is_allowed(), "{path:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_read_guards_fail_closed_on_unresolvable_links() {
        let home = tempfile::tempdir().unwrap();
        let dangling = home.path().join("dangling");
        std::os::unix::fs::symlink(home.path().join("missing"), &dangling).unwrap();
        let looping = home.path().join("looping");
        std::os::unix::fs::symlink(&looping, &looping).unwrap();
        for path in [dangling, looping] {
            assert!(matches!(check_credential_read(&path, home.path()),
                GuardDecision::BlockedUnresolvablePath { .. }));
            assert!(matches!(check_bash_private_read(&format!("cat '{}'", path.display()), home.path()),
                GuardDecision::BlockedUnresolvablePath { .. }));
            assert!(matches!(check_bash_private_read("echo hello", &path),
                GuardDecision::BlockedUnresolvablePath { .. }));
        }
    }

    #[test]
    fn read_guard_blocks_only_credential_directory_components() {
        let home = Path::new("/tmp/duduclaw-credential-guard-test");
        assert!(!check_credential_read(&home.join("credentials/ledger.db"), home).is_allowed());
        assert!(!check_credential_read(&home.join("Credentials/ledger.db"), home).is_allowed());
        assert!(!check_credential_read(&home.join("secrets/mcp/alice.enc"), home).is_allowed());
        assert!(!check_credential_read(&home.join("Secrets/mcp/alice.enc"), home).is_allowed());
        assert!(check_credential_read(&home.join("secrets-notes/a.md"), home).is_allowed());
        assert!(check_credential_read(&home.join("credentials-notes/a.md"), home).is_allowed());
    }

    #[test]
    fn read_guard_blocks_private_state_and_installation_key() {
        let home = Path::new("/tmp/duduclaw-credential-guard-test");
        for rel in ["state/installation.key", "State/Installation.KEY", "state/mfa-relay.json",
            "state/mfa-relay-state.json", "state", "agents/x/../../state/installation.key"] {
            assert!(!check_credential_read(&home.join(rel), home).is_allowed(), "{rel}");
        }
        assert!(check_credential_read(&home.join("statements/a.md"), home).is_allowed());
        assert!(check_credential_read(&home.join("agents/x/state/notes.md"), home).is_allowed());
        assert!(check_credential_read(Path::new("/tmp/elsewhere/state/installation.key"), home).is_allowed());
    }

    #[cfg(unix)]
    #[test]
    fn read_guard_follows_symlink_into_state() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("state")).unwrap();
        std::fs::write(home.path().join("state/installation.key"), [0u8; 32]).unwrap();
        let alias = home.path().join("notes.bin");
        std::os::unix::fs::symlink(home.path().join("state/installation.key"), &alias).unwrap();
        assert!(!check_credential_read(&alias, home.path()).is_allowed());
    }
    #[cfg(unix)]
    #[test]
    fn read_guard_follows_symlink_into_credentials() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("credentials")).unwrap();
        std::fs::write(home.path().join("credentials/ledger.db"), b"fixture").unwrap();
        let alias = home.path().join("notes");
        std::os::unix::fs::symlink(home.path().join("credentials"), &alias).unwrap();
        assert!(!check_credential_read(&alias.join("ledger.db"), home.path()).is_allowed());
    }

    #[cfg(unix)]
    #[test]
    fn read_guard_follows_symlink_into_secrets() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("secrets/mcp")).unwrap();
        std::fs::write(home.path().join("secrets/mcp/alice.enc"), b"fixture").unwrap();
        let alias = home.path().join("notes");
        std::os::unix::fs::symlink(home.path().join("secrets"), &alias).unwrap();
        assert!(!check_credential_read(&alias.join("mcp/alice.enc"), home.path()).is_allowed());
    }

}
