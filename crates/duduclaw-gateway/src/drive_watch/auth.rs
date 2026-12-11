//! Purpose-separated MACs using the existing gateway-held identity secret.
//! Neither a source marker nor JSON can confer gateway provenance.
use std::path::Path;
use hmac::{Hmac, Mac};
use sha2::Sha256;

fn mac(home: &Path, domain: &[u8], parts: &[&[u8]]) -> Result<Hmac<Sha256>, String> {
    let key = zeroize::Zeroizing::new(duduclaw_core::load_identity_key(home)
        .ok_or("Drive signing key unavailable")?);
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).map_err(|_| "Drive signing key unavailable")?;
    mac.update(b"duduclaw/drive-watch/v1");
    for part in std::iter::once(domain).chain(parts.iter().copied()) {
        mac.update(&(part.len() as u64).to_be_bytes());
        mac.update(part);
    }
    Ok(mac)
}

pub(crate) fn sign(home: &Path, domain: &[u8], parts: &[&[u8]]) -> Result<String, String> {
    Ok(hex::encode(mac(home, domain, parts)?.finalize().into_bytes()))
}

pub(super) fn verify(home: &Path, domain: &[u8], parts: &[&[u8]], tag: &str) -> bool {
    if tag.len() != 64 { return false; }
    let Ok(tag) = hex::decode(tag) else { return false; };
    mac(home, domain, parts).is_ok_and(|mac| mac.verify_slice(&tag).is_ok())
}

pub(crate) fn verified_event(home: &Path, row: &crate::events_store::EventRow) -> bool {
    row.event == "drive_file" && row.source.as_deref().is_some_and(|tag| verify(home, b"event",
        &[&row.id.to_be_bytes(), row.event.as_bytes(), row.payload.as_bytes(), row.ts.as_bytes()], tag))
}
