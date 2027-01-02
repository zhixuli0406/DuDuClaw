//! Per-send Google Chat file policy and delivery, with instance-local test fakes.
use std::path::Path;
use async_trait::async_trait;
use super::{ChannelSendError, GoogleChatSender, DeliveryNotice, delivery_filename, delivery_notice};
use crate::google_identity::drive_write::{channel_upload, transport::{ChannelFileMime, GoogleId, CHANNEL_FILE_LIMIT}};
pub(super) use channel_upload::{Uploaded, UploadFailure};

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
        recipient: Option<&str>, settings: &FileSettings) -> Result<Uploaded, UploadFailure>;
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
        recipient: Option<&str>, settings: &FileSettings) -> Result<Uploaded, UploadFailure> {
        if !self.target.file_app_unchanged().await { return Err(().into()); }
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

pub(super) async fn send(sender: &GoogleChatSender, data: &[u8], name: &str, mime: &str, caption: &str, archived: bool) -> Result<(), ChannelSendError> {
    let target = match &sender.file_creds {
        Some(creds) => crate::googlechat::PreparedNoticeText::from_file_turn(&sender.home_dir, &sender.space, creds.clone()),
        None => crate::googlechat::PreparedNoticeText::prepare_file(&sender.home_dir, sender.agent.as_deref(), &sender.space).await,
    }.map_err(|e| ChannelSendError(e.user_message(&sender.home_dir)))?;
    let io = LiveFileIo { sender, target };
    deliver(&sender.home_dir, sender.delivery_agent.as_deref(), &sender.space, &io, data, name, mime, caption, archived).await
}

pub(super) async fn deliver(
    home: &Path, agent: Option<&str>, space: &str, io: &dyn FileIo,
    data: &[u8], filename: &str, mime: &str, caption: &str, archived: bool,
) -> Result<(), ChannelSendError> {
    let name = delivery_filename(filename);
    let settings = FileSettings::read(home);
    const INVALID_SETTINGS: &str = "\u{9001}\u{6a94}\u{8a2d}\u{5b9a}\u{7121}\u{6cd5}\u{8b80}\u{53d6}\u{6216}\u{683c}\u{5f0f}\u{932f}\u{8aa4}\u{ff0c}\u{5df2}\u{505c}\u{6b62}\u{4e0a}\u{50b3}\u{ff0c}\u{8acb}\u{7ba1}\u{7406}\u{54e1}\u{6aa2}\u{67e5}\u{8a2d}\u{5b9a}\u{3002}";
    if settings.as_ref().is_ok_and(|settings| !settings.drive_link()) {
        let kind = if archived { DeliveryNotice::DriveDisabled } else { DeliveryNotice::Failed { archived } };
        let notice = delivery_notice(Some(home), &name, kind);
        return io.post(&if caption.is_empty() { notice } else { format!("{caption}\n{notice}") }).await;
    }
    let result = async {
        let settings = settings.map_err(|_| INVALID_SETTINGS)?;
        let mime = ChannelFileMime::parse(mime).ok_or("不支援此檔案類型，檔案未上傳。請改用支援的格式。")?;
        if data.len() > CHANNEL_FILE_LIMIT { return Err("檔案超過 25 MB，未上傳。請縮小檔案或改用其他傳檔方式。"); }
        if !mime.matches_content(&name, data) { return Err("檔案內容與副檔名或格式不符，已停止上傳。請重新產生檔案。"); }
        let agent = agent.filter(|id| !id.is_empty()).ok_or("無法確認產生檔案的 AI 員工，已停止上傳。請重新指定員工後再試一次。")?;
        let recipient = if settings.share { io.recipient().map_err(|_| "無法確認私訊對象身分，已停止上傳，請管理員檢查綁定。")? } else { None };
        let folder = GoogleId::new(settings.folder.clone()).map_err(|_| "送檔設定無法讀取或格式錯誤，已停止上傳。")?;
        use sha2::{Digest, Sha256};
        let extras = vec![
            ("delivery_id", serde_json::json!(uuid::Uuid::new_v4().to_string())),
            ("space_sha256", serde_json::json!(format!("{:x}", Sha256::digest(space.as_bytes())))),
            ("bytes", serde_json::json!(data.len())), ("mime", serde_json::json!(mime.as_str())),
            ("share_requested", serde_json::json!(recipient.is_some())),
        ];
        const AUDIT_FAILURE: &str = "送檔紀錄無法儲存，已停止後續傳送。請管理員檢查紀錄與雲端硬碟資料夾，本次不會重新上傳。";
        let audit = |tool: &str, file_id: Option<&str>, share_result: &str, link_post_result: &str, success: bool| {
            let mut fields = extras.clone();
            fields.extend([
                ("file_id", serde_json::json!(file_id)),
                ("share_result", serde_json::json!(share_result)),
                ("permission_added", serde_json::json!(share_result == "added")),
                ("link_post_result", serde_json::json!(link_post_result)),
            ]);
            duduclaw_security::audit::try_append_tool_call_with_extras(
                home, agent, tool, "Google Chat Drive file delivery", success, &fields,
            ).map_err(|_| AUDIT_FAILURE)
        };
        // The durable intent is mandatory and precedes every external upload.
        audit("googlechat_file_delivery_intent", None, "not_attempted", "not_attempted", true)?;
        let uploaded = match io.upload(&folder, &name, data, mime, recipient.as_deref(), &settings).await {
            Ok(uploaded) => uploaded,
            Err(failure) => {
                audit("googlechat_file_upload_outcome", failure.file_id.as_deref(), failure.share_result, "not_attempted", false)?;
                return Err("雲端硬碟上傳或分享未能完成；檔案可能已建立，請管理員檢查資料夾。本次不會重新上傳。");
            }
        };
        // Persist the known file id/share result before attempting the link.
        audit("googlechat_file_upload_outcome", Some(&uploaded.id), uploaded.share_result, "not_attempted", true)?;
        let text = format!("AI 產出的檔案：{name}\n{}", uploaded.link);
        let text = if caption.is_empty() { text } else { format!("{caption}\n{text}") };
        let posted = io.post(&text).await;
        audit("googlechat_file_delivered", Some(&uploaded.id), uploaded.share_result,
            if posted.is_ok() { "posted" } else { "failed_or_unknown" }, posted.is_ok())?;
        posted.map_err(|_| "檔案已上傳，但連結傳送未能完成，請管理員檢查資料夾。本次不會重新上傳。")?;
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
