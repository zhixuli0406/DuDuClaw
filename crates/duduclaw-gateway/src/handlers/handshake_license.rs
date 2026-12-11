//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    // ── OpenClaw handshake ───────────────────────────────────

    pub(crate) fn handle_connect_challenge(&self, _params: Value) -> WsFrame {
        let challenge = uuid::Uuid::new_v4().to_string();
        WsFrame::ok_response("", json!({ "challenge": challenge }))
    }

    pub(crate) fn handle_connect(&self, params: Value) -> WsFrame {
        let version = params
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        WsFrame::ok_response(
            "",
            json!({ "version": crate::updater::current_version(), "client_version": version, "status": "connected", "boot_id": crate::live_events::boot_id() }),
        )
    }

    pub(crate) fn handle_hello_ok(&self, _params: Value) -> WsFrame {
        WsFrame::ok_response("", json!({ "ack": true }))
    }

    /// `license.status` — read-only snapshot of the current LicenseRuntime.
    ///
    /// Returns OpenSource defaults when no runtime is registered (e.g. a
    /// gateway started without `start_gateway`) or when no license file is
    /// installed. Never errors — license queries must not break the
    /// dashboard. Dashboard surface fields are stable across schema bumps
    /// because we project through [`crate::license_runtime::LicenseSnapshot`]
    /// rather than serializing the raw [`duduclaw_license::License`] (which
    /// contains the Ed25519 signature).
    /// `license.fingerprint` — this machine's fingerprint, shown in the
    /// dashboard upgrade card so the operator can have a license issued.
    ///
    /// `fingerprint` is deliberately the **strong** value — identical to what
    /// `duduclaw license fingerprint` prints — because this RPC exists to get a
    /// *new* license issued, and issuing against a legacy placeholder-MAC value
    /// would perpetuate the weak binding this card is meant to fix. `effective`
    /// reports what the currently-installed license is actually bound to, and
    /// `legacy_binding` flags the "still accepted, please re-issue" state.
    pub(crate) async fn handle_license_fingerprint(&self) -> WsFrame {
        if duduclaw_license::fingerprint_hardware_unavailable() {
            return WsFrame::error_response("", "無法讀取此 Mac 的硬體識別，已停止產生新授權指紋。請重新啟動服務後再試。");
        }
        if duduclaw_license::fingerprint_is_hostname_only() {
            return WsFrame::error_response("", "無法取得有效的本機識別，已停止產生新授權指紋。");
        }
        let strong = crate::license_runtime::strong_fingerprint();
        let effective = crate::license_runtime::cached_fingerprint();
        let mut payload = json!({
            "fingerprint": strong,
            "effective": effective,
            "legacy_binding": effective != strong,
            "fingerprint_strength": crate::license_runtime::preferred_fingerprint_strength(),
        });
        if let Some(object) = payload.as_object_mut() {
            if let Some(runtime) = self.license_runtime.as_ref().or_else(|| crate::license_runtime::global()) {
                let snap = runtime.snapshot_for_admin().await.for_admin(true);
                object.insert("binding_format".into(), json!(snap.binding_format));
                object.insert("binding_migration".into(), json!(snap.binding_migration));
                object.insert("rebind_state".into(), json!(snap.rebind_state));
                object.insert("phone_home_overdue".into(), json!(snap.phone_home_overdue));
                object.insert("grace_days_remaining".into(), json!(snap.grace_days_remaining));
            } else {
                // No runtime means no installed license. Match `license.status`,
                // which reports `unbound` rather than the local fingerprint class.
                object.insert("binding_format".into(), json!("unbound"));
                object.insert("binding_migration".into(), Value::Null);
                object.insert("rebind_state".into(), Value::Null);
                object.insert("phone_home_overdue".into(), Value::Null);
                object.insert("grace_days_remaining".into(), Value::Null);
            }
        }
        WsFrame::ok_response("", payload)
    }

    /// `license.activate {key}` — install a purchased license from the
    /// dashboard (base64 blob or raw JSON; filesystem paths deliberately not
    /// accepted from a browser form). Signature/fingerprint/expiry verified
    /// fail-closed, then the license runtime hot-reloads — no restart needed.
    pub(crate) async fn handle_license_activate(&self, params: Value) -> WsFrame {
        let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
        if key.chars().count() > 64_000 {
            return WsFrame::error_response("", "授權金鑰內容過長");
        }
        let Some(runtime) = self.license_runtime.as_ref().or_else(|| crate::license_runtime::global()) else {
            return WsFrame::error_response("", "授權服務尚未就緒，請稍後再試");
        };
        let license = match crate::license_runtime::parse_license_key(key) {
            Ok(l) => l,
            Err(e) => return WsFrame::error_response("", &e),
        };
        match runtime.install_and_reload(license).await {
            Ok(snapshot) => {
                info!(tier = %snapshot.tier, "license activated via dashboard");
                // Edition may have flipped (e.g. → enterprise): push a fresh
                // system.status so open dashboards update without a refresh.
                self.broadcast_system_status().await;
                WsFrame::ok_response("", json!({ "success": true, "status": snapshot }))
            }
            Err(e) => WsFrame::error_response("", &e),
        }
    }

    /// `license.sync` (Admin) — RM-175: refresh the licence from the control
    /// plane now (signed refresh, same verification as the scheduled one),
    /// then answer like `license.status` plus `sync: {outcome, message}` and
    /// `restart_recommended` (the edition resolved now differs from the one
    /// this gateway booted with). Seat limit and expiry apply immediately.
    pub(crate) async fn handle_license_sync(&self) -> WsFrame {
        let Some(runtime) = self.license_runtime.as_ref().or_else(|| crate::license_runtime::global()) else {
            return WsFrame::error_response("", "授權服務尚未就緒，請稍後再試");
        };
        let outcome = runtime.sync_now().await;
        info!(outcome = outcome.as_str(), "license sync requested from dashboard");
        if matches!(
            outcome,
            crate::license_runtime::SyncOutcome::Updated | crate::license_runtime::SyncOutcome::Revoked
        ) {
            self.broadcast_system_status().await;
        }
        self.license_sync_response(&outcome).await
    }

    /// The `license.sync` answer for an outcome (split out for tests).
    pub(crate) async fn license_sync_response(&self, outcome: &crate::license_runtime::SyncOutcome) -> WsFrame {
        let mut payload = match self.license_status_payload(true).await {
            Ok(payload) => payload,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let restart_recommended = match crate::license_runtime::boot_edition_profile() {
            Some(boot) => self.resolve_edition_profile().await != boot,
            None => false,
        };
        if let Some(object) = payload.as_object_mut() {
            object.insert("sync".into(), outcome.to_json());
            object.insert("restart_recommended".into(), json!(restart_recommended));
        }
        WsFrame::ok_response("", payload)
    }

    /// RM-175: `seat_limit` is the cap `agents.create` enforces
    /// ([`Self::effective_agent_cap`]; `null` when uncapped, then
    /// `seat_unlimited: true`), `seats_used` the employees holding a seat
    /// (`duduclaw_core::agent_seats::seat_holders`; `null` when they cannot be
    /// counted). Never an invented number.
    async fn add_seat_fields(&self, payload: &mut Value) {
        let cap = self.effective_agent_cap().await;
        let home = self.home_dir.clone();
        let counts = match duduclaw_core::agent_seats::SeatAdmission::acquire_async(&home).await {
            Ok(admission) => tokio::task::spawn_blocking(move || -> std::io::Result<(usize, usize)> {
                let seats = duduclaw_core::agent_seats::scan_agent_seats(admission.home())?;
                Ok((seats.iter().filter(|s| s.holds_seat()).count(),
                    seats.iter().filter(|s| s.is_avatar_exempt()).count()))
            }).await.ok().and_then(|scan| scan.ok()),
            Err(_) => None,
        };
        if let Some(object) = payload.as_object_mut() {
            object.insert("seat_limit".into(), if cap == 0 { Value::Null } else { json!(cap) });
            object.insert("seat_unlimited".into(), json!(cap == 0));
            object.insert("seats_used".into(), counts.map_or(Value::Null, |(used, _)| json!(used)));
            object.insert("avatars_exempt".into(), counts.map_or(Value::Null, |(_, avatars)| json!(avatars)));
        }
    }

    pub(crate) async fn handle_license_status(&self, is_admin: bool) -> WsFrame {
        match self.license_status_payload(is_admin).await {
            Ok(payload) => WsFrame::ok_response("", payload),
            Err(e) => WsFrame::error_response("", &e),
        }
    }

    /// The `license.status` payload: snapshot plus seat fields.
    async fn license_status_payload(&self, is_admin: bool) -> Result<Value, String> {
        let snapshot = match self.license_runtime.as_ref().or_else(|| crate::license_runtime::global()) {
            Some(runtime) if is_admin => runtime.snapshot_for_admin().await,
            Some(runtime) => runtime.snapshot().await,
            None => crate::license_runtime::LicenseSnapshot {
                tier: duduclaw_license::LicenseTier::OpenSource,
                mode: "opensource",
                installed: false,
                validation_warning: None,
                rebind_state: None, binding_migration: None,
                binding_format: Some("unbound"),
                phone_home_overdue: None,
                grace_days_remaining: None,
                customer_id: None,
                subscription_id: None,
                expires_at: None,
                days_until_expiry: None,
                last_phone_home: None,
                days_since_phone_home: None,
                fingerprint_match: None,
                fingerprint_strength: crate::license_runtime::preferred_fingerprint_strength(),
                max_agents: None,
                nfr: false,
            },
        };

        let snapshot = snapshot.for_admin(is_admin);
        let mut payload = serde_json::to_value(&snapshot)
            .map_err(|e| format!("serialize license snapshot: {e}"))?;
        self.add_seat_fields(&mut payload).await;
        Ok(payload)
    }
}
