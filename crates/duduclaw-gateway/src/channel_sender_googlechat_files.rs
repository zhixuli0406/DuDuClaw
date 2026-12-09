//! Per-send Google Chat file policy and delivery, with instance-local test fakes.
use std::path::Path;
use async_trait::async_trait;
use super::{ChannelSendError, GoogleChatSender, delivery_filename};
use crate::google_identity::drive_write::{channel_upload, transport::{ChannelFileMime, GoogleId, CHANNEL_FILE_LIMIT}};
pub(super) use channel_upload::Uploaded;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FileSettings {
    delivery: String,
    folder: String,
    share: bool,
}
impl FileSettings {
    pub(crate) fn read(home: &Path) -> Result<Self, ()> {
        let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| ())?;
        let root = raw.parse::<toml::Value>().map_err(|_| ())?;
        let channels = match root.get("channels") {
            None => None,
            Some(value) => Some(value.as_table().ok_or(())?),
        };
        let get = |key: &str| channels.and_then(|table| table.get(key));
        let string = |key, default: &str| -> Result<String, ()> {
            match get(key) { None => Ok(default.into()), Some(v) => v.as_str().map(str::to_owned).ok_or(()) }
        };
        let delivery = string("googlechat_file_delivery", "notice")?;
        if !matches!(delivery.as_str(), "notice" | "drive_link") { return Err(()); }
        let folder = string("googlechat_file_folder_id", "")?;
        if !folder.is_empty() && GoogleId::new(folder.clone()).is_err() { return Err(()); }
        let share = match get("googlechat_file_share_with_requester") {
            None => false, Some(value) => value.as_bool().ok_or(())?,
        };
        Ok(Self { delivery, folder, share })
    }
    pub(crate) fn drive_link(&self) -> bool { self.delivery == "drive_link" && !self.folder.is_empty() }
}

#[async_trait]
pub(super) trait FileIo: Send + Sync {
    fn recipient(&self) -> Result<Option<String>, ()>;
    async fn upload(&self, folder: &GoogleId, name: &str, data: &[u8], mime: ChannelFileMime,
        recipient: Option<&str>, settings: &FileSettings) -> Result<Uploaded, ()>;
    async fn post(&self, text: &str) -> Result<(), ChannelSendError>;
}

struct LiveFileIo<'a> {
    sender: &'a GoogleChatSender,
    target: crate::googlechat::PreparedNoticeText,
}

/// The app, space and requesting principal must all match an authenticated DM
/// proof. A member's login email or a model-provided address is not sufficient.
pub(super) fn verified_member(
    db: &duduclaw_auth::UserDb, account: &str, space: &str, principal: &str,
) -> Result<Option<String>, ()> {
    if principal.is_empty() { return Ok(None); }
    let Some(uid) = db.find_verified_user_id_by_channel("googlechat", principal).map_err(|_| ())? else { return Ok(None); };
    if !db.matches_googlechat_dm(&uid, account, space, principal).map_err(|_| ())? {
        return Ok(None);
    }
    if !db.get_user(&uid).map_err(|_| ())?.is_some_and(|u| u.status == duduclaw_auth::UserStatus::Active) {
        return Ok(None);
    }
    Ok(Some(uid))
}

#[async_trait]
impl FileIo for LiveFileIo<'_> {
    fn recipient(&self) -> Result<Option<String>, ()> {
        let Some(db) = crate::decision_notify::open_user_db_read_only(&self.sender.home_dir).map_err(|_| ())? else { return Ok(None); };
        let Some(uid) = verified_member(&db, self.target.account_email(), &self.sender.space, &self.sender.user_id)? else { return Ok(None); };
        let state = crate::person_credentials::authority_state(&self.sender.home_dir, &uid).map_err(|_| ())?;
        let Some(metadata) = state.metadata else { return Ok(None); };
        if metadata.status != crate::person_credentials::Status::Connected || metadata.google_sub.is_empty()
            || metadata.owner_kind != "user" || metadata.owner_id != uid || metadata.provider != "google" {
            return Ok(None);
        }
        crate::google_identity::drive_write::transport::ReaderEmail::new(&metadata.account_email).map_err(|_| ())?;
        Ok(Some(metadata.account_email))
    }
    async fn upload(&self, folder: &GoogleId, name: &str, data: &[u8], mime: ChannelFileMime,
        recipient: Option<&str>, settings: &FileSettings) -> Result<Uploaded, ()> {
        if !self.target.file_app_unchanged().await { return Err(()); }
        channel_upload::upload(&self.sender.home_dir, folder, name, data, mime, recipient, || {
            if FileSettings::read(&self.sender.home_dir)? != *settings { return Err(()); }
            if settings.share && self.recipient()?.as_deref() != recipient { return Err(()); }
            Ok(())
        }).await
    }
    async fn post(&self, text: &str) -> Result<(), ChannelSendError> {
        self.target.send_file_text(self.sender.thread.as_deref(), text).await
            .map_err(|e| ChannelSendError(e.user_message(&self.sender.home_dir)))
    }
}

pub(super) async fn send(sender: &GoogleChatSender, data: &[u8], name: &str, mime: &str, caption: &str) -> Result<(), ChannelSendError> {
    let target = match &sender.file_creds {
        Some(creds) => crate::googlechat::PreparedNoticeText::from_file_turn(&sender.home_dir, &sender.space, creds.clone()),
        None => crate::googlechat::PreparedNoticeText::prepare_file(&sender.home_dir, sender.agent.as_deref(), &sender.space).await,
    }.map_err(|e| ChannelSendError(e.user_message(&sender.home_dir)))?;
    let io = LiveFileIo { sender, target };
    deliver(&sender.home_dir, sender.agent.as_deref(), &sender.space, &io, data, name, mime, caption).await
}

pub(super) async fn deliver(
    home: &Path, agent: Option<&str>, space: &str, io: &dyn FileIo,
    data: &[u8], filename: &str, mime: &str, caption: &str,
) -> Result<(), ChannelSendError> {
    // Never include host paths, markup controls or unbounded filenames in notices.
    let name: String = delivery_filename(filename).chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '`')).take(200).collect();
    let result = async {
        let settings = FileSettings::read(home).map_err(|_| "送檔設定無法讀取或格式錯誤，已停止上傳，請管理員檢查設定。")?;
        if !settings.drive_link() { return Err("尚未啟用雲端硬碟連結，或未指定資料夾。請向管理員索取檔案，或改用可傳檔的通道。"); }
        let mime = ChannelFileMime::parse(mime).ok_or("不支援此檔案類型，檔案未上傳。請改用支援的格式。")?;
        if data.len() > CHANNEL_FILE_LIMIT { return Err("檔案超過 25 MB，未上傳。請縮小檔案或改用其他傳檔方式。"); }
        let recipient = if settings.share { io.recipient().map_err(|_| "無法確認私訊對象身分，已停止上傳，請管理員檢查綁定。")? } else { None };
        let folder = GoogleId::new(settings.folder.clone()).map_err(|_| "送檔設定無法讀取或格式錯誤，已停止上傳。")?;
        let uploaded = io.upload(&folder, &name, data, mime, recipient.as_deref(), &settings).await
            .map_err(|_| "雲端硬碟上傳或分享未能完成；檔案可能已建立，請管理員檢查資料夾。本次不會重新上傳。")?;
        let text = format!("AI 產出的檔案：{name}\n{}", uploaded.link);
        let text = if caption.is_empty() { text } else { format!("{caption}\n{text}") };
        io.post(&text).await.map_err(|_| "檔案已上傳，但連結傳送未能完成，請管理員檢查資料夾。本次不會重新上傳。")?;
        use sha2::{Digest, Sha256};
        duduclaw_security::audit::append_tool_call_with_extras(home, agent.unwrap_or("shared"),
            "googlechat_file_delivered", "Google Chat Drive link delivered", true, &[
                ("space_sha256", serde_json::json!(format!("{:x}", Sha256::digest(space.as_bytes())))),
                ("file_id", serde_json::json!(uploaded.id)), ("bytes", serde_json::json!(data.len())),
                ("mime", serde_json::json!(mime.as_str())), ("permission_added", serde_json::json!(recipient.is_some())),
            ]);
        Ok::<_, &str>(())
    }.await;
    match result {
        Ok(()) => Ok(()),
        Err(reason) => {
            let notice = format!("📎 已產生檔案「{name}」。{reason}");
            io.post(&if caption.is_empty() { notice } else { format!("{caption}\n{notice}") }).await
        }
    }
}
