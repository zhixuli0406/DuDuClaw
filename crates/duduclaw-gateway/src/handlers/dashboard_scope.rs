//! Minimum roles for the employee dashboard surface, before extension dispatch.
//! Record-level ownership and Viewer/Operator checks still belong to handlers.
use duduclaw_auth::models::UserRole;

const EMPLOYEE_METHODS: &[&str] = &[
    "chat.threads.list",
    "chat.threads.open",
    "chat.threads.history",
    "autopilot.affecting_me",
    "agents.org_chart",
    "org.chart",
    "skills.recent",
    "cron.list",
    "cron.templates",
    "cron.add",
    "cron.update",
    "cron.pause",
    "cron.resume",
    "cron.remove",
    "cron.run_now",
    "reminders.list",
    "reminders.cancel",
    "assign_schedules.list",
    "assign_schedules.pause",
    "assign_schedules.resume",
    "assign_schedules.remove",
];

/// `None` leaves unrelated legacy namespaces to their existing dispatch gates.
/// Unknown methods in the registered namespaces default to Admin, including
/// extensions. Nested chart/recent methods are reserved without changing the
/// rest of the pre-existing agents/skills APIs.
/// RM-027 org chart editing. Proposing and following proposals is Manager
/// work; applying directly (and any future `org.*` member) is Admin.
const MANAGER_METHODS: &[&str] = &["org.propose_change", "org.pending_changes", "org.placement"];

pub(super) fn minimum_role(method: &str) -> Option<UserRole> {
    if super::grok_leftovers_rpc::owns(method) { return Some(UserRole::Admin); }
    if method.split('.').next() == Some("model_tiers") || method == "me.model_cap" {
        return Some(super::model_tiers_rpc::minimum_role(method).unwrap_or(UserRole::Admin));
    }
    if matches!(method, "accounts.refresh_models" | "accounts.update" | "accounts.vendor_budget.set") { return Some(UserRole::Admin); }
    if method.split('.').take(2).eq(["tools", "third_party_rows"]) {
        return Some(UserRole::Admin);
    }
    if method.split('.').take(2).eq(["me", "tools"]) {
        return Some(if super::me_tools_rpc::METHODS.contains(&method) { UserRole::Employee } else { UserRole::Admin });
    }
    if method.split('.').next() == Some("company_tools") {
        return Some(UserRole::Admin);
    }
    if method.split('.').next() == Some("drive_watch") {
        // Company watches have no authoritative department ownership.
        return Some(UserRole::Admin);
    }
    if matches!(method, "approvals.confirm_policy.get" | "approvals.confirm_policy.set")
        || method.split('.').take(2).eq(["approvals", "confirm_policy"]) {
        return Some(UserRole::Admin);
    }
    if super::standing_send_rpc::owns(method) {
        return Some(super::standing_send_rpc::minimum_role(method));
    }
    if super::redaction_keys_rpc::owns(method) || super::redaction_leak_test_rpc::owns(method) {
        return Some(UserRole::Admin);
    }
    if method.split('.').take(2).eq(["redaction", "canaries"])
        || method.split('.').take(2).eq(["redaction", "model_checks"]) {
        return Some(UserRole::Admin);
    }
    if matches!(method, "redaction.consistency.get" | "redaction.consistency.set") {
        return Some(UserRole::Admin);
    }
    if method == "users.manager_change_preview" {
        return Some(UserRole::Admin);
    }
    if super::self_create_member_rpc::owns(method) {
        // Only explicitly implemented member methods receive Employee scope.
        return Some(if super::self_create_member_rpc::METHODS.contains(&method) {
            UserRole::Employee
        } else { UserRole::Admin });
    }
    if EMPLOYEE_METHODS.contains(&method) {
        return Some(UserRole::Employee);
    }
    if method.split('.').take(2).eq(["chat", "threads"]) {
        return Some(UserRole::Admin);
    }
    if MANAGER_METHODS.contains(&method) {
        return Some(UserRole::Manager);
    }
    if method == "system.outage_status" {
        return Some(UserRole::Admin);
    }
    let namespace = method.split('.').next().unwrap_or("");
    // Isolation connector lifecycle: Admin, plus step-up in its handler.
    if method.strip_prefix("isolation.").is_some_and(|rest| rest.starts_with("connector_")) {
        return Some(UserRole::Admin);
    }
    if namespace == "org" || method.split('.').take(2).eq(["templates", "self_create"]) {
        return Some(UserRole::Admin);
    }
    if matches!(namespace, "cron" | "reminders" | "assign_schedules")
        || method.starts_with("agents.org_chart.")
        || method.starts_with("skills.recent.")
    {
        Some(UserRole::Admin)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_scope_registers_employee_methods_explicitly() {
        for method in EMPLOYEE_METHODS {
            assert_eq!(minimum_role(method), Some(UserRole::Employee), "{method}");
        }
        for method in ["cron", "cron.future", "cron.add.future", "reminders.future",
            "assign_schedules.future", "agents.org_chart.future", "skills.recent.future",
            "isolation.connector_list", "isolation.connector_provision", "isolation.connector_future"] {
            assert_eq!(minimum_role(method), Some(UserRole::Admin), "{method}");
        }
        for method in ["ping", "agents.list", "skills.list", "cronish.list", "isolation.recording_status", "organization.list"] {
            assert_eq!(minimum_role(method), None, "{method}");
        }
    }

    #[test]
    fn org_chart_editing_methods_have_explicit_floors() {
        assert_eq!(minimum_role("org.propose_change"), Some(UserRole::Manager));
        assert_eq!(minimum_role("org.pending_changes"), Some(UserRole::Manager));
        assert_eq!(minimum_role("org.placement"), Some(UserRole::Manager));
        assert_eq!(minimum_role("org.apply_change"), Some(UserRole::Admin));
        assert_eq!(minimum_role("org.chart"), Some(UserRole::Employee));
        assert_eq!(minimum_role("org.chart.future"), Some(UserRole::Admin));
        // Fail closed for any member nobody registered.
        assert_eq!(minimum_role("org.future"), Some(UserRole::Admin));
        assert_eq!(minimum_role("org"), Some(UserRole::Admin));
    }
}
