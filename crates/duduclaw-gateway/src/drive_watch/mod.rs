//! Company Google Drive folder changes, persisted before cursor advancement.
//! Administrative RPCs live outside this module. No personal/employee identity
//! fallback, recursive watching, Drive content downloads, or push subscriptions.
pub(crate) mod auth;
pub mod poll;
pub mod store;

use std::path::Path;
use serde::Deserialize;
use crate::google_workspace::{self, GoogleApiError, GoogleAuthError, GoogleBackend};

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
            GoogleApiError::Auth(error) => error.into(),
            GoogleApiError::Unauthorized | GoogleApiError::Forbidden(_) => Self::Auth,
            _ => Self::Unavailable,
        }
    }
}

impl From<GoogleAuthError> for DriveError {
    fn from(error: GoogleAuthError) -> Self {
        if error.needs_reconnect() { Self::Auth } else { Self::Unavailable }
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
    async fn changes(&self, home: &Path, connection_id: &str, cursor: &str, drive_id: Option<&str>) -> Result<ChangesPage, DriveError>;
}

pub struct CompanyDrive;

impl CompanyDrive {
    pub(crate) async fn check_connection(home: &Path) -> Result<(), DriveError> {
        Self::connect(home).await.map(|_| ())
    }

    async fn connect(home: &Path) -> Result<(String, String), DriveError> {
        // Keep temporary config I/O errors distinct from a disabled/missing
        // integration; neither case may fall through to a different identity.
        let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound { DriveError::Auth } else { DriveError::Unavailable }
        })?;
        let config: toml::Table = raw.parse().map_err(|_| DriveError::Auth)?;
        if config.get("integrations").and_then(|v| v.as_table())
            .and_then(|t| t.get("google_workspace")).and_then(|v| v.as_bool()) != Some(true) {
            return Err(DriveError::Auth);
        }
        let backend = google_workspace::selected_path(home).map_err(DriveError::from)?;
        let GoogleBackend::Direct(token) = google_workspace::resolve_backend_for_tool(home, "drive_search")
            .await.map_err(DriveError::from)? else { return Err(DriveError::Auth); };
        // A stable Drive permission id pins the account across token refreshes.
        // In particular a reconnect must never silently reuse another user's cursor.
        let about = google_workspace::api_get(&token, "https://www.googleapis.com/drive/v3/about?fields=user(permissionId)").await?;
        let id = about.get("user").and_then(|u| u.get("permissionId")).and_then(|v| v.as_str())
            .filter(|id| store::valid_id(id)).ok_or(DriveError::InvalidResponse)?;
        if google_workspace::selected_path(home).map_err(DriveError::from)? != backend {
            return Err(DriveError::ConnectionChanged);
        }
        Ok((token, format!("company:{backend}:{id}")))
    }

    async fn folder(token: &str, folder_id: &str) -> Result<(String, Option<String>), DriveError> {
        let url = format!("https://www.googleapis.com/drive/v3/files/{folder_id}?fields=id,name,mimeType,trashed,driveId&supportsAllDrives=true");
        let folder = google_workspace::api_get(token, &url).await?;
        checked_folder(&folder, folder_id)
    }

    pub(crate) async fn verify_watch(home: &Path, watch: &store::DriveWatch) -> Result<(), DriveError> {
        let (token, connection_id) = Self::connect(home).await?;
        if connection_id != watch.connection_id { return Err(DriveError::ConnectionChanged); }
        let (_, drive_id) = Self::folder(&token, &watch.folder_id).await?;
        if drive_id != watch.drive_id { return Err(DriveError::ConnectionChanged); }
        Ok(())
    }

    /// P13's Admin-only add path calls this before `store::insert`. Capture the
    /// time before the start token request so newly created files cannot fall
    /// between the timestamp and the cursor. This does not write the store.
    pub(crate) async fn prepare_watch(home: &Path, folder_id: &str, created_by: &str) -> Result<store::DriveWatch, DriveError> {
        if !store::valid_id(folder_id) { return Err(DriveError::NotFolder); }
        let (token, connection_id) = Self::connect(home).await?;
        let (folder_name, drive_id) = Self::folder(&token, folder_id).await?;
        let created_at = chrono::Utc::now().to_rfc3339();
        let start = google_workspace::api_get(&token, changes_url(None, drive_id.as_deref())?.as_str()).await?;
        let cursor = start.get("startPageToken").and_then(|v| v.as_str())
            .filter(|s| store::valid_cursor(s)).ok_or(DriveError::InvalidResponse)?;
        let mut watch = store::DriveWatch::new(folder_id.into(), created_by.into(), connection_id, cursor.into(), created_at);
        watch.drive_id = drive_id;
        watch.folder_name = folder_name;
        // Capture the cursor BEFORE the bounded baseline so changes during
        // enumeration are replayed. The initial replay also retains unknown
        // tombstones: enumeration can miss a member deleted before its page.
        watch.members = Self::members(&token, folder_id, watch.drive_id.as_deref()).await?;
        watch.validate().map_err(|_| DriveError::InvalidResponse)?;
        Ok(watch)
    }
}

/// Shared metadata gate for creation and resume; missing fields fail closed.
pub(crate) fn checked_folder(folder: &serde_json::Value, folder_id: &str) -> Result<(String, Option<String>), DriveError> {
    if !store::valid_id(folder_id)
        || folder.get("id").and_then(|v| v.as_str()) != Some(folder_id)
        || folder.get("mimeType").and_then(|v| v.as_str()) != Some("application/vnd.google-apps.folder")
        || folder.get("trashed").and_then(|v| v.as_bool()) != Some(false) {
        return Err(DriveError::NotFolder);
    }
    let name = folder.get("name").and_then(|v| v.as_str()).ok_or(DriveError::InvalidResponse)?;
    let drive_id = match folder.get("driveId") {
        None => None,
        Some(value) => Some(value.as_str().filter(|s| store::valid_id(s))
            .ok_or(DriveError::InvalidResponse)?.to_owned()),
    };
    Ok((clean_name(name), drive_id))
}

#[async_trait::async_trait]
impl DriveApi for CompanyDrive {
    async fn changes(&self, home: &Path, connection_id: &str, cursor: &str, drive_id: Option<&str>) -> Result<ChangesPage, DriveError> {
        if !store::valid_cursor(cursor) { return Err(DriveError::InvalidResponse); }
        let (token, actual) = Self::connect(home).await?;
        if actual != connection_id { return Err(DriveError::ConnectionChanged); }
        // All request origins/paths are constants; opaque tokens are URL query
        // values, never path segments or URLs. Existing transport forbids redirects.
        let url = changes_url(Some(cursor), drive_id)?;
        let value = google_workspace::api_get(&token, url.as_str()).await?;
        serde_json::from_value(value).map_err(|_| DriveError::InvalidResponse)
    }
}

fn changes_url(cursor: Option<&str>, drive_id: Option<&str>) -> Result<reqwest::Url, DriveError> {
    let endpoint = if cursor.is_some() { "https://www.googleapis.com/drive/v3/changes" }
        else { "https://www.googleapis.com/drive/v3/changes/startPageToken" };
    let mut url = reqwest::Url::parse(endpoint).map_err(|_| DriveError::InvalidResponse)?;
    url.query_pairs_mut().append_pair("supportsAllDrives", "true");
    if let Some(id) = drive_id {
        if !store::valid_id(id) { return Err(DriveError::InvalidResponse); }
        url.query_pairs_mut().append_pair("driveId", id);
    }
    // getStartPageToken accepts driveId/supportsAllDrives, but not
    // includeItemsFromAllDrives (that parameter belongs to changes.list).
    if let Some(cursor) = cursor {
        if !store::valid_cursor(cursor) { return Err(DriveError::InvalidResponse); }
        url.query_pairs_mut().append_pair("pageToken", cursor).append_pair("pageSize", "100")
            .append_pair("includeItemsFromAllDrives", "true").append_pair("includeRemoved", "true")
            .append_pair("fields", "newStartPageToken,nextPageToken,changes(fileId,removed,time,file(id,name,mimeType,parents,trashed,createdTime,modifiedTime,webViewLink))");
    }
    Ok(url)
}

impl CompanyDrive {
    async fn members(token: &str, folder: &str, drive_id: Option<&str>) -> Result<std::collections::BTreeMap<String, store::Member>, DriveError> {
        Self::members_with(folder, drive_id, |url| async move {
            google_workspace::api_get(token, url.as_str()).await.map_err(DriveError::from)
        }).await
    }

    async fn members_with<F, Fut>(folder: &str, drive_id: Option<&str>, mut get: F)
        -> Result<std::collections::BTreeMap<String, store::Member>, DriveError>
    where F: FnMut(reqwest::Url) -> Fut,
        Fut: std::future::Future<Output = Result<serde_json::Value, DriveError>>,
    {
        let mut members = std::collections::BTreeMap::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::BTreeSet::new();
        // Empty/short pages are legal; cap work independently of member count.
        for _ in 0..100 {
            let mut url = reqwest::Url::parse("https://www.googleapis.com/drive/v3/files")
                .map_err(|_| DriveError::InvalidResponse)?;
            url.query_pairs_mut().append_pair("q", &format!("'{folder}' in parents and trashed = false"))
                .append_pair("pageSize", "1000").append_pair("supportsAllDrives", "true")
                .append_pair("includeItemsFromAllDrives", "true")
                .append_pair("fields", "nextPageToken,incompleteSearch,files(id,name,mimeType,parents,trashed,createdTime,modifiedTime)");
            if let Some(id) = drive_id { url.query_pairs_mut().append_pair("corpora", "drive").append_pair("driveId", id); }
            if let Some(cursor) = &cursor { url.query_pairs_mut().append_pair("pageToken", cursor); }
            let page = get(url).await?;
            if page.get("incompleteSearch").and_then(|v| v.as_bool()) == Some(true) { return Err(DriveError::Unavailable); }
            let files = page.get("files").and_then(|v| v.as_array()).ok_or(DriveError::InvalidResponse)?;
            if files.len() > 1000 { return Err(DriveError::InvalidResponse); }
            for file in files {
                let file: DriveFile = serde_json::from_value(file.clone()).map_err(|_| DriveError::InvalidResponse)?;
                if file.trashed || !file.parents.iter().any(|p| p == folder) { return Err(DriveError::InvalidResponse); }
                let metadata = store::Member::from_file(&file)?;
                members.insert(file.id, metadata);
                if members.len() > store::MAX_NEW_FILES { return Err(DriveError::Capacity); }
            }
            match page.get("nextPageToken") {
                None => return Ok(members),
                Some(value) => {
                    let next = value.as_str().filter(|s| store::valid_cursor(s)).ok_or(DriveError::InvalidResponse)?;
                    if !seen.insert(next.to_owned()) { return Err(DriveError::InvalidResponse); }
                    cursor = Some(next.to_owned());
                }
            }
        }
        Err(DriveError::Capacity)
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
