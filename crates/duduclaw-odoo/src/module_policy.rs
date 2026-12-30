//! RM-251 module permissions and high-risk operation classification.
use serde::{Deserialize, Deserializer, Serialize};

use crate::access_policy::{OdooOp, Verb, valid_policy_model};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OdooModule {
    Purchasing,
    Sales,
    Accounting,
    Hr,
    AdminSettings,
    Other,
}

impl OdooModule {
    pub const ALL: [Self; 6] = [
        Self::Purchasing,
        Self::Sales,
        Self::Accounting,
        Self::Hr,
        Self::AdminSettings,
        Self::Other,
    ];

    pub fn classify(model: &str) -> Self {
        if !valid_policy_model(model) {
            return Self::Other;
        }
        match model {
            "product.supplierinfo" => return Self::Purchasing,
            "res.currency"
            | "res.currency.rate"
            | "res.bank"
            | "res.partner.bank"
            | "payment.transaction"
            | "payment.provider"
            | "payment.method" => return Self::Accounting,
            "fetchmail.server" | "payment.token" | "res.config.settings" => {
                return Self::AdminSettings;
            }
            _ => {}
        }
        let mut parts = model.split('.');
        match parts.next() {
            Some("purchase") => Self::Purchasing,
            Some("sale" | "crm" | "pos" | "delivery" | "loyalty" | "quotation") => Self::Sales,
            Some("account") => Self::Accounting,
            Some("hr") => Self::Hr,
            Some("ir" | "base" | "auth_oauth" | "auth_totp" | "web_tour" | "web_editor") => {
                Self::AdminSettings
            }
            Some("res") if matches!(parts.next(), Some("users" | "groups" | "company")) => {
                Self::AdminSettings
            }
            _ => Self::Other,
        }
    }
}

pub const MODEL_FAMILIES: &[&str] = &[
    "purchase",
    "sale",
    "crm",
    "pos",
    "delivery",
    "loyalty",
    "quotation",
    "account",
    "hr",
    "ir",
    "base",
    "auth_oauth",
    "auth_totp",
    "web_tour",
    "web_editor",
    "res.users",
];

fn legacy_other_write(model: &str) -> bool {
    match model.split('.').next() {
        Some(
            "stock" | "mrp" | "project" | "helpdesk" | "calendar" | "fleet" | "maintenance"
            | "website" | "im_livechat" | "product",
        ) => true,
        Some("res") => matches!(
            model,
            "res.partner" | "res.country" | "res.country.state" | "res.country.group"
        ),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OdooModuleCrud {
    pub read: bool,
    pub create: bool,
    pub write: bool,
    pub unlink: bool,
}

impl OdooModuleCrud {
    fn intersect(self, other: Self) -> Self {
        Self {
            read: self.read && other.read,
            create: self.create && other.create,
            write: self.write && other.write,
            unlink: self.unlink && other.unlink,
        }
    }

    pub fn allows(self, verb: Verb) -> bool {
        match verb {
            Verb::Read => self.read,
            Verb::Create => self.create,
            Verb::Unlink => self.unlink,
            _ => self.write,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OdooModulePermissions {
    pub purchasing: OdooModuleCrud,
    pub sales: OdooModuleCrud,
    pub accounting: OdooModuleCrud,
    pub hr: OdooModuleCrud,
    pub admin_settings: OdooModuleCrud,
    pub other: OdooModuleCrud,
}

impl OdooModulePermissions {
    pub fn default_matrix() -> Self {
        let read_only = OdooModuleCrud {
            read: true,
            ..Default::default()
        };
        Self {
            purchasing: read_only,
            sales: read_only,
            accounting: read_only,
            other: read_only,
            ..Default::default()
        }
    }

    pub fn get(self, module: OdooModule) -> OdooModuleCrud {
        match module {
            OdooModule::Purchasing => self.purchasing,
            OdooModule::Sales => self.sales,
            OdooModule::Accounting => self.accounting,
            OdooModule::Hr => self.hr,
            OdooModule::AdminSettings => self.admin_settings,
            OdooModule::Other => self.other,
        }
    }

    pub fn effective(company: Option<Self>, agent: Option<Self>) -> Self {
        let company = company.unwrap_or_else(Self::default_matrix);
        let agent = agent.unwrap_or(company);
        Self {
            purchasing: company.purchasing.intersect(agent.purchasing),
            sales: company.sales.intersect(agent.sales),
            accounting: company.accounting.intersect(agent.accounting),
            hr: company.hr.intersect(agent.hr),
            admin_settings: company.admin_settings.intersect(agent.admin_settings),
            other: company.other.intersect(agent.other),
        }
    }

    pub fn widens(before: Option<Self>, after: Option<Self>) -> bool {
        match (before, after) {
            (Some(_), None) => true,
            (before, Some(after)) => OdooModule::ALL.into_iter().any(|module| {
                let new = after.get(module);
                let old = before.unwrap_or_else(Self::default_matrix).get(module);
                [Verb::Read, Verb::Create, Verb::Write, Verb::Unlink]
                    .into_iter()
                    .any(|verb| new.allows(verb) && !old.allows(verb))
            }),
            (None, None) => false,
        }
    }
}

pub fn module_allows(
    company: Option<OdooModulePermissions>,
    agent: Option<OdooModulePermissions>,
    op: &OdooOp<'_>,
) -> bool {
    let module = OdooModule::classify(op.model);
    if company.is_none() && agent.is_none() {
        // Keep incumbent grants, with explicit opt-in for accounting and unknown-model writes.
        return op.verb == Verb::Read
            || (module != OdooModule::Accounting
                && (module != OdooModule::Other || legacy_other_write(op.model)));
    }
    OdooModulePermissions::effective(company, agent)
        .get(module)
        .allows(op.verb)
}

pub fn deserialize_read_only_models<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<String>, D::Error> {
    let mut models = Vec::<String>::deserialize(d)?;
    if models.iter().any(|model| !valid_policy_model(model)) {
        return Err(serde::de::Error::custom(
            "Invalid read-only Odoo model name",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    models.retain(|model| seen.insert(model.clone()));
    Ok(models)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighRiskActionKind {
    Post,
    Unpost,
    Confirm,
}

impl HighRiskActionKind {
    pub fn classify(model: &str, method: &str) -> Option<Self> {
        let module = OdooModule::classify(model);
        match method {
            "action_post" if module == OdooModule::Accounting => Some(Self::Post),
            "action_draft" | "action_cancel"
                if module == OdooModule::Accounting
                    || matches!(model, "sale.order" | "purchase.order") =>
            {
                Some(Self::Unpost)
            }
            "action_validate" if module == OdooModule::Accounting => Some(Self::Confirm),
            "button_confirm" if module == OdooModule::Purchasing => Some(Self::Confirm),
            "button_draft"
            | "button_cancel"
            | "remove_move_reconcile"
            | "js_remove_outstanding_partial" => Some(Self::Unpost),
            "action_confirm"
            | "action_create_payments"
            | "reconcile"
            | "js_assign_outstanding_line" => Some(Self::Confirm),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighRiskActionPolicy {
    Deny,
    #[default]
    RequireApproval,
    AllowAuto,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OdooHighRiskActions {
    pub post: HighRiskActionPolicy,
    pub unpost: HighRiskActionPolicy,
    pub confirm: HighRiskActionPolicy,
    #[serde(
        deserialize_with = "deserialize_amount_cap",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_approve_max_amount: Option<f64>,
}

pub fn deserialize_amount_cap<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    let cap = Option::<f64>::deserialize(d)?;
    if cap.is_some_and(|cap| !cap.is_finite() || cap < 0.0) {
        return Err(serde::de::Error::custom(
            "Expected a finite non-negative Odoo amount cap",
        ));
    }
    Ok(cap)
}

impl OdooHighRiskActions {
    pub fn decision(
        self,
        action: HighRiskActionKind,
        trusted_amount: Option<f64>,
    ) -> HighRiskActionPolicy {
        let policy = match action {
            HighRiskActionKind::Post => self.post,
            HighRiskActionKind::Unpost => self.unpost,
            HighRiskActionKind::Confirm => self.confirm,
        };
        if policy == HighRiskActionPolicy::AllowAuto
            && self.auto_approve_max_amount.is_some_and(|cap| {
                cap > 0.0
                    && trusted_amount
                        .is_none_or(|amount| !amount.is_finite() || amount < 0.0 || amount > cap)
            })
        {
            return HighRiskActionPolicy::RequireApproval;
        }
        policy
    }

    pub fn widens(self, after: Self) -> bool {
        let cap = |value: Option<f64>| value.filter(|&n| n > 0.0).unwrap_or(f64::INFINITY);
        after.post > self.post
            || after.unpost > self.unpost
            || after.confirm > self.confirm
            || cap(after.auto_approve_max_amount) > cap(self.auto_approve_max_amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AgentOdooConfig,
        access_policy::{OdooAccessConfig, ToolKind, method_verb},
    };

    fn operation<'a>(model: &'a str, method: &'a str) -> OdooOp<'a> {
        OdooOp {
            tool: ToolKind::Generic,
            model,
            method,
            verb: method_verb(method),
        }
    }

    #[test]
    fn exact_overrides_and_segment_boundaries_cover_all_modules() {
        use OdooModule::*;
        for (model, wanted) in [
            ("product.supplierinfo", Purchasing),
            ("purchase.requisition.line", Purchasing),
            ("loyalty.card", Sales),
            ("pos.order", Sales),
            ("res.partner.bank", Accounting),
            ("account.analytic.line", Accounting),
            ("payment.method", Accounting),
            ("hr.expense.sheet", Hr),
            ("res.users.settings", AdminSettings),
            ("ir.attachment", AdminSettings),
            ("payment.token", AdminSettings),
            ("product.supplierinfo.custom", Other),
            ("res.usersettings", Other),
            ("x_secret_ledger", Other),
            ("custom_fin.entry", Other),
            ("account.", Other),
            ("res.partner", Other),
        ] {
            assert_eq!(OdooModule::classify(model), wanted, "{model}");
        }
    }

    #[test]
    fn strict_matrices_preserve_legacy_and_only_allow_intersection() {
        let company = OdooAccessConfig::parse_config_toml(
            "[odoo_access.module_permissions.accounting]\nread=true\ncreate=true\nwrite=true",
        )
        .unwrap();
        let agent = AgentOdooConfig::parse_agent_toml(
            "[odoo.module_permissions.accounting]\nread=true\nwrite=true\nunlink=true",
        )
        .unwrap()
        .unwrap();
        for (method, allowed) in [
            ("read", true),
            ("create", false),
            ("write", true),
            ("action_post", true),
            ("unlink", false),
        ] {
            assert_eq!(
                company.module_allows(&agent, &operation("account.move", method)),
                allowed
            );
        }
        let legacy = OdooAccessConfig::default();
        let default_agent = AgentOdooConfig::default();
        assert!(legacy.module_allows(&default_agent, &operation("sale.order", "create")));
        assert!(legacy.module_allows(&default_agent, &operation("account.move", "read")));
        for model in ["account.move", "custom_fin.entry", "x_secret_ledger"] {
            assert!(!legacy.module_allows(&default_agent, &operation(model, "create")));
        }
        assert!(!legacy.module_allows(&agent, &operation("account.move", "write")));
        assert!(!company.module_allows(&agent, &operation("sale.order", "read")));
        for section in [
            "accounting]\nwriter=true",
            "sales]\nwrite=1",
            "purchasing]\nread='true'",
            "typo]\nread=true",
        ] {
            let raw = format!("[odoo_access.module_permissions.{section}");
            assert!(OdooAccessConfig::parse_config_toml(&raw).is_err());
        }
    }

    #[test]
    fn read_only_union_applies_to_parent_and_related_mutations() {
        let company = OdooAccessConfig::parse_config_toml(
            "[odoo_access]\nread_only_models=['account.move']\n[odoo_access.module_permissions.accounting]\nread=true\ncreate=true\nwrite=true\nunlink=true",
        ).unwrap();
        let agent = AgentOdooConfig::parse_agent_toml(
            "[odoo]\nread_only_models=['account.move.line','account.move']",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            company.effective_read_only_models(&agent),
            ["account.move", "account.move.line"]
        );
        for model in ["account.move", "account.move.line"] {
            assert!(company.module_allows(&agent, &operation(model, "read")));
            for method in ["create", "write", "unlink", "action_post", "button_draft"] {
                assert!(!company.module_allows(&agent, &operation(model, method)));
            }
            let mut attach = operation(model, "create");
            attach.verb = Verb::Attach;
            assert!(!company.module_allows(&agent, &attach));
        }
        assert!(
            OdooAccessConfig::parse_config_toml("[odoo_access]\nread_only_models=['account.*']")
                .is_err()
        );
        assert!(
            AgentOdooConfig::parse_agent_toml("[odoo]\nread_only_models=['account..move']")
                .is_err()
        );
    }

    #[test]
    fn high_risk_defaults_and_caps_are_fail_closed() {
        use HighRiskActionKind::*;
        use HighRiskActionPolicy::*;
        let default = OdooHighRiskActions::default();
        for kind in [Post, Unpost, Confirm] {
            assert_eq!(default.decision(kind, Some(0.0)), RequireApproval);
        }
        let auto = OdooHighRiskActions {
            post: AllowAuto,
            unpost: Deny,
            auto_approve_max_amount: Some(100.0),
            ..default
        };
        assert!(default.widens(auto));
        assert!(auto.widens(OdooHighRiskActions {
            auto_approve_max_amount: None,
            ..auto
        }));
        for amount in [
            None,
            Some(100.01),
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(-1.0),
        ] {
            assert_eq!(auto.decision(Post, amount), RequireApproval);
        }
        assert_eq!(auto.decision(Post, Some(100.0)), AllowAuto);
        assert_eq!(auto.decision(Unpost, Some(0.0)), Deny);
        for amount in ["nan", "inf", "-inf", "-0.01"] {
            let raw = format!("[odoo.high_risk_actions]\nauto_approve_max_amount={amount}");
            assert!(AgentOdooConfig::parse_agent_toml(&raw).is_err());
        }
        for (model, method, kind) in [
            ("account.move", "action_post", Post),
            ("account.move", "button_draft", Unpost),
            ("account.move", "button_cancel", Unpost),
            ("sale.order", "action_confirm", Confirm),
            ("account.payment", "action_draft", Unpost),
            ("account.payment", "action_cancel", Unpost),
            ("sale.order", "action_cancel", Unpost),
            ("purchase.order", "action_draft", Unpost),
            ("purchase.order", "action_cancel", Unpost),
            ("account.payment", "action_validate", Confirm),
            ("purchase.order", "button_confirm", Confirm),
        ] {
            assert_eq!(HighRiskActionKind::classify(model, method), Some(kind));
            assert_eq!(default.decision(kind, None), RequireApproval);
        }
        for method in [
            "action_draft",
            "action_cancel",
            "action_validate",
            "button_confirm",
        ] {
            assert_eq!(
                HighRiskActionKind::classify("x_custom.record", method),
                None
            );
        }
    }
}
