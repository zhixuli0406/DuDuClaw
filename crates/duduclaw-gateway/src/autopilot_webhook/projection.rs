//! Offline preparation for a structured payload declared by a destination administrator.
//! The caller must resolve destination authority and event provenance before passing input.

pub use crate::autopilot_fields::FieldContext;
use crate::autopilot_fields::{placeholder_allowed, valid_segment};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum ScalarKind {
    Text,
    Number,
    Boolean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    InvalidMapping,
    MappingExceedsDestinationSchema,
    FieldOutsideEventVocabulary,
    MissingOrWrongType,
    EmptyPayload,
    PayloadOverLimit,
}

#[derive(Clone, Debug)]
pub struct ApprovedField<'a> {
    pub event_path: &'a str,
    pub kind: ScalarKind,
}

/// Project just the declared event fields as typed scalars. URLs, headers,
/// methods and destination credentials are outside the payload contract.
pub fn project(
    trigger_event: &str,
    context: &FieldContext<'_>,
    event: &Value,
    approved: &BTreeMap<&str, ApprovedField<'_>>,
    selection: &[&str],
    max_payload_bytes: usize,
) -> Result<Value, Rejection> {
    if selection.is_empty() {
        return Err(Rejection::EmptyPayload);
    }
    if selection.len() > approved.len() {
        return Err(Rejection::MappingExceedsDestinationSchema);
    }

    let mut payload = Map::new();
    let mut min_payload_bytes = 0_usize;
    for &key in selection {
        if !valid_segment(key) || payload.contains_key(key) {
            return Err(Rejection::InvalidMapping);
        }
        let field = approved
            .get(key)
            .ok_or(Rejection::MappingExceedsDestinationSchema)?;
        let path = field.event_path.split('.').collect::<Vec<_>>();
        if !placeholder_allowed(trigger_event, &path, context) {
            return Err(Rejection::FieldOutsideEventVocabulary);
        }

        let mut value = event;
        for segment in path {
            value = value
                .as_object()
                .and_then(|object| object.get(segment))
                .ok_or(Rejection::MissingOrWrongType)?;
        }
        let matches = match field.kind {
            ScalarKind::Text => value.is_string(),
            ScalarKind::Number => value.is_number(),
            ScalarKind::Boolean => value.is_boolean(),
        };
        if !matches {
            return Err(Rejection::MissingOrWrongType);
        }
        min_payload_bytes = min_payload_bytes
            .saturating_add(key.len())
            .saturating_add(value.as_str().map_or(1, str::len));
        if min_payload_bytes > max_payload_bytes {
            return Err(Rejection::PayloadOverLimit);
        }
        payload.insert(key.to_owned(), value.clone());
    }

    let result = Value::Object(payload);
    let size = serde_json::to_vec(&result)
        .expect("JSON Value is serializable")
        .len();
    if size > max_payload_bytes {
        return Err(Rejection::PayloadOverLimit);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CONTEXT: FieldContext<'_> = FieldContext {
        cep_then_event: None,
        tick_fields: &[],
    };
    const LIMIT: usize = 1024;

    fn fields() -> BTreeMap<&'static str, ApprovedField<'static>> {
        BTreeMap::from([
            (
                "event_id",
                ApprovedField {
                    event_path: "event_id",
                    kind: ScalarKind::Text,
                },
            ),
            (
                "state",
                ApprovedField {
                    event_path: "status",
                    kind: ScalarKind::Text,
                },
            ),
        ])
    }

    #[test]
    fn yields_only_selected_fields_and_never_copies_transport_instructions() {
        let event = json!({"event_id":"evt-2","status":"approved","url":"https://ignored.invalid",
                            "headers":{"authorization":"synthetic-private"},"private_reason":"fixture"});
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &event,
                &fields(),
                &["state"],
                LIMIT
            ),
            Ok(json!({"state":"approved"}))
        );
    }

    #[test]
    fn rejects_fields_outside_admin_registration() {
        let event = json!({"event_id":"evt-2","status":"approved","approval_id":"not-selected"});
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &event,
                &fields(),
                &["approval_id"],
                LIMIT
            ),
            Err(Rejection::MappingExceedsDestinationSchema)
        );
    }

    #[test]
    fn rejects_destination_schema_fields_the_event_does_not_publish() {
        let map = BTreeMap::from([(
            "secret",
            ApprovedField {
                event_path: "private_reason",
                kind: ScalarKind::Text,
            },
        )]);
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &json!({"private_reason":"fixture"}),
                &map,
                &["secret"],
                LIMIT
            ),
            Err(Rejection::FieldOutsideEventVocabulary)
        );
    }

    #[test]
    fn rejects_missing_and_non_scalar_values_whole_payload() {
        for bad in [
            json!(null),
            json!(3),
            json!({}),
            json!(["approved"]),
            json!(true),
        ] {
            assert_eq!(
                project(
                    "approval_resolved",
                    &CONTEXT,
                    &json!({"event_id":"evt-2","status":bad}),
                    &fields(),
                    &["event_id", "state"],
                    LIMIT
                ),
                Err(Rejection::MissingOrWrongType)
            );
        }
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &json!({"event_id":"evt-2"}),
                &fields(),
                &["event_id", "state"],
                LIMIT
            ),
            Err(Rejection::MissingOrWrongType)
        );
    }

    #[test]
    fn preserves_numeric_and_boolean_values_for_registered_scalar_fields() {
        let map = BTreeMap::from([
            (
                "ratio",
                ApprovedField {
                    event_path: "data.ratio",
                    kind: ScalarKind::Number,
                },
            ),
            (
                "active",
                ApprovedField {
                    event_path: "data.active",
                    kind: ScalarKind::Boolean,
                },
            ),
        ]);
        let event = json!({"data":{"ratio":1.75,"active":true,"extra":"ignored"}});
        assert_eq!(
            project(
                "mcp_event",
                &CONTEXT,
                &event,
                &map,
                &["ratio", "active"],
                LIMIT
            ),
            Ok(json!({"ratio":1.75,"active":true}))
        );
    }

    #[test]
    fn checks_total_encoded_payload_bytes_including_escaping() {
        let event = json!({"status":"登記\"\\\n"});
        let expected = json!({"state":"登記\"\\\n"});
        let size = serde_json::to_vec(&expected).unwrap().len();
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &event,
                &fields(),
                &["state"],
                size
            ),
            Ok(expected)
        );
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &event,
                &fields(),
                &["state"],
                size - 1
            ),
            Err(Rejection::PayloadOverLimit)
        );
    }

    #[test]
    fn rejects_oversized_text_before_copying_into_the_payload() {
        let event = json!({"status": "a".repeat(LIMIT + 1)});
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &event,
                &fields(),
                &["state"],
                LIMIT
            ),
            Err(Rejection::PayloadOverLimit)
        );
    }

    #[test]
    fn rejects_duplicate_and_empty_selection() {
        let event = json!({"status":"approved"});
        assert_eq!(
            project(
                "approval_resolved",
                &CONTEXT,
                &event,
                &fields(),
                &["state", "state"],
                LIMIT
            ),
            Err(Rejection::InvalidMapping)
        );
        assert_eq!(
            project("approval_resolved", &CONTEXT, &event, &fields(), &[], LIMIT),
            Err(Rejection::EmptyPayload)
        );
    }

    #[test]
    fn cep_uses_the_authoritative_final_event_and_tick_fields() {
        let context = FieldContext {
            cep_then_event: Some("tick"),
            tick_fields: &["count".into()],
        };
        let map = BTreeMap::from([(
            "count",
            ApprovedField {
                event_path: "count",
                kind: ScalarKind::Number,
            },
        )]);
        let event = json!({"count":11,"event_name":"odoo_event"});
        assert_eq!(
            project("cep_trigger", &context, &event, &map, &["count"], LIMIT),
            Ok(json!({"count":11}))
        );
        assert_eq!(
            project("cep_trigger", &CONTEXT, &event, &map, &["count"], LIMIT),
            Err(Rejection::FieldOutsideEventVocabulary)
        );
    }
}
