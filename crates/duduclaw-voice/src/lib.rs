//! Speech recognition, synthesis, and local Kokoro model support.

pub mod stt;
pub mod tts;
pub mod tts_kokoro;

// Reuse the workspace's race-safe script fixture in Unix tests.
#[cfg(all(test, unix))]
#[path = "../../duduclaw-gateway/src/test_exec.rs"]
mod test_exec;
