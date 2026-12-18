//! No network query runs on the broadcast receiver or under a DB writer.
use super::*;
use crate::autopilot_store::odoo::Receipt;
use crate::odoo_events::assignee;

impl AutopilotEngine {
    pub(super) async fn consume_assignments(&self) {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if !duduclaw_core::gateway_instance::held(&self.home_dir) {
                continue;
            }
            match self.store.odoo_claim().await {
                Ok(Some(item)) => {
                    let (result, retry) = match self.admit_assignment(&item).await {
                        Ok(code) => (code, false),
                        Err(code) => (code, true),
                    };
                    if let Err(error) = self.store.odoo_finish(&item, result, retry).await {
                        warn!(%error,"Odoo receipt retained for recovery");
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    warn!(%error,"Odoo inbox unavailable; private delivery deferred");
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    continue;
                }
            }
            if let Err(error) = self.advance_assignment_once().await {
                warn!(%error,"Odoo run retained for recovery");
            }
        }
    }

    // Err leaves the receipt retryable. Ok is either an exact durable run or
    // a final disposition committed with its history under the claim token.
    async fn admit_assignment(&self, item: &Receipt) -> Result<&'static str, &'static str> {
        // After a crash between the run COMMIT and ACK, recover that exact
        // admission even if the rule or login has since been revoked. Execution
        // still needs live authorization and the original frozen fields.
        if let Some(fields) = &item.frozen {
            let key = fields
                .get("event_id")
                .and_then(Value::as_str)
                .ok_or("missing_odoo_event")?;
            let id = DurableDelivery::Odoo(key).run_id(&item.rule);
            if let Some(run) = self
                .store
                .get_run(&id)
                .await
                .map_err(|_| "run_unavailable")?
            {
                let raw = serde_json::to_string(fields).map_err(|_| "invalid_odoo_projection")?;
                return Ok(
                    if run.rule_hash == item.revision
                        && run
                            .verify_protected_replay(
                                &id,
                                &item.rule,
                                assignee::TRIGGER,
                                &crate::autopilot_approval::event_ref(assignee::TRIGGER, fields),
                                &raw,
                            )
                            .is_ok()
                    {
                        "accepted"
                    } else {
                        "stale_replay"
                    },
                );
            }
        }
        let Some(rule) = self
            .store
            .get_rule(&item.rule)
            .await
            .map_err(|_| "rule_unavailable")?
        else {
            return Ok("rule_removed");
        };
        if crate::autopilot_approval::rule_revision_hash(&rule) != item.revision || !rule.enabled {
            return Ok("rule_changed");
        }
        if let Err(code) = assignee::authorized(&self.home_dir, &rule) {
            return Ok(code);
        }
        if !item.source.current(&self.home_dir) {
            return Ok("source_changed");
        }
        let fields = match assignee::lookup(
            &self.home_dir,
            &item.model,
            item.record,
            (&item.source, &item.version, item.observe_only),
            &rule,
            item.max_grant,
            item.frozen.as_ref(),
        )
        .await
        {
            Ok(f) => f,
            Err("odoo_read_retry") => return Err("odoo_read_retry"),
            Err("odoo_assignment_storage_unavailable") => {
                return Err("odoo_assignment_storage_unavailable");
            }
            Err(code) => return Ok(code),
        };
        let origin = EventOrigin::gateway();
        if crate::autopilot_scope::check(&self.home_dir, &rule, None, &fields, origin)
            != crate::autopilot_scope::ScopeDecision::Allow
        {
            return Ok("scope_denied");
        }
        let Ok(conditions) = serde_json::from_str::<Value>(&rule.conditions) else {
            return Ok("invalid_conditions");
        };
        if crate::handlers::validate_autopilot_conditions(&conditions).is_err() {
            return Ok("invalid_conditions");
        }
        if !evaluate(&conditions, &assignee::public_fields(&fields)) {
            return Ok("conditions_unmatched");
        }
        let key = fields
            .get("event_id")
            .and_then(Value::as_str)
            .ok_or("missing_odoo_event")?;
        let delivery = DurableDelivery::Odoo(key);
        let id = delivery.run_id(&rule.id);
        let raw = serde_json::to_string(&fields).map_err(|_| "invalid_odoo_projection")?;
        self.store
            .odoo_pin(item, &fields)
            .await
            .map_err(|_| "odoo_pin_failed")?;
        if !duduclaw_core::gateway_instance::held(&self.home_dir) {
            return Err("gateway_unavailable");
        }
        if self
            .store
            .get_run(&id)
            .await
            .map_err(|_| "run_unavailable")?
            .is_none()
        {
            self.fire_matched_rule_delivery(
                origin,
                &rule,
                assignee::TRIGGER,
                &fields,
                chrono::Utc::now(),
                Some(delivery),
            )
            .await
            .map_err(|_| "admission_deferred")?;
        }
        let Some(run) = self
            .store
            .get_run(&id)
            .await
            .map_err(|_| "run_unavailable")?
        else {
            return Ok("rule_skipped");
        };
        if run.rule_hash != item.revision
            || run
                .verify_protected_replay(
                    &id,
                    &rule.id,
                    assignee::TRIGGER,
                    &crate::autopilot_approval::event_ref(assignee::TRIGGER, &fields),
                    &raw,
                )
                .is_err()
        {
            return Ok("stale_replay");
        }
        Ok("accepted")
    }
}
