//! Migration bundle (plan §3.2): a strict reader for the uncompressed ustar image
//! held in the verifier's sealed memfd, the root-threshold `BundleAuthorization`
//! and the legacy release minisign signature. Pure functions over bytes; the
//! caller owns every file descriptor and never reopens the bundle by path.
use std::collections::BTreeMap;
use duduclaw_isolation::{ids::Sha256Digest, update::*};
use crate::{Error, Result, metadata::{decode_canonical, MAX_METADATA_BYTES}};

pub const ROOT_ENTRY: &str = "root.json";
pub const ROOT_SIGNATURES_ENTRY: &str = "root.json.signatures.json";
pub const MANIFEST_ENTRY: &str = "manifest.json";
pub const MANIFEST_SIGNATURES_ENTRY: &str = "manifest.json.signatures.json";
const ARTIFACT_PREFIX: &str = "artifacts/";
const BLOCK: usize = 512;

/// Hard bounds applied while parsing, before any manifest is authenticated.
/// Exact artifact sizes are enforced afterwards by [`BundleEntries::check_manifest`].
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bound on tar headers of any type (every header counts, not only members).
    pub max_entries: usize,
    pub max_metadata_bytes: usize,
    pub max_signature_bytes: usize,
    pub max_artifact_bytes: usize,
}
impl Limits {
    /// `MAX_ARTIFACTS + 4` entries; the per-artifact bound equals the publication
    /// policy's 512 MiB ceiling (`publication::MAX_ARTIFACT_BYTES`).
    pub const BOOTSTRAP: Limits = Limits { max_entries: MAX_ARTIFACTS + 4,
        max_metadata_bytes: MAX_METADATA_BYTES, max_signature_bytes: 64 * 1024,
        max_artifact_bytes: 512 * 1024 * 1024 };
}

/// Byte range of one regular-file member inside the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry { pub offset: usize, pub size: usize }

#[derive(Debug)]
pub struct BundleEntries {
    pub root: Entry,
    pub root_signatures: Entry,
    pub manifest: Entry,
    pub manifest_signatures: Entry,
    /// Keyed by artifact id (`artifacts/<id>` in the tar).
    pub artifacts: BTreeMap<String, Entry>,
}
impl BundleEntries {
    pub fn data(image: &[u8], entry: Entry) -> Result<&[u8]> {
        let end = entry.offset.checked_add(entry.size).ok_or(Error::Invalid)?;
        image.get(entry.offset..end).ok_or(Error::Invalid)
    }
    /// The tar must carry exactly the authenticated manifest's artifacts, each with
    /// exactly the signed size. Hashes are checked when the bytes are staged.
    pub fn check_manifest(&self, manifest: &ReleaseManifest) -> Result<()> {
        if self.artifacts.len() != manifest.artifacts.len() { return Err(Error::Signature); }
        for artifact in &manifest.artifacts {
            let entry = self.artifacts.get(&artifact.id).ok_or(Error::Signature)?;
            if u64::try_from(entry.size).map_err(|_| Error::Signature)? != artifact.size_bytes {
                return Err(Error::Signature);
            }
        }
        Ok(())
    }
}

fn block(image: &[u8], offset: usize) -> Result<&[u8]> {
    image.get(offset..offset.checked_add(BLOCK).ok_or(Error::Invalid)?).ok_or(Error::Invalid)
}
fn field(header: &[u8], start: usize, end: usize) -> Result<&[u8]> { header.get(start..end).ok_or(Error::Invalid) }

/// POSIX octal: optional leading spaces, at least one digit, then NUL/space padding.
/// GNU base-256 (high bit) and any other byte are refused.
fn octal(bytes: &[u8]) -> Result<u64> {
    let mut value: u64 = 0;
    let mut digits = 0usize;
    let mut leading = true;
    let mut ended = false;
    for &byte in bytes {
        if ended {
            if byte != 0 && byte != b' ' { return Err(Error::Invalid); }
            continue;
        }
        match byte {
            b' ' if leading => continue,
            b'0'..=b'7' => {
                leading = false;
                digits += 1;
                value = value.checked_mul(8).and_then(|v| v.checked_add(u64::from(byte - b'0'))).ok_or(Error::Invalid)?;
            }
            0 | b' ' => ended = true,
            _ => return Err(Error::Invalid),
        }
    }
    if digits == 0 { return Err(Error::Invalid); }
    Ok(value)
}

/// NUL-terminated ASCII text; every byte after the terminator must be NUL.
fn text(bytes: &[u8]) -> Result<&str> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let (value, rest) = bytes.split_at(end);
    if rest.iter().any(|b| *b != 0) || !value.is_ascii() { return Err(Error::Invalid); }
    std::str::from_utf8(value).map_err(|_| Error::Invalid)
}

fn checksum_ok(header: &[u8]) -> Result<()> {
    let expected = octal(field(header, 148, 156)?)?;
    let actual: u64 = header.iter().enumerate()
        .map(|(index, byte)| if (148..156).contains(&index) { 32 } else { u64::from(*byte) }).sum();
    if expected != actual { return Err(Error::Invalid); }
    Ok(())
}

fn header_name(header: &[u8]) -> Result<String> {
    let name = text(field(header, 0, 100)?)?;
    let prefix = text(field(header, 345, 500)?)?;
    if name.is_empty() { return Err(Error::Invalid); }
    Ok(if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") })
}

/// Same identifier rule as `ReleaseManifest::validate` artifact ids.
fn artifact_id(name: &str) -> Option<&str> {
    let id = name.strip_prefix(ARTIFACT_PREFIX)?;
    let ok = !id.is_empty() && id.len() <= 128 && id != "." && id != ".."
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then_some(id)
}

/// Parse the whole image. The bundle format (plan §3.2) is plain uncompressed
/// ustar, so only regular-file headers with whitelisted names are accepted: no
/// pax headers of any kind (extended or global), no links, devices, directories,
/// FIFOs or GNU extensions; no duplicates; every header counts toward
/// `max_entries`; bounded sizes; zero padding; two-or-more zero blocks and
/// nothing else at the end.
pub fn read_ustar(image: &[u8], limits: &Limits) -> Result<BundleEntries> {
    let mut offset = 0usize;
    let mut metadata: [Option<Entry>; 4] = [None; 4];
    let mut artifacts = BTreeMap::new();
    let mut headers = 0usize;
    loop {
        let header = block(image, offset)?;
        if header.iter().all(|b| *b == 0) {
            let rest = image.get(offset..).ok_or(Error::Invalid)?;
            if rest.len() < 2 * BLOCK || rest.iter().any(|b| *b != 0) { return Err(Error::Invalid); }
            break;
        }
        // Counted before anything else about the header is interpreted.
        headers = headers.checked_add(1).ok_or(Error::Invalid)?;
        if headers > limits.max_entries { return Err(Error::Invalid); }
        checksum_ok(header)?;
        if field(header, 257, 263)? != b"ustar\0" || field(header, 263, 265)? != b"00" { return Err(Error::Invalid); }
        if field(header, 157, 257)?.iter().any(|b| *b != 0) { return Err(Error::Invalid); }
        let declared = octal(field(header, 124, 136)?)?;
        let typeflag = *header.get(156).ok_or(Error::Invalid)?;
        if typeflag != b'0' && typeflag != 0 { return Err(Error::Invalid); }
        let start = offset.checked_add(BLOCK).ok_or(Error::Invalid)?;
        let name = header_name(header)?;
        let size = usize::try_from(declared).map_err(|_| Error::Invalid)?;
        let entry = Entry { offset: start, size };
        let (slot, limit) = match name.as_str() {
            ROOT_ENTRY => (Some(0), limits.max_metadata_bytes),
            ROOT_SIGNATURES_ENTRY => (Some(1), limits.max_signature_bytes),
            MANIFEST_ENTRY => (Some(2), limits.max_metadata_bytes),
            MANIFEST_SIGNATURES_ENTRY => (Some(3), limits.max_signature_bytes),
            other => {
                artifact_id(other).ok_or(Error::Invalid)?;
                (None, limits.max_artifact_bytes)
            }
        };
        if size > limit { return Err(Error::Invalid); }
        BundleEntries::data(image, entry)?;
        match slot {
            Some(index) => {
                let target = metadata.get_mut(index).ok_or(Error::Invalid)?;
                if target.replace(entry).is_some() { return Err(Error::Invalid); }
            }
            None => {
                let id = artifact_id(&name).ok_or(Error::Invalid)?.to_owned();
                if artifacts.insert(id, entry).is_some() { return Err(Error::Invalid); }
            }
        }
        let padded = size.checked_add(BLOCK - 1).ok_or(Error::Invalid)? / BLOCK * BLOCK;
        let next = start.checked_add(padded).ok_or(Error::Invalid)?;
        let padding = image.get(start.checked_add(size).ok_or(Error::Invalid)?..next).ok_or(Error::Invalid)?;
        if padding.iter().any(|b| *b != 0) { return Err(Error::Invalid); }
        offset = next;
    }
    let [root, root_signatures, manifest, manifest_signatures] = metadata;
    Ok(BundleEntries { root: root.ok_or(Error::Invalid)?, root_signatures: root_signatures.ok_or(Error::Invalid)?,
        manifest: manifest.ok_or(Error::Invalid)?, manifest_signatures: manifest_signatures.ok_or(Error::Invalid)?,
        artifacts })
}

/// Transition dual signature, half two (plan §3.2): canonical `BundleAuthorization`
/// with root threshold under the fixed migration-bundle namespace, bound to the
/// exact bundle digest/size, the verifier's version and the host architecture.
#[allow(clippy::too_many_arguments)]
pub fn verify_authorization(root: &RootMetadata, bytes: &[u8], armors: &[String], bundle_sha256: Sha256Digest,
    bundle_size: u64, arch: Architecture, version: ReleaseVersion, now: u64) -> Result<BundleAuthorization> {
    crate::trust::validate_root(root, now)?;
    let authorization: BundleAuthorization = decode_canonical(bytes)?;
    authorization.validate()?;
    crate::trust::verify_bundle_threshold(root, armors, bytes)?;
    if now >= authorization.expires_at_unix { return Err(Error::Expired); }
    if authorization.bundle_sha256 != bundle_sha256 || authorization.bundle_size != bundle_size {
        return Err(Error::Signature);
    }
    if authorization.arch != arch || authorization.version != version { return Err(Error::Incompatible); }
    Ok(authorization)
}

/// The exact `.minisig` text minisign writes: four non-empty `\n`-terminated
/// lines (untrusted comment, signature, trusted comment, global signature) and
/// nothing after the fourth newline. No CR or other control byte, no empty line;
/// both signature lines are standard base64 text. `Signature::decode` alone would
/// ignore trailing lines, so this runs first.
pub(crate) fn strict_signature_text(text: &str) -> Result<()> {
    let body = text.strip_suffix('\n').ok_or(Error::Signature)?;
    let lines: Vec<&str> = body.split('\n').collect();
    let [untrusted, signature, trusted, global] = *lines.as_slice() else { return Err(Error::Signature) };
    let printable = |line: &str| !line.is_empty() && line.bytes().all(|b| (0x20..0x7f).contains(&b) || b >= 0x80);
    let base64 = |line: &str| !line.is_empty()
        && line.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
    if !lines.iter().copied().all(printable) || !base64(signature) || !base64(global)
        || !untrusted.starts_with("untrusted comment: ") || !trusted.starts_with("trusted comment: ") {
        return Err(Error::Signature);
    }
    Ok(())
}

/// Transition dual signature, half one: the legacy release minisign key. Legacy
/// (non-prehashed) signatures are refused, as in the gateway updater, and the
/// trusted comment must be exactly the one the release pipeline signs.
pub fn verify_legacy_signature(data: &[u8], signature: &str, public_key: &str, trusted_comment: &str) -> Result<()> {
    strict_signature_text(signature)?;
    let key = minisign_verify::PublicKey::from_base64(public_key).map_err(|_| Error::Signature)?;
    let signature = minisign_verify::Signature::decode(signature).map_err(|_| Error::Signature)?;
    key.verify(data, &signature, false).map_err(|_| Error::Signature)?;
    if signature.trusted_comment() != trusted_comment { return Err(Error::Signature); }
    Ok(())
}
