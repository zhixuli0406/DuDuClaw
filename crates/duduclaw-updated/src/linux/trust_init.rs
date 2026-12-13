//! R1 trust-root initialisation (plan §4.1 `trust_init::publish`), called by R3
//! step S4 after the gateway is stopped and its processes are clear. Isolation
//! facts start here. Everything runs under the bootstrap stage lock, the version
//! lock and STATE_ROOT/update.lock, taken in that order before STATE_ROOT may be
//! created (`bootstrap_verify` LOCK ORDER). Each step first
//! reads back what exists and skips it when already complete; anything present but
//! different refuses (no repair, no overwrite), so an interrupted run resumes by
//! calling `publish` again with the same receipt.
use std::{io::{Seek, SeekFrom}, os::unix::fs::PermissionsExt, path::Path};
use duduclaw_isolation::{ids::Sha256Digest, update::*};
use crate::{Error, Result, publication::artifact_name, state::State, trust_store::TrustLedger};
use super::{bootstrap_verify::{self, Context, StageReceipt}, files::{Directory, copy_artifact, verify_fd},
    launcher::SlotReceipt, service::TrustBundle, CONFIG_ROOT, INSTALL_ROOT, STATE_ROOT};

/// Update-service subset of duduclaw-cli `protected_linux_layout::DIRECTORIES`,
/// parent first, with the same modes. (STATE_ROOT is created first, under the
/// acceptance locks: `bootstrap_verify::create_state_root_locked`.)
pub const UPDATE_DIRECTORIES: &[(&str, u32)] = &[
    ("/etc/duduclaw-updated", 0o700),
    ("/var/lib/duduclaw-updated", 0o700),
    ("/opt/duduclaw-isolated", 0o755),
    ("/opt/duduclaw-isolated/generations", 0o755),
    ("/opt/duduclaw-isolated/slots", 0o700),
    ("/opt/duduclaw-isolated/slots/a", 0o700),
    ("/opt/duduclaw-isolated/slots/b", 0o700),
];
/// File name the launcher verifies in a slot directory.
const SLOT_BINARY: &str = "duduclaw-updated";
const SLOT_TEMPORARY: &str = "duduclaw-updated.next";
const STATE_FILE: &str = "state.json";
const LEDGER_FILE: &str = "trust-ledger.json";
/// Same bound as `Directory::json`.
const MAX_STATE_BYTES: usize = 1024 * 1024;

fn missing(error: &Error) -> bool {
    matches!(error, Error::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
}

/// Publish trust.json, slot A, state.json and `current` for the staged generation
/// and return its digest. The receipt must equal the re-verified staging area, and
/// its pin must be this build's compiled pin of the same kind (test vs production).
pub fn publish(stage: &StageReceipt) -> Result<Sha256Digest> {
    // First action: dumpable 0, NNP, umask 077, then real AND effective uid 0.
    // Nothing (receipt, stage, any path) is read before both hold.
    super::harden()?;
    super::require_root()?;
    let context = Context::production()?;
    publish_at(Path::new(bootstrap_verify::PROTECTED_ROOT), stage, &context)
}

pub(crate) fn publish_at(protected: &Path, stage: &StageReceipt, context: &Context) -> Result<Sha256Digest> {
    super::require_root()?;
    if stage.schema_version != 1 || stage.root_sha256 != context.pin || stage.verifier_pin_kind != context.pin_kind {
        return Err(Error::Signature);
    }
    let digest = stage.manifest_digest;

    // 1. Update-service directories. STATE_ROOT first, and only under the bootstrap
    //    acceptance locks (LOCK ORDER in bootstrap_verify: stage lock -> version-lock
    //    -> STATE_ROOT/update.lock if the root exists), all held until this function
    //    returns: a state root can then never appear between a bootstrap acceptance's
    //    last history re-read and its high-water write / stage publish. Under those
    //    locks, BEFORE anything is created, the stage is re-opened and fully
    //    re-verified from disk (it must equal `stage`), the history is re-read and
    //    `check_history` re-run, and the high-water record must be exactly this
    //    candidate (`bootstrap_verify::reverify_for_publish`): a receipt overtaken by a
    //    newer acceptance is refused and no state root is created. Nothing is read from
    //    the stage before the locks are held. A caller that already holds the CLI's
    //    version-lock (e.g. the future CLI installer inside `version_lock`) must NOT
    //    call `publish` (flock per open file description): it would wait for itself and
    //    be refused as Busy after the bounded wait, never run unlocked.
    let (locks, (staged, root)) = bootstrap_verify::create_state_root_locked(protected, Path::new(STATE_ROOT), || {
        let staged = bootstrap_verify::reverify_for_publish(protected, Path::new(STATE_ROOT), stage, context)?;
        let root = crate::trust::verify_root(&staged.root_bytes, &staged.root_signatures, context.pin, context.now)?;
        Ok((staged, root))
    })?;
    let state = &locks.state;
    for (path, mode) in UPDATE_DIRECTORIES { ensure_path(path, *mode)?; }

    // 2. Immutable generation from the staging area (verified, never selected here).
    let install = Directory::open(Path::new(INSTALL_ROOT))?;
    let published = super::bootstrap::publish_generation(&staged.artifacts, &install, &staged.manifest,
        &staged.manifest_bytes, &staged.manifest_signature)?;
    if published != digest { return Err(Error::Signature); }

    // 3. trust.json = BootstrapBundle{root, signatures, pin}.
    let config = Directory::open(Path::new(CONFIG_ROOT))?;
    write_trust(&config, &staged.root_bytes, &staged.root_signatures, context)?;

    // 4. Slot A executable and its receipt.
    install_slot_a(&install, &config, &root, &staged.manifest, &staged.manifest_bytes, &staged.manifest_signature,
        digest, context.now)?;

    // 5. state.json, read back byte-for-byte and through State::validate.
    write_state(state, &install, &staged.manifest, &staged.manifest_bytes, &staged.manifest_signature, digest,
        context.now)?;

    // 6. current -> generations/<hex>, read back.
    super::activation::publish_initial_current(&install, digest)?;
    if super::activation::read_current()? != digest { return Err(Error::Maintenance); }

    // 7. trust-ledger.json, so later verification no longer depends on trust.json.
    record_ledger(state, &staged.manifest_bytes, &staged.manifest_signature, context.now)?;
    Ok(digest)
}

fn ensure_path(path: &str, mode: u32) -> Result<Directory> {
    let path = Path::new(path);
    let parent = Directory::open(path.parent().ok_or(Error::Invalid)?)?;
    let name = path.file_name().and_then(|name| name.to_str()).ok_or(Error::Invalid)?;
    bootstrap_verify::ensure_dir(&parent, name, mode)
}

fn write_trust(config: &Directory, root_bytes: &[u8], signatures: &[String], context: &Context) -> Result<()> {
    let expected = TrustBundle { root: String::from_utf8(root_bytes.to_vec()).map_err(|_| Error::Invalid)?,
        signatures: signatures.to_vec(), pin: context.pin };
    let expected_bytes = serde_json::to_vec(&expected)?;
    match config.json::<TrustBundle>("trust.json") {
        Ok(existing) => if serde_json::to_vec(&existing)? != expected_bytes { return Err(Error::Maintenance); },
        Err(error) if missing(&error) => config.atomic_json("trust.json", &expected)?,
        Err(error) => return Err(error),
    }
    let written: TrustBundle = config.json("trust.json")?;
    if serde_json::to_vec(&written)? != expected_bytes { return Err(Error::Maintenance); }
    TrustLedger::bootstrap(written.root.as_bytes(), &written.signatures, written.pin, context.now)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn install_slot_a(install: &Directory, config: &Directory, root: &RootMetadata, manifest: &ReleaseManifest,
    manifest_bytes: &[u8], signature: &str, digest: Sha256Digest, now: u64) -> Result<()> {
    let artifact = manifest.artifacts.iter().find(|a| a.install_target == InstallTarget::UpdateSlot).ok_or(Error::Signature)?;
    if artifact_name(&artifact.install_target)? != SLOT_BINARY { return Err(Error::Invalid); }
    let slots = install.child("slots")?;
    let slot = slots.child("a")?;
    match slot.read(SLOT_BINARY) {
        Ok(_) => (),
        Err(error) if missing(&error) => {
            // Same .next + rename protocol as launcher::stage_inactive_slot.
            let generation = install.child("generations")?.child(&hex::encode(digest.0))?;
            let mut source = verify_fd(generation.read(SLOT_BINARY)?, artifact.size_bytes, artifact.sha256)?;
            source.seek(SeekFrom::Start(0))?;
            match slot.remove(SLOT_TEMPORARY) {
                Ok(()) => (),
                Err(error) if missing(&error) => (),
                Err(error) => return Err(error),
            }
            let mut target = slot.create(SLOT_TEMPORARY)?;
            copy_artifact(&mut source, &mut target, artifact)?;
            target.set_permissions(std::fs::Permissions::from_mode(0o700))?;
            target.sync_all()?;
            drop(target);
            slot.rename(SLOT_TEMPORARY, &slot, SLOT_BINARY, false)?;
            slots.sync()?;
            install.sync()?;
        }
        Err(error) => return Err(error),
    }
    let installed = slot.read(SLOT_BINARY)?;
    if installed.metadata()?.permissions().mode() & 0o7777 != 0o700 { return Err(Error::Maintenance); }
    verify_fd(installed, artifact.size_bytes, artifact.sha256)?;
    let manifest_text = String::from_utf8(manifest_bytes.to_vec()).map_err(|_| Error::Invalid)?;
    match config.json::<SlotReceipt>("slot-a.json") {
        // An interrupted run keeps its original acceptance time.
        Ok(_) => (),
        Err(error) if missing(&error) => config.atomic_json("slot-a.json",
            &SlotReceipt { manifest: manifest_text.clone(), signature: signature.to_owned(), accepted_at_unix: now })?,
        Err(error) => return Err(error),
    }
    let receipt: SlotReceipt = config.json("slot-a.json")?;
    check_slot_receipt(root, &receipt, manifest_bytes, signature, now)
}

/// Pure check of step 4's receipt at the transaction time `now` (a receipt left by
/// an interrupted earlier attempt carries that attempt's, earlier, time).
fn check_slot_receipt(root: &RootMetadata, receipt: &SlotReceipt, manifest_bytes: &[u8], signature: &str, now: u64)
    -> Result<()> {
    if receipt.manifest.as_bytes() != manifest_bytes || receipt.signature != signature { return Err(Error::Maintenance); }
    crate::trust::verify_installed_release(root, manifest_bytes, signature, receipt.accepted_at_unix, now)?;
    Ok(())
}

/// Pure check of step 7's ledger at the transaction time `now`.
fn check_ledger(ledger: &TrustLedger, manifest_bytes: &[u8], signature: &str, now: u64) -> Result<()> {
    ledger.current(now)?;
    ledger.verify_installed(manifest_bytes, signature, now)?;
    Ok(())
}

pub(crate) fn initial_state(manifest: &ReleaseManifest, digest: Sha256Digest) -> State {
    State { schema_version: 1, product: manifest.product, arch: manifest.arch, floor: manifest.version,
        serial: manifest.serial, committed_digest: digest, highest_serial: manifest.serial, highest_digest: digest,
        pending: None, selector: SlotSelector { active: UpdateSlot::A, previous: UpdateSlot::A, trial_slot: None, attempts: 0 },
        maintenance: false, requests: vec![], resume_required: false, running_generation: None, running_version: None }
}

/// The canonical bytes of a state snapshot: exactly what `Directory::atomic_json` writes.
pub(crate) fn canonical_state(state: &State) -> Result<Vec<u8>> { Ok(serde_json::to_vec(state)?) }

/// Step 5. Until steps 6 and 7 have both proved this generation (`current` names
/// it AND the trust ledger records it), an existing state.json must be byte-for-byte
/// the initial state this function writes: a divergent snapshot left between step 5
/// and steps 6–7 (selector, pending, highest serial/digest, maintenance, requests,
/// ...) is refused, never adopted. Only afterwards, when the started service may
/// legitimately have moved runtime fields, is a different snapshot accepted, and
/// then only if `State::validate` passes and the committed identity is unchanged.
#[allow(clippy::too_many_arguments)]
fn write_state(state: &Directory, install: &Directory, manifest: &ReleaseManifest, manifest_bytes: &[u8],
    signature: &str, digest: Sha256Digest, now: u64) -> Result<()> {
    let expected = initial_state(manifest, digest);
    expected.validate()?;
    let expected_bytes = canonical_state(&expected)?;
    match state.bytes(STATE_FILE, MAX_STATE_BYTES) {
        Ok(existing) => {
            if existing == expected_bytes { return Ok(()); }
            let proven = later_steps_agree(state, install, manifest_bytes, signature, digest, now)?;
            return accept_existing_state(&existing, &expected, &expected_bytes, proven);
        }
        Err(error) if missing(&error) => state.atomic_json(STATE_FILE, &expected)?,
        Err(error) => return Err(error),
    }
    let written = state.bytes(STATE_FILE, MAX_STATE_BYTES)?;
    if written != expected_bytes { return Err(Error::Maintenance); }
    let parsed: State = serde_json::from_slice(&written)?;
    parsed.validate()
}

/// Pure decision for an existing state.json (see `write_state`).
pub(crate) fn accept_existing_state(existing: &[u8], expected: &State, expected_bytes: &[u8], later_steps_agree: bool)
    -> Result<()> {
    if existing == expected_bytes { return Ok(()); }
    if !later_steps_agree { return Err(Error::Maintenance); }
    let state: State = serde_json::from_slice(existing).map_err(|_| Error::Maintenance)?;
    state.validate()?;
    if state.schema_version != expected.schema_version || state.product != expected.product
        || state.arch != expected.arch || state.floor != expected.floor || state.serial != expected.serial
        || state.committed_digest != expected.committed_digest {
        return Err(Error::Maintenance);
    }
    Ok(())
}

/// True only when step 6 (`current` -> generations/<digest>) AND step 7 (a valid
/// trust ledger that records exactly this release) both hold. Absence of either is
/// `false`; any other read or validation failure refuses.
fn later_steps_agree(state: &Directory, install: &Directory, manifest_bytes: &[u8], signature: &str,
    digest: Sha256Digest, now: u64) -> Result<bool> {
    match super::activation::read_current_at(install) {
        Ok(current) if current == digest => (),
        Ok(_) => return Ok(false),
        Err(error) if missing(&error) => return Ok(false),
        Err(error) => return Err(error),
    }
    let ledger: TrustLedger = match state.json(LEDGER_FILE) {
        Ok(ledger) => ledger,
        Err(error) if missing(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    check_ledger(&ledger, manifest_bytes, signature, now)?;
    Ok(true)
}

/// Step 7. `now` is the publication's single transaction time (`Context::now`): the
/// ledger is derived, stamped and verified at it, never at a fresh wall-clock read
/// (which would put the root entry after `now`, "from the future" -> Signature). A
/// ledger an interrupted earlier attempt wrote is kept as is (its stamps are that
/// attempt's earlier time) and only verified.
fn record_ledger(state: &Directory, manifest_bytes: &[u8], signature: &str, now: u64) -> Result<()> {
    let exists = match state.read(LEDGER_FILE) {
        Ok(_) => true,
        Err(error) if missing(&error) => false,
        Err(error) => return Err(error),
    };
    if !exists {
        // The ledger must be derivable from trust.json + the slot A receipt + state.
        super::trust_admin::ledger_at(now)?;
        super::trust_admin::record_release_at(manifest_bytes, signature, now)?;
    }
    let ledger: TrustLedger = state.json(LEDGER_FILE)?;
    check_ledger(&ledger, manifest_bytes, signature, now)
}
