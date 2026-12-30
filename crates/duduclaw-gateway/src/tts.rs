//! Compatibility facade for the gateway's TTS router and providers.

use std::path::Path;

use duduclaw_gateway_spi::ProductPolicyPort;

pub use duduclaw_voice::tts::{
    AzureTts, CommandTtsProvider, MAX_TTS_AUDIO_BYTES, MAX_TTS_TEXT_CHARS, MiniMaxTts,
    OpenAiTtsProvider, PiperTtsProvider, TtsProvider, TtsStrategy, build_tts_command_args,
};

pub type TtsRouter = duduclaw_voice::tts::TtsRouter<GatewayProductPolicy>;

#[doc(hidden)]
pub struct GatewayProductPolicy;

impl ProductPolicyPort for GatewayProductPolicy {
    fn load_provider_policy(home: &Path) -> Result<impl Fn(&str) -> bool + Send + Sync, String> {
        let policy = crate::product_policy::load(home)?;
        Ok(move |provider: &str| policy.require_provider(provider).is_ok())
    }
}
