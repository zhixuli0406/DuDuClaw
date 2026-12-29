use super::*;
use crate::jwt::{JwtConfig, MAX_ACCESS_TTL_SECS, MIN_ACCESS_TTL_SECS};
use crate::mfa::MfaCipher;
use crate::models::{UserRole, UserStatus};
use crate::remembered_sessions::{session_valid, session_valid_for_token};
use crate::UserDb;

const BASE_NOW: i64 = 1_800_000_000;

struct TestCipher;
impl MfaCipher for TestCipher {
    fn encrypt(&self, s: &str) -> Result<String> {
        Ok(format!("sealed:{s}"))
    }
    fn decrypt(&self, s: &str) -> Result<String> {
        s.strip_prefix("sealed:")
            .map(str::to_owned)
            .ok_or_else(|| "decrypt failed".to_string())
    }
}

fn test_jwt() -> JwtConfig {
    JwtConfig::new(b"rm255-api-refresh-test-secret-at-least-32-bytes")
}

fn setup() -> (tempfile::TempDir, UserDb, User) {
    let dir = tempfile::tempdir().unwrap();
    let db = UserDb::new(&dir.path().join("users.db")).unwrap();
    let user = db
        .create_user("alice@example.test", "Alice", "password-123", UserRole::Employee)
        .unwrap();
    (dir, db, user)
}

fn set_cutover(db: &UserDb, cutover: i64) {
    db.conn()
        .execute(
            "UPDATE auth_meta SET value = ?1 WHERE key = 'api_refresh_cutover_at'",
            [cutover],
        )
        .unwrap();
}

fn issue_at(
    jwt: &JwtConfig,
    now: i64,
) -> impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<(String, i64)> + '_ {
    move |user, access, session| {
        let (tok, exp) = jwt.issue_access_token_in_session_at(user, access, Some(session), now as u64)?;
        Ok((tok, exp as i64))
    }
}

fn rotate_issuer(
    jwt: &JwtConfig,
    now: i64,
) -> impl FnOnce(&User, &[(String, AccessLevel)], &str, Option<i64>) -> Result<(String, i64)> + '_ {
    move |user, access, session, fixed_exp| match fixed_exp {
        Some(exp) => {
            let tok = jwt.issue_access_token_with_bounds(
                user,
                access,
                Some(session),
                now as u64,
                exp as u64,
            )?;
            Ok((tok, exp))
        }
        None => {
            let (tok, exp) =
                jwt.issue_access_token_in_session_at(user, access, Some(session), now as u64)?;
            Ok((tok, exp as i64))
        }
    }
}

#[test]
fn policy_clamping_rejects_unbounded_values_and_clamps_idle_to_max() {
    let default_policy: ApiRefreshPolicy = serde_json::from_str("{}").unwrap();
    assert_eq!(default_policy, ApiRefreshPolicy::default());
    assert_eq!(default_policy.access_ttl_secs(), 30 * 60);
    assert_eq!(default_policy.refresh_idle_secs(), 7 * 86400);
    assert_eq!(default_policy.refresh_max_secs(), 90 * 86400);
    assert_eq!(default_policy.refresh_grace_secs(), 10);
    assert_eq!(
        default_policy.legacy_stateless_refresh_mode,
        LegacyStatelessRefreshMode::Grace
    );

    // Out-of-range values always fail closed to safe defaults.
    let bad = ApiRefreshPolicy {
        access_ttl_mins: 0,
        refresh_idle_days: 0,
        refresh_max_days: 9999,
        refresh_grace_secs: 999,
        legacy_stateless_refresh_mode: LegacyStatelessRefreshMode::Reject,
    };
    let clean = bad.clone().sanitize();
    assert_eq!(clean.access_ttl_mins, DEFAULT_ACCESS_TTL_MINS);
    assert_eq!(clean.refresh_idle_days, DEFAULT_REFRESH_IDLE_DAYS);
    assert_eq!(clean.refresh_max_days, DEFAULT_REFRESH_MAX_DAYS);
    assert_eq!(clean.refresh_grace_secs, DEFAULT_REFRESH_GRACE_SECS);
    assert_eq!(
        clean.legacy_stateless_refresh_mode,
        LegacyStatelessRefreshMode::Reject
    );
    // Getters also fail closed even without calling sanitize().
    assert_eq!(bad.access_ttl_secs(), DEFAULT_ACCESS_TTL_MINS * 60);
    assert_eq!(bad.refresh_idle_secs(), (DEFAULT_REFRESH_IDLE_DAYS as i64) * 86400);
    assert_eq!(bad.refresh_max_secs(), (DEFAULT_REFRESH_MAX_DAYS as i64) * 86400);
    assert_eq!(bad.refresh_grace_secs(), DEFAULT_REFRESH_GRACE_SECS as i64);

    // Idle > max is clamped down to max.
    let idle_gt_max = ApiRefreshPolicy {
        access_ttl_mins: 60,
        refresh_idle_days: 30,
        refresh_max_days: 14,
        refresh_grace_secs: 0,
        legacy_stateless_refresh_mode: LegacyStatelessRefreshMode::Grace,
    }
    .sanitize();
    assert_eq!(idle_gt_max.refresh_idle_days, 14);
    assert_eq!(idle_gt_max.refresh_max_days, 14);
    assert_eq!(idle_gt_max.refresh_grace_secs, 0);

    // JwtConfig clamps access TTL bounds and refuses unbounded explicit bounds.
    let low = test_jwt().with_access_ttl_secs(1);
    assert_eq!(low.access_ttl_secs, MIN_ACCESS_TTL_SECS);
    let high = test_jwt().with_access_ttl_secs(u64::MAX);
    assert_eq!(high.access_ttl_secs, MAX_ACCESS_TTL_SECS);
    let (_dir, _db, user) = setup();
    assert!(high
        .issue_access_token_with_bounds(&user, &[], Some("sid"), 1000, 1000)
        .is_err());
    assert!(high
        .issue_access_token_with_bounds(&user, &[], Some("sid"), 1000, 1000 + MAX_ACCESS_TTL_SECS + 1)
        .is_err());
    assert!(high
        .issue_access_token_with_bounds(&user, &[], Some("sid"), 1000, 1000 + MAX_ACCESS_TTL_SECS)
        .is_ok());
}

#[test]
fn sliding_rotation_updates_generation_slides_idle_and_never_stores_plaintext() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    let issued = db
        .api_session_issue_if_unenrolled(
            &user.id,
            user.credential_epoch,
            false,
            ApiSessionMeta {
                label: "Desktop Browser",
                ip: Some("203.0.113.10"),
                now: BASE_NOW,
            },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();

    assert!(is_api_refresh_token(&issued.refresh_token));
    assert_eq!(
        parse_token_public_parts(&issued.refresh_token),
        Some((issued.session_id.as_str(), 0))
    );
    assert_eq!(issued.generation, 0);
    assert_eq!(issued.idle_expires_at, BASE_NOW + 7 * 86400);
    assert_eq!(issued.absolute_expires_at, BASE_NOW + 90 * 86400);
    let debug_str = format!("{issued:?}");
    assert!(!debug_str.contains(&issued.refresh_token));
    assert!(!debug_str.contains(&issued.access_token));

    // Rotate 3 days later: idle slides forward by 7 days, absolute stays anchored.
    let t1 = BASE_NOW + 3 * 86400;
    let rotated = db
        .api_refresh_rotate(
            &issued.refresh_token,
            ApiRefreshContext {
                user_agent: Some("DuDuClaw/1.90"),
                ip: Some("203.0.113.10"),
                now: t1,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, t1),
        )
        .unwrap();
    assert!(!rotated.is_grace_hit());
    let tok1 = rotated.into_tokens();
    assert_eq!(tok1.generation, 1);
    assert_ne!(tok1.refresh_token, issued.refresh_token);
    assert_eq!(tok1.idle_expires_at, t1 + 7 * 86400);
    assert_eq!(tok1.absolute_expires_at, BASE_NOW + 90 * 86400);

    // Policy shrink clamps effective_abs on next rotation.
    let shrunk = ApiRefreshPolicy {
        refresh_max_days: 10,
        refresh_idle_days: 7,
        ..ApiRefreshPolicy::default()
    };
    let t2 = BASE_NOW + 6 * 86400;
    let tok2 = db
        .api_refresh_rotate(
            &tok1.refresh_token,
            ApiRefreshContext {
                user_agent: Some("DuDuClaw/1.90"),
                ip: Some("203.0.113.10"),
                now: t2,
                legacy_client_hint: false,
            },
            &shrunk,
            rotate_issuer(&jwt, t2),
        )
        .unwrap()
        .into_tokens();
    assert_eq!(tok2.generation, 2);
    assert_eq!(tok2.absolute_expires_at, BASE_NOW + 10 * 86400);
    assert_eq!(tok2.idle_expires_at, BASE_NOW + 10 * 86400);

    // Zero plaintext in DB or audit log.
    let conn = db.conn();
    let (cur_hash, prev_hash): (String, Option<String>) = conn
        .query_row(
            "SELECT current_token_hash, prev_token_hash FROM api_refresh_families WHERE id = ?1",
            [&issued.session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(cur_hash, sha256_hex(&tok2.refresh_token));
    assert_eq!(prev_hash.as_deref(), Some(sha256_hex(&tok1.refresh_token).as_str()));
    for secret in [
        &issued.refresh_token,
        &tok1.refresh_token,
        &tok2.refresh_token,
        &issued.access_token,
        &tok1.access_token,
        &tok2.access_token,
    ] {
        assert_ne!(cur_hash, *secret);
        let leaks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auth_audit_log WHERE target LIKE ?1 OR detail LIKE ?1",
                [format!("%{secret}%")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaks, 0);
    }
}

#[test]
fn dual_cap_idle_and_absolute_expiry_block_rotation_and_session_valid() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy {
        refresh_idle_days: 2,
        refresh_max_days: 5,
        ..ApiRefreshPolicy::default()
    };

    // Idle expiry check.
    let s1 = db
        .api_session_issue_if_unenrolled(
            &user.id,
            user.credential_epoch,
            false,
            ApiSessionMeta {
                label: "IdleTest",
                ip: None,
                now: BASE_NOW,
            },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();
    assert!(db
        .remember_session_valid(Some(&s1.session_id), &user.id, s1.idle_expires_at - 1)
        .unwrap());
    assert!(!db
        .remember_session_valid(Some(&s1.session_id), &user.id, s1.idle_expires_at)
        .unwrap());
    let err = db
        .api_refresh_rotate(
            &s1.refresh_token,
            ApiRefreshContext {
                user_agent: Some("UA"),
                ip: Some("198.51.100.1"),
                now: s1.idle_expires_at,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, s1.idle_expires_at),
        )
        .unwrap_err();
    assert_eq!(err, ApiRefreshError::Unauthorized);

    // Absolute ceiling check: slide repeatedly until capped, then expire at exact absolute_expires_at.
    let mut current = db
        .api_session_issue_if_unenrolled(
            &user.id,
            user.credential_epoch,
            false,
            ApiSessionMeta {
                label: "AbsTest",
                ip: None,
                now: BASE_NOW,
            },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();
    for day in 1..=4 {
        let now = BASE_NOW + day * 86400;
        current = db
            .api_refresh_rotate(
                &current.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("UA"),
                    ip: Some("198.51.100.1"),
                    now,
                    legacy_client_hint: false,
                },
                &policy,
                rotate_issuer(&jwt, now),
            )
            .unwrap()
            .into_tokens();
        assert_eq!(current.absolute_expires_at, BASE_NOW + 5 * 86400);
        assert!(current.idle_expires_at <= current.absolute_expires_at);
    }
    assert_eq!(current.idle_expires_at, BASE_NOW + 5 * 86400);
    let abs_err = db
        .api_refresh_rotate(
            &current.refresh_token,
            ApiRefreshContext {
                user_agent: Some("UA"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 5 * 86400,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 5 * 86400),
        )
        .unwrap_err();
    assert_eq!(abs_err, ApiRefreshError::Unauthorized);
    assert!(!db
        .remember_session_valid(Some(&current.session_id), &user.id, BASE_NOW + 5 * 86400)
        .unwrap());
}

#[test]
fn grace_window_allows_two_same_fp_retries_preserves_access_exp_and_revokes_on_third() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    let gen0 = db
        .api_session_issue_if_unenrolled(
            &user.id,
            user.credential_epoch,
            false,
            ApiSessionMeta {
                label: "GraceClient",
                ip: Some("203.0.113.5"),
                now: BASE_NOW,
            },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();

    let t_rot = BASE_NOW + 100;
    let gen1 = db
        .api_refresh_rotate(
            &gen0.refresh_token,
            ApiRefreshContext {
                user_agent: Some("Mozilla/5.0  Test"),
                ip: Some("203.0.113.5"),
                now: t_rot,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, t_rot),
        )
        .unwrap()
        .into_tokens();

    // Hit 1 (cached in memory): returns exact same access_token and access_expires_at.
    let hit1 = db
        .api_refresh_rotate(
            &gen0.refresh_token,
            ApiRefreshContext {
                user_agent: Some("  Mozilla/5.0 Test "),
                ip: Some("203.0.113.5"),
                now: t_rot + 3,
                legacy_client_hint: false,
            },
            &policy,
            |_, _, _, _| panic!("cache hit must not call issuer"),
        )
        .unwrap();
    assert!(hit1.is_grace_hit());
    let hit1_tok = hit1.into_tokens();
    assert_eq!(hit1_tok.access_token, gen1.access_token);
    assert_eq!(hit1_tok.access_expires_at, gen1.access_expires_at);
    assert_eq!(hit1_tok.refresh_token, gen1.refresh_token);
    assert_eq!(hit1_tok.generation, 1);
    assert_eq!(hit1_tok.idle_expires_at, gen1.idle_expires_at);

    // Hit 2 after cache eviction (simulating cross-process retry): re-signs with exact grace_access_exp.
    db.api_refresh_cache.clear();
    let hit2 = db
        .api_refresh_rotate(
            &gen0.refresh_token,
            ApiRefreshContext {
                user_agent: Some("Mozilla/5.0 Test"),
                ip: Some("203.0.113.5"),
                now: t_rot + 10,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, t_rot + 10),
        )
        .unwrap();
    assert!(hit2.is_grace_hit());
    let hit2_tok = hit2.into_tokens();
    assert_eq!(hit2_tok.access_expires_at, gen1.access_expires_at);
    assert_eq!(hit2_tok.refresh_token, gen1.refresh_token);
    assert_eq!(hit2_tok.generation, 1);

    // Hit 3 within grace window exceeds MAX_GRACE_HITS (2) -> revokes whole family and bumps acl_generation.
    let acl_before = db.acl_generation().unwrap();
    let err = db
        .api_refresh_rotate(
            &gen0.refresh_token,
            ApiRefreshContext {
                user_agent: Some("Mozilla/5.0 Test"),
                ip: Some("203.0.113.5"),
                now: t_rot + 10,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, t_rot + 10),
        )
        .unwrap_err();
    assert_eq!(
        err,
        ApiRefreshError::ReuseDetected {
            family_id: gen0.session_id.clone(),
            reason: "reuse_grace_limit",
        }
    );
    assert!(db.acl_generation().unwrap() > acl_before);
    assert!(!db
        .remember_session_valid(Some(&gen0.session_id), &user.id, t_rot + 11)
        .unwrap());
    // Even the current gen1 token is now rejected because the whole family was revoked.
    assert_eq!(
        db.api_refresh_rotate(
            &gen1.refresh_token,
            ApiRefreshContext {
                user_agent: Some("Mozilla/5.0 Test"),
                ip: Some("203.0.113.5"),
                now: t_rot + 11,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, t_rot + 11),
        )
        .unwrap_err(),
        ApiRefreshError::Unauthorized
    );
}

#[test]
fn previous_generation_obeys_tightened_absolute_and_disabled_grace() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();
    let original = db.api_session_issue_if_unenrolled(
        &user.id, 0, false, ApiSessionMeta { label: "Browser", ip: None, now: BASE_NOW },
        &policy, issue_at(&jwt, BASE_NOW),
    ).unwrap();
    let rotate_at = BASE_NOW + 86400 - 1;
    let context = ApiRefreshContext {
        user_agent: Some("Browser"), ip: None, now: rotate_at, legacy_client_hint: false,
    };
    db.api_refresh_rotate(&original.refresh_token, context, &policy, rotate_issuer(&jwt, rotate_at))
        .unwrap();

    let shortened = ApiRefreshPolicy { refresh_max_days: 1, ..policy.clone() };
    let replay = ApiRefreshContext { now: rotate_at + 1, ..context };
    assert_eq!(db.api_refresh_rotate(
        &original.refresh_token, replay, &shortened, rotate_issuer(&jwt, replay.now),
    ).unwrap_err(), ApiRefreshError::Unauthorized);

    let grace = db.api_refresh_rotate(
        &original.refresh_token, context, &shortened, rotate_issuer(&jwt, context.now),
    ).unwrap().into_tokens();
    assert_eq!(grace.absolute_expires_at, BASE_NOW + 86400);
    assert_eq!(grace.idle_expires_at, grace.absolute_expires_at);
    assert!(!db.remember_session_valid(Some(&original.session_id), &user.id, replay.now).unwrap());

    let disabled = ApiRefreshPolicy { refresh_grace_secs: 0, ..policy };
    assert!(matches!(db.api_refresh_rotate(
        &original.refresh_token, context, &disabled, rotate_issuer(&jwt, context.now),
    ), Err(ApiRefreshError::ReuseDetected { .. })));
}

#[test]
fn grace_window_fp_mismatch_and_past_window_replay_revoke_immediately() {
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    // Case A: different IP at 0s after rotation -> immediate reuse_grace_fp_mismatch.
    {
        let (_dir, db, user) = setup();
        let gen0 = db
            .api_session_issue_if_unenrolled(
                &user.id,
                0,
                false,
                ApiSessionMeta { label: "A", ip: Some("198.51.100.1"), now: BASE_NOW },
                &policy,
                issue_at(&jwt, BASE_NOW),
            )
            .unwrap();
        let _gen1 = db
            .api_refresh_rotate(
                &gen0.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("BrowserA"),
                    ip: Some("198.51.100.1"),
                    now: BASE_NOW + 10,
                    legacy_client_hint: false,
                },
                &policy,
                rotate_issuer(&jwt, BASE_NOW + 10),
            )
            .unwrap();
        let err = db
            .api_refresh_rotate(
                &gen0.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("BrowserA"),
                    ip: Some("198.51.100.99"),
                    now: BASE_NOW + 10,
                    legacy_client_hint: false,
                },
                &policy,
                rotate_issuer(&jwt, BASE_NOW + 10),
            )
            .unwrap_err();
        assert_eq!(
            err,
            ApiRefreshError::ReuseDetected {
                family_id: gen0.session_id.clone(),
                reason: "reuse_grace_fp_mismatch",
            }
        );
        assert!(!db
            .remember_session_valid(Some(&gen0.session_id), &user.id, BASE_NOW + 11)
            .unwrap());
    }

    // Case B: past grace window -> reuse_detected, or legacy_client_replay ONLY when legacy_client_hint && fp_match (P2-I4).
    for (legacy_hint, same_fp, expected_reason) in [
        (false, true, "reuse_detected"),
        (true, true, "legacy_client_replay"),
        (true, false, "reuse_detected"),
    ] {
        let (_dir, db, user) = setup();
        let gen0 = db
            .api_session_issue_if_unenrolled(
                &user.id,
                0,
                false,
                ApiSessionMeta { label: "B", ip: Some("198.51.100.1"), now: BASE_NOW },
                &policy,
                issue_at(&jwt, BASE_NOW),
            )
            .unwrap();
        let _gen1 = db
            .api_refresh_rotate(
                &gen0.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("Client/1.89"),
                    ip: Some("198.51.100.1"),
                    now: BASE_NOW + 10,
                    legacy_client_hint: false,
                },
                &policy,
                rotate_issuer(&jwt, BASE_NOW + 10),
            )
            .unwrap();
        let replay_ip = if same_fp { "198.51.100.1" } else { "203.0.113.77" };
        let err = db
            .api_refresh_rotate(
                &gen0.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("Client/1.89"),
                    ip: Some(replay_ip),
                    now: BASE_NOW + 21, // > grace_until (BASE_NOW + 20)
                    legacy_client_hint: legacy_hint,
                },
                &policy,
                rotate_issuer(&jwt, BASE_NOW + 21),
            )
            .unwrap_err();
        assert_eq!(
            err,
            ApiRefreshError::ReuseDetected {
                family_id: gen0.session_id.clone(),
                reason: expected_reason,
            }
        );
        let stored_reason: String = db
            .conn()
            .query_row(
                "SELECT revoked_reason FROM api_refresh_families WHERE id = ?1",
                [&gen0.session_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored_reason, expected_reason);
    }

    // Case C: grace_secs = 0 disables grace window completely.
    {
        let (_dir, db, user) = setup();
        let no_grace = ApiRefreshPolicy {
            refresh_grace_secs: 0,
            ..ApiRefreshPolicy::default()
        };
        let gen0 = db
            .api_session_issue_if_unenrolled(
                &user.id,
                0,
                false,
                ApiSessionMeta { label: "ZeroGrace", ip: None, now: BASE_NOW },
                &no_grace,
                issue_at(&jwt, BASE_NOW),
            )
            .unwrap();
        let _gen1 = db
            .api_refresh_rotate(
                &gen0.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("UA"),
                    ip: Some("198.51.100.1"),
                    now: BASE_NOW + 10,
                    legacy_client_hint: false,
                },
                &no_grace,
                rotate_issuer(&jwt, BASE_NOW + 10),
            )
            .unwrap();
        let err = db
            .api_refresh_rotate(
                &gen0.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("UA"),
                    ip: Some("198.51.100.1"),
                    now: BASE_NOW + 10,
                    legacy_client_hint: false,
                },
                &no_grace,
                rotate_issuer(&jwt, BASE_NOW + 10),
            )
            .unwrap_err();
        assert_eq!(
            err,
            ApiRefreshError::ReuseDetected {
                family_id: gen0.session_id,
                reason: "reuse_detected",
            }
        );
    }
}

#[test]
fn forged_and_malformed_tokens_fail_in_memory_without_revoking_victim() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();
    let gen0 = db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "Victim", ip: None, now: BASE_NOW },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();
    let gen1 = db
        .api_refresh_rotate(
            &gen0.refresh_token,
            ApiRefreshContext {
                user_agent: Some("UA"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 10,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 10),
        )
        .unwrap()
        .into_tokens();

    let forged_cases = [
        gen1.refresh_token.replace(".1.", ".0."),
        gen1.refresh_token.replace(".1.", ".01."),
        gen1.refresh_token.replace(".1.", ".2."),
        format!("ddc_rt_{}.1.{}", gen0.session_id, "a".repeat(64)),
        format!("ddc_rt_{}.1.{}", gen0.session_id, "A".repeat(64)),
        format!("ddc_rt_not-a-uuid.1.{}", "a".repeat(64)),
        format!("ddc_rt_{}.1.{}", gen0.session_id, "a".repeat(200)),
        "not-a-refresh-token".to_string(),
    ];
    for forged in &forged_cases {
        assert_eq!(
            db.api_refresh_rotate(
                forged,
                ApiRefreshContext {
                    user_agent: Some("Attacker"),
                    ip: Some("203.0.113.99"),
                    now: BASE_NOW + 100,
                    legacy_client_hint: false,
                },
                &policy,
                rotate_issuer(&jwt, BASE_NOW + 100),
            )
            .unwrap_err(),
            ApiRefreshError::Unauthorized
        );
        assert!(db.api_refresh_logout_by_token(forged, BASE_NOW + 100).is_err());
    }
    // Victim family remains completely unaffected and rotates normally.
    assert!(db
        .remember_session_valid(Some(&gen0.session_id), &user.id, BASE_NOW + 101)
        .unwrap());
    assert!(db
        .api_refresh_rotate(
            &gen1.refresh_token,
            ApiRefreshContext {
                user_agent: Some("UA"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 101,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 101),
        )
        .is_ok());
}

#[test]
fn unconditional_password_epoch_blocks_epoch_zero_legacy_upgrade_without_family() {
    let (_dir, db, user) = setup();
    set_cutover(&db, BASE_NOW);
    assert_eq!(user.credential_epoch, 0);

    // Retired trigger must not exist; single source of truth is mfa_password_epoch.
    let retired_exists: bool = db
        .conn()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='member_keys_password_epoch')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!retired_exists);

    // Non-MFA user with NO api_refresh_families and NO member_api_keys changes password:
    // credential_epoch MUST increment from 0 to 1 unconditionally (P0-1).
    db.update_user(&user.id, None, None, Some("new-password-456"))
        .unwrap();
    let updated = db.get_user(&user.id).unwrap().unwrap();
    assert_eq!(updated.credential_epoch, 1);

    // Stolen pre-cutover legacy refresh JWT (epoch=0) can NO LONGER upgrade!
    let jwt = test_jwt();
    let legacy_jti = Uuid::new_v4().to_string();
    let err = db
        .api_refresh_upgrade_legacy(
            Some(&legacy_jti),
            &user.id,
            0,
            (BASE_NOW - 3600) as u64,
            (BASE_NOW + 7 * 86400) as u64,
            ApiRefreshContext {
                user_agent: Some("OldClient"),
                ip: Some("198.51.100.5"),
                now: BASE_NOW + 60,
                legacy_client_hint: true,
            },
            &ApiRefreshPolicy::default(),
            rotate_issuer(&jwt, BASE_NOW + 60),
        )
        .unwrap_err();
    assert_eq!(err, ApiRefreshError::Unauthorized);

    // Also verify status suspension and role change revoke active API families.
    for action in ["suspend", "role"] {
        let (_dir2, db2, u2) = setup();
        let sess = db2
            .api_session_issue_if_unenrolled(
                &u2.id,
                u2.credential_epoch,
                false,
                ApiSessionMeta { label: "Live", ip: None, now: BASE_NOW },
                &ApiRefreshPolicy::default(),
                issue_at(&jwt, BASE_NOW),
            )
            .unwrap();
        let acl_before = db2.acl_generation().unwrap();
        match action {
            "suspend" => db2.set_user_status(&u2.id, UserStatus::Suspended).unwrap(),
            "role" => {
                db2.apply_user_update(
                    &u2.id,
                    &UserUpdate {
                        role: Some(UserRole::Manager),
                        ..UserUpdate::default()
                    },
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        assert!(db2.acl_generation().unwrap() > acl_before);
        assert!(!db2
            .remember_session_valid(Some(&sess.session_id), &u2.id, BASE_NOW + 10)
            .unwrap());
        assert_eq!(
            db2.api_refresh_rotate(
                &sess.refresh_token,
                ApiRefreshContext {
                    user_agent: Some("UA"),
                    ip: None,
                    now: BASE_NOW + 10,
                    legacy_client_hint: false,
                },
                &ApiRefreshPolicy::default(),
                rotate_issuer(&jwt, BASE_NOW + 10),
            )
            .unwrap_err(),
            ApiRefreshError::Unauthorized
        );
    }
}

#[test]
fn change_own_password_and_issue_api_session_atomic_handover_and_owner_stamp() {
    let dir = tempfile::tempdir().unwrap();
    // Single-connection pool proves zero UserDb re-entrancy / deadlock (P2-R9).
    let db = UserDb::new_single_connection_for_test(&dir.path().join("users.db")).unwrap();
    let user = db
        .create_user("admin@local", "Admin", "initial-password", UserRole::Admin)
        .unwrap();
    db.conn()
        .execute(
            "UPDATE users SET must_change_password = 1 WHERE id = ?1",
            [&user.id],
        )
        .unwrap();

    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    // Seed two existing sessions (one API family on another device + one remembered device).
    let other_device = db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "OtherDevice", ip: Some("198.51.100.2"), now: BASE_NOW },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();
    // Temporarily clear must_change_password to seed a remembered device, then set it back.
    db.conn()
        .execute("UPDATE users SET must_change_password = 0 WHERE id = ?1", [&user.id])
        .unwrap();
    let (rem_family, rem_secret, _) = db
        .remember_create(
            &user.id,
            0,
            &Uuid::new_v4().to_string(),
            "Remembered",
            None,
            30,
            BASE_NOW,
            false,
            |_, _, fam| Ok(fam.to_owned()),
        )
        .unwrap();
    db.conn()
        .execute("UPDATE users SET must_change_password = 1 WHERE id = ?1", [&user.id])
        .unwrap();

    let proof = PasswordChangeProof {
        expected_epoch: user.credential_epoch,
        expected_session_id: Some(&other_device.session_id),
        expected_iat: Some(BASE_NOW as u64),
        access_expires_at: Some((BASE_NOW + 60) as u64),
        current_password_verified: true,
    };
    // Failed issuer rolls back password change, epoch bump, and old session revocations.
    assert!(db
        .change_own_password_and_issue_api_session(
            &user.id,
            "new-strong-password-1",
            proof,
            ApiSessionMeta { label: "Self", ip: Some("198.51.100.1"), now: BASE_NOW + 10 },
            &policy,
            |_, _, _| Err("injected issuer failure".into()),
        )
        .is_err());
    assert_eq!(db.get_user(&user.id).unwrap().unwrap().credential_epoch, 0);
    assert!(db.get_user(&user.id).unwrap().unwrap().must_change_password);
    assert!(db
        .remember_session_valid(Some(&other_device.session_id), &user.id, BASE_NOW + 11)
        .unwrap());
    assert!(db
        .remember_session_valid(Some(&rem_family), &user.id, BASE_NOW + 11)
        .unwrap());

    // Succeeding self-service password change (owner_authenticated = true):
    // bumps epoch 0 -> 1, clears must_change_password, revokes all old families,
    // stamps owner_authenticated = 1, and mints a live replacement session at epoch 1.
    let replacement = db
        .change_own_password_and_issue_api_session(
            &user.id,
            "new-strong-password-1",
            proof,
            ApiSessionMeta { label: "Self", ip: Some("198.51.100.1"), now: BASE_NOW + 20 },
            &policy,
            issue_at(&jwt, BASE_NOW + 20),
        )
        .unwrap();
    let updated = db.get_user(&user.id).unwrap().unwrap();
    assert_eq!(updated.credential_epoch, 1);
    assert!(!updated.must_change_password);
    assert_ne!(replacement.session_id, other_device.session_id);

    // Old sessions are immediately dead; replacement session is alive and rotates.
    assert!(!db
        .remember_session_valid(Some(&other_device.session_id), &user.id, BASE_NOW + 21)
        .unwrap());
    assert!(!db
        .remember_session_valid(Some(&rem_family), &user.id, BASE_NOW + 21)
        .unwrap());
    assert!(db
        .remember_rotate(&rem_secret, BASE_NOW + 21, false, |_, _, _| Ok(()))
        .is_err());
    assert!(db
        .remember_session_valid(Some(&replacement.session_id), &user.id, BASE_NOW + 21)
        .unwrap());
    let rotated = db
        .api_refresh_rotate(
            &replacement.refresh_token,
            ApiRefreshContext {
                user_agent: Some("Self"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 25,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 25),
        )
        .unwrap()
        .into_tokens();
    assert_eq!(rotated.generation, 1);

    // P2-I5 check: first change has owner_authenticated = 1; second change with
    // owner_authenticated = false leaves credential_changes.owner_authenticated = 0.
    let changes1 = crate::credential_changes::changes_after(&db.conn(), &user.id, 0, 10).unwrap();
    assert_eq!(changes1.len(), 1);
    assert!(changes1[0].by_owner());

    let seq_before = changes1[0].seq;
    let _replacement2 = db
        .change_own_password_and_issue_api_session(
            &user.id,
            "new-strong-password-2",
            PasswordChangeProof {
                expected_epoch: updated.credential_epoch,
                expected_session_id: Some(&replacement.session_id),
                current_password_verified: false,
                ..proof
            },
            ApiSessionMeta { label: "RestRoute", ip: None, now: BASE_NOW + 30 },
            &policy,
            issue_at(&jwt, BASE_NOW + 30),
        )
        .unwrap();
    let changes2 =
        crate::credential_changes::changes_after(&db.conn(), &user.id, seq_before, 10).unwrap();
    assert_eq!(changes2.len(), 1);
    assert!(!changes2[0].by_owner());
    assert!(!changes2[0].owner_authenticated);
}

#[test]
fn password_handover_rechecks_revocation_and_epoch_after_authentication() {
    for revoke_session in [true, false] {
        let (_dir, db, user) = setup();
        let jwt = test_jwt();
        let policy = ApiRefreshPolicy::default();
        let meta = ApiSessionMeta { label: "Dashboard", ip: None, now: BASE_NOW };
        let original = db.api_session_issue_if_unenrolled(
            &user.id, user.credential_epoch, false, meta, &policy, issue_at(&jwt, BASE_NOW),
        ).unwrap();
        let proof = PasswordChangeProof {
            expected_epoch: user.credential_epoch,
            expected_session_id: Some(&original.session_id),
            expected_iat: Some(BASE_NOW as u64),
            access_expires_at: Some((BASE_NOW + 60) as u64),
            current_password_verified: true,
        };
        assert!(db.remember_session_valid(proof.expected_session_id, &user.id, BASE_NOW).unwrap());
        let current_password = if revoke_session {
            db.api_refresh_revoke(&user.id, Some(&original.session_id), BASE_NOW).unwrap();
            "password-123"
        } else {
            db.apply_user_update(&user.id, &UserUpdate {
                password: Some("admin-reset-password"),
                ..UserUpdate::default()
            }).unwrap();
            "admin-reset-password"
        };
        let result = db.change_own_password_and_issue_api_session(
            &user.id, "stale-change-password", proof, meta, &policy,
            |_, _, _| panic!("invalidated session reached replacement issuance"),
        );
        assert!(result.is_err());
        assert!(db.verify_password(&user.email, current_password).is_ok());
        assert!(db.verify_password(&user.email, "stale-change-password").is_err());
    }
}

#[test]
fn single_tx_mfa_confirm_and_disable_issue_api_without_single_conn_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    // POOL_SIZE = 1 proves zero re-entrancy / deadlock (P2-R9).
    let db = UserDb::new_single_connection_for_test(&dir.path().join("users.db")).unwrap();
    let user = db
        .create_user("mfa-api@example.test", "MfaApi", "password-123", UserRole::Admin)
        .unwrap();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    let pre_mfa = db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "PreMfa", ip: None, now: 3000 },
            &policy,
            issue_at(&jwt, 3000),
        )
        .unwrap();

    let (enroll_token, secret) =
        crate::mfa::test_totp_prepare(&db, &user.id, "password-123", &TestCipher);
    let totp = crate::mfa::test_totp_code(&secret, 100);

    // Injected issuer failure rolls back MFA enrollment and keeps pre_mfa alive.
    assert!(db
        .mfa_confirm_and_issue_api(
            &user.id,
            Some(&enroll_token),
            &totp,
            &TestCipher,
            3000,
            ApiSessionMeta { label: "PostMfa", ip: None, now: 3000 },
            &policy,
            |_, _, _| Err("issuer error".into()),
        )
        .is_err());
    assert!(!db.mfa_active(&user.id).unwrap());
    assert!(db
        .remember_session_valid(Some(&pre_mfa.session_id), &user.id, 3001)
        .unwrap());

    // Confirm MFA and mint replacement API session in the same transaction.
    let (post_mfa, recovery_codes) = db
        .mfa_confirm_and_issue_api(
            &user.id,
            Some(&enroll_token),
            &totp,
            &TestCipher,
            3000,
            ApiSessionMeta { label: "PostMfa", ip: None, now: 3000 },
            &policy,
            issue_at(&jwt, 3000),
        )
        .unwrap();
    assert_eq!(recovery_codes.len(), 10);
    assert_eq!(db.get_user(&user.id).unwrap().unwrap().credential_epoch, 1);
    assert!(!db
        .remember_session_valid(Some(&pre_mfa.session_id), &user.id, 3001)
        .unwrap());
    assert!(db
        .remember_session_valid(Some(&post_mfa.session_id), &user.id, 3001)
        .unwrap());

    // Disable MFA and mint fresh epoch-2 replacement API session atomically.
    let (post_disable, _) = db
        .mfa_change_and_issue_api(
            &user.id,
            &recovery_codes[0],
            true,
            &TestCipher,
            3030,
            ApiSessionMeta { label: "PostDisable", ip: None, now: 3030 },
            &policy,
            issue_at(&jwt, 3030),
        )
        .unwrap();
    assert_eq!(db.get_user(&user.id).unwrap().unwrap().credential_epoch, 2);
    assert!(!db
        .remember_session_valid(Some(&post_mfa.session_id), &user.id, 3031)
        .unwrap());
    assert!(db
        .remember_session_valid(Some(&post_disable.session_id), &user.id, 3031)
        .unwrap());
}

#[test]
fn single_revoke_all_revoke_logout_and_admin_revoke_enforce_ownership_and_acl_fence() {
    let (_dir, db, alice) = setup();
    let bob = db
        .create_user("bob@example.test", "Bob", "password-123", UserRole::Employee)
        .unwrap();
    let admin = db
        .create_user("admin@example.test", "Admin", "password-123", UserRole::Admin)
        .unwrap();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    let a1 = db
        .api_session_issue_if_unenrolled(
            &alice.id,
            0,
            false,
            ApiSessionMeta { label: "A1", ip: None, now: BASE_NOW },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();
    let a2 = db
        .api_session_issue_if_unenrolled(
            &alice.id,
            0,
            false,
            ApiSessionMeta { label: "A2", ip: None, now: BASE_NOW + 1 },
            &policy,
            issue_at(&jwt, BASE_NOW + 1),
        )
        .unwrap();
    let member_key = db
        .member_key_create(&alice.id, "CI", 7, 0, false, &[])
        .unwrap();

    // Horizontal cross-user revocation must affect 0 rows and leave Alice's session valid.
    assert_eq!(
        db.api_refresh_revoke(&bob.id, Some(&a1.session_id), BASE_NOW + 5)
            .unwrap(),
        0
    );
    assert!(db
        .remember_session_valid(Some(&a1.session_id), &alice.id, BASE_NOW + 5)
        .unwrap());

    // Owner single revocation invalidates only a1 and bumps acl_generation.
    let acl_before = db.acl_generation().unwrap();
    assert_eq!(
        db.api_refresh_revoke(&alice.id, Some(&a1.session_id), BASE_NOW + 6)
            .unwrap(),
        1
    );
    assert!(db.acl_generation().unwrap() > acl_before);
    assert!(!db
        .remember_session_valid(Some(&a1.session_id), &alice.id, BASE_NOW + 6)
        .unwrap());
    assert!(db
        .remember_session_valid(Some(&a2.session_id), &alice.id, BASE_NOW + 6)
        .unwrap());

    // Logout by token is idempotent and marks reason='logout'.
    assert!(db.api_refresh_logout_by_token(&a2.refresh_token, BASE_NOW + 7).unwrap());
    assert!(!db.api_refresh_logout_by_token(&a2.refresh_token, BASE_NOW + 8).unwrap());
    let reason: String = db
        .conn()
        .query_row(
            "SELECT revoked_reason FROM api_refresh_families WHERE id = ?1",
            [&a2.session_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(reason, "logout");

    // Revoke all bumps credential_epoch and invalidates member_api_keys as well.
    let a3 = db
        .api_session_issue_if_unenrolled(
            &alice.id,
            0,
            false,
            ApiSessionMeta { label: "A3", ip: None, now: BASE_NOW + 9 },
            &policy,
            issue_at(&jwt, BASE_NOW + 9),
        )
        .unwrap();
    assert_eq!(db.api_refresh_list(&alice.id, BASE_NOW + 9).unwrap().len(), 1);
    db.api_refresh_revoke(&alice.id, None, BASE_NOW + 10).unwrap();
    assert_eq!(db.get_user(&alice.id).unwrap().unwrap().credential_epoch, 1);
    assert!(!db
        .remember_session_valid(Some(&a3.session_id), &alice.id, BASE_NOW + 10)
        .unwrap());
    assert!(db.member_key_context(&member_key.info.id, &alice.id).is_err());

    // Admin revoke all stamps revoked_reason='admin_revoke' and refuses non-admin actor.
    let a4 = db
        .api_session_issue_if_unenrolled(
            &alice.id,
            1,
            false,
            ApiSessionMeta { label: "A4", ip: None, now: BASE_NOW + 11 },
            &policy,
            issue_at(&jwt, BASE_NOW + 11),
        )
        .unwrap();
    assert!(db
        .api_refresh_admin_revoke_all(&bob.id, 0, &alice.id, BASE_NOW + 12)
        .is_err());
    db.api_refresh_admin_revoke_all(&admin.id, 0, &alice.id, BASE_NOW + 12)
        .unwrap();
    let admin_reason: String = db
        .conn()
        .query_row(
            "SELECT revoked_reason FROM api_refresh_families WHERE id = ?1",
            [&a4.session_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(admin_reason, "admin_revoke");
    assert_eq!(db.get_user(&alice.id).unwrap().unwrap().credential_epoch, 2);
}

#[test]
fn remember_exchange_marks_exchanged_blocks_api_refresh_and_keeps_access_valid() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    let login = db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "Web", ip: Some("198.51.100.1"), now: BASE_NOW },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();

    // Exchange > 300s after login is refused.
    assert!(db
        .api_refresh_exchange_remembered(
            &login.refresh_token,
            &user.id,
            0,
            &login.session_id,
            login.access_expires_at,
            "Web",
            Some("198.51.100.1"),
            30,
            BASE_NOW + 301,
            false,
            |_, _, _| Ok(()),
        )
        .is_err());

    // Valid exchange within 300s transitions api_refresh_families -> 'exchanged'.
    let (_, rem_secret, _) = db
        .api_refresh_exchange_remembered(
            &login.refresh_token,
            &user.id,
            0,
            &login.session_id,
            login.access_expires_at,
            "Web",
            Some("198.51.100.1"),
            30,
            BASE_NOW + 10,
            false,
            |_, _, fam| Ok(fam.to_owned()),
        )
        .unwrap();

    let (state, valid_until): (String, Option<i64>) = db
        .conn()
        .query_row(
            "SELECT state, access_valid_until FROM api_refresh_families WHERE id = ?1",
            [&login.session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "exchanged");
    assert_eq!(valid_until, Some(login.access_expires_at));

    // Original ddc_rt_ can no longer be refreshed.
    assert_eq!(
        db.api_refresh_rotate(
            &login.refresh_token,
            ApiRefreshContext {
                user_agent: Some("Web"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 15,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 15),
        )
        .unwrap_err(),
        ApiRefreshError::Unauthorized
    );

    // In-flight access token remains valid (remembered_families has matching id).
    assert!(db
        .remember_session_valid(Some(&login.session_id), &user.id, BASE_NOW + 15)
        .unwrap());

    // Unified listing reports the remembered session (and not the exchanged api row).
    let listed = db.api_refresh_list(&user.id, BASE_NOW + 15).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].kind, "remembered");
    assert_eq!(listed[0].id, login.session_id);

    // Secondary guard: even if remembered_families row is absent, exchanged row
    // respects access_valid_until and expires cleanly at access_expires_at.
    let (_dir2, db2, u2) = setup();
    let login2 = db2
        .api_session_issue_if_unenrolled(
            &u2.id,
            0,
            false,
            ApiSessionMeta { label: "Web2", ip: None, now: BASE_NOW },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();
    db2.conn()
        .execute(
            "UPDATE api_refresh_families SET state = 'exchanged', access_valid_until = ?2 WHERE id = ?1",
            params![login2.session_id, login2.access_expires_at],
        )
        .unwrap();
    assert!(db2
        .remember_session_valid(Some(&login2.session_id), &u2.id, login2.access_expires_at - 1)
        .unwrap());
    assert!(!db2
        .remember_session_valid(Some(&login2.session_id), &u2.id, login2.access_expires_at)
        .unwrap());

    // Revoking the remembered session immediately invalidates the session.
    db.remember_logout(&rem_secret).unwrap();
    let state: String = db.conn().query_row(
        "SELECT state FROM api_refresh_families WHERE id = ?1",
        [&login.session_id], |row| row.get(0),
    ).unwrap();
    assert_eq!(state, "revoked");
    assert!(!db
        .remember_session_valid(Some(&login.session_id), &user.id, BASE_NOW + 20)
        .unwrap());
}

#[test]
fn shared_session_valid_enforces_post_cutover_and_sunset_fail_closed() {
    let (_dir, db, user) = setup();
    set_cutover(&db, BASE_NOW);
    let unknown_jti = Uuid::new_v4().to_string();

    // Pre-cutover unknown jti within 7d+300s sunset is allowed (legacy grace).
    assert!(session_valid_for_token(
        &db.conn(),
        Some(&unknown_jti),
        &user.id,
        Some((BASE_NOW - 10) as u64),
        BASE_NOW + 100
    )
    .unwrap());
    assert!(session_valid(&db.conn(), Some(&unknown_jti), &user.id, BASE_NOW + 100).unwrap());

    // Post-cutover issued_at >= cutover_at with unknown or missing jti fails closed!
    assert!(!session_valid_for_token(
        &db.conn(),
        Some(&unknown_jti),
        &user.id,
        Some(BASE_NOW as u64),
        BASE_NOW + 100
    )
    .unwrap());
    assert!(!session_valid_for_token(
        &db.conn(),
        None,
        &user.id,
        Some(BASE_NOW as u64),
        BASE_NOW + 100
    )
    .unwrap());

    // Past global sunset (cutover + 7d + 300s), ALL unknown/missing sessions fail closed even without issued_at.
    assert!(!session_valid(
        &db.conn(),
        Some(&unknown_jti),
        &user.id,
        BASE_NOW + LEGACY_SUNSET_SECS
    )
    .unwrap());
    assert!(!session_valid(&db.conn(), None, &user.id, BASE_NOW + LEGACY_SUNSET_SECS).unwrap());

    // Corrupt or missing api_refresh_cutover_at returns Err (fail closed).
    db.conn()
        .execute("DELETE FROM auth_meta WHERE key = 'api_refresh_cutover_at'", [])
        .unwrap();
    assert!(session_valid(&db.conn(), Some(&unknown_jti), &user.id, BASE_NOW + 100).is_err());
}

#[test]
fn legacy_stateless_upgrade_enforces_exp_cap_sunset_and_p2_i4_replay_classification() {
    let (_dir, db, user) = setup();
    set_cutover(&db, BASE_NOW);
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();

    let pre_iat = (BASE_NOW - 3600) as u64;
    let legacy_exp = (BASE_NOW + 5 * 86400) as u64; // 5 days left (NOT 90 days!)

    // Reject missing or non-UUID jti, post-cutover iat, Reject mode, and post-sunset time.
    for (jti, iat, now, mode) in [
        (None, pre_iat, BASE_NOW + 10, LegacyStatelessRefreshMode::Grace),
        (Some("not-a-uuid"), pre_iat, BASE_NOW + 10, LegacyStatelessRefreshMode::Grace),
        (Some("11111111-1111-4111-8111-111111111111"), BASE_NOW as u64, BASE_NOW + 10, LegacyStatelessRefreshMode::Grace),
        (Some("22222222-2222-4222-8222-222222222222"), pre_iat, BASE_NOW + 10, LegacyStatelessRefreshMode::Reject),
        (Some("33333333-3333-4333-8333-333333333333"), pre_iat, BASE_NOW + LEGACY_SUNSET_SECS, LegacyStatelessRefreshMode::Grace),
    ] {
        let pol = ApiRefreshPolicy {
            legacy_stateless_refresh_mode: mode,
            ..policy.clone()
        };
        assert_eq!(
            db.api_refresh_upgrade_legacy(
                jti,
                &user.id,
                0,
                iat,
                legacy_exp,
                ApiRefreshContext {
                    user_agent: Some("OldWeb"),
                    ip: Some("198.51.100.1"),
                    now,
                    legacy_client_hint: true,
                },
                &pol,
                rotate_issuer(&jwt, now),
            )
            .unwrap_err(),
            ApiRefreshError::Unauthorized
        );
    }

    // Valid first upgrade: absolute_expires_at is pinned to legacy_exp (no 90-day extension!).
    let jti1 = Uuid::new_v4().to_string();
    let upg = db
        .api_refresh_upgrade_legacy(
            Some(&jti1),
            &user.id,
            0,
            pre_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("OldWeb"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 100,
                legacy_client_hint: true,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 100),
        )
        .unwrap()
        .into_tokens();
    assert_eq!(upg.session_id, jti1);
    assert_eq!(upg.generation, 1);
    assert_eq!(upg.absolute_expires_at, legacy_exp as i64);
    assert_eq!(upg.idle_expires_at, legacy_exp as i64);

    // Same-FP retry within 10s grace window succeeds as GraceHit.
    let grace = db
        .api_refresh_upgrade_legacy(
            Some(&jti1),
            &user.id,
            0,
            pre_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("OldWeb"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 105,
                legacy_client_hint: true,
            },
            &policy,
            |_, _, _, _| panic!("cache hit should not call issuer"),
        )
        .unwrap();
    assert!(grace.is_grace_hit());
    assert_eq!(grace.tokens().access_token, upg.access_token);

    // Past grace window with SAME fingerprint -> revoked with 'legacy_client_replay'.
    let err_same_fp = db
        .api_refresh_upgrade_legacy(
            Some(&jti1),
            &user.id,
            0,
            pre_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("OldWeb"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 200,
                legacy_client_hint: true,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 200),
        )
        .unwrap_err();
    assert_eq!(
        err_same_fp,
        ApiRefreshError::ReuseDetected {
            family_id: jti1.clone(),
            reason: "legacy_client_replay",
        }
    );

    // P2-I4: second upgrade replayed past grace with DIFFERENT fingerprint -> 'reuse_detected' (NOT legacy_client_replay!).
    let jti2 = Uuid::new_v4().to_string();
    let _ = db
        .api_refresh_upgrade_legacy(
            Some(&jti2),
            &user.id,
            0,
            pre_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("OldWeb"),
                ip: Some("198.51.100.1"),
                now: BASE_NOW + 100,
                legacy_client_hint: true,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 100),
        )
        .unwrap();
    let err_diff_fp = db
        .api_refresh_upgrade_legacy(
            Some(&jti2),
            &user.id,
            0,
            pre_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("StolenUA"),
                ip: Some("203.0.113.88"),
                now: BASE_NOW + 200,
                legacy_client_hint: true,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 200),
        )
        .unwrap_err();
    assert_eq!(
        err_diff_fp,
        ApiRefreshError::ReuseDetected {
            family_id: jti2,
            reason: "reuse_detected",
        }
    );
}

#[test]
fn per_user_active_lru_eviction_retained_cap_and_retention_safe_prune() {
    let (_dir, db, user) = setup();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy {
        refresh_idle_days: 1,
        refresh_max_days: 1,
        ..ApiRefreshPolicy::default()
    };

    let mut sessions = Vec::new();
    for i in 0..MAX_ACTIVE_API_SESSIONS {
        let s = db
            .api_session_issue_if_unenrolled(
                &user.id,
                0,
                false,
                ApiSessionMeta { label: "Cap", ip: None, now: BASE_NOW + i },
                &policy,
                issue_at(&jwt, BASE_NOW + i),
            )
            .unwrap();
        sessions.push(s);
    }
    assert_eq!(db.api_refresh_list(&user.id, BASE_NOW + 100).unwrap().len(), 32);

    // 33rd active session LRU-evicts the oldest session (sessions[0]).
    let s33 = db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "Cap33", ip: None, now: BASE_NOW + 100 },
            &policy,
            issue_at(&jwt, BASE_NOW + 100),
        )
        .unwrap();
    assert_eq!(db.api_refresh_list(&user.id, BASE_NOW + 100).unwrap().len(), 32);
    let evicted_reason: String = db
        .conn()
        .query_row(
            "SELECT revoked_reason FROM api_refresh_families WHERE id = ?1",
            [&sessions[0].session_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(evicted_reason, "evicted_lru");
    assert!(db
        .remember_session_valid(Some(&s33.session_id), &user.id, BASE_NOW + 101)
        .unwrap());

    // Prune respects 7-day tombstone retention after max(absolute_expires_at, revoked_at).
    let abs_exp = sessions[0].absolute_expires_at;
    assert_eq!(
        db.api_refresh_prune_expired(abs_exp + API_REFRESH_RETENTION_SECS - 1)
            .unwrap(),
        0
    );
    // Once retention passes, expired rows are pruned cleanly.
    let deleted = db
        .api_refresh_prune_expired(s33.absolute_expires_at + API_REFRESH_RETENTION_SECS)
        .unwrap();
    assert_eq!(deleted, 33);

    // Retained cap (128) refuses creating row #129 while tombstones are inside retention window.
    for i in 0..MAX_RETAINED_API_SESSIONS {
        let s = db
            .api_session_issue_if_unenrolled(
                &user.id,
                0,
                false,
                ApiSessionMeta { label: "Retain", ip: None, now: BASE_NOW + i },
                &policy,
                issue_at(&jwt, BASE_NOW + i),
            )
            .unwrap();
        db.api_refresh_revoke(&user.id, Some(&s.session_id), BASE_NOW + i)
            .unwrap();
    }
    assert!(db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "OverCap", ip: None, now: BASE_NOW + 500 },
            &policy,
            issue_at(&jwt, BASE_NOW + 500),
        )
        .is_err());
}

#[test]
fn api_refresh_key_is_independent_0600_and_fails_closed_when_missing_or_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("users.db");
    let key_path = db_path.with_extension("api-refresh-key");
    let remember_key_path = db_path.with_extension("remember-key");

    // Concurrent key creation via hard-link yields identical key on both threads.
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let other_path = db_path.clone();
    let other_barrier = barrier.clone();
    let worker = std::thread::spawn(move || {
        let conn = Connection::open_in_memory().unwrap();
        other_barrier.wait();
        let k = load_key(&other_path, &conn).unwrap();
        sign_token(&k, "00000000-0000-4000-8000-000000000001", 0)
    });
    let conn = Connection::open_in_memory().unwrap();
    barrier.wait();
    let k = load_key(&db_path, &conn).unwrap();
    assert_eq!(
        sign_token(&k, "00000000-0000-4000-8000-000000000001", 0),
        worker.join().unwrap()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let db = UserDb::new(&db_path).unwrap();
    assert_ne!(
        std::fs::read(&key_path).unwrap(),
        std::fs::read(&remember_key_path).unwrap()
    );

    let user = db
        .create_user("key@example.test", "Key", "password-123", UserRole::Employee)
        .unwrap();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();
    let issued = db
        .api_session_issue_if_unenrolled(
            &user.id,
            0,
            false,
            ApiSessionMeta { label: "Reopen", ip: None, now: BASE_NOW },
            &policy,
            issue_at(&jwt, BASE_NOW),
        )
        .unwrap();

    // Key survives reopen and rotates existing token.
    let reopened = UserDb::new(&db_path).unwrap();
    assert!(reopened
        .api_refresh_rotate(
            &issued.refresh_token,
            ApiRefreshContext {
                user_agent: Some("UA"),
                ip: None,
                now: BASE_NOW + 10,
                legacy_client_hint: false,
            },
            &policy,
            rotate_issuer(&jwt, BASE_NOW + 10),
        )
        .is_ok());
    drop(reopened);
    drop(db);

    // Corrupt key length fails closed.
    std::fs::write(&key_path, b"corrupt-key").unwrap();
    assert!(UserDb::new(&db_path).is_err());

    // Missing key when api_refresh_families is non-empty fails closed.
    std::fs::remove_file(&key_path).unwrap();
    assert!(UserDb::new(&db_path).is_err());
}

#[test]
fn epoch_zero_user_without_family_demotion_and_suspension_block_legacy_upgrade() {
    let (_dir, db, _) = setup();
    let user = db.create_user("demoted@example.test", "Admin", "initial-password", UserRole::Admin).unwrap();
    let jwt = test_jwt();
    let policy = ApiRefreshPolicy::default();
    let now = chrono::Utc::now().timestamp();
    let cutover_at = now - 5;
    db.conn()
        .execute(
            "UPDATE auth_meta SET value = ?1 WHERE key = 'api_refresh_cutover_at'",
            [cutover_at],
        )
        .unwrap();

    // User has epoch = 0 and ZERO api_refresh_families rows.
    assert_eq!(db.get_user(&user.id).unwrap().unwrap().credential_epoch, 0);
    let family_count: i64 = db
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM api_refresh_families WHERE user_id = ?1",
            [&user.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(family_count, 0);

    // Pre-cutover legacy refresh JWT minted before demotion.
    let legacy_iat = (cutover_at - 60) as u64;
    let legacy_exp = (now + 86_400) as u64;
    let legacy_jti = Uuid::new_v4().to_string();

    // Demote Admin -> Employee without bumping credential_epoch (preserves user_update contract).
    db.apply_user_update(
        &user.id,
        &UserUpdate {
            role: Some(UserRole::Employee),
            ..UserUpdate::default()
        },
    )
    .unwrap();

    // Role fence MUST block both legacy refresh upgrade and pre-cutover unknown-family access JWTs.
    assert_eq!(
        db.api_refresh_upgrade_legacy(
            Some(&legacy_jti),
            &user.id,
            0,
            legacy_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("LegacyClient/1.89"),
                ip: Some("198.51.100.77"),
                now,
                legacy_client_hint: true,
            },
            &policy,
            rotate_issuer(&jwt, now),
        )
        .unwrap_err(),
        ApiRefreshError::Unauthorized
    );
    assert!(!db
        .remember_session_valid_for_token(None, &user.id, Some(legacy_iat), now)
        .unwrap());

    let fence = read_role_changed_at(&db.conn(), &user.id).unwrap().unwrap();
    db.conn().execute(
        "UPDATE auth_meta SET value = ?1 WHERE key = 'api_refresh_cutover_at'",
        [fence + 10],
    ).unwrap();
    assert!(db.remember_session_valid_for_token(None, &user.id, Some((fence + 1) as u64), fence).unwrap());
    assert!(!db.remember_session_valid_for_token(None, &user.id, Some(fence as u64), fence).unwrap());
    assert!(!db.remember_session_valid(Some(&legacy_jti), &user.id, fence).unwrap());
    assert_eq!(
        db.api_refresh_upgrade_legacy(
            Some(&legacy_jti), &user.id, 0, fence as u64, legacy_exp,
            ApiRefreshContext { user_agent: None, ip: None, now: fence, legacy_client_hint: false },
            &policy, rotate_issuer(&jwt, fence),
        ).unwrap_err(),
        ApiRefreshError::Unauthorized,
    );

    // Suspension on an epoch = 0 user without any family unconditionally bumps epoch and blocks upgrade.
    let suspended = db
        .create_user("susp0@example.test", "Susp0", "initial-password", UserRole::Employee)
        .unwrap();
    assert_eq!(suspended.credential_epoch, 0);
    db.set_user_status(&suspended.id, UserStatus::Suspended).unwrap();
    assert_eq!(db.get_user(&suspended.id).unwrap().unwrap().credential_epoch, 1);
    assert_eq!(
        db.api_refresh_upgrade_legacy(
            Some(&Uuid::new_v4().to_string()),
            &suspended.id,
            0,
            legacy_iat,
            legacy_exp,
            ApiRefreshContext {
                user_agent: Some("LegacyClient/1.89"),
                ip: Some("198.51.100.78"),
                now,
                legacy_client_hint: true,
            },
            &policy,
            rotate_issuer(&jwt, now),
        )
        .unwrap_err(),
        ApiRefreshError::Unauthorized
    );
}
