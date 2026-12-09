//! Company Google Drive folder changes, persisted before cursor advancement.
//! Administrative RPCs live outside this module. No personal/employee identity
//! fallback, recursive watching, Drive content downloads, or push subscriptions.
pub mod poll;
pub mod store;

use std::path::Path;
use serde::Deserialize;
use crate::google_workspace::{self, GoogleApiError, GoogleBackend};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveError { Auth, ConnectionChanged, Unavailable, InvalidResponse, NotFolder, Capacity }

impl DriveError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Auth => "需要重新連線並允許雲端硬碟讀取",
            Self::ConnectionChanged => "公司 Google 連線已變更，請重新建立監看",
            Self::Unavailable => "暫時無法讀取雲端硬碟，稍後重試",
            Self::InvalidResponse => "雲端硬碟回傳無效資料，未更新監看進度",
            Self::NotFolder => "指定的雲端硬碟項目不是可用的資料夾",
            Self::Capacity => "監看已達檔案紀錄上限，請重新建立監看",
        }
    }

    fn pauses(self) -> bool {
        matches!(self, Self::Auth | Self::ConnectionChanged | Self::NotFolder | Self::Capacity)
    }
}

impl From<GoogleApiError> for DriveError {
    fn from(error: GoogleApiError) -> Self {
        // Never persist or log provider bodies, URLs, tokens, or refresh errors.
        match error {
            GoogleApiError::Auth(_) | GoogleApiError::Unauthorized | GoogleApiError::Forbidden(_) => Self::Auth,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub trashed: bool,
    pub created_time: String,
    pub modified_time: String,
    #[serde(default)]
    pub web_view_link: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveChange {
    // Shared-drive membership changes need not identify a file.
    #[serde(default)]
    pub file_id: String,
    #[serde(default)]
    pub removed: bool,
    pub time: String,
    pub file: Option<DriveFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesPage {
    #[serde(default)]
    pub changes: Vec<DriveChange>,
    pub next_page_token: Option<String>,
    pub new_start_page_token: Option<String>,
}

#[async_trait::async_trait]
pub trait DriveApi: Send + Sync {
    async fn changes(&self, home: &Path, connection_id: &str, cursor: &str) -> Result<ChangesPage, DriveError>;
}

pub struct CompanyDrive;

impl CompanyDrive {
    async fn connect(home: &Path) -> Result<(String, String), DriveError> {
        if !google_workspace::integration_enabled(home) { return Err(DriveError::Auth); }
        let backend = google_workspace::selected_path(home).map_err(|_| DriveError::Auth)?;
        let GoogleBackend::Direct(token) = google_workspace::resolve_backend_for_tool(home, "drive_search")
            .await.map_err(|_| DriveError::Auth)? else { return Err(DriveError::Auth); };
        // A stable Drive permission id pins the account across token refreshes.
        // In particular a reconnect must never silently reuse another user's cursor.
        let about = google_workspace::api_get(&token, "https://www.googleapis.com/drive/v3/about?fields=user(permissionId)").await?;
        let id = about.get("user").and_then(|u| u.get("permissionId")).and_then(|v| v.as_str())
            .filter(|id| store::valid_id(id)).ok_or(DriveError::InvalidResponse)?;
        if google_workspace::selected_path(home).map_err(|_| DriveError::Auth)? != backend {
            return Err(DriveError::ConnectionChanged);
        }
        Ok((token, format!("company:{backend}:{id}")))
    }

    /// P13's Admin-only add path calls this before `store::insert`. Capture the
    /// time before the start token request so newly created files cannot fall
    /// between the timestamp and the cursor. This does not write the store.
    pub async fn prepare_watch(home: &Path, folder_id: &str, created_by: &str) -> Result<store::DriveWatch, DriveError> {
        if !store::valid_id(folder_id) { return Err(DriveError::NotFolder); }
        let (token, connection_id) = Self::connect(home).await?;
        let url = format!("https://www.googleapis.com/drive/v3/files/{folder_id}?fields=id,mimeType,trashed&supportsAllDrives=true");
        let folder = google_workspace::api_get(&token, &url).await?;
        if folder.get("id").and_then(|v| v.as_str()) != Some(folder_id)
            || folder.get("mimeType").and_then(|v| v.as_str()) != Some("application/vnd.google-apps.folder")
            || folder.get("trashed").and_then(|v| v.as_bool()) != Some(false) {
            return Err(DriveError::NotFolder);
        }
        let created_at = chrono::Utc::now().to_rfc3339();
        let start = google_workspace::api_get(&token,
            "https://www.googleapis.com/drive/v3/changes/startPageToken?supportsAllDrives=true").await?;
        let cursor = start.get("startPageToken").and_then(|v| v.as_str())
            .filter(|s| store::valid_cursor(s)).ok_or(DriveError::InvalidResponse)?;
        let watch = store::DriveWatch::new(folder_id.into(), created_by.into(), connection_id, cursor.into(), created_at);
        watch.validate().map_err(|_| DriveError::InvalidResponse)?;
        Ok(watch)
    }
}

#[async_trait::async_trait]
impl DriveApi for CompanyDrive {
    async fn changes(&self, home: &Path, connection_id: &str, cursor: &str) -> Result<ChangesPage, DriveError> {
        if !store::valid_cursor(cursor) { return Err(DriveError::InvalidResponse); }
        let (token, actual) = Self::connect(home).await?;
        if actual != connection_id { return Err(DriveError::ConnectionChanged); }
        // All request origins/paths are constants; opaque tokens are URL query
        // values, never path segments or URLs. Existing transport forbids redirects.
        let mut url = reqwest::Url::parse("https://www.googleapis.com/drive/v3/changes")
            .map_err(|_| DriveError::InvalidResponse)?;
        url.query_pairs_mut()
            .append_pair("pageToken", cursor)
            .append_pair("pageSize", "100")
            .append_pair("includeItemsFromAllDrives", "true")
            .append_pair("supportsAllDrives", "true")
            .append_pair("fields", "newStartPageToken,nextPageToken,changes(fileId,removed,time,file(id,name,mimeType,parents,trashed,createdTime,modifiedTime,webViewLink))");
        let value = google_workspace::api_get(&token, url.as_str()).await?;
        serde_json::from_value(value).map_err(|_| DriveError::InvalidResponse)
    }
}

/// The raw matching value is bounded and has no control characters. The
/// prompt-bound copy additionally passes through perception/input_guard.
pub fn clean_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(200).collect();
    duduclaw_core::truncate_chars(&clean, 200).to_string()
}

#[cfg(test)]
mod tests;
