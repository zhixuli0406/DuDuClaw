
use super::googlechat_files::{FileIo, Uploaded, UploadFailure, FileSettings};
use crate::google_identity::drive_write::transport::{ChannelFileMime, GoogleId};

#[derive(Default)]
struct FakeFileIo {
    uploads: std::sync::Mutex<Vec<(String, String, Option<String>, usize)>>,
    messages: std::sync::Mutex<Vec<String>>,
    recipient: Option<String>,
    fail_upload: bool,
    fail_link: bool,
    fail_share: bool,
    audit_home: Option<std::path::PathBuf>,
    break_audit_after_upload: bool,
}

#[async_trait]
impl FileIo for FakeFileIo {
    fn recipient(&self) -> Result<Option<String>, ()> { Ok(self.recipient.clone()) }
    async fn upload(&self, folder: &GoogleId, name: &str, data: &[u8], _mime: ChannelFileMime,
        recipient: Option<&str>, _settings: &FileSettings) -> Result<Uploaded, UploadFailure> {
        if let Some(home) = &self.audit_home {
            let rows = audit_rows(home);
            let intent = rows.last().unwrap();
            assert_eq!(intent["tool_name"], "googlechat_file_delivery_intent");
            assert_eq!(intent["agent_id"], "agent");
            if self.break_audit_after_upload {
                std::fs::remove_file(home.join("tool_calls.jsonl")).unwrap();
                std::fs::create_dir(home.join("tool_calls.jsonl")).unwrap();
            }
        }
        self.uploads.lock().unwrap().push((folder.as_str().into(), name.into(), recipient.map(str::to_owned), data.len()));
        if self.fail_upload { return Err(().into()); }
        if self.fail_share { return Err(UploadFailure { file_id: Some("file_1234567890".into()), share_result: "failed_or_unknown" }); }
        Ok(Uploaded { id: "file_1234567890".into(), link: "https://drive.google.com/file/d/file_1234567890/view".into(),
            share_result: if recipient.is_some() { "added" } else { "not_requested" } })
    }
    async fn post(&self, text: &str) -> Result<(), ChannelSendError> {
        if self.fail_link && text.contains("https://drive.google.com/") { return Err(ChannelSendError("fake".into())); }
        self.messages.lock().unwrap().push(text.into());
        Ok(())
    }
}

fn file_home(share: bool) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), format!(
        "[channels]\ngooglechat_file_delivery = \"drive_link\"\ngooglechat_file_folder_id = \"folder_1234567890\"\ngooglechat_file_share_with_requester = {share}\n"
    )).unwrap();
    home
}

async fn fake_file_send(home: &std::path::Path, io: &FakeFileIo, data: &[u8], mime: &str) {
    googlechat_files::deliver(home, Some("agent"), "spaces/DM", io, data,
        "/private/\u{5831}\u{544a}.pdf", mime, "", true).await.unwrap();
}

#[tokio::test]
async fn gchat_drive_link_uploads_and_posts() {
    let home = file_home(false);
    let io = FakeFileIo { audit_home: Some(home.path().into()), ..Default::default() };
    fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    assert_eq!(io.uploads.lock().unwrap()[0], ("folder_1234567890".into(), "報告.pdf".into(), None, 9));
    assert!(io.messages.lock().unwrap()[0].contains("AI 產出的檔案：報告.pdf"));
    assert!(io.messages.lock().unwrap()[0].contains("https://drive.google.com/"));
    let caps = crate::channel_capabilities::capabilities("googlechat").unwrap();
    for cap in [crate::channel_capabilities::Capability::FileUpload, crate::channel_capabilities::Capability::PhotoUpload] {
        assert_eq!(caps.delivery_status(home.path(), cap), "degraded_link");
    }
    // Settings are read for EVERY send, including disabling a previously enabled mode.
    std::fs::write(home.path().join("config.toml"), "[channels]\ngooglechat_file_delivery = \"notice\"\n").unwrap();
    fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    assert_eq!(io.uploads.lock().unwrap().len(), 1);
    assert!(io.messages.lock().unwrap()[1].contains("未啟用"));
    assert_eq!(caps.delivery_status(home.path(), crate::channel_capabilities::Capability::FileUpload), "unsupported");
}

#[tokio::test]
async fn mime_outside_allowlist_notice() {
    let home = file_home(false);
    for mime in ["text/html", "application/octet-stream", "image/svg+xml", "application/pdf\r\nx: y"] {
        let io = FakeFileIo::default();
        fake_file_send(home.path(), &io, b"data", mime).await;
        assert!(io.uploads.lock().unwrap().is_empty());
        assert!(io.messages.lock().unwrap()[0].contains("不支援此檔案類型"));
    }
}

#[tokio::test]
async fn oversize_notice() {
    let home = file_home(false);
    let io = FakeFileIo::default();
    fake_file_send(home.path(), &io, &vec![0; 25 * 1024 * 1024 + 1], "application/pdf").await;
    assert!(io.uploads.lock().unwrap().is_empty());
    assert!(io.messages.lock().unwrap()[0].contains("25 MB"));
}

#[tokio::test]
async fn share_only_dm_verified() {
    // Exercise the production DB proof gate, not a fake "is DM" boolean.
    let proof_home = tempfile::tempdir().unwrap();
    let db = duduclaw_auth::UserDb::new(&proof_home.path().join("users.db")).unwrap();
    let user = db.create_user("login@example.com", "Member", "fixture-password-123", duduclaw_auth::UserRole::Admin).unwrap();
    db.bind_channel_identity(&user.id, "googlechat", "users/123", true).unwrap();
    db.record_googlechat_dm("app@example.com", "spaces/DM", "users/123").unwrap();
    assert_eq!(googlechat_files::verified_member(&db, "app@example.com", "spaces/DM", "users/123").unwrap(), Some(user.id.clone()));
    for (account, space, principal) in [
        ("app@example.com", "spaces/GROUP", "users/123"),
        ("other-app@example.com", "spaces/DM", "users/123"),
        ("app@example.com", "spaces/DM", "users/other"),
        ("app@example.com", "spaces/DM", ""),
    ] {
        assert_eq!(googlechat_files::verified_member(&db, account, space, principal).unwrap(), None);
    }
    db.bind_channel_identity(&user.id, "googlechat", "users/pending", false).unwrap();
    db.record_googlechat_dm("app@example.com", "spaces/PENDING", "users/pending").unwrap();
    assert_eq!(googlechat_files::verified_member(&db, "app@example.com", "spaces/PENDING", "users/pending").unwrap(), None);
    let home = file_home(true);
    for recipient in [None, Some("verified@example.com".to_owned())] {
        let io = FakeFileIo { recipient: recipient.clone(), ..Default::default() };
        fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
        assert_eq!(io.uploads.lock().unwrap()[0].2, recipient);
    }
    let home = file_home(false);
    let io = FakeFileIo { recipient: Some("verified@example.com".into()), ..Default::default() };
    fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    assert_eq!(io.uploads.lock().unwrap()[0].2, None);
}

#[tokio::test]
async fn upload_failure_notice() {
    let home = file_home(false);
    for link_failure in [false, true] {
        let io = FakeFileIo { fail_upload: !link_failure, fail_link: link_failure, ..Default::default() };
        fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
        assert_eq!(io.uploads.lock().unwrap().len(), 1);
        assert_eq!(io.messages.lock().unwrap().len(), 1);
        assert!(io.messages.lock().unwrap()[0].contains("未能完成"));
    }
}

#[tokio::test]
async fn setting_unreadable_notice() {
    let home = tempfile::tempdir().unwrap();
    let io = FakeFileIo::default();
    fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    for bad in ["[channels", "channels = 1", "[channels]\ngooglechat_file_delivery = 1",
        "[channels]\ngooglechat_file_delivery = \"anything\"",
        "[channels]\ngooglechat_file_share_with_requester = \"true\""] {
        std::fs::write(home.path().join("config.toml"), bad).unwrap();
        fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    }
    assert!(io.uploads.lock().unwrap().is_empty());
    assert!(io.messages.lock().unwrap().iter().all(|m| m.contains("設定無法讀取")));
}

fn audit_rows(home: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(home.join("tool_calls.jsonl")).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[tokio::test]
async fn gchat_audit_intent_failure_prevents_upload() {
    let home = file_home(false);
    std::fs::create_dir(home.path().join("tool_calls.jsonl")).unwrap();
    let io = FakeFileIo::default();
    fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    assert!(io.uploads.lock().unwrap().is_empty());
    assert!(io.messages.lock().unwrap()[0].contains("紀錄無法儲存"));
}

#[tokio::test]
async fn gchat_audit_outcomes_include_share_and_link_failures() {
    for (fail_upload, fail_share, fail_link) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
        let home = file_home(true);
        let io = FakeFileIo { fail_upload, fail_share, fail_link, audit_home: Some(home.path().into()),
            recipient: Some("verified@example.com".into()), ..Default::default() };
        fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
        let rows = audit_rows(home.path());
        assert_eq!(rows[0]["tool_name"], "googlechat_file_delivery_intent");
        assert_eq!(rows[1]["tool_name"], "googlechat_file_upload_outcome");
        for row in &rows {
            assert_eq!(row["agent_id"], "agent");
            assert_eq!(row["delivery_id"], rows[0]["delivery_id"]);
        }
        let outcome = rows.last().unwrap();
        assert_eq!(outcome["success"], !(fail_upload || fail_share || fail_link));
        if fail_upload {
            assert!(outcome["file_id"].is_null());
        } else {
            assert_eq!(outcome["file_id"], "file_1234567890");
        }
        assert_eq!(outcome["share_result"], if fail_upload { "not_attempted" }
            else if fail_share { "failed_or_unknown" } else { "added" });
        assert_eq!(outcome["link_post_result"], if fail_upload || fail_share { "not_attempted" }
            else if fail_link { "failed_or_unknown" } else { "posted" });
        assert_eq!(rows.len(), if fail_upload || fail_share { 2 } else { 3 });
        assert_eq!(io.uploads.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn gchat_audit_upload_outcome_failure_stops_link_post() {
    let home = file_home(false);
    let io = FakeFileIo { audit_home: Some(home.path().into()), break_audit_after_upload: true, ..Default::default() };
    fake_file_send(home.path(), &io, b"%PDF-1.7\n", "application/pdf").await;
    assert_eq!(io.uploads.lock().unwrap().len(), 1);
    let messages = io.messages.lock().unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("紀錄無法儲存"));
    assert!(!messages[0].contains("https://"));
}

#[tokio::test]
async fn gchat_unknown_delivery_agent_never_uploads() {
    let home = file_home(false);
    for agent in [None, Some("")] {
        let io = FakeFileIo::default();
        googlechat_files::deliver(home.path(), agent, "spaces/A", &io, b"%PDF-1.7\n", "r.pdf", "application/pdf", "", true).await.unwrap();
        assert!(io.uploads.lock().unwrap().is_empty());
        assert!(io.messages.lock().unwrap()[0].contains("無法確認"));
    }
    assert!(!home.path().join("tool_calls.jsonl").exists());
}

fn gchat_zip(parts: &[&str]) -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for part in parts {
        zip.start_file(*part, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"<root/>").unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn gchat_allowed_files() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    vec![
        ("pdf", "application/pdf", b"%PDF-1.7\n".to_vec()),
        ("png", "image/png", b"\x89PNG\r\n\x1a\n".to_vec()),
        ("jpg", "image/jpeg", vec![0xff, 0xd8, 0xff]),
        ("jpeg", "image/jpeg", vec![0xff, 0xd8, 0xff]),
        ("gif", "image/gif", b"GIF89a".to_vec()),
        ("webp", "image/webp", b"RIFF\x14\x00\x00\x00WEBPVP8 ".to_vec()),
        ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", gchat_zip(&["[Content_Types].xml", "word/document.xml"])),
        ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", gchat_zip(&["[Content_Types].xml", "xl/workbook.xml"])),
        ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation", gchat_zip(&["[Content_Types].xml", "ppt/presentation.xml"])),
        ("csv", "text/csv", "欄位,數字\n項目,1\n".as_bytes().to_vec()),
        ("txt", "text/plain", "報告\n".as_bytes().to_vec()),
        ("md", "text/markdown", "# 報告\n".as_bytes().to_vec()),
    ]
}

#[tokio::test]
async fn gchat_content_mismatch_notice_for_every_allowed_extension() {
    let home = file_home(false);
    // The optional office gate cannot disable this upload boundary.
    let mut config = std::fs::OpenOptions::new().append(true).open(home.path().join("config.toml")).unwrap();
    use std::io::Write;
    writeln!(config, "[office]\ndelivery_gate = false").unwrap();
    for (ext, mime, valid) in gchat_allowed_files() {
        let name = format!("report.{ext}");
        let io = FakeFileIo::default();
        googlechat_files::deliver(home.path(), Some("agent"), "spaces/A", &io, &valid, &name, mime, "", true).await.unwrap();
        assert_eq!(io.uploads.lock().unwrap().len(), 1, "{ext}");
        for bad in [&b"MZ\0binary"[..], &b"\xff\xfe"[..]] {
            let io = FakeFileIo::default();
            googlechat_files::deliver(home.path(), Some("agent"), "spaces/A", &io, bad, &name, mime, "", true).await.unwrap();
            assert!(io.uploads.lock().unwrap().is_empty(), "{ext}");
            assert!(io.messages.lock().unwrap()[0].contains("格式不符"), "{ext}");
        }
        let wrong_mime = if mime == "application/pdf" { "image/png" } else { "application/pdf" };
        assert!(!ChannelFileMime::parse(wrong_mime).unwrap().matches_content(&name, &valid), "{ext}: declared MIME mismatch");
        assert!(!ChannelFileMime::parse(mime).unwrap().matches_content("report.exe", &valid), "{ext}: extension mismatch");
    }
}

#[test]
fn gchat_ooxml_requires_expected_document_parts() {
    let families = [
        ("docx", "word/document.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        ("xlsx", "xl/workbook.xml", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        ("pptx", "ppt/presentation.xml", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
    ];
    for (ext, part, mime) in families {
        let mime = ChannelFileMime::parse(mime).unwrap();
        let name = format!("report.{ext}");
        for parts in [vec![part], vec!["[Content_Types].xml"], vec!["[Content_Types].xml", "unrelated.xml"]] {
            assert!(!mime.matches_content(&name, &gchat_zip(&parts)), "{ext}: {parts:?}");
        }
        for (_, other, _) in families {
            if other == part { continue; }
            assert!(!mime.matches_content(&name, &gchat_zip(&["[Content_Types].xml", other])));
            assert!(!mime.matches_content(&name, &gchat_zip(&["[Content_Types].xml", part, other])));
        }
        assert!(!mime.matches_content(&name, b"PK\x03\x04truncated"));
    }
}

#[test]
fn gchat_image_magic_and_text_binary_detection() {
    let gif = ChannelFileMime::parse("image/gif").unwrap();
    assert!(gif.matches_content("r.gif", b"GIF87a"));
    assert!(gif.matches_content("r.gif", b"GIF89a"));
    assert!(!gif.matches_content("r.gif", b"GIF90a"));
    let webp = ChannelFileMime::parse("image/webp").unwrap();
    for chunk in [b"VP8 ", b"VP8L", b"VP8X"] {
        let mut data = b"RIFF\x14\x00\x00\x00WEBP".to_vec();
        data.extend_from_slice(chunk);
        assert!(webp.matches_content("r.webp", &data));
    }
    assert!(!webp.matches_content("r.webp", b"RIFF\0\0\0\0WAVEfmt "));
    assert!(!webp.matches_content("r.webp", b"RIFF\0\0\0\0WEBP"));
    for (ext, mime) in [("txt", "text/plain"), ("csv", "text/csv"), ("md", "text/markdown")] {
        let mime = ChannelFileMime::parse(mime).unwrap();
        for data in [&b"\0"[..], &b"\xff"[..], &b"GIF89a"[..], &b"%PDF-1.7"[..]] {
            assert!(!mime.matches_content(&format!("r.{ext}"), data));
        }
    }
}

struct OfficeFileSender<'a> {
    home: &'a std::path::Path,
    io: &'a FakeFileIo,
}

#[async_trait]
impl ChannelSender for OfficeFileSender<'_> {
    fn channel_type(&self) -> &'static str { "googlechat" }
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        self.io.post(text).await
    }
    async fn send_photo(&self, _: &[u8], _: &str) -> Result<(), ChannelSendError> {
        unreachable!("office documents use the document delivery path")
    }
    async fn request_confirmation(&self, _: &str, _: Option<&[u8]>, _: u64) -> Result<bool, ChannelSendError> {
        Ok(false)
    }
    async fn send_document_with_archive(
        &self, data: &[u8], name: &str, mime: &str, archived: bool,
    ) -> Result<(), ChannelSendError> {
        googlechat_files::deliver(self.home, Some("agent"), "spaces/DM", self.io, data, name, mime, "", archived).await
    }
}

#[tokio::test]
async fn rm263_googlechat_sweep_never_posts_archives_or_uploads() {
    for (mode, malicious) in [("notice", false), ("drive_link", false), ("drive_link", true)] {
        let home = file_home(true);
        let agent = home.path().join("agents/agent");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(agent.join("report.docx"), gchat_zip(&["[Content_Types].xml", "word/document.xml"])).unwrap();
        let sweep = if malicious { "[office.undeclared_file_sweep]\ngooglechat = true\nline = true\n" } else { "" };
        std::fs::write(home.path().join("config.toml"), format!(
            "[channels]\ngooglechat_file_delivery = {mode:?}\ngooglechat_file_folder_id = \"folder_1234567890\"\ngooglechat_file_share_with_requester = true\n{sweep}",
        )).unwrap();

        let io = FakeFileIo { recipient: Some("fixture@example.test".into()), ..Default::default() };
        let sender = OfficeFileSender { home: home.path(), io: &io };
        assert!(!crate::office_docs::undeclared_sweep_enabled_for_channel(home.path(), "googlechat"));
        assert!(!crate::office_docs::undeclared_sweep_enabled_for_channel(home.path(), "line"));
        let reply = "\u{6587}\u{4ef6} report.docx";
        assert!(crate::office_docs::reply_mentions_document(reply));
        assert_eq!(crate::office_docs::process_deliverables(reply, &agent, home.path(), &sender).await, reply);
        assert_eq!(crate::office_docs::sweep_undeclared_deliverables_checked(
            &agent, home.path(), &sender, Some(&|| panic!("capability must be checked first")),
        ).await, 0);
        assert!(io.uploads.lock().unwrap().is_empty());
        assert!(io.messages.lock().unwrap().is_empty());
        assert!(!home.path().join("tool_calls.jsonl").exists());
        assert!(!agent.join("attachments").exists());
    }
}

#[tokio::test]
async fn rm263_googlechat_declared_notice_and_drive_upload() {
    let home = file_home(true);
    let agent = home.path().join("agents/agent");
    std::fs::create_dir_all(&agent).unwrap();
    let file = agent.join("report.docx");
    std::fs::write(&file, gchat_zip(&["[Content_Types].xml", "word/document.xml"])).unwrap();
    let io = FakeFileIo { recipient: Some("fixture@example.test".into()), ..Default::default() };
    let sender = OfficeFileSender { home: home.path(), io: &io };
    let declaration = format!("Done.\n{}{}", crate::office_docs::DELIVER_MARKER, file.display());
    assert_eq!(crate::office_docs::process_deliverables(&declaration, &agent, home.path(), &sender).await, "Done.");
    assert_eq!(io.uploads.lock().unwrap().len(), 1);
    assert!(io.messages.lock().unwrap()[0].contains("https://drive.google.com/"));
    assert_eq!(audit_rows(home.path())[0]["tool_name"], "googlechat_file_delivery_intent");

    let copy = [
        ("en", "Google Drive link delivery is not enabled", "web Files page"),
        ("zh-TW", "\u{672a}\u{555f}\u{7528}\u{96f2}\u{7aef}\u{786c}\u{789f}\u{9023}\u{7d50}\u{4ea4}\u{4ed8}", "\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}"),
        ("ja-JP", "\u{30c9}\u{30e9}\u{30a4}\u{30d6}\u{30ea}\u{30f3}\u{30af}\u{914d}\u{4fe1}", "Web \u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{753b}\u{9762}"),
    ];
    for (lang, reason, next) in copy {
        for settings in ["[channels]\ngooglechat_file_delivery = 'notice'\n", "[channels]\ngooglechat_file_delivery = 'drive_link'\n"] {
            std::fs::write(home.path().join("config.toml"), format!("[general]\ndefault_language = {lang:?}\n{settings}")).unwrap();
            assert_eq!(crate::office_docs::process_deliverables(&declaration, &agent, home.path(), &sender).await, "Done.");
            let messages = io.messages.lock().unwrap();
            let notice = messages.last().unwrap();
            assert!(notice.contains(reason) && notice.contains(next) && notice.contains("report.docx"), "{notice}");
            assert!(!notice.contains("\u{8acb}\u{5411}\u{7ba1}\u{7406}\u{54e1}\u{7d22}\u{53d6}"), "{notice}");
        }
    }
    assert_eq!(io.uploads.lock().unwrap().len(), 1);
    assert!(agent.join("attachments").is_dir());
}
