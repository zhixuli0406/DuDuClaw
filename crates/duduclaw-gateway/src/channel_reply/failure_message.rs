use super::*;

/// Lowercase + collapse all whitespace runs to a single space, so
/// containment checks are robust to formatting differences between a
/// wiki page and an extracted fact. CJK-safe (no byte slicing).
pub(super) fn normalize_for_dedup(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Wiki/memory injection dedup: keep only facts whose normalized text is
/// NOT already present in the (normalized) prompt built so far — the
/// prompt already contains the injected wiki pages, so a contained fact
/// would be pure duplication. Trivially short facts (< 6 chars) are kept
/// as-is: containment matches on them are too noisy to trust.
pub(super) fn filter_facts_not_in_prompt(facts: &[String], prompt: &str) -> Vec<String> {
    let normalized_prompt = normalize_for_dedup(prompt);
    facts
        .iter()
        .filter(|f| {
            let nf = normalize_for_dedup(f);
            nf.chars().count() < 6 || !normalized_prompt.contains(&nf)
        })
        .cloned()
        .collect()
}

/// Classify an error string produced by `call_claude_cli_rotated` or the Direct API fallback.
pub(crate) fn classify_cli_failure(err: &str) -> FailureReason {
    if let Some(outcome) = crate::work_outcome::WorkOutcome::decode(err) {
        return match outcome {
            crate::work_outcome::WorkOutcome::MaxTurns { .. } => FailureReason::MaxTurns,
            crate::work_outcome::WorkOutcome::TimeoutTotal { .. } => FailureReason::TimeoutTotal,
            crate::work_outcome::WorkOutcome::TimeoutNoProgress { .. } => FailureReason::TimeoutNoProgress,
        };
    }
    let lower = err.to_lowercase();

    if lower.contains("claude cli not found") {
        return FailureReason::BinaryMissing;
    }
    // Auth failures come through the stream-json `is_error` branch as
    // "claude CLI stream error: Not logged in · Please run /login" or
    // "claude CLI assistant error: authentication_failed".
    //
    // 2026-09-08 incident (DESIGN-account-credential-hardening-2026-09 §D2):
    // an org whose Claude Code subscription access was revoked answers with
    // `oauth_org_not_allowed` / `oauth_not_allowed_for_organization`, and a
    // pasted short-lived access token answers with
    // "OAuth access token is invalid". Neither matched here, so 18 hours of
    // dead-token failures classified as `Unknown` — the rotator kept retrying
    // them on the generic error path and the user-facing message pointed at
    // the debug log instead of the account page.
    if lower.contains("not logged in")
        || lower.contains("authentication_failed")
        || lower.contains("please run /login")
        || lower.contains("oauth_org_not_allowed")
        || lower.contains("oauth_not_allowed_for_organization")
        || lower.contains("not allowed for this organization")
        || lower.contains("invalid bearer token")
        || lower.contains("oauth access token is invalid")
        || lower.contains("disabled claude subscription access")
    {
        return FailureReason::AuthFailed;
    }
    if lower.contains("hard timeout") || lower.contains("timed out") {
        return FailureReason::TimeoutTotal;
    }
    if lower.contains("empty response") {
        return FailureReason::EmptyResponse;
    }
    // WP10 M4: tiered "nothing selectable" markers emitted by
    // `rotate_cli_spawn`. Checked before the generic no-accounts test because
    // they are strictly more specific.
    if lower.contains("no accounts available: billing cooldown") {
        return FailureReason::AccountsCoolingDownLong;
    }
    if lower.contains("no accounts available: short cooldown") {
        return FailureReason::AccountsCoolingDownShort;
    }
    if lower.contains("no accounts available: reason unknown") {
        return FailureReason::AccountsCoolingDownUnknown;
    }
    if lower.contains("no accounts") || lower.contains("no account configured") {
        return FailureReason::NoAccounts;
    }
    // Reuse the shared billing/rate classifiers so we stay in sync with claude_runner.
    if crate::claude_runner::is_billing_error(err) {
        return FailureReason::Billing;
    }
    if crate::claude_runner::is_rate_limit_error(err) {
        return FailureReason::RateLimited;
    }
    if lower.contains("spawn error")
        || lower.contains("no such file")
        || lower.contains("exit ")
        || lower.contains("read error")
    {
        return FailureReason::SpawnError;
    }
    FailureReason::Unknown
}

/// Sub-classify an [`FailureReason::AuthFailed`] error into the two kinds a
/// human has to act on differently.
///
/// * `"org_disabled"` — Anthropic revoked this organization's Claude Code
///   subscription access (HTTP 403). A new token from the same org will fail
///   the same way; the fix is an API key or an admin conversation.
/// * `"invalid_token"` — the credential itself is wrong or expired (HTTP
///   401). Re-running `claude setup-token` fixes it.
/// * `None` — not an auth failure at all.
///
/// The string form feeds the operator-facing outage message
/// (`auth_outage.rs`); [`auth_failure_kind_for`] maps the same verdict onto
/// the rotator's typed `AuthFailureKind` for the state machine.
pub(crate) fn auth_failure_kind_hint(err: &str) -> Option<&'static str> {
    if classify_cli_failure(err) != FailureReason::AuthFailed {
        return None;
    }
    let lower = err.to_lowercase();
    if lower.contains("oauth_org_not_allowed")
        || lower.contains("oauth_not_allowed_for_organization")
        || lower.contains("not allowed for this organization")
        || lower.contains("disabled claude subscription access")
    {
        return Some("org_disabled");
    }
    Some("invalid_token")
}

/// The rotator-facing twin of [`auth_failure_kind_hint`] (D2): the typed
/// `AuthFailureKind` a spawn failure should be booked against, or `None` when
/// the failure is not an authentication failure at all.
///
/// One classifier, two renderings — deriving both from `auth_failure_kind_hint`
/// keeps the operator's message and the account's state machine from ever
/// disagreeing about *why* an account died. Anything auth-shaped that is not
/// recognisably an org rejection is treated as an invalid token: that is the
/// safe default (it points the operator at re-issuing their own credential,
/// an action they can always take).
pub(crate) fn auth_failure_kind_for(
    err: &str,
) -> Option<duduclaw_agent::account_rotator::AuthFailureKind> {
    use duduclaw_agent::account_rotator::AuthFailureKind;
    match auth_failure_kind_hint(err) {
        Some("org_disabled") => Some(AuthFailureKind::OrgDisabled),
        Some(_) => Some(AuthFailureKind::InvalidToken),
        None => None,
    }
}

/// Summarized-failure retry hint (context decontamination, arXiv:2605.08563).
///
/// Returns a one-line deterministic hint for *model-behavior* failures where
/// re-sending the identical prompt tends to reproduce the identical failure.
/// Infra failures (rate limit / billing / auth / spawn / missing binary)
/// return `None`: the model did nothing wrong, so the retry prompt must stay
/// byte-identical to preserve the prompt cache. Zero LLM cost — the summary
/// is synthesized from the failure class, never from raw stderr (which could
/// carry prompt-injection payloads).
pub(crate) fn retry_hint_for(err: &str) -> Option<String> {
    if crate::work_outcome::is_work_result(err) { return None; }
    match classify_cli_failure(err) {
        FailureReason::MaxTurns | FailureReason::TimeoutNoProgress => None,
        FailureReason::Timeout | FailureReason::TimeoutTotal => Some(
            "A previous attempt at this exact request timed out before completing. \
             Do not repeat the same approach: answer more directly, keep tool use \
             to a minimum, and prefer a shorter response."
                .to_string(),
        ),
        FailureReason::EmptyResponse => Some(
            "A previous attempt at this exact request ended without producing any \
             text. Reply with a direct textual answer."
                .to_string(),
        ),
        _ => None,
    }
}

/// Which dashboard page a classified failure should point the user at
/// (Stripe error-object pattern: every failure carries "where to go look").
///
/// Two groups: failures where the fix is an account/quota action already
/// surfaced on the billing page (rate limit, billing exhaustion, no/cooling
/// accounts) land on [`DeepLinkKind::Billing`]; everything else — a CLI-side
/// problem the user can't self-serve from an account page — lands on
/// [`DeepLinkKind::System`], the same debug-log destination the message text
/// already tells people to check by hand.
pub(super) fn failure_console_link_kind(reason: FailureReason) -> crate::deep_link::DeepLinkKind {
    use crate::deep_link::DeepLinkKind;
    match reason {
        FailureReason::RateLimited
        | FailureReason::Billing
        | FailureReason::NoAccounts
        | FailureReason::AccountsCoolingDownLong
        | FailureReason::AccountsCoolingDownShort
        | FailureReason::AccountsCoolingDownUnknown => DeepLinkKind::Billing,
        FailureReason::BinaryMissing
        | FailureReason::AuthFailed
        | FailureReason::Timeout | FailureReason::TimeoutTotal | FailureReason::TimeoutNoProgress | FailureReason::MaxTurns
        | FailureReason::SpawnError
        | FailureReason::EmptyResponse
        | FailureReason::Unknown => DeepLinkKind::System,
    }
}

/// Resolve the dashboard "console" deep link for a classified failure, or
/// `None` when no dashboard address is usable for this chat recipient
/// (`public_deep_link`'s container-aware contract — see `deep_link.rs`).
/// `id` is irrelevant to both `DeepLinkKind::Billing` and
/// `DeepLinkKind::System` (neither is a per-object route today), so an
/// empty string is passed, matching the existing
/// `Channels`/`Billing` call sites in `channel_alerts.rs`/`budget.rs`.
pub(super) fn failure_console_url(home_dir: &Path, reason: FailureReason) -> Option<String> {
    crate::deep_link::public_deep_link(home_dir, failure_console_link_kind(reason), "")
}

/// Public documentation URL for a classified failure, or `None` when no
/// matching page exists in `docs/` — never a guessed/invented URL (project
/// convention). Only the account-rotation family of failures has a real
/// on-topic doc today (`docs/features/zh-TW/07-account-rotation.md` covers
/// OAuth/API-key rotation, health tracking and cooldown horizons — exactly
/// what `RateLimited`/`Billing`/`NoAccounts`/`AccountsCoolingDown*` are
/// about); the CLI-side failures (`BinaryMissing`/`AuthFailed`/`Timeout`/
/// `SpawnError`/`EmptyResponse`/`Unknown`) have no dedicated troubleshooting
/// doc in the public tree, so this deliberately returns `None` for them
/// rather than pointing at a loosely-related guide.
pub(super) fn failure_doc_url(reason: FailureReason) -> Option<&'static str> {
    match reason {
        FailureReason::RateLimited
        | FailureReason::Billing
        | FailureReason::NoAccounts
        | FailureReason::AccountsCoolingDownLong
        | FailureReason::AccountsCoolingDownShort
        | FailureReason::AccountsCoolingDownUnknown => Some(
            "https://github.com/zhixuli0406/DuDuClaw/blob/main/docs/features/zh-TW/07-account-rotation.md",
        ),
        FailureReason::BinaryMissing
        | FailureReason::AuthFailed
        | FailureReason::Timeout | FailureReason::TimeoutTotal | FailureReason::TimeoutNoProgress | FailureReason::MaxTurns
        | FailureReason::SpawnError
        | FailureReason::EmptyResponse
        | FailureReason::Unknown => None,
    }
}

/// Build a zh-TW user-facing message for a classified failure.
///
/// Messages directly tell the user *why* CLI failed (rate limit, billing, etc.)
/// and whether a local model fallback was used. When a dashboard deep link is
/// resolvable (a valid public URL, or `[gateway] port` on native hosts — see
/// `deep_link.rs`), a single "🔎 詳情：<url>" line is
/// appended so the failure carries a concrete "go look here" destination
/// (Stripe error-object pattern), not just a category label. Fail-quiet: no
/// resolvable base URL means no link line, never a dangling/placeholder one.
/// Only the console link is surfaced here — the doc link is dashboard-side
/// (`channel_failures.jsonl`'s `doc_url` field), keeping the channel message
/// to at most one URL.
pub(crate) fn format_fallback_message(
    agent_name: &str,
    reason: FailureReason,
    home_dir: &Path,
) -> String {
    let dir = home_dir.join("agents").join(agent_name);
    let timeout_secs = crate::runtime_config::claude_timeout_secs(home_dir, Some(&dir));
    format_fallback_message_with_timeout(agent_name, reason, home_dir, timeout_secs)
}

pub(super) fn format_fallback_message_with_timeout(
    agent_name: &str, reason: FailureReason, home_dir: &Path, timeout_secs: u64,
) -> String {
    let duration = if timeout_secs % 60 == 0 {
        format!("{} 分鐘", timeout_secs / 60)
    } else {
        format!("{timeout_secs} 秒")
    };
    let body = match reason {
        FailureReason::BinaryMissing => format!(
            "{agent_name} 暫時無法回應：系統找不到 Claude Code CLI。\n\
             請確認已安裝，並執行：\n\
             $ claude auth status"
        ),
        FailureReason::AuthFailed => format!(
            "{agent_name} 無法回應：Claude Code 未登入或認證失效。\n\
             請在終端執行：\n\
             $ claude /login\n\
             登入完成後，可繼續對我說話。"
        ),
        FailureReason::RateLimited => format!(
            "{agent_name} 暫時忙線中（API 使用量已達上限），請稍後再試。\n\
             系統會在背景自動偵測恢復，屆時將自動切回 Claude。\n\
             若持續發生，可在儀表板加入備用 OAuth 帳號以啟用自動輪替。"
        ),
        FailureReason::Billing => format!(
            "{agent_name} 無法回應：目前帳號額度已用完。\n\
             請於 Anthropic Console 儲值，或在儀表板切換到其他有效帳號。"
        ),
        FailureReason::TimeoutTotal if timeout_secs > 0 => format!(
            "已達 {duration}的時間上限，尚未產生最終答案。已完成的部分已保留，回覆『繼續』可以接著做。\n\
             需要延長上限時，請洽管理員。"
        ),
        FailureReason::MaxTurns | FailureReason::TimeoutTotal | FailureReason::TimeoutNoProgress => super::TurnFailureReason::from(reason).text(None).to_string(),
        FailureReason::Timeout => format!(
            "{agent_name} 這次處理逾時（已達 {duration}安全上限）。\n\
             請重新送出訊息，或將任務拆成較小的步驟。需要延長上限時，請洽管理員。"
        ),
        FailureReason::SpawnError => format!(
            "{agent_name} 啟動 Claude Code 子程序失敗。\n\
             請查看 ~/.duduclaw/debug.log 取得詳細錯誤。"
        ),
        FailureReason::EmptyResponse => format!(
            "{agent_name} 這次沒有回覆內容（空回應）。\n\
             請重送訊息；若持續發生請回報。"
        ),
        FailureReason::NoAccounts => format!(
            "{agent_name} 目前沒有可用的 Claude 帳號。\n\
             請到儀表板加入 OAuth 或 API Key。"
        ),
        // WP10 M4 — the recovery horizon differs by an order of magnitude
        // between billing exhaustion and a rate-limit cooldown, so the message
        // says which one the user is actually waiting on.
        FailureReason::AccountsCoolingDownLong => format!(
            "{agent_name} 目前無法回應：帳號額度已用盡，正在冷卻中。\n\
             最長可能需要 24 小時才會自動恢復。\n\
             若不想等，可於 Anthropic Console 儲值，或在儀表板加入其他帳號。"
        ),
        FailureReason::AccountsCoolingDownShort => format!(
            "{agent_name} 目前忙線中，帳號正在短暫冷卻。\n\
             通常幾分鐘內會自動恢復，請稍後再送一次。"
        ),
        FailureReason::AccountsCoolingDownUnknown => format!(
            "{agent_name} 目前沒有可用的帳號，系統正在等待恢復。\n\
             若是短暫忙線，幾分鐘內會自動恢復；若是額度用盡，最長可能需要 24 小時。\n\
             可到儀表板查看帳號狀態，或加入其他帳號以立即恢復服務。"
        ),
        FailureReason::Unknown => format!(
            "{agent_name} 暫時無法回應。\n\
             請稍後再試，或查看 ~/.duduclaw/debug.log 取得詳細原因。"
        ),
    };
    match failure_console_url(home_dir, reason) {
        Some(url) => format!("{body}\n🔎 詳情：{url}"),
        None => body,
    }
}

/// Pure routing decision: does `[general] inference_mode` (config.toml)
/// prefer local inference FIRST on the channel-reply path?
///
/// Exact token equality — never a substring check (2026-06 conventions) —
/// and case-sensitive to match the dispatcher's `match mode.as_str()` arms,
/// so both paths agree on what "local" means. Anything else ("hybrid",
/// "claude", absent/empty, typos) keeps the CLI-first behavior unchanged.
pub(super) fn local_inference_first(inference_mode: &str) -> bool {
    inference_mode == "local"
}

/// Translate a raw CLI error into a short zh-TW hint for the user.
pub(super) fn classify_cli_error_hint(err: &str) -> &'static str {
    let reason = classify_cli_failure(err);
    match reason {
        FailureReason::RateLimited => "使用量已達上限",
        FailureReason::Billing => "帳號額度用完",
        FailureReason::AuthFailed => "認證失效",
        FailureReason::Timeout | FailureReason::TimeoutTotal => "已達執行時限，尚未產生最終答案",
        FailureReason::TimeoutNoProgress => "長時間沒有進展",
        FailureReason::MaxTurns => "這一輪的步數用完了",
        FailureReason::EmptyResponse => "空回應",
        FailureReason::BinaryMissing => "CLI 未安裝",
        FailureReason::NoAccounts => "無可用帳號",
        FailureReason::AccountsCoolingDownLong => "額度用盡冷卻中",
        FailureReason::AccountsCoolingDownShort => "短暫冷卻中",
        FailureReason::AccountsCoolingDownUnknown => "帳號冷卻中",
        FailureReason::SpawnError => "程序啟動失敗",
        _ => "連線異常",
    }
}


/// Share the machine-operation policy with preset and delegated entry points.
/// Public/unknown origins fail closed; only internal jobs may omit a human.
pub(super) fn operator_machine_access_allowed(home: &Path, session: &str) -> bool {
    use crate::session_origin::OriginKind;
    let origin = crate::session_origin::origin_for_current_turn(session);
    if matches!(origin.kind(), OriginKind::PublicVisitor | OriginKind::WebchatVisitor | OriginKind::Unknown) {
        return false;
    }
    let principal = crate::on_behalf_of::current();
    let wire = principal.as_deref().or_else(|| {
        (origin.kind() != OriginKind::Internal).then_some("unknown:requester")
    });
    crate::on_behalf_of::access::system_operation_permitted(home, wire)
}

pub(super) fn operator_diagnostics_allowed(home: &Path, session: &str) -> bool {
    // Background jobs may operate but never receive interactive diagnostics.
    crate::on_behalf_of::current().is_some() && operator_machine_access_allowed(home, session)
}

pub(super) fn operator_access_refusal(language: Option<&str>) -> &'static str {
    match language.unwrap_or("zh-TW") {
        "zh-CN" | "zh_CN" => "只有系统管理员可以通过这位 AI 员工操作机器。请改用其他 AI 员工处理工作。",
        "en" => "Only an administrator can use this AI employee to operate the machine. Please choose another AI employee for your work.",
        "ja" | "ja-JP" => "この AI スタッフで機器を操作できるのは管理者だけです。業務には別の AI スタッフを選んでください。",
        _ => "只有系統管理員可以透過這位 AI 員工操作機器。請改用其他 AI 員工處理工作。",
    }
}

/// Every account is out of quota: usage limit, rate limit, credit, or a
/// quota cooldown. Same grouping as the turn-failure notice's `Quota`.
pub(crate) fn is_quota_exhaustion(reason: FailureReason) -> bool {
    matches!(
        super::failure_notice::TurnFailureReason::from(reason),
        super::failure_notice::TurnFailureReason::Quota
    )
}

/// Only a confirmed delivery/queue receipt permits a notification claim.
pub(crate) fn quota_failure_message(language: Option<&str>, delivery: crate::auth_outage::NoticeDelivery) -> String {
    use crate::auth_outage::NoticeDelivery;
    let notified = matches!(delivery, NoticeDelivery::Delivered | NoticeDelivery::DeliveredWithoutFeed);
    let (limit, status, retry) = match language.unwrap_or("zh-TW") {
        "zh-CN" | "zh_CN" => (
            "目前 AI 服务用量已达上限，暂时无法回应。",
            if notified { "已通知管理员。" } else if delivery == NoticeDelivery::FeedOnly { "已在管理界面留下提醒，尚未成功通知管理员。" } else { "尚未成功通知管理员，请联系管理员。" },
            "请稍后再试。",
        ),
        "en" => (
            "The AI service has reached its usage limit and cannot respond right now. ",
            if notified { "An administrator has been notified. " } else if delivery == NoticeDelivery::FeedOnly { "A reminder was saved in the dashboard, but an administrator has not been notified. " } else { "An administrator has not been notified; please contact an administrator. " },
            "Please try again later.",
        ),
        "ja" | "ja-JP" => (
            "AI サービスの利用上限に達したため、現在応答できません。",
            if notified { "管理者に通知しました。" } else if delivery == NoticeDelivery::FeedOnly { "管理画面にお知らせを残しましたが、管理者への通知は成功していません。" } else { "管理者への通知は成功していません。管理者に連絡してください。" },
            "しばらくしてからもう一度お試しください。",
        ),
        _ => (
            "目前 AI 服務用量已達上限，暫時無法回應。",
            if notified { "已通知管理員。" } else if delivery == NoticeDelivery::FeedOnly { "已在管理介面留下提醒，尚未成功通知管理員。" } else { "尚未成功通知管理員，請聯絡管理員。" },
            "請稍後再試。",
        ),
    };
    format!("{limit}{status}{retry}")
}

/// What a member (not an operator, not a public visitor) is told when no
/// account could answer. No account names, provider text or links.
pub(super) fn end_user_failure_message(agent: &str, reason: FailureReason, language: Option<&str>) -> String {
    if is_quota_exhaustion(reason) {
        return quota_failure_message(language, crate::auth_outage::NoticeDelivery::Unavailable);
    }
    if matches!(reason, FailureReason::MaxTurns | FailureReason::TimeoutTotal | FailureReason::TimeoutNoProgress) {
        return super::TurnFailureReason::from(reason).text(language).to_string();
    }
    match (language.unwrap_or("zh-TW"), reason) {
        ("zh-CN" | "zh_CN", FailureReason::Timeout) => format!("{agent} 这次处理超时，请稍后重试，或将工作拆成较小的步骤。"),
        ("zh-CN" | "zh_CN", _) => format!("{agent} 暂时无法回应，请稍后再试；若持续发生，请联系管理员。"),
        ("en", FailureReason::Timeout) => format!("{agent} took too long to respond. Please try again later or split the work into smaller steps."),
        ("en", _) => format!("{agent} cannot respond right now. Please try again later; if this continues, contact an administrator."),
        ("ja" | "ja-JP", FailureReason::Timeout) => format!("{agent} の応答が時間切れになりました。時間をおいて再試行するか、作業を小さな手順に分けてください。"),
        ("ja" | "ja-JP", _) => format!("{agent} は現在応答できません。時間をおいて再試行し、問題が続く場合は管理者に連絡してください。"),
        (_, FailureReason::Timeout) => format!("{agent} 這次處理逾時，請稍後重試，或將工作拆成較小的步驟。"),
        _ => format!("{agent} 暫時無法回應，請稍後再試；若持續發生，請聯絡管理員。"),
    }
}

#[cfg(test)]
mod audience_tests {
    use super::*;

    #[test]
    fn quota_exhaustion_gets_its_own_member_sentence() {
        const QUOTA: &str = "目前 AI 服務用量已達上限，暫時無法回應。尚未成功通知管理員，請聯絡管理員。請稍後再試。";
        for reason in [
            FailureReason::RateLimited,
            FailureReason::Billing,
            FailureReason::AccountsCoolingDownLong,
            FailureReason::AccountsCoolingDownShort,
        ] {
            assert!(is_quota_exhaustion(reason), "{reason:?}");
            assert_eq!(end_user_failure_message("Worker", reason, None), QUOTA);
            for language in ["en", "ja-JP", "zh-CN"] {
                let text = end_user_failure_message("Worker", reason, Some(language));
                assert_ne!(text, QUOTA);
                assert!(!text.contains("Worker"), "no detail: {text}");
            }
        }
        for reason in [
            FailureReason::AuthFailed,
            FailureReason::SpawnError,
            FailureReason::Unknown,
            FailureReason::NoAccounts,
            FailureReason::AccountsCoolingDownUnknown,
        ] {
            assert!(!is_quota_exhaustion(reason), "{reason:?}");
            assert_eq!(
                end_user_failure_message("Worker", reason, None),
                "Worker 暫時無法回應，請稍後再試；若持續發生，請聯絡管理員。"
            );
        }
        assert!(end_user_failure_message("Worker", FailureReason::Timeout, None).contains("逾時"));
    }

    /// The all-accounts-failed branch raises the same once-per-outage alarm
    /// for quota exhaustion as for authentication (checked over the source:
    /// the branch sits at the end of a full model turn).
    #[test]
    fn quota_exhaustion_raises_the_outage_alarm() {
        let src = include_str!("inner.rs").replace("\r\n", "\n");
        let auth = src.find("crate::auth_outage::record_outage_with_metadata(&ctx.home_dir, outage_agent").unwrap();
        let quota = src.find("} else if super::failure_message::is_quota_exhaustion(reason) {").unwrap();
        let alarm = src.find("crate::auth_outage::record_quota_outage_with_metadata(&ctx.home_dir, outage_agent").unwrap();
        assert!(auth < quota && quota < alarm);
        // Before the member's sentence is chosen.
        assert!(alarm < src.find("return end_user_failure_message(&name, reason").unwrap());
    }

    #[test]
    fn quota_delivery_copy_in_all_four_languages() {
        use crate::auth_outage::NoticeDelivery;
        for (language, delivered, saved, failed) in [
            ("zh-TW", "已通知管理員", "已在管理介面留下提醒", "尚未成功通知管理員"),
            ("zh-CN", "已通知管理员", "已在管理界面留下提醒", "尚未成功通知管理员"),
            ("en", "An administrator has been notified", "A reminder was saved in the dashboard", "An administrator has not been notified"),
            ("ja-JP", "管理者に通知しました", "管理画面にお知らせを残しました", "管理者への通知は成功していません"),
        ] {
            for status in [NoticeDelivery::Delivered, NoticeDelivery::DeliveredWithoutFeed] {
                assert!(quota_failure_message(Some(language), status).contains(delivered));
            }
            let text = quota_failure_message(Some(language), NoticeDelivery::FeedOnly);
            assert!(text.contains(saved));
            assert!(!text.contains(delivered));
            let text = quota_failure_message(Some(language), NoticeDelivery::Unavailable);
            assert!(text.contains(failed));
            assert!(!text.contains(saved));
            assert!(!text.contains(delivered));
        }
    }

    #[test]
    fn prompt_identity_simplified_chinese_fixed_messages() {
        assert!(operator_access_refusal(Some("zh-CN")).contains("系统管理员"));
        assert!(end_user_failure_message("A", FailureReason::Timeout, Some("zh-CN")).contains("处理超时"));
    }

    #[tokio::test]
    async fn system_operator_access_requires_live_enterprise_admin_and_rejects_public_origins() {
        let dir = tempfile::tempdir().unwrap();
        crate::team_edition::record(dir.path(), duduclaw_core::EditionProfile::Enterprise);
        let db = duduclaw_auth::UserDb::new(&dir.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@example.invalid", "Admin", "isolated-test-password", duduclaw_auth::models::UserRole::Admin).unwrap();
        let employee = db.create_user("employee@example.invalid", "Employee", "isolated-test-password", duduclaw_auth::models::UserRole::Employee).unwrap();
        assert!(!admin.must_change_password, "a newly enrolled test account is usable");
        for (user, allowed) in [(&admin, true), (&employee, false)] {
            assert_eq!(crate::on_behalf_of::access::system_operation_permitted(
                dir.path(), Some(&format!("user:{}", user.id)),
            ), allowed);
            crate::on_behalf_of::scope_first(Some(format!("user:{}", user.id)), async {
                crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(user.id.clone(), async {
                    assert_eq!(operator_machine_access_allowed(dir.path(), "webchat:account:connection"), allowed);
                    assert_eq!(operator_diagnostics_allowed(dir.path(), "webchat:account:connection"), allowed);
                    assert!(!operator_machine_access_allowed(dir.path(), "odoolivechat:1:42"));
                    assert!(!operator_diagnostics_allowed(dir.path(), "odoolivechat:1:42"));
                }).await;
            }).await;
        }
        assert!(!operator_machine_access_allowed(dir.path(), "webchat:visitor"));
        assert!(!operator_machine_access_allowed(dir.path(), "unknown:visitor"));
        assert!(operator_machine_access_allowed(dir.path(), "cron:worker"));
        for reason in [FailureReason::SpawnError, FailureReason::Unknown, FailureReason::AuthFailed] {
            let text = end_user_failure_message("Worker", reason, None);
            assert!(!text.contains("debug.log") && !text.contains("~/") && !text.contains("http"));
        }
        for language in ["en", "ja-JP", "zh-TW"] {
            let text = end_user_failure_message("Worker", FailureReason::SpawnError, Some(language));
            assert!(!text.contains("debug.log") && !text.contains("~/"));
            assert!(!operator_access_refusal(Some(language)).is_empty());
        }
        rusqlite::Connection::open(dir.path().join("users.db")).unwrap()
            .execute("UPDATE users SET status='suspended' WHERE id=?1", [&admin.id]).unwrap();
        crate::on_behalf_of::scope_first(Some(format!("user:{}", admin.id)), async {
            assert!(!operator_machine_access_allowed(dir.path(), "line:admin"));
        }).await;
    }

    #[tokio::test]
    async fn personal_multi_account_access_keeps_machine_and_diagnostic_gates() {
        let dir = tempfile::tempdir().unwrap();
        let db = duduclaw_auth::UserDb::new(&dir.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@example.invalid", "Admin", "isolated-test-password", duduclaw_auth::UserRole::Admin).unwrap();
        let employee = db.create_user("employee@example.invalid", "Employee", "isolated-test-password", duduclaw_auth::UserRole::Employee).unwrap();
        crate::team_edition::record(dir.path(), duduclaw_core::EditionProfile::Personal);
        for (principal, allowed) in [
            (format!("user:{}", admin.id), true),
            (format!("user:{}", employee.id), false),
            ("unmapped:line:owner".into(), false),
            ("unmapped:telegram:owner".into(), false),
        ] {
            crate::on_behalf_of::scope_first(Some(principal), async {
                assert_eq!(operator_machine_access_allowed(dir.path(), "line:owner"), allowed);
                assert_eq!(operator_diagnostics_allowed(dir.path(), "line:owner"), allowed);
            }).await;
        }
        assert!(operator_machine_access_allowed(dir.path(), "cron:worker"));
        assert!(!operator_diagnostics_allowed(dir.path(), "cron:worker"));
    }

    #[tokio::test]
    async fn system_operator_access_preserves_personal_owner_without_identity_database() {
        let dir = tempfile::tempdir().unwrap();
        crate::team_edition::record(dir.path(), duduclaw_core::EditionProfile::Personal);
        for channel in ["line", "telegram"] {
            for principal in [None, Some(format!("unmapped:{channel}:owner"))] {
                assert!(crate::on_behalf_of::access::system_operation_permitted(dir.path(), principal.as_deref()));
                crate::on_behalf_of::scope_first(principal, async {
                    assert!(operator_machine_access_allowed(dir.path(), &format!("{channel}:owner")));
                    assert!(!operator_machine_access_allowed(dir.path(), "webchat:visitor"));
                    assert!(!operator_machine_access_allowed(dir.path(), "odoolivechat:1:42"));
                    assert!(!operator_machine_access_allowed(dir.path(), "unknown:visitor"));
                }).await;
            }
        }
        assert!(!dir.path().join("users.db").exists(), "owner access must not create users.db");
    }

    #[tokio::test]
    async fn system_operator_access_refuses_unmapped_enterprise_senders_and_missing_identity_store() {
        let dir = tempfile::tempdir().unwrap();
        crate::team_edition::record(dir.path(), duduclaw_core::EditionProfile::Enterprise);
        for channel in ["line", "telegram"] {
            for principal in [None, Some(format!("unmapped:{channel}:owner")), Some("user:missing".into())] {
                if let Some(principal) = principal.as_deref() {
                    assert!(!crate::on_behalf_of::access::system_operation_permitted(dir.path(), Some(principal)));
                }
                crate::on_behalf_of::scope_first(principal, async {
                    assert!(!operator_machine_access_allowed(dir.path(), &format!("{channel}:owner")));
                }).await;
            }
        }
        assert!(!dir.path().join("users.db").exists());
    }
}
