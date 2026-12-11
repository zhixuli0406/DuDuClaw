//! Company-owned channel uploads. This does not widen the AI write tool policy.
use std::path::Path;
use super::{credential, transport::*};

#[derive(Debug)]
pub(crate) struct Uploaded {
    pub id: String,
    pub link: String,
    pub share_result: &'static str,
}

/// Preserve known external effects even when sharing or response validation fails.
#[derive(Debug)]
pub(crate) struct UploadFailure {
    pub file_id: Option<String>,
    pub share_result: &'static str,
}
impl From<()> for UploadFailure {
    fn from(_: ()) -> Self { Self { file_id: None, share_result: "not_attempted" } }
}

fn home_route(home: &Path) -> Result<credential::IdentityRoute, ()> {
    if crate::runtime_readiness::is_protected_linux() { return Err(()); }
    match crate::google_workspace::selected_path(home).map_err(|_| ())?.as_str() {
        "service_account" => Ok(credential::IdentityRoute::HomeServiceAccount),
        "oauth" => Ok(credential::IdentityRoute::HomeOAuth),
        _ => Err(()),
    }
}

pub(crate) async fn upload(
    home: &Path, folder: &GoogleId, name: &str, data: &[u8], mime: ChannelFileMime,
    recipient: Option<&str>, revalidate: impl Fn() -> Result<(), ()>,
) -> Result<Uploaded, UploadFailure> {
    if data.len() > CHANNEL_FILE_LIMIT || !mime.matches_content(name, data) { return Err(().into()); }
    let reader = recipient.map(ReaderEmail::new).transpose().map_err(|_| ())?;
    let route = home_route(home)?;
    let token = credential::write_token(home, &route).await.map_err(|_| ())?;
    let coordinator = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home);
    let _lease = coordinator.shared().await.map_err(|_| ())?;
    if home_route(home)? != route { return Err(().into()); }
    if matches!(route, credential::IdentityRoute::HomeOAuth) {
        credential::validate_oauth_token(home, &route, &token.meta).map_err(|_| ())?;
    } else if crate::google_identity::home_subject(home).as_deref() != Some(token.meta.account_email.as_str()) {
        return Err(().into());
    }
    revalidate()?;
    let mut transport = WriteTransport::new(token.bearer).map_err(|_| ())?;
    // Validate the actual destination, including shared-drive folder capability.
    let metadata = response(transport.send(&WriteCall::DriveGetMetadata {
        file_id: folder.clone(), fields: MetadataFields::Scope,
    }).await)?;
    if metadata["id"].as_str() != Some(folder.as_str())
        || metadata["mimeType"].as_str() != Some("application/vnd.google-apps.folder")
        || metadata["trashed"].as_bool() != Some(false)
        || metadata.pointer("/capabilities/canAddChildren").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(().into());
    }
    revalidate()?;
    let mut uploaded = upload_with_transport(&mut transport, folder, name, data, mime).await?;
    if let Some(email) = reader {
        // The live verified binding must still select the same single reader.
        let failure = |share_result| UploadFailure { file_id: Some(uploaded.id.clone()), share_result };
        revalidate().map_err(|_| failure("not_attempted"))?;
        let file_id = GoogleId::new(uploaded.id.clone()).map_err(|_| failure("not_attempted"))?;
        response(transport.send(&WriteCall::ChannelFileReader { file_id, email }).await)
            .map_err(|_| failure("failed_or_unknown"))?;
        uploaded.share_result = "added";
    }
    Ok(uploaded)
}

fn response(result: WriteResult) -> Result<serde_json::Value, ()> {
    match result {
        WriteResult::Ok((status, body)) if (200..300).contains(&status) =>
            serde_json::from_slice(&body).map_err(|_| ()),
        _ => Err(()),
    }
}

/// Uses exactly the same bounded, no-redirect, no-retry multipart transport.
pub(crate) async fn upload_with_transport(
    transport: &mut WriteTransport, folder: &GoogleId, name: &str, data: &[u8], mime: ChannelFileMime,
) -> Result<Uploaded, UploadFailure> {
    if data.len() > CHANNEL_FILE_LIMIT || !mime.matches_content(name, data) { return Err(().into()); }
    let result = response(transport.send(&WriteCall::ChannelFileUpload {
        folder: folder.clone(), name: name.into(), content: axum::body::Bytes::copy_from_slice(data), mime,
    }).await)?;
    let id = GoogleId::new(result["id"].as_str().ok_or(())?).map_err(|_| ())?;
    let failure = || UploadFailure { file_id: Some(id.as_str().into()), share_result: "not_attempted" };
    if result["parents"].as_array().is_none_or(|parents| parents.len() != 1 || parents[0].as_str() != Some(folder.as_str())) {
        return Err(failure());
    }
    let link = result["webViewLink"].as_str().ok_or_else(failure)?;
    let url = url::Url::parse(link).map_err(|_| failure())?;
    let valid_path = match url.host_str() {
        Some("drive.google.com") => url.path() == format!("/file/d/{}/view", id.as_str()),
        Some("docs.google.com") => ["document", "spreadsheets", "presentation"].iter()
            .any(|kind| url.path() == format!("/{kind}/d/{}/edit", id.as_str())),
        _ => false,
    };
    if url.scheme() != "https" || !valid_path || url.port().is_some()
        || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some()
        || link.chars().any(|c| c.is_control()) {
        return Err(failure());
    }
    Ok(Uploaded { id: id.as_str().into(), link: url.to_string(), share_result: "not_requested" })
}
