//! Live-instance JSON-RPC syntax verification for `OdooConnector`.
//!
//! These tests hit a *real* Odoo instance (never mocked) to verify that
//! `introspect_schema` / `schema_fields` / `partner_search` speak correct
//! Odoo ORM JSON-RPC — field names on `ir.model` / `ir.model.fields`, and the
//! Polish-notation `domain` list for OR queries. They are `#[ignore]`d by
//! default (no CI dependency on a live Odoo) and driven entirely by env vars:
//!
//! ```text
//! ODOO_LIVE_URL=http://127.0.0.1:8069
//! ODOO_LIVE_DB=livetest
//! ODOO_LIVE_USER=admin
//! ODOO_LIVE_PASSWORD=admin
//! cargo test -p duduclaw-odoo --test live_odoo -- --ignored --nocapture
//! ```

use duduclaw_odoo::{OdooConfig, OdooConnector, PARTNER_SEARCH_FIELDS};

fn env_or_skip(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

async fn connect() -> OdooConnector {
    let url = env_or_skip("ODOO_LIVE_URL").expect("ODOO_LIVE_URL not set");
    let db = env_or_skip("ODOO_LIVE_DB").expect("ODOO_LIVE_DB not set");
    let user = env_or_skip("ODOO_LIVE_USER").expect("ODOO_LIVE_USER not set");
    let password = env_or_skip("ODOO_LIVE_PASSWORD").expect("ODOO_LIVE_PASSWORD not set");

    let config = OdooConfig {
        url,
        db,
        username: user,
        // res.partner is security-blocked by default; the schema sweep only
        // reports models visible under the effective policy.
        unblock_models: vec!["res.partner".into()],
        ..Default::default()
    };

    OdooConnector::connect(&config, &password)
        .await
        .expect("connect/authenticate against live Odoo failed")
}

#[tokio::test]
#[ignore]
async fn live_connect_and_authenticate() {
    let conn = connect().await;
    assert!(conn.uid.is_some(), "expected a uid after authentication");
    println!("[live] connected, uid={:?}", conn.uid);
}

#[tokio::test]
#[ignore]
async fn live_introspect_schema() {
    let conn = connect().await;
    let policy = duduclaw_odoo::schema::ScanPolicy::from_config(&OdooConfig {
        unblock_models: vec!["res.partner".into()],
        ..Default::default()
    });
    let report = conn
        .introspect_schema(50, &policy)
        .await
        .expect("introspect_schema RPC failed");

    println!(
        "[live] introspect_schema: total_models={} truncated={} kept={}",
        report.total_models,
        report.truncated,
        report.models.len()
    );
    assert!(!report.models.is_empty(), "expected at least one model");

    let partner = report
        .models
        .iter()
        .find(|m| m.model == "res.partner")
        .expect("res.partner should be discoverable via ir.model introspection");

    println!(
        "[live] res.partner: name={} field_count={}",
        partner.name, partner.field_count
    );
    assert!(!partner.fields.is_empty(), "res.partner should have fields");

    // Field metadata sanity: name/ttype/label populated for a well-known field.
    let name_field = partner
        .fields
        .iter()
        .find(|f| f.name == "name")
        .expect("res.partner.name field should be present");
    println!(
        "[live] res.partner.name field: ttype={} label={:?}",
        name_field.ttype, name_field.label
    );
    assert_eq!(name_field.ttype, "char");
    assert!(
        !name_field.label.is_empty(),
        "field_description (label) must not be empty — verifies the ir.model.fields column name is correct"
    );
}

#[tokio::test]
#[ignore]
async fn live_schema_fields_res_partner() {
    let conn = connect().await;
    let fields = conn
        .schema_fields("res.partner", 200)
        .await
        .expect("schema_fields (fields_get) RPC failed");

    println!("[live] schema_fields(res.partner): {} fields", fields.len());
    assert!(!fields.is_empty());

    let email_field = fields
        .iter()
        .find(|f| f.name == "email")
        .expect("res.partner.email field should be present via fields_get");
    println!(
        "[live] email field: ttype={} label={:?} required={}",
        email_field.ttype, email_field.label, email_field.required
    );
    assert_eq!(email_field.ttype, "char");
}

#[tokio::test]
#[ignore]
async fn live_partner_search_azure_demo() {
    let conn = connect().await;
    let result = conn
        .partner_search("Azure", 10)
        .await
        .expect("partner_search RPC failed");

    let arr = result
        .as_array()
        .expect("partner_search should return an array");
    println!(
        "[live] partner_search('Azure'): {} row(s): {}",
        arr.len(),
        serde_json::to_string(&result).unwrap_or_default()
    );
    assert!(
        !arr.is_empty(),
        "expected at least one demo partner matching 'Azure' (e.g. Azure Interior)"
    );

    // Whitelist enforcement: every returned row must only contain
    // PARTNER_SEARCH_FIELDS (+ Odoo's implicit id/display_name is fine since
    // PARTNER_SEARCH_FIELDS includes "id").
    for row in arr {
        let obj = row.as_object().expect("row should be a JSON object");
        for key in obj.keys() {
            assert!(
                PARTNER_SEARCH_FIELDS.contains(&key.as_str()),
                "partner_search leaked a non-whitelisted field: {key}"
            );
        }
    }
}

// RM-251 fixture contract: run one suite per disposable Community database.
// ODOO_RM251_FIXTURE is a local JSON file with the arguments named below.
// The caller captures the isolated reverse-proxy access log for LIVE-10.
// Use the MCP acceptance procedure for broker and employee-policy assertions.
mod accounting_live {
    use super::env_or_skip;
    use duduclaw_odoo::{
        OdooConfig, OdooConnector,
        models::{accounting_ops as ops, accounting_reports},
    };
    use serde_json::{Value, json};

    fn fixture(key: &str) -> Value {
        let path = env_or_skip("ODOO_RM251_FIXTURE")
            .expect("Set ODOO_RM251_FIXTURE to the local fixture JSON");
        let data: Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).expect("Invalid fixture JSON");
        data.get(key)
            .cloned()
            .unwrap_or_else(|| panic!("Missing fixture key {key}"))
    }

    async fn connect(user_key: &str, credential_key: &str) -> OdooConnector {
        let url = env_or_skip("ODOO_LIVE_URL").expect("Set the loopback fixture URL");
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert!(matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]")));
        let db = env_or_skip("ODOO_LIVE_DB").expect("Set the disposable fixture database");
        assert!(
            db.starts_with("rm251_"),
            "Run only on a disposable RM-251 database"
        );
        let protocol = env_or_skip("ODOO_LIVE_PROTOCOL").expect("Choose jsonrpc or json2");
        assert!(matches!(protocol.as_str(), "jsonrpc" | "json2"));
        let config = OdooConfig {
            url,
            db,
            protocol,
            username: env_or_skip(user_key).expect("Set fixture login"),
            auth_method: "api_key".into(),
            allow_private_network: true,
            ..Default::default()
        };
        let credential = env_or_skip(credential_key).expect("Set fixture API key");
        let conn = OdooConnector::connect(&config, &credential)
            .await
            .expect("Fixture authentication failed");
        let status = conn.status();
        assert!(
            status
                .version
                .starts_with(if conn.uses_json2() { "19." } else { "18." })
        );
        assert_ne!(status.edition, "Enterprise");
        conn
    }

    async fn accountant() -> OdooConnector {
        connect("ODOO_LIVE_USER", "ODOO_LIVE_API_KEY").await
    }

    async fn apply(conn: &OdooConnector, tool: &str, args: &Value) -> Result<Value, String> {
        let review = ops::review(conn, tool, args).await?;
        ops::execute_reviewed(conn, tool, args, &review.digest(conn, tool, args)).await
    }

    #[tokio::test]
    #[ignore = "LIVE-01 requires isolated Community master data"]
    async fn live_01_account_master_data() {
        let conn = accountant().await;
        for resource in [
            "accounts",
            "taxes",
            "analytic_accounts",
            "currency_rates",
            "journals",
        ] {
            let result = ops::master_read(&conn, &json!({"resource":resource}))
                .await
                .unwrap();
            let rows = result["records"].as_array().unwrap();
            assert!(!rows.is_empty(), "Seed fixture master data for {resource}");
            if resource == "accounts" {
                assert!(rows.iter().all(|row| row["company_ids"].is_array()));
            }
            if resource == "taxes" {
                assert!(rows.iter().all(|row| row["price_include"].is_boolean()));
            }
        }
    }

    #[tokio::test]
    #[ignore = "LIVE-02 requires isolated invoices, bills, refunds and attachment parent"]
    async fn live_02_draft_invoices_and_pdf() {
        let conn = accountant().await;
        for draft in fixture("drafts").as_array().unwrap() {
            let created = ops::draft_create(&conn, draft).await.unwrap();
            assert_eq!(created["state"], "draft");
            let id = created["move_id"].as_i64().unwrap();
            let update =
                ops::draft_update(&conn, &json!({"move_id":id,"ref":"RM-251 fixture update"}))
                    .await
                    .unwrap();
            assert_eq!(update["state"], "draft");
            let pdf = std::fs::read(fixture("pdf_path").as_str().unwrap()).unwrap();
            let attachment = conn
                .attachment_create("account.move", id, "fixture.pdf", "application/pdf", &pdf)
                .await
                .unwrap();
            let read = ops::move_get(&conn, &json!({"move_id":id}), true)
                .await
                .unwrap();
            let rows = read["attachments"].as_array().unwrap();
            assert!(rows.iter().any(|row| row["id"] == attachment));
            assert!(rows.iter().all(|row| row.get("datas").is_none()));
        }
        let posted = fixture("already_posted_move_id");
        assert!(
            ops::draft_update(&conn, &json!({"move_id":posted,"ref":"Forbidden"}))
                .await
                .unwrap_err()
                .contains("Only draft")
        );
    }

    #[tokio::test]
    #[ignore = "LIVE-03 requires a journal and analytic account fixture"]
    async fn live_03_balanced_entry() {
        let conn = accountant().await;
        let args = fixture("journal_entry");
        let mut invalid = args.clone();
        invalid["lines"][0]["debit"] = json!(-1);
        assert!(ops::journal_create(&conn, &invalid).await.is_err());
        let created = ops::journal_create(&conn, &args).await.unwrap();
        assert_eq!(created["state"], "draft");
        let lines = conn
            .search_read(
                "account.move.line",
                vec![json!(["move_id", "=", created["move_id"]])],
                &["id", "analytic_distribution"],
                200,
            )
            .await
            .unwrap();
        assert!(
            lines
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["analytic_distribution"].is_object())
        );
    }

    #[tokio::test]
    #[ignore = "LIVE-04 exercises server reviews; dashboard ActionGrant requires the MCP fixture"]
    async fn live_04_post_state_and_stale_snapshot() {
        let conn = accountant().await;
        let args = fixture("post");
        let tool = "odoo_account_move_state";
        let target = args["ids"][0].as_i64().unwrap();
        let old = ops::review(&conn, tool, &args)
            .await
            .unwrap()
            .digest(&conn, tool, &args);
        assert!(
            conn.write(
                "account.move",
                &[target],
                json!({"ref":"RM-251 changed during approval",
            "invoice_line_ids":fixture("post_change_commands")})
            )
            .await
            .unwrap()
        );
        let err = ops::execute_reviewed(&conn, tool, &args, &old)
            .await
            .unwrap_err();
        assert!(err.contains("changed"));
        assert_eq!(apply(&conn, tool, &args).await.unwrap()["applied"], true);
        let details = ops::move_get(&conn, &json!({"move_id":target}), false)
            .await
            .unwrap();
        assert_eq!(details["move"]["state"], "posted");
    }

    #[tokio::test]
    #[ignore = "LIVE-05 requires separate full, partial and write-off invoice fixtures"]
    async fn live_05_payments_and_replay() {
        let conn = accountant().await;
        let tool = "odoo_account_payment_register";
        for args in fixture("payments").as_array().unwrap() {
            let review = ops::review(&conn, tool, args).await.unwrap();
            let digest = review.digest(&conn, tool, args);
            let payment = ops::execute_reviewed(&conn, tool, args, &digest)
                .await
                .unwrap();
            assert!(payment["payment_id"].as_i64().is_some_and(|id| id > 0));
            assert!(payment.get("move_id").is_some());
            assert!(
                ops::execute_reviewed(&conn, tool, args, &digest)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    #[ignore = "LIVE-06 requires bank and outstanding-line fixtures for all Community operations"]
    async fn live_06_bank_and_reconciliation() {
        let conn = accountant().await;
        let rows = ops::bank_statements(&conn, &fixture("bank")).await.unwrap();
        assert!(!rows.as_array().unwrap().is_empty());
        for args in fixture("reconciliations").as_array().unwrap() {
            assert_eq!(
                apply(&conn, "odoo_account_reconcile", args).await.unwrap()["applied"],
                true
            );
        }
    }

    #[tokio::test]
    #[ignore = "LIVE-07 requires a partially reconciled move and its removal arguments"]
    async fn live_07_unpost_requires_unreconcile() {
        let conn = accountant().await;
        let unpost = fixture("unpost");
        let tool = "odoo_account_move_state";
        assert!(
            ops::review(&conn, tool, &unpost)
                .await
                .unwrap_err()
                .contains("Unreconcile")
        );
        apply(
            &conn,
            "odoo_account_reconcile",
            &fixture("unpost_prerequisite"),
        )
        .await
        .unwrap();
        assert_eq!(apply(&conn, tool, &unpost).await.unwrap()["applied"], true);
        assert_eq!(
            apply(&conn, tool, &fixture("cancel")).await.unwrap()["applied"],
            true
        );
    }

    #[tokio::test]
    #[ignore = "LIVE-08 requires Community ledger and independently calculated expected totals"]
    async fn live_08_community_financial_reports() {
        let conn = accountant().await;
        let config = fixture("report");
        let expected = fixture("report_expected");
        for kind in [
            "aged_receivable",
            "aged_payable",
            "trial_balance",
            "profit_and_loss",
            "balance_sheet",
        ] {
            let mut args = config.clone();
            args["report_type"] = json!(kind);
            let report = accounting_reports::report(&conn, &args).await.unwrap();
            assert_eq!(report["truncated"], false);
            let totals = expected[kind]
                .as_object()
                .expect("Supply expected financial totals for all five reports");
            assert!(!totals.is_empty());
            for (field, expected) in totals {
                assert_eq!(&report[field], expected, "{kind}.{field}");
            }
            if matches!(kind, "trial_balance" | "balance_sheet") {
                assert_eq!(report["balanced"], true);
            }
        }
    }

    #[tokio::test]
    #[ignore = "LIVE-09 checks real Odoo ACL; DuDuClaw layer intersection requires the MCP fixture"]
    async fn live_09_odoo_readonly_role_acl() {
        let conn = connect("ODOO_LIVE_READONLY_USER", "ODOO_LIVE_READONLY_API_KEY").await;
        let entry = fixture("journal_entry");
        let error = conn
            .create("account.move", ops::journal_values(&entry).unwrap())
            .await
            .unwrap_err();
        assert!(error.to_ascii_lowercase().contains("access"), "{error}");
    }

    #[tokio::test]
    #[ignore = "LIVE-10 requires fresh isolated JSON-2 reverse-proxy logs"]
    async fn live_10_json2_never_uses_legacy_endpoint() {
        let conn = accountant().await;
        if !conn.uses_json2() {
            return;
        }
        ops::master_read(&conn, &json!({"resource":"accounts","limit":1}))
            .await
            .unwrap();
        let path = env_or_skip("ODOO_RM251_ACCESS_LOG")
            .expect("Set the proxy log with HTTP request lines");
        let log = std::fs::read_to_string(path).unwrap();
        let hits: Vec<_> = log
            .lines()
            .filter_map(|line| line.split('"').nth(1))
            .filter_map(|request| request.split_whitespace().nth(1))
            .collect();
        assert!(hits.iter().any(|path| path.starts_with("/json/2/")));
        assert!(
            hits.iter()
                .all(|path| path.starts_with("/json/2/") || *path == "/web/version")
        );
    }
}
