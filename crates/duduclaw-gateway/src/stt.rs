//! Compatibility facade for STT with the gateway's credential resolver.

use std::path::Path;

use duduclaw_gateway_spi::ConfigCryptoPort;
use zeroize::Zeroizing;

pub use duduclaw_voice::stt::{
    CommandStt, DEFAULT_STT_MODEL, OpenAiCompatStt, SttProvider, SttProviderKind,
    build_command_args, channel_audio_filename, check_audio_size, guess_audio_mime,
    parse_provider_kind,
};

pub async fn build_provider_from_config(
    home_dir: &Path,
) -> Result<Option<Box<dyn SttProvider>>, String> {
    duduclaw_voice::stt::build_provider_from_config(home_dir, &GatewayConfigCrypto).await
}

pub async fn transcribe_channel_audio(
    home_dir: &Path,
    audio: &[u8],
    language: Option<&str>,
) -> Result<String, String> {
    duduclaw_voice::stt::transcribe_channel_audio(home_dir, audio, language, &GatewayConfigCrypto)
        .await
}

struct GatewayConfigCrypto;

impl ConfigCryptoPort for GatewayConfigCrypto {
    async fn read_encrypted_config_field(
        &self,
        home: &Path,
        section: &str,
        field: &str,
    ) -> Option<Zeroizing<String>> {
        crate::config_crypto::read_encrypted_config_field(home, section, field)
            .await
            .map(Zeroizing::new)
    }
}
