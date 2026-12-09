
use super::googlechat_files::{FileIo, Uploaded, FileSettings};
use crate::google_identity::drive_write::transport::{ChannelFileMime, GoogleId};

#[derive(Default)]
struct FakeFileIo {
    uploads: std::sync::Mutex<Vec<(String, String, Option<String>, usize)>>,
    messages: std::sync::Mutex<Vec<String>>,
    recipient: Option<String>,
    fail_upload: bool,
    fail_link: bool,
}

#[async_trait]
impl FileIo for FakeFileIo {
    fn recipient(&self) -> Result<Option<String>, ()> { Ok(self.recipient.clone()) }
    async fn upload(&self, folder: &GoogleId, name: &str, data: &[u8], _mime: ChannelFileMime,
        recipient: Option<&str>, _settings: &FileSettings) -> Result<Uploaded, ()> {
        self.uploads.lock().unwrap().push((folder.as_str().into(), name.into(), recipient.map(str::to_owned), data.len()));
        if self.fail_upload { return Err(()); }
        Ok(Uploaded { id: "file_1234567890".into(), link: "https://drive.google.com/file/d/file_1234567890/view".into() })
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
        "/private/報告.pdf", mime, "").await.unwrap();
}

#[tokio::test]
async fn gchat_drive_link_uploads_and_posts() {
    let home = file_home(false);
    let io = FakeFileIo::default();
    fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
    assert_eq!(io.uploads.lock().unwrap()[0], ("folder_1234567890".into(), "報告.pdf".into(), None, 3));
    assert!(io.messages.lock().unwrap()[0].contains("AI 產出的檔案：報告.pdf"));
    assert!(io.messages.lock().unwrap()[0].contains("https://drive.google.com/"));
    let caps = crate::channel_capabilities::capabilities("googlechat").unwrap();
    for cap in [crate::channel_capabilities::Capability::FileUpload, crate::channel_capabilities::Capability::PhotoUpload] {
        assert_eq!(caps.delivery_status(home.path(), cap), "degraded_link");
    }
    // Settings are read for EVERY send, including disabling a previously enabled mode.
    std::fs::write(home.path().join("config.toml"), "[channels]\ngooglechat_file_delivery = \"notice\"\n").unwrap();
    fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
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
        fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
        assert_eq!(io.uploads.lock().unwrap()[0].2, recipient);
    }
    let home = file_home(false);
    let io = FakeFileIo { recipient: Some("verified@example.com".into()), ..Default::default() };
    fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
    assert_eq!(io.uploads.lock().unwrap()[0].2, None);
}

#[tokio::test]
async fn upload_failure_notice() {
    let home = file_home(false);
    for link_failure in [false, true] {
        let io = FakeFileIo { fail_upload: !link_failure, fail_link: link_failure, ..Default::default() };
        fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
        assert_eq!(io.uploads.lock().unwrap().len(), 1);
        assert_eq!(io.messages.lock().unwrap().len(), 1);
        assert!(io.messages.lock().unwrap()[0].contains("未能完成"));
    }
}

#[tokio::test]
async fn setting_unreadable_notice() {
    let home = tempfile::tempdir().unwrap();
    let io = FakeFileIo::default();
    fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
    for bad in ["[channels", "channels = 1", "[channels]\ngooglechat_file_delivery = 1",
        "[channels]\ngooglechat_file_delivery = \"anything\"",
        "[channels]\ngooglechat_file_share_with_requester = \"true\""] {
        std::fs::write(home.path().join("config.toml"), bad).unwrap();
        fake_file_send(home.path(), &io, b"pdf", "application/pdf").await;
    }
    assert!(io.uploads.lock().unwrap().is_empty());
    assert!(io.messages.lock().unwrap().iter().all(|m| m.contains("設定無法讀取")));
}
