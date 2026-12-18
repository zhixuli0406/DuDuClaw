//! The sender owns retries until this route returns its own durable receipt.
//! No broadcast payload, delivery status or receiver can authorize an assignment.
use super::*;
use crate::autopilot_store::odoo;

fn version(event: &OdooEvent) -> Option<&str> {
    if event.event_type != assignee::TRIGGER
        || !matches!(event.model.as_str(), "crm.lead" | "sale.order")
        || event.record_id <= 0
    {
        return None;
    }
    let raw = event.data.get("write_date")?.as_str()?;
    let fmt = "%Y-%m-%d %H:%M:%S";
    let date = chrono::NaiveDateTime::parse_from_str(raw, fmt).ok()?;
    (date.format(fmt).to_string() == raw).then_some(raw)
}

pub(super) async fn handle(State(state): State<OdooWebhookState>, body: String) -> Response {
    let (event, table) = match verified_webhook(&state.home_dir, &body).await {
        Ok(verified) => verified,
        Err(response) => return response,
    };
    if !OdooConfig::from_toml(&table).member_credentials {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(section) = table.get("odoo") else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(write_date) = version(&event) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"ok":false,"error":"invalid assignment hint"})),
        )
            .into_response();
    };
    let batch = vec![(event.model.clone(), event.record_id, write_date.to_owned())];
    match odoo::accept(
        &state.home_dir,
        assignee::Source::new(section, None),
        batch,
        None,
    )
    .await
    {
        Ok(()) => (
            StatusCode::ACCEPTED,
            axum::Json(json!({"ok":true,"received":true})),
        )
            .into_response(),
        Err(reason) if reason == odoo::NO_RULE => (
            StatusCode::CONFLICT,
            axum::Json(json!({"ok":false,"error":"no enabled assignment rule"})),
        )
            .into_response(),
        Err(_) => {
            warn!("Odoo assignment not received; retry only the assignment webhook");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(json!({"ok":false,"retry":true})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests;
