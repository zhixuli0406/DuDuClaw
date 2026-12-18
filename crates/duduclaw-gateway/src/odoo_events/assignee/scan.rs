//! Sole poll producer for private assignments. Catch up after restarts without
//! changing the records, order, cadence or company scope of ordinary events.
use super::*;
use crate::autopilot_store::odoo;

pub(crate) async fn scan(home: &Path) {
    loop {
        let cfg = load_odoo_config(home);
        if cfg.member_credentials
            && polling_active(&cfg)
            && duduclaw_core::gateway_instance::held(home)
            && effective_poll_models(&cfg)
                .iter()
                .any(|m| matches!(m.as_str(), "crm.lead" | "sale.order"))
        {
            let active = match odoo::open(home).and_then(|db| odoo::rules(&db)) {
                Ok(rules) => rules.iter().any(|rule| authorized(home, rule).is_ok()),
                Err(_) => {
                    warn!("Odoo assignment storage unavailable; private poll cursor retained");
                    false
                }
            };
            if active {
                let Ok(_permit) = READS.acquire().await else {
                    return;
                };
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(15), page(home)).await,
                    Ok(Ok(()))
                ) {
                    warn!("Odoo assignment catch-up deferred");
                }
            }
        }
        tokio::time::sleep(effective_poll_interval(&cfg)).await;
    }
}

async fn page(home: &Path) -> Check<()> {
    let table = read_config_table(home).ok_or(CHANGED)?;
    let cfg = OdooConfig::from_toml(&table);
    let section = table.get("odoo").ok_or(CHANGED)?;
    let models: Vec<_> = effective_poll_models(&cfg)
        .into_iter()
        .filter(|m| matches!(m.as_str(), "crm.lead" | "sale.order") && snapshot(home, m, 1).is_ok())
        .collect();
    if models.is_empty() || !polling_active(&cfg) {
        return Err(CHANGED);
    }
    let authority = poll_io_authority(home.to_owned(), section.clone());
    let credential = resolve_snapshot_credential(home, &table, &cfg)
        .await
        .ok_or(DENIED)?;
    let conn = OdooConnector::connect_checked(&cfg, &credential, authority)
        .await
        .map_err(remote_error)?;
    if !supported(&conn.edition_gate.odoo_version, cfg.uses_json2()) {
        return Err(ACL);
    }
    let uid = conn.uid.filter(|id| *id > 0).ok_or(ACL)?;
    let user = row(
        &conn,
        "res.users",
        uid,
        &["id", "company_ids", "active", "login"],
        &[],
    )
    .await?;
    let mut companies = account(&user, &cfg.username)?;
    companies.sort_unstable();
    let source = Source::new(section, Some(&conn));
    let key = payload_hash(&json!([source, companies]));
    let conn = conn.with_company_ids(companies);
    // Persist every initial lower bound before fetching a page. Retrying
    // the first full or interrupted page must not slide the five-minute window.
    let first = (chrono::Utc::now() - chrono::Duration::minutes(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut positions = Vec::new();
    for model in models {
        let stored = {
            let db = odoo::open(home).map_err(|_| RETRY)?;
            odoo::poll_position(&db, &key, &model).map_err(|_| RETRY)?
        };
        let previous = if let Some(raw) = stored {
            raw
        } else {
            let raw = serde_json::to_string(&(&first, 0_i64)).map_err(|_| DENIED)?;
            odoo::accept(
                home,
                source.clone(),
                Vec::new(),
                Some((key.clone(), model.clone(), raw.clone(), None)),
            )
            .await
            .map_err(|_| RETRY)?;
            raw
        };
        positions.push((model, previous));
    }
    for (model, previous) in positions {
        let (date, id): (String, i64) = serde_json::from_str(&previous).map_err(|_| DENIED)?;
        let mut tracker = PollTracker::with_limit(100);
        tracker
            .resume_position(&model, &date, id)
            .map_err(|_| DENIED)?;
        let records = match tracker
            .poll_model(&conn, &model, &["id", "write_date"])
            .await
        {
            Ok(records) => records,
            Err(_) => {
                warn!(%model,"Odoo assignment page deferred");
                continue;
            }
        };
        conn.verify_io().map_err(|_| CHANGED)?;
        let Some(position) = tracker.position(&model) else {
            continue;
        };
        let next = serde_json::to_string(&position).map_err(|_| DENIED)?;
        let mut batch = Vec::new();
        for record in records {
            batch.push((
                model.clone(),
                positive(&record["id"])?,
                record["write_date"].as_str().ok_or(ACL)?.to_owned(),
            ));
        }
        odoo::accept(
            home,
            source.clone(),
            batch,
            Some((key.clone(), model, next, Some(previous))),
        )
        .await
        .map_err(|_| RETRY)?;
    }
    Ok(())
}
