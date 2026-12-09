//! Process-epoch encryption. No keyfile, environment variable or serialized key.
use hmac::{Hmac, Mac};
use rand::{rngs::OsRng, RngCore};
use ring::aead;
use sha2::Sha256;
use std::sync::{Arc, OnceLock};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"DDNAT001";
pub(super) const OVERHEAD: usize = MAGIC.len() + 12 + 16;

// Deliberately neither Debug nor Serialize nor Clone: only the Arc is shared.
pub(crate) struct EpochKey {
    key: Zeroizing<[u8; 32]>,
    epoch: [u8; 32],
}

impl EpochKey {
    pub(crate) fn generate() -> Result<Self, String> {
        let mut key = Zeroizing::new([0u8; 32]);
        let mut epoch = [0u8; 32];
        OsRng.try_fill_bytes(key.as_mut()).map_err(|_| "native session RNG failed")?;
        OsRng.try_fill_bytes(&mut epoch).map_err(|_| "native session RNG failed")?;
        Ok(Self { key, epoch })
    }

    /// All store handles in one gateway share an epoch, even after closing a DB.
    pub(crate) fn gateway() -> Result<Arc<Self>, String> {
        static KEY: OnceLock<Result<Arc<EpochKey>, String>> = OnceLock::new();
        KEY.get_or_init(|| Self::generate().map(Arc::new)).clone()
    }

    pub(crate) fn epoch(&self) -> &[u8; 32] { &self.epoch }

    pub(crate) fn session_key(&self, session: &str, generation: &str) -> Result<String, String> {
        // The design uses a NUL separator, so reject ambiguous encodings.
        if session.is_empty() || generation.is_empty()
            || session.as_bytes().contains(&0) || generation.as_bytes().contains(&0) {
            return Err("invalid native session identity".into());
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_ref())
            .map_err(|_| "native session key unavailable")?;
        mac.update(session.as_bytes());
        mac.update(&[0]);
        mac.update(generation.as_bytes());
        Ok(hex::encode(mac.finalize().into_bytes()))
    }

    pub(crate) fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, self.key.as_ref())
            .map_err(|_| "native session key unavailable")?;
        let mut nonce = [0u8; 12];
        OsRng.try_fill_bytes(&mut nonce).map_err(|_| "native session RNG failed")?;
        let mut data = Zeroizing::new(plaintext.to_vec());
        aead::LessSafeKey::new(key).seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad), &mut *data,
        ).map_err(|_| "native session encryption failed")?;
        let mut blob = Vec::with_capacity(OVERHEAD + plaintext.len());
        blob.extend_from_slice(MAGIC);
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&data);
        Ok(blob)
    }

    pub(crate) fn open(&self, aad: &[u8], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        if blob.len() < OVERHEAD || blob.get(..MAGIC.len()) != Some(MAGIC.as_slice()) {
            return Err("invalid native session seal".into());
        }
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, self.key.as_ref())
            .map_err(|_| "native session key unavailable")?;
        let nonce = aead::Nonce::try_assume_unique_for_key(&blob[MAGIC.len()..MAGIC.len() + 12])
            .map_err(|_| "invalid native session seal")?;
        let mut data = Zeroizing::new(blob[MAGIC.len() + 12..].to_vec());
        let len = aead::LessSafeKey::new(key).open_in_place(nonce, aead::Aad::from(aad), &mut data)
            .map_err(|_| "native session authentication failed")?.len();
        data.truncate(len);
        Ok(data)
    }
}
