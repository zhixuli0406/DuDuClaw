//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

//! `skills.share` must resolve the same union of sources the my-skills
//! list shows (agent SKILLS dir + global `<home>/skills`), and must reject
//! traversal-shaped names before touching the filesystem.
use super::*;

#[tokio::test]
async fn share_falls_back_to_global_skill() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("skills")).unwrap();
    std::fs::write(
        home.path().join("skills").join("pptx.md"),
        "---\nname: pptx\n---\n\nbody",
    )
    .unwrap();
    // Agent exists but has no local copy of the skill.
    std::fs::create_dir_all(
        home.path()
            .join("agents")
            .join("ceo-assistant")
            .join("SKILLS"),
    )
    .unwrap();
    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    let frame = handler
        .handle_skills_share(json!({ "agent_id": "ceo-assistant", "skill_name": "pptx" }), &UserContext::admin_fallback())
        .await;
    assert!(
        matches!(frame, WsFrame::Response { ok: true, .. }),
        "sharing a global-scope skill must succeed: {frame:?}"
    );
    assert!(
        home.path()
            .join("shared")
            .join("skills")
            .join("pptx.md")
            .exists()
    );
}

#[tokio::test]
async fn share_prefers_agent_copy_over_global() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("skills")).unwrap();
    std::fs::write(home.path().join("skills").join("pptx.md"), "global-body").unwrap();
    let agent_skills = home
        .path()
        .join("agents")
        .join("ceo-assistant")
        .join("SKILLS");
    std::fs::create_dir_all(&agent_skills).unwrap();
    std::fs::write(agent_skills.join("pptx.md"), "agent-body").unwrap();
    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    let frame = handler
        .handle_skills_share(json!({ "agent_id": "ceo-assistant", "skill_name": "pptx" }), &UserContext::admin_fallback())
        .await;
    assert!(matches!(frame, WsFrame::Response { ok: true, .. }));
    let shared =
        std::fs::read_to_string(home.path().join("shared").join("skills").join("pptx.md"))
            .unwrap();
    assert!(
        shared.contains("agent-body"),
        "agent copy must win: {shared}"
    );
}

#[tokio::test]
async fn share_rejects_traversal_names() {
    let home = tempfile::tempdir().unwrap();
    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    for (agent, skill) in [
        ("ceo-assistant", "../evil"),
        ("ceo-assistant", ".hidden"),
        ("../escape", "pptx"),
    ] {
        let frame = handler
            .handle_skills_share(json!({ "agent_id": agent, "skill_name": skill }), &UserContext::admin_fallback())
            .await;
        assert!(
            matches!(frame, WsFrame::Response { ok: false, .. }),
            "must reject ({agent}, {skill})"
        );
    }
}

fn assert_ok(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(payload), .. } => payload,
        other => panic!("expected success: {other:?}"),
    }
}

fn assert_conflict(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: false, error: Some(error), .. } => {
            assert_eq!(error["code"], "skill_name_conflict", "{error}");
            error
        }
        other => panic!("expected conflict: {other:?}"),
    }
}

fn seed_skill(home: &std::path::Path, agent: &str, name: &str, body: &str) {
    let root = home.join("agents").join(agent).join("SKILLS");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(format!("{name}.md")), body).unwrap();
}

#[tokio::test]
async fn conflict_errors_by_default() {
    let home = crate::fs_safe::gateway_test_home();
    seed_skill(home.path(), "a1", "demo", "original");
    seed_skill(home.path(), "a2", "demo", "replacement");
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &admin).await);
    let path = home.path().join("shared/skills/demo.md");
    let before = std::fs::read(&path).unwrap();
    let error = assert_conflict(h.handle_skills_share(json!({"agent_id":"a2", "skill_name":"demo"}), &admin).await);
    assert_eq!(error["shared_by"], "a1");
    assert_eq!(error["suggested_name"], "demo-a2");
    assert_eq!(error["can_replace"], true);
    assert_conflict(h.handle_skills_share(json!({"agent_id":"a2", "skill_name":"demo", "on_conflict":"replace"}), &admin).await);
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn rename_suffix() {
    let home = crate::fs_safe::gateway_test_home();
    seed_skill(home.path(), "a1", "demo", "original");
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &admin).await);
    let before = std::fs::read(home.path().join("shared/skills/demo.md")).unwrap();
    for name in ["demo-a1", "demo-a1-2"] {
        let response = assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo", "on_conflict":"rename"}), &admin).await);
        assert_eq!(response["skill_name"], name);
    }
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo", "on_conflict":"rename", "new_name":"custom.name"}), &admin).await);
    assert_eq!(std::fs::read(home.path().join("shared/skills/demo.md")).unwrap(), before);
    assert_eq!(assert_ok(h.handle_skills_shared_list().await)["skills"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn replace_keeps_adoption_owner_only() {
    let f = crate::dept_grants::tests::fixture().await;
    seed_skill(&f.home, "a1", "demo", "original");
    seed_skill(&f.home, "a2", "demo", "replacement");
    f.db.bind_agent(&f.mgr_a.user_id, "a2", AccessLevel::Owner).unwrap();
    assert_ok(f.h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &f.admin).await);
    assert_ok(f.h.handle_skills_adopt(json!({"target_agent_id":"b1", "skill_name":"demo"}), &f.admin).await);
    let path = f.home.join("shared/skills/demo.md");
    let before = std::fs::read(&path).unwrap();
    let replace = json!({"agent_id":"a2", "skill_name":"demo", "on_conflict":"replace", "confirm":true});
    let error = assert_conflict(f.h.handle_skills_share(replace.clone(), &f.mgr_a).await);
    assert_eq!(error["can_replace"], false);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // Department grant and ownership of the new source do not grant ownership
    // of the original sharer. Adding that live binding permits replacement.
    f.db.bind_agent(&f.mgr_a.user_id, "a1", AccessLevel::Owner).unwrap();
    assert_ok(f.h.handle_skills_share(replace.clone(), &f.mgr_a).await);
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("usage_count: 1\n"));
    assert!(content.contains("adopted_by: b1\n"));
    assert!(content.contains("replacement"));
    assert_eq!(std::fs::read_to_string(f.home.join("agents/b1/SKILLS/demo.md")).unwrap(), "original");
    // Admin can also replace an existing team's skill without clearing usage.
    assert_ok(f.h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo", "on_conflict":"replace", "confirm":true}), &f.admin).await);
    assert!(std::fs::read_to_string(&path).unwrap().contains("usage_count: 1\n"));
    f.db.unbind_agent(&f.mgr_a.user_id, "a1").unwrap();
    let error = assert_conflict(f.h.handle_skills_share(json!({"agent_id":"a2", "skill_name":"demo", "on_conflict":"replace", "confirm":true}), &f.mgr_a).await);
    assert_eq!(error["can_replace"], false, "revoked ownership must be re-read");
}

#[tokio::test]
async fn folder_skill_shared() {
    let home = crate::fs_safe::gateway_test_home();
    let root = home.path().join("agents/a1/SKILLS/demo");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::create_dir_all(root.join("empty")).unwrap();
    let body = "---\nname: demo\n---\n\n技能內容\nusage_count: 999\nshared_by: attacker\n";
    std::fs::write(root.join("SKILL.md"), body).unwrap();
    std::fs::write(root.join("scripts/data.bin"), [0_u8, 255, 1]).unwrap();
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.join("scripts/data.bin"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    seed_skill(home.path(), "a1", "flat", "legacy");
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    for name in ["demo", "flat"] {
        assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":name}), &admin).await);
    }
    let listing = assert_ok(h.handle_skills_shared_list().await);
    assert_eq!(listing["skills"].as_array().unwrap().len(), 2);
    assert_eq!(listing["skills"][0]["format"], "folder");
    assert_eq!(listing["skills"][0]["shared_by"], "a1");
    assert_eq!(listing["skills"][0]["usage_count"], 0);
    assert_ok(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo"}), &admin).await);
    let target = home.path().join("agents/a2/SKILLS/demo");
    assert_eq!(std::fs::read_to_string(target.join("SKILL.md")).unwrap(), body);
    assert_eq!(std::fs::read(target.join("scripts/data.bin")).unwrap(), [0, 255, 1]);
    assert!(target.join("empty").is_dir());
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(target.join("scripts/data.bin")).unwrap().permissions().mode() & 0o111, 0o111);
    }
    let listing = assert_ok(h.handle_skills_shared_list().await);
    assert_eq!(listing["skills"][0]["usage_count"], 1);
    assert_eq!(listing["skills"][0]["adopted_by"], json!(["a2"]));
    // Replacing a folder removes stale resources only after confirmation.
    std::fs::remove_file(root.join("scripts/data.bin")).unwrap();
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo", "on_conflict":"replace", "confirm":true}), &admin).await);
    assert!(target.join("scripts/data.bin").exists());
    assert_conflict(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo"}), &admin).await);
    assert_ok(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo", "on_conflict":"replace", "confirm":true}), &admin).await);
    assert!(!target.join("scripts/data.bin").exists());
    assert_eq!(assert_ok(h.handle_skills_shared_list().await)["skills"][0]["usage_count"], 2);
    // Global folder skills have the same fallback behavior as legacy files.
    std::fs::create_dir_all(home.path().join("skills/global")).unwrap();
    std::fs::write(home.path().join("skills/global/SKILL.md"), "global").unwrap();
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"global"}), &admin).await);
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_refused() {
    use std::os::unix::fs::symlink;
    let home = crate::fs_safe::gateway_test_home();
    let outside = crate::fs_safe::gateway_test_home();
    std::fs::write(outside.path().join("secret"), "untouched").unwrap();
    seed_skill(home.path(), "a1", "demo", "valid");
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    let params = json!({"agent_id":"a1", "skill_name":"demo"});
    let path = home.path().join("agents/a1/SKILLS/demo.md");
    std::fs::remove_file(&path).unwrap();
    symlink(outside.path().join("secret"), &path).unwrap();
    assert!(matches!(h.handle_skills_share(params.clone(), &admin).await, WsFrame::Response {ok:false, ..}));
    std::fs::remove_file(&path).unwrap();
    let folder = home.path().join("agents/a1/SKILLS/demo");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("SKILL.md"), "body").unwrap();
    symlink(outside.path().join("secret"), folder.join("asset")).unwrap();
    assert!(matches!(h.handle_skills_share(params.clone(), &admin).await, WsFrame::Response {ok:false, ..}));
    std::fs::remove_file(folder.join("asset")).unwrap();
    assert_ok(h.handle_skills_share(params, &admin).await);
    // A linked target agent directory must never redirect an adoption.
    symlink(outside.path(), home.path().join("agents/a2")).unwrap();
    assert!(matches!(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo"}), &admin).await, WsFrame::Response {ok:false, ..}));
    let shared = home.path().join("shared/skills/demo");
    std::fs::rename(&shared, home.path().join("saved-demo")).unwrap();
    symlink(outside.path(), &shared).unwrap();
    assert!(matches!(h.handle_skills_shared_list().await, WsFrame::Response {ok:false, ..}));
    assert_eq!(std::fs::read_to_string(outside.path().join("secret")).unwrap(), "untouched");
    assert!(!outside.path().join("SKILLS").exists());
}

#[tokio::test]
async fn path_traversal_refused() {
    let home = crate::fs_safe::gateway_test_home();
    seed_skill(home.path(), "a1", "demo", "valid");
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &admin).await);
    for bad in ["../evil", "/tmp/evil", "x\\evil", "..", ".hidden", "x:evil"] {
        for params in [
            json!({"agent_id":"a1", "skill_name":bad}),
            json!({"agent_id":bad, "skill_name":"demo"}),
            json!({"agent_id":"a1", "skill_name":"demo", "on_conflict":"rename", "new_name":bad}),
        ] {
            assert!(matches!(h.handle_skills_share(params, &admin).await, WsFrame::Response {ok:false, ..}));
        }
        for params in [
            json!({"target_agent_id":"a2", "skill_name":bad}),
            json!({"target_agent_id":bad, "skill_name":"demo"}),
            json!({"target_agent_id":"a2", "skill_name":"demo", "on_conflict":"rename", "new_name":bad}),
        ] {
            assert!(matches!(h.handle_skills_adopt(params, &admin).await, WsFrame::Response {ok:false, ..}));
        }
    }
    assert!(!home.path().join("evil.md").exists());
}

#[tokio::test]
async fn adopt_conflict() {
    let home = crate::fs_safe::gateway_test_home();
    seed_skill(home.path(), "a1", "demo", "shared");
    seed_skill(home.path(), "a2", "demo", "keep me");
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    assert_ok(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &admin).await);
    let params = json!({"target_agent_id":"a2", "skill_name":"demo"});
    assert_conflict(h.handle_skills_adopt(params, &admin).await);
    assert_conflict(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo", "on_conflict":"replace"}), &admin).await);
    assert_eq!(std::fs::read_to_string(home.path().join("agents/a2/SKILLS/demo.md")).unwrap(), "keep me");
    assert_ok(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo", "on_conflict":"rename"}), &admin).await);
    assert_eq!(std::fs::read_to_string(home.path().join("agents/a2/SKILLS/demo-a2.md")).unwrap(), "shared");
    assert_ok(h.handle_skills_adopt(json!({"target_agent_id":"a2", "skill_name":"demo", "on_conflict":"replace", "confirm":true}), &admin).await);
    assert_eq!(std::fs::read_to_string(home.path().join("agents/a2/SKILLS/demo.md")).unwrap(), "shared");
    let list = assert_ok(h.handle_skills_shared_list().await);
    assert_eq!(list["skills"][0]["usage_count"], 2);
    assert_eq!(list["skills"][0]["adopted_by"], json!(["a2"]));
}

#[tokio::test]
async fn folder_limits_refused() {
    let home = crate::fs_safe::gateway_test_home();
    let root = home.path().join("agents/a1/SKILLS/demo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("SKILL.md"), "body").unwrap();
    let h = MethodHandler::new(home.path().to_path_buf()).await;
    let admin = UserContext::admin_fallback();
    for i in 0..64 { std::fs::write(root.join(format!("asset-{i}")), "x").unwrap(); }
    assert!(matches!(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &admin).await, WsFrame::Response {ok:false, ..}));
    for i in 0..64 { std::fs::remove_file(root.join(format!("asset-{i}"))).unwrap(); }
    std::fs::write(root.join("large"), vec![0; 5 * 1024 * 1024]).unwrap();
    assert!(matches!(h.handle_skills_share(json!({"agent_id":"a1", "skill_name":"demo"}), &admin).await, WsFrame::Response {ok:false, ..}));
    assert!(!home.path().join("shared/skills/demo").exists());
}
