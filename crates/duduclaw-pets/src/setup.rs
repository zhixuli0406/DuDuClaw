//! Desktop setup. Only an explicit user action may start a download.
use crate::{ModelSpec, OnnxRemover, PetError, Result};
use duduclaw_onnx::{install, manifest};
use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
};

fn root() -> PathBuf {
    manifest::ort_lib_root_under_home(&duduclaw_core::duduclaw_home())
}

pub fn supported() -> bool {
    manifest::ort_archive_for_current_platform().is_some()
        && duduclaw_onnx::refuse_in_process_models().is_ok()
}

/// Called on a worker thread, never on a window event.
pub fn runtime_ready() -> bool {
    supported() && install::verify_ort_lib(&root()).is_ok()
}

pub fn model_ready(spec: &ModelSpec) -> bool {
    let path = spec.local_path();
    supported()
        && path.symlink_metadata().is_ok_and(|m| m.is_file())
        && install::sha256_file(&path).is_ok_and(|sha| sha == spec.expected_sha256)
}

/// Reuse the shared verified installer, including its per-directory lock,
/// redirect policy, platform pins and validation of the extracted library.
pub async fn ensure_runtime() -> Result<()> {
    duduclaw_onnx::refuse_in_process_models().map_err(PetError::Inference)?;
    let archive = manifest::ort_archive_for_current_platform()
        .ok_or_else(|| PetError::ModelUnavailable("ONNX Runtime".into()))?;
    let dir = root();
    let client = install::http_client("DuDuClaw-PetStudio")
        .map_err(|e| PetError::ModelDownload(e.to_string()))?;
    install::install_ort(
        &client,
        &dir,
        archive,
        &Arc::new(AtomicBool::new(false)),
        &|_| {},
    )
    .await
    .map_err(|e| PetError::ModelDownload(e.to_string()))?;
    install::verify_ort_lib(&dir).map_err(PetError::Inference)
}

/// Blocking. Report success only once the selected model can open a real session.
pub fn prepare_model(spec: &ModelSpec) -> Result<String> {
    duduclaw_onnx::refuse_in_process_models().map_err(PetError::Inference)?;
    if !model_ready(spec) {
        crate::download_model(spec)?;
    }
    OnnxRemover::load(spec)?;
    Ok(spec.expected_sha256.to_string())
}
