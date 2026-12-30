//! `[approval] forbid_self_approval` (default off): a request raised while
//! an employee works for a person cannot be approved by that same person.
//! Denying stays possible. Bound requests are not covered here: they are
//! decided only by the exact person they are bound to.

use std::path::Path;

/// Reply when the decider is the person the request was raised for.
pub const REFUSAL: &str =
    "這項要求是 AI 員工替你辦事時提出的，依設定不能由你自己同意，請另一位有權限的人決定（拒絕仍可以）。";

/// `[approval] forbid_self_approval` from `<home>/config.toml`. Missing file
/// or key = off; a file that exists but cannot be read or parsed = on (a
/// gate that cannot read its config denies).
pub fn enabled(home: &Path) -> bool {
    let content = match std::fs::read_to_string(home.join("config.toml")) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let Ok(table) = content.parse::<toml::Table>() else {
        return true;
    };
    let Some(section) = table.get("approval") else {
        return false;
    };
    let Some(section) = section.as_table() else {
        return true;
    };
    match section.get("forbid_self_approval") {
        None => false,
        Some(v) => v.as_bool().unwrap_or(true),
    }
}

/// Whether approving a request raised for `on_behalf_of` is refused for
/// `decider` (the decider's own principal, wire form).
pub fn refuses(home: &Path, on_behalf_of: Option<&str>, decider: Option<&str>, approve: bool) -> bool {
    if !approve {
        return false;
    }
    match (on_behalf_of, decider) {
        (Some(raised_for), Some(decider)) if raised_for == decider => enabled(home),
        _ => false,
    }
}

/// Mandatory separation for accounting approvals. Verified channel requesters
/// are normally stored as user principals. Check legacy channel references and
/// previously unmapped senders that now have a verified binding as well.
pub(crate) fn accounting_refuses(
    home: &Path, db: &duduclaw_auth::UserDb, on_behalf_of: Option<&str>, decider_id: &str,
) -> bool {
    use duduclaw_core::{HumanPrincipal, human_principal::DIGEST_UNAVAILABLE};

    let Some(raw) = on_behalf_of else { return false };
    match HumanPrincipal::parse(raw) {
        Ok(HumanPrincipal::User(id)) => id == decider_id,
        Ok(HumanPrincipal::Unmapped { channel, digest }) if digest != DIGEST_UNAVAILABLE => {
            db.channel_identities_for_user(decider_id).map_or(true, |identities| {
                identities.iter().filter(|identity| identity.verified && identity.channel == channel)
                    .any(|identity| {
                        let current = crate::trigger_route::access::keyed_digest(home, &channel, &identity.channel_user_id);
                        current == DIGEST_UNAVAILABLE || current == digest
                    })
            })
        }
        Ok(HumanPrincipal::Unmapped { .. }) => true,
        Err(_) => {
            let Some((channel, sender)) = raw.split_once(':') else { return true };
            if sender.is_empty() || matches!(channel, "user" | "unmapped")
                || HumanPrincipal::unmapped(channel, DIGEST_UNAVAILABLE).is_none()
            {
                return true;
            }
            match db.find_verified_user_id_by_channel(channel, sender) {
                Ok(Some(id)) => id == decider_id,
                Ok(None) | Err(_) => true,
            }
        }
    }
}

#[cfg(test)]
mod accounting_tests {
    use super::*;
    use duduclaw_auth::{UserDb, UserRole};
    use duduclaw_core::HumanPrincipal;

    #[test]
    fn protected_accounting_approval_rechecks_verified_requester_identity() {
        let home = crate::fs_safe::gateway_private_test_home();
        let db = UserDb::new(&home.path().join("users.db")).unwrap();
        let requester = db.create_user("a@test.invalid", "Requester", "test-password", UserRole::Admin).unwrap();
        let approver = db.create_user("b@test.invalid", "Approver", "test-password", UserRole::Manager).unwrap();
        let channel = "telegram";
        let sender = "4298";
        let digest = crate::trigger_route::access::keyed_digest(home.path(), channel, sender);
        let unmapped = HumanPrincipal::unmapped(channel, &digest).unwrap().to_string();
        assert_ne!(digest, duduclaw_core::human_principal::DIGEST_UNAVAILABLE);
        assert!(accounting_refuses(home.path(), &db, Some("telegram:4298"), &requester.id));
        db.bind_channel_identity(&requester.id, channel, sender, true).unwrap();
        let canonical = HumanPrincipal::user(&requester.id).unwrap().to_string();
        for principal in [canonical.as_str(), "telegram:4298", unmapped.as_str()] {
            assert!(accounting_refuses(home.path(), &db, Some(principal), &requester.id));
            assert!(!accounting_refuses(home.path(), &db, Some(principal), &approver.id));
        }
        assert!(accounting_refuses(home.path(), &db, Some("unknown:rejected-principal"), &approver.id));
    }
}
