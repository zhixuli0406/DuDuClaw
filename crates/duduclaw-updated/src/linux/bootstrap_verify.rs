//! R1 bootstrap verifier (plan §4.1). Verifies the migration bundle in the fixed
//! root-only inbox WITHOUT publishing any isolation fact, stages the verified
//! generation in the root-only bootstrap area (not a fact), then execs the staged
//! gateway from a sealed memfd. The CLI accepts no path: every location below is
//! a constant. Every failure is final: no retry, no downgrade, no path fallback.
use std::{ffi::CString, fs::File, io::{Read, Seek, SeekFrom, Write}, mem::MaybeUninit,
    os::{fd::{AsRawFd, FromRawFd, RawFd}, unix::fs::{FileExt, PermissionsExt}}, path::{Path, PathBuf},
    time::{Duration, Instant}};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use duduclaw_isolation::{ids::Sha256Digest, update::*};
use crate::{Error, Result, bundle::{self, BundleEntries, Limits}, metadata::MAX_METADATA_BYTES,
    publication::manifest_digest, state::State, trust_store::TrustLedger};
use super::files::{self, Directory, copy_artifact, verify_fd};

/// Customer download directory (design §8 step 2), root 0700.
pub const MIGRATE_INBOX: &str = "/root/duduclaw-migrate";
/// Root 0700 single-binary protected state directory; NOT an isolation fact.
pub const PROTECTED_ROOT: &str = "/var/lib/duduclaw-protected";
/// `<PROTECTED_ROOT>/bootstrap/<manifest-hex>/` holds one verified generation.
pub const STAGE_DIRECTORY: &str = "bootstrap";
/// R3's re-entrant journal (plan §4.3); read here only for the resume check.
pub const BOOTSTRAP_JOURNAL: &str = "isolation-bootstrap.json";
pub const STAGE_RECEIPT: &str = "verified.json";
/// Root-owned version floor of the single-binary protected install (plan §3.1,
/// design §10.0 item 2; written by duduclaw-cli `protected_linux_install::record_floor`).
pub const VERSION_FLOOR: &str = "version-floor";
/// Version reserved by an interrupted single-binary upgrade (same writer and rules).
pub const VERSION_PENDING: &str = "version-pending";
/// `<PROTECTED_ROOT>/bootstrap-high-water.json` (root 0600, NOT an isolation fact):
/// the newest bundle this host's verifier accepted, persisted before anything runs.
pub const BOOTSTRAP_HIGH_WATER: &str = "bootstrap-high-water.json";
const MAX_HIGH_WATER_BYTES: u64 = 4096;
/// `<PROTECTED_ROOT>/version-lock`: duduclaw-cli `protected_linux_install::version_lock`
/// holds it (exclusive flock) while it writes version-floor / version-pending.
pub const VERSION_LOCK: &str = "version-lock";
/// `files::Directory::lock`'s file, in the state root and in the bootstrap stage directory.
const UPDATE_LOCK: &str = "update.lock";
/// Bounded wait for all acceptance locks together (see [`AcceptanceLocks`]).
const LOCK_WAIT: Duration = Duration::from_secs(60);
const LOCK_POLL: Duration = Duration::from_millis(50);
/// Updater state and trust ledger below `linux::STATE_ROOT` (plan §3.1).
const UPDATER_STATE: &str = "state.json";
const UPDATER_LEDGER: &str = "trust-ledger.json";
const STAGE_ARTIFACTS: &str = "artifacts";
const MAX_SIDE_FILE_BYTES: u64 = 64 * 1024;
const MAX_RECEIPT_BYTES: usize = 1024 * 1024;
const MAX_JOURNAL_BYTES: usize = 64 * 1024;
/// Same bound as duduclaw-cli `read_version_file`.
const MAX_VERSION_FILE_BYTES: u64 = 128;
/// Linux 6.3+ `MFD_EXEC`; older kernels reject the unknown flag with EINVAL.
const MFD_EXEC: libc::c_uint = 0x0010;
const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;

/// Which root key set the compiled pin belongs to (plan §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinKind {
    Production,
    #[cfg(duduclaw_test_root)]
    Test,
}
impl PinKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Production => "PRODUCTION",
            #[cfg(duduclaw_test_root)]
            Self::Test => "TEST",
        }
    }
}

#[cfg(duduclaw_test_root)]
#[used]
static TEST_ISOLATION_BUILD_MARKER: &[u8] = b"DUDUCLAW-TEST-ISOLATION-ROOT-BUILD";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapMode { Install, Upgrade, Rollback }
impl BootstrapMode {
    pub fn as_str(self) -> &'static str {
        match self { Self::Install => "install", Self::Upgrade => "upgrade", Self::Rollback => "rollback" }
    }
}

/// `verified.json` (plan §4.1), root 0600. `mode` and `verified_at_unix` record the
/// FIRST verification of this generation; a later run re-verifies everything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageReceipt {
    pub schema_version: u16,
    pub mode: BootstrapMode,
    pub manifest_digest: Sha256Digest,
    pub root_sha256: Sha256Digest,
    pub bundle_sha256: Sha256Digest,
    pub bundle_size: u64,
    pub authorization_sha256: Sha256Digest,
    pub verifier_pin_kind: PinKind,
    pub verified_at_unix: u64,
    /// Exactly the signed manifest's artifacts: id, sha256, size_bytes, mode, install_target.
    pub artifacts: Vec<ReleaseArtifact>,
}

/// `bootstrap-high-water.json`: written atomically (temp + fsync + rename +
/// directory fsync) after a bundle is accepted and before any of its bytes run.
/// It only moves forward ([`raised_high_water`]); a failed or aborted run never lowers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HighWater {
    pub schema_version: u16,
    pub version: ReleaseVersion,
    pub serial: u64,
    /// Generation (signed manifest) digest.
    pub digest: Sha256Digest,
    /// Digest of the root-authorised bundle (`BundleAuthorization::bundle_sha256`).
    pub bundle_sha256: Sha256Digest,
}

/// The eleven steps of `verify_and_stage` + exec (plan §4.1), for refusal reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Step {
    Harden = 1, Preconditions = 2, OpenInbox = 3, Seal = 4, LegacySignature = 5, Root = 6,
    Authorization = 7, Manifest = 8, Stage = 9, Announce = 10, Exec = 11,
}
impl Step {
    pub fn number(self) -> u8 { self as u8 }
    /// Fixed zh-TW guidance; never a path, file content or OS error text.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Harden => "需要以 root 執行，而且這個驗證程式必須是內建信任根指紋的發行建置。",
            Self::Preconditions => "這台主機已有隔離安裝的紀錄，且不屬於這個安裝包或這個模式時，請先執行 duduclaw-bootstrap rollback；rollback 只能用於日誌中尚未提交、且與這個安裝包相同的世代。",
            Self::OpenInbox => "遷移暫存目錄或其中的檔案不符合要求：必須由 root 擁有、目錄權限 0700、檔案不可被他人寫入、不可為連結，且檔名須與這個驗證程式的版本一致。",
            Self::Seal => "無法把安裝包複製進密封的記憶體檔案。",
            Self::LegacySignature => "安裝包的發行金鑰（minisign）簽章驗證未通過。",
            Self::Root => "信任根與內建指紋不符，或信任根的門檻簽章未通過。",
            Self::Authorization => "遷移安裝包授權（信任根門檻簽章）未通過、已過期，或與安裝包、版本、架構不符。",
            Self::Manifest => "發行清單簽章未通過、其版本或元件與安裝包授權不符，或其版本／序號不新於這台主機已記錄的版本下限或已接受的發行（不能用來降版；同版本只接受先前已記錄的同一個安裝包）；升級模式另需這台主機的版本下限紀錄。",
            Self::Stage => "暫存區寫入或重新驗證失敗；既有的暫存內容與這次的驗證結果不同時不會覆寫。",
            Self::Announce => "無法輸出驗證結果。",
            Self::Exec => "無法執行已驗證的 gateway。",
        }
    }
}

/// Step-2 hint for a host whose bootstrap journal is committed: a completed
/// installation, or the state an uninstall retained. Rollback can never apply
/// there, and this version has no command to re-enable or clear that state.
pub const COMPLETED_INSTALLATION_HINT: &str = "這台主機已有完成的隔離安裝，或已解除安裝但保留的狀態；install 不會重新執行已完成的安裝。若產品目前已安裝，請使用已安裝的 duduclaw 管理它；若已解除安裝，這個版本還沒有可以恢復或清除保留狀態的指令，請聯絡供應商。";

/// Which step-2 rule refused ([`precondition_rule`]). It selects only the step-2
/// hint; the error code is always `MaintenanceRequired` ([`Self::error`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreconditionRefusal {
    /// The journal records a committed run (installed, or uninstalled with retained state).
    CompletedInstallation,
    /// An uncommitted journal of another mode, isolation facts without a journal,
    /// or rollback without a journal.
    NotResumable,
}
impl PreconditionRefusal {
    /// The error every step-2 refusal reports (unchanged by the sub-case).
    pub fn error(self) -> Error { Error::Maintenance }
}

#[derive(Debug)]
pub struct Refusal {
    pub step: Step,
    pub error: Error,
    /// Set only for a step-2 refusal decided by [`precondition_rule`]; hint selection only.
    pub precondition: Option<PreconditionRefusal>,
}
impl Refusal {
    pub fn at(step: Step, error: Error) -> Self { Self { step, error, precondition: None } }
    /// Fixed zh-TW guidance: the step's hint, except for a step-2 refusal on a host
    /// with a completed installation (see [`COMPLETED_INSTALLATION_HINT`]).
    pub fn hint(&self) -> &'static str {
        match (self.step, self.precondition) {
            (Step::Preconditions, Some(PreconditionRefusal::CompletedInstallation)) => COMPLETED_INSTALLATION_HINT,
            (step, _) => step.hint(),
        }
    }
}

/// Compile-time root fingerprint. Missing or malformed input disables bootstrap.
pub fn pinned_root() -> Result<(Sha256Digest, PinKind)> {
    #[cfg(not(duduclaw_test_root))]
    { Ok((parse_pin(option_env!("DUDUCLAW_BOOTSTRAP_ROOT_SHA256"))?, PinKind::Production)) }
    #[cfg(duduclaw_test_root)]
    {
        let _ = std::hint::black_box(TEST_ISOLATION_BUILD_MARKER);
        Ok((parse_pin(option_env!("DUDUCLAW_BOOTSTRAP_TEST_ROOT_SHA256"))?, PinKind::Test))
    }
}

#[cfg(duduclaw_test_root)]
pub fn require_disposable_test_host() -> Result<()> {
    let (pin, _) = pinned_root()?;
    let etc = Directory::open(Path::new("/etc"))?;
    let marker = etc.read("duduclaw-TEST-disposable")?;
    let metadata = marker.metadata()?;
    let machine = etc.bytes("machine-id", 128)?;
    let machine = std::str::from_utf8(&machine).map_err(|_| Error::Maintenance)?.trim_end_matches('\n');
    if machine.len() != 32 || !machine.bytes().all(|byte| byte.is_ascii_hexdigit())
        || metadata.permissions().mode() & 0o7777 != 0o444
    {
        return Err(Error::Maintenance);
    }
    let expected = format!("TEST {} {}\n", hex::encode(pin.0), machine);
    let mut actual = Vec::new();
    marker.take(expected.len() as u64 + 1).read_to_end(&mut actual)?;
    if actual != expected.as_bytes() { return Err(Error::Maintenance); }
    Ok(())
}

fn compiled_bundle_key() -> Result<String> {
    #[cfg(not(duduclaw_test_root))]
    { Ok(LEGACY_RELEASE_MINISIGN_KEY.to_owned()) }
    #[cfg(duduclaw_test_root)]
    {
        let key = option_env!("DUDUCLAW_BOOTSTRAP_TEST_MINISIGN_KEY").ok_or(Error::Maintenance)?;
        if key == LEGACY_RELEASE_MINISIGN_KEY || minisign_verify::PublicKey::from_base64(key).is_err() {
            return Err(Error::Maintenance);
        }
        Ok(key.to_owned())
    }
}
fn parse_pin(raw: Option<&str>) -> Result<Sha256Digest> {
    let text = raw.ok_or(Error::Maintenance)?;
    let pin = parse_digest(text).map_err(|_| Error::Maintenance)?;
    if pin.0 == [0; 32] { return Err(Error::Maintenance); }
    Ok(pin)
}
/// Exactly 64 lowercase hex digits (sha256sum output).
fn parse_digest(text: &str) -> Result<Sha256Digest> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(Error::Invalid);
    }
    let bytes: [u8; 32] = hex::decode(text).map_err(|_| Error::Invalid)?.try_into().map_err(|_| Error::Invalid)?;
    Ok(Sha256Digest(bytes))
}

fn arch_text(arch: Architecture) -> &'static str {
    match arch { Architecture::X86_64 => "x86_64", Architecture::Aarch64 => "aarch64" }
}

/// Every value a verification decision depends on. Production values come only
/// from compiled constants ([`Context::production`]); tests inject a test key set.
pub(crate) struct Context {
    pub pin: Sha256Digest,
    pub pin_kind: PinKind,
    pub release_key: String,
    pub arch: Architecture,
    /// The verifier's own release; the bundle file name and authorization must match it.
    pub version: ReleaseVersion,
    pub now: u64,
}
impl Context {
    pub(crate) fn production() -> Result<Self> {
        let (pin, pin_kind) = pinned_root()?;
        Ok(Self { pin, pin_kind, release_key: compiled_bundle_key()?,
            arch: super::bootstrap::host_architecture()?,
            version: crate::parse_version(env!("CARGO_PKG_VERSION"))?, now: super::now()? })
    }
    /// Fixed bundle file name (plan §3.2) for this verifier's version and the host arch.
    pub(crate) fn tar_name(&self) -> String {
        let lane = if cfg!(duduclaw_test_root) { "-TEST" } else { "" };
        format!("duduclaw-isolated-linux-{}-{}{lane}.tar", arch_text(self.arch), crate::version_text(self.version))
    }
    /// The comment the release pipeline signs (`minisign -t "duduclaw $TAG $f"`).
    pub(crate) fn trusted_comment(&self) -> String {
        let lane = if cfg!(duduclaw_test_root) { " TEST" } else { "" };
        format!("duduclaw{lane} v{} {}", crate::version_text(self.version), self.tar_name())
    }
}

pub(crate) struct Paths {
    /// Inbox relative to "/", resolved with openat2 from a "/" dirfd.
    pub inbox: String,
    pub protected: PathBuf,
    /// Root under which `ISOLATION_FACTS` are probed ("/" in production).
    pub facts_root: PathBuf,
    /// Updater state directory holding state.json and trust-ledger.json (`linux::STATE_ROOT`).
    pub state_root: PathBuf,
}
impl Paths {
    fn production() -> Self {
        Self { inbox: MIGRATE_INBOX.trim_start_matches('/').to_owned(), protected: PathBuf::from(PROTECTED_ROOT),
            facts_root: PathBuf::from("/"), state_root: PathBuf::from(super::STATE_ROOT) }
    }
}

pub(crate) struct Config {
    pub context: Context,
    pub paths: Paths,
}

/// The three small inbox files, read once through their verified fds.
#[derive(Clone)]
pub(crate) struct SideFiles {
    pub minisig: String,
    pub authorization: Vec<u8>,
    pub authorization_signatures: Vec<u8>,
}

pub(crate) struct Verified {
    pub bundle_sha256: Sha256Digest,
    pub bundle_size: u64,
    pub authorization_sha256: Sha256Digest,
    pub entries: BundleEntries,
    pub root_bytes: Vec<u8>,
    pub root_signature_bytes: Vec<u8>,
    pub manifest_bytes: Vec<u8>,
    pub manifest_signature_bytes: Vec<u8>,
    pub manifest: ReleaseManifest,
}

pub(crate) struct Staged {
    pub receipt: StageReceipt,
    pub version: ReleaseVersion,
    pub gateway: ReleaseArtifact,
}

/// Files of a re-verified staging directory.
pub(crate) struct StagedFiles {
    pub artifacts: Directory,
    pub root_bytes: Vec<u8>,
    pub root_signatures: Vec<String>,
    pub manifest_bytes: Vec<u8>,
    pub manifest_signature: String,
    pub manifest: ReleaseManifest,
}

fn missing(error: &Error) -> bool {
    matches!(error, Error::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
}
fn cstring(value: &str) -> Result<CString> { CString::new(value).map_err(|_| Error::Invalid) }
fn signature_list(bytes: &[u8]) -> Result<Vec<String>> { serde_json::from_slice(bytes).map_err(|_| Error::Signature) }

// ---------------------------------------------------------------- public entry points

/// Steps 1–9: verify everything and write the staging area; returns its receipt.
pub fn verify_and_stage(mode: BootstrapMode) -> Result<StageReceipt> {
    let config = harden_and_configure()?;
    let mut step = Step::Harden;
    Ok(verify_and_stage_with(&config, mode, &mut step)?.receipt)
}

/// Steps 1–11. Returns only on refusal; success replaces this process with the
/// staged gateway (`service bootstrap-continue`, implemented by R3).
pub fn run(mode: BootstrapMode) -> std::result::Result<std::convert::Infallible, Refusal> {
    run_with(mode, &[])
}

/// [`run`] with the canonical argv tail of `bootstrap_cli::Forwarded::args`
/// appended to `service bootstrap-continue` (R3: `--dns-upstream`,
/// `--host-public-address`, `--enable-now`; install mode only, never a path).
/// Any other tail, or a tail on another mode, refuses before anything is read.
pub fn run_with(mode: BootstrapMode, forwarded: &[String]) -> std::result::Result<std::convert::Infallible, Refusal> {
    if !forwarded_tail_allowed(mode, forwarded) {
        return Err(Refusal::at(Step::Harden, Error::Invalid));
    }
    let config = harden_and_configure().map_err(|error| Refusal::at(Step::Harden, error))?;
    let mut step = Step::Harden;
    let mut precondition = None;
    let staged = verify_and_stage_reporting(&config, mode, &mut step, &mut precondition)
        .map_err(move |error| Refusal { step, error, precondition })?;
    announce(&config.context, &staged).map_err(|error| Refusal::at(Step::Announce, error))?;
    let error = match exec_gateway(&config.paths, &staged, mode, forwarded) {
        Ok(never) => match never {}, Err(error) => error };
    Err(Refusal::at(Step::Exec, error))
}

/// The tail must be exactly what `bootstrap_cli::parse_invocation` +
/// `Forwarded::args` can produce, and only for install.
fn forwarded_tail_allowed(mode: BootstrapMode, forwarded: &[String]) -> bool {
    if forwarded.is_empty() { return true; }
    if mode != BootstrapMode::Install { return false; }
    let mut args = vec!["install".to_owned()];
    args.extend(forwarded.iter().cloned());
    let (command, parsed) = crate::bootstrap_cli::parse_invocation(args.into_iter().map(std::ffi::OsString::from));
    command == crate::bootstrap_cli::Command::Install && parsed.args() == forwarded
}

/// R3 S0: re-verify a staged generation (root pin, signatures, every artifact hash
/// and mode, exact file set) and return its receipt.
pub fn load_stage(generation: Sha256Digest) -> Result<StageReceipt> {
    let context = Context::production()?;
    Ok(open_stage_at(Path::new(PROTECTED_ROOT), generation, &context)?.0)
}

fn verify_sealed_gateway(executable: File, artifact: &ReleaseArtifact) -> Result<()> {
    // SAFETY: the executable descriptor is live and F_GET_SEALS takes no third argument.
    let seals = unsafe { libc::fcntl(executable.as_raw_fd(), libc::F_GET_SEALS) };
    let required = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
    if seals < 0 || seals & required != required || executable.metadata()?.len() != artifact.size_bytes {
        return Err(Error::Signature);
    }
    let mut hash = Sha256::new();
    if std::io::copy(&mut executable.take(artifact.size_bytes + 1), &mut hash)? != artifact.size_bytes
        || hash.finalize().as_slice() != artifact.sha256.0 {
        return Err(Error::Signature);
    }
    Ok(())
}

/// Read back official delivery bytes on their native architecture without
/// creating a stage, updater state, journal, or version floor.
pub fn verify_inbox() -> std::result::Result<(Sha256Digest, Sha256Digest), Refusal> {
    let config = harden_and_configure().map_err(|error| Refusal::at(Step::Harden, error))?;
    let mut step = Step::OpenInbox;
    let result = (|| {
        let Inbox { tar, tar_size, side } = open_inbox(&config.paths, &config.context)?;
        step = Step::Seal;
        let image = SealedImage::copy_from(&tar, tar_size)?;
        let verified = verify_bundle(image.bytes(), &side, &config.context, &mut step)?;
        step = Step::Stage;
        for artifact in &verified.manifest.artifacts {
            let entry = *verified.entries.artifacts.get(&artifact.id).ok_or(Error::Signature)?;
            let content = BundleEntries::data(image.bytes(), entry)?;
            if manifest_digest(content) != artifact.sha256 { return Err(Error::Signature); }
        }
        Ok((verified.bundle_sha256, manifest_digest(&verified.manifest_bytes)))
    })();
    result.map_err(|error| Refusal::at(step, error))
}

/// Read-only initial root check using the same compiled production pin and
/// threshold verifier as bootstrap. The separately approved pin must agree.
pub fn verify_private_initial_root(root_path: &Path, signatures_path: &Path, approved_pin: &str) -> Result<Sha256Digest> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let (pin, kind) = pinned_root()?;
    if kind != PinKind::Production || parse_digest(approved_pin)? != pin {
        return Err(Error::Signature);
    }
    let read_public = |path: &Path, limit: u64| -> Result<Vec<u8>> {
        let file = std::fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)?;
        let metadata = file.metadata()?;
        let size = metadata.len();
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.mode() & 0o022 != 0
            || size == 0 || size > limit {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    };
    let bytes = read_public(root_path, MAX_METADATA_BYTES as u64)?;
    let signatures = signature_list(&read_public(signatures_path, MAX_SIDE_FILE_BYTES)?)?;
    let root = crate::trust::verify_root(&bytes, &signatures, pin, super::now()?)?;
    if root.version != 1 || root.frozen || !root.revoked_key_ids.is_empty() {
        return Err(Error::Incompatible);
    }
    let mut public_keys = std::collections::BTreeSet::new();
    for key in root.root_keys.iter().chain(std::iter::once(&root.target_key)) {
        if !public_keys.insert(crate::sshsig::validate_key(key)?.to_bytes()) {
            return Err(Error::Signature);
        }
    }
    Ok(pin)
}

/// Offline delivery readback from a private snapshot. The release workstation
/// may check either architecture. The pin, legacy key, version, validity, and
/// artifact rules are shared with the native installer. No root state is read.
pub fn verify_private_delivery(directory: &Path, arch: Architecture) -> Result<serde_json::Value> {
    use std::os::unix::fs::OpenOptionsExt;

    let (pin, pin_kind) = pinned_root()?;
    if pin_kind != PinKind::Production {
        return Err(Error::Maintenance);
    }
    let context = Context { pin, pin_kind, release_key: LEGACY_RELEASE_MINISIGN_KEY.to_owned(),
        arch, version: crate::parse_version(env!("CARGO_PKG_VERSION"))?, now: super::now()? };
    let directory = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(directory)?;
    // SAFETY: geteuid has no arguments. Directory and files must belong to
    // the invoking account and may not be writable by another account.
    let uid = unsafe { libc::geteuid() };
    let metadata = statx(&directory)?;
    if metadata.uid != uid || metadata.mode & 0o7777 != 0o700 { return Err(Error::Maintenance); }
    let member = |name: &str, limit: u64| -> Result<(File, u64)> {
        let file = files::open_at(&directory, &cstring(name)?, libc::O_RDONLY | libc::O_NONBLOCK, 0, true)?;
        let meta = statx(&file)?;
        if meta.mode & libc::S_IFMT != libc::S_IFREG || meta.uid != uid || meta.nlink != 1
            || meta.mode & 0o022 != 0 || meta.size == 0 || meta.size > limit {
            return Err(Error::Maintenance);
        }
        Ok((file, meta.size))
    };
    let sidecar = |name: &str| -> Result<Vec<u8>> {
        let (file, size) = member(name, MAX_SIDE_FILE_BYTES)?;
        let mut bytes = Vec::new();
        file.take(MAX_SIDE_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size { return Err(Error::Maintenance); }
        Ok(bytes)
    };
    let name = context.tar_name();
    let (tar, size) = member(&name, MAX_MIGRATION_BUNDLE_BYTES)?;
    let side = SideFiles {
        minisig: String::from_utf8(sidecar(&format!("{name}.minisig"))?).map_err(|_| Error::Signature)?,
        authorization: sidecar(&format!("{name}.authorization.json"))?,
        authorization_signatures: sidecar(&format!("{name}.authorization.json.signatures.json"))?,
    };
    let image = SealedImage::copy_from(&tar, size)?;
    let verified = verify_bundle(image.bytes(), &side, &context, &mut Step::LegacySignature)?;
    let mut artifacts = std::collections::BTreeMap::new();
    let mut claude_acceptance = None;
    let mut external_claude = None;
    for artifact in &verified.manifest.artifacts {
        let entry = *verified.entries.artifacts.get(&artifact.id).ok_or(Error::Signature)?;
        let content = BundleEntries::data(image.bytes(), entry)?;
        if manifest_digest(content) != artifact.sha256 { return Err(Error::Signature); }
        if artifact.id == crate::publication::POLICY_ENTRY {
            let descriptor = crate::publication::verified_external_claude(content, &verified.manifest)?;
            external_claude = Some(descriptor);
            let policy: serde_json::Value = serde_json::from_slice(content)?;
            let runtimes = policy["runtimes"].as_array().ok_or(Error::Invalid)?;
            let [runtime] = runtimes.as_slice() else { return Err(Error::Incompatible); };
            claude_acceptance = runtime.get("mcp_acceptance").filter(|value| value.is_object()).cloned();
        }
        artifacts.insert(&artifact.id, hex::encode(artifact.sha256.0));
    }
    Ok(serde_json::json!({
        "schema_version": 1, "arch": arch_text(arch), "version": crate::version_text(context.version),
        "root_sha256": hex::encode(pin.0), "bundle_sha256": hex::encode(verified.bundle_sha256.0),
        "generation_sha256": hex::encode(manifest_digest(&verified.manifest_bytes).0), "artifacts": artifacts,
        "claude_acceptance": claude_acceptance.ok_or(Error::Incompatible)?,
        "external_claude": external_claude.ok_or(Error::Incompatible)?,
    }))
}

// ---------------------------------------------------------------- state machine

/// Step 1: dumpable 0, NNP, umask 077; real AND effective uid 0; compiled pin present.
fn harden_and_configure() -> Result<Config> {
    super::harden()?;
    super::require_root()?;
    #[cfg(duduclaw_test_root)]
    require_disposable_test_host()?;
    Ok(Config { context: Context::production()?, paths: Paths::production() })
}

pub(crate) fn verify_and_stage_with(config: &Config, mode: BootstrapMode, step: &mut Step) -> Result<Staged> {
    verify_and_stage_reporting(config, mode, step, &mut None)
}

/// [`verify_and_stage_with`] that also reports which step-2 rule refused (set
/// only when [`precondition_rule`] refuses; used for the hint, never the code).
fn verify_and_stage_reporting(config: &Config, mode: BootstrapMode, step: &mut Step,
    precondition: &mut Option<PreconditionRefusal>) -> Result<Staged> {
    *step = Step::Preconditions;
    let resume = preconditions(&config.paths, mode, precondition)?;
    *step = Step::OpenInbox;
    let Inbox { tar, tar_size, side } = open_inbox(&config.paths, &config.context)?;
    *step = Step::Seal;
    let image = SealedImage::copy_from(&tar, tar_size)?;
    drop(tar); // From here on only the sealed memfd is used, never the path.
    let verified = verify_bundle(image.bytes(), &side, &config.context, step)?;
    // Deferred half of step 2: the generation is known only after step 8.
    let generation = manifest_digest(&verified.manifest_bytes);
    if resume.is_some_and(|expected| expected != generation) {
        *step = Step::Preconditions;
        return Err(Error::Maintenance);
    }
    // Anti-rollback (part of accepting the manifest), per mode: see check_history.
    // Refused here before anything is created; `stage` re-checks under the acceptance
    // locks ([`AcceptanceLocks`]) and durably records the high-water mark before
    // staging (and so before step 11).
    *step = Step::Manifest;
    check_history(&read_history(&config.paths)?, mode, resume, &verified.manifest,
        &high_water_of(&verified, generation), config.context.now)?;
    *step = Step::Stage;
    let receipt = if resume == Some(generation) {
        let (receipt, _) = open_stage_at(&config.paths.protected, generation, &config.context)?;
        if receipt.bundle_sha256 != verified.bundle_sha256
            || receipt.authorization_sha256 != verified.authorization_sha256
            || receipt.artifacts != verified.manifest.artifacts {
            return Err(Error::Signature);
        }
        check_publish(&read_history(&config.paths)?, &receipt, &verified.manifest, config.context.now)?;
        receipt
    } else {
        stage(&config.paths, &config.context, mode, resume, image.bytes(), &verified)?
    };
    let gateway = verified.manifest.artifacts.iter().find(|a| a.install_target == InstallTarget::Gateway)
        .cloned().ok_or(Error::Signature)?;
    Ok(Staged { receipt, version: verified.manifest.version, gateway })
}

// Step 2 ------------------------------------------------------------------------

/// Only NotFound proves absence (same rule as duduclaw-core `isolation_install`).
fn present(path: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

fn require_unused_host(paths: &Paths) -> Result<()> {
    const LEGACY_RESIDUE: &[&str] = &[
        "var/lib/duduclaw",
        "var/lib/duduclaw-protected/root.key",
        "var/lib/duduclaw-protected/fresh-install-pending",
        "opt/duduclaw/bin/duduclaw",
        "usr/local/libexec/duduclaw/protected-launcher",
        "etc/systemd/system/duduclaw-gateway.service",
    ];
    if LEGACY_RESIDUE.iter().any(|path| present(&paths.facts_root.join(path)))
        || nix::unistd::User::from_name("duduclaw").map_err(super::transport::errno)?.is_some() {
        return Err(Error::Maintenance);
    }
    Ok(())
}
pub(crate) fn facts_present(root: &Path) -> Vec<&'static str> {
    ISOLATION_FACTS.iter().copied().filter(|fact| present(&root.join(fact.trim_start_matches('/')))).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshPhase { Prepared, Configuring, Services, Committed }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Journal {
    schema_version: u16,
    mode: BootstrapMode,
    generation: String,
    committed: bool,
    phase: FreshPhase,
    options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host: Option<Sha256Digest>,
}
impl Journal {
    fn digest(&self) -> Result<Sha256Digest> { parse_digest(&self.generation) }
    fn validate(&self) -> Result<()> {
        if self.schema_version != 2 || self.mode != BootstrapMode::Install
            || self.committed != (self.phase == FreshPhase::Committed)
            || (self.host.is_none() && self.phase != FreshPhase::Prepared)
            || !forwarded_tail_allowed(self.mode, &self.options) {
            return Err(Error::Maintenance);
        }
        self.digest()?;
        Ok(())
    }
}
fn read_journal(protected: &Path) -> Result<Option<Journal>> {
    let Some(dir) = optional(Directory::open(protected))? else { return Ok(None); };
    if mode_of(&dir)? != 0o700 { return Err(Error::Maintenance); }
    let Some(bytes) = read_private_file(&dir, BOOTSTRAP_JOURNAL, MAX_JOURNAL_BYTES as u64)? else {
        return Ok(None);
    };
    let journal: Journal = serde_json::from_slice(&bytes)?;
    journal.validate()?;
    Ok(Some(journal))
}

/// Retain the installer lock across service effects. The updater and selector
/// use their own locks. The installer must quiesce its services before retrying
/// a step that writes updater state.
pub struct FreshTransaction {
    _lock: File,
    directory: Directory,
    journal: Journal,
    receipt: StageReceipt,
    files: StagedFiles,
}

impl FreshTransaction {
    pub fn open(mode: BootstrapMode, generation: Sha256Digest, options: &[String]) -> Result<Self> {
        let config = harden_and_configure()?;
        if mode == BootstrapMode::Upgrade || !forwarded_tail_allowed(mode, options) { return Err(Error::Invalid); }
        let directory = Directory::open(&config.paths.protected)?;
        let lock = open_lock(&directory, "bootstrap-run.lock", &[])?;
        flock_until(&lock, Instant::now() + LOCK_WAIT)?;
        let host = manifest_digest(&Directory::open(Path::new("/etc"))?.bytes("machine-id", 128)?);
        let (receipt, files) = open_stage_at(&config.paths.protected, generation, &config.context)?;
        if receipt.mode != BootstrapMode::Install || files.manifest.version != config.context.version {
            return Err(Error::Signature);
        }
        let gateway = files.manifest.artifacts.iter().find(|a| a.install_target == InstallTarget::Gateway)
            .ok_or(Error::Signature)?;
        verify_sealed_gateway(File::open("/proc/self/exe")?, gateway)?;
        let existing = read_journal(&config.paths.protected)?;
        let journal = if let Some(journal) = existing {
            check_publish(&read_history(&config.paths)?, &receipt, &files.manifest, config.context.now)?;
            if journal.committed || journal.digest()? != generation
                || journal.host.is_some_and(|bound| bound != host)
                || (mode == BootstrapMode::Install && options != journal.options) {
                return Err(Error::Maintenance);
            }
            if journal.phase == FreshPhase::Prepared { require_unused_host(&config.paths)?; }
            journal
        } else {
            if mode != BootstrapMode::Install { return Err(Error::Maintenance); }
            let stages = directory.child(STAGE_DIRECTORY)?;
            let locks = AcceptanceLocks::acquire(&config.paths, &directory, &stages, LOCK_WAIT)?;
            require_unused_host(&config.paths)?;
            if !facts_present(&config.paths.facts_root).is_empty() { return Err(Error::Maintenance); }
            let history = read_history_locked(&config.paths, &locks)?;
            if history.floor.is_some() || history.pending.is_some() || history.state.is_some() || history.ledger.is_some() {
                return Err(Error::Maintenance);
            }
            check_publish(&history, &receipt, &files.manifest, config.context.now)?;
            let journal = Journal { schema_version: 2, mode, generation: hex::encode(generation.0),
                committed: false, phase: FreshPhase::Prepared, options: options.to_vec(), host: Some(host) };
            directory.atomic_json(BOOTSTRAP_JOURNAL, &journal)?;
            journal
        };
        let mut transaction = Self { _lock: lock, directory, journal, receipt, files };
        if transaction.journal.host.is_none() {
            let mut journal = transaction.journal.clone();
            journal.host = Some(host);
            transaction.write(journal)?;
        }
        Ok(transaction)
    }

    pub fn phase(&self) -> FreshPhase { self.journal.phase }
    pub fn options(&self) -> &[String] { &self.journal.options }
    pub fn manifest(&self) -> &ReleaseManifest { &self.files.manifest }
    pub fn receipt(&self) -> &StageReceipt { &self.receipt }
    pub fn artifact_file(&self, artifact: &ReleaseArtifact) -> Result<File> {
        if !self.files.manifest.artifacts.contains(artifact) { return Err(Error::Signature); }
        let mut file = verify_fd(self.files.artifacts.read(&artifact.id)?, artifact.size_bytes, artifact.sha256)?;
        file.seek(SeekFrom::Start(0))?;
        Ok(file)
    }
    pub fn register_claude(&self, downloader: &super::download::Downloader) -> Result<()> {
        super::external_runtime::register(self, downloader)
    }
    pub fn cancel_preparation(&self) -> Result<()> {
        if self.phase() != FreshPhase::Prepared { return Err(Error::Maintenance); }
        self.directory.remove(BOOTSTRAP_JOURNAL)
    }
    pub fn advance(&mut self, next: FreshPhase) -> Result<()> {
        if !matches!((self.phase(), next), (FreshPhase::Prepared, FreshPhase::Configuring)
            | (FreshPhase::Configuring, FreshPhase::Services)
            | (FreshPhase::Services, FreshPhase::Committed)) {
            return Err(Error::Maintenance);
        }
        let mut journal = self.journal.clone();
        journal.phase = next;
        journal.committed = next == FreshPhase::Committed;
        self.write(journal)
    }
    fn write(&mut self, journal: Journal) -> Result<()> {
        journal.validate()?;
        self.directory.atomic_json(BOOTSTRAP_JOURNAL, &journal)?;
        if read_journal(Path::new(PROTECTED_ROOT))?.as_ref() != Some(&journal) { return Err(Error::Maintenance); }
        self.journal = journal;
        Ok(())
    }
}

/// Check the generation-specific marker written by the verified fresh installer.
/// Absence selects the established managed path. An invalid marker fails closed.
pub fn fresh_marker() -> Result<Option<Sha256Digest>> {
    let Some(directory) = optional(Directory::open(Path::new("/etc/duduclaw")))? else { return Ok(None); };
    let Some(mut file) = optional(directory.read("fresh-claude-v4"))? else { return Ok(None); };
    if file.metadata()?.permissions().mode() & 0o7777 != 0o444 || file.metadata()?.len() != 65 {
        return Err(Error::Maintenance);
    }
    let mut bytes = [0; 65];
    file.read_exact(&mut bytes)?;
    if bytes[64] != b'\n' { return Err(Error::Maintenance); }
    Ok(Some(parse_digest(std::str::from_utf8(&bytes[..64]).map_err(|_| Error::Maintenance)?)?))
}

/// No fact may exist unless R3's journal records an uncommitted run (of the same
/// mode, except for rollback); its generation must equal the one verified later.
/// A refusal reports `Error::Maintenance` (MaintenanceRequired) whatever the
/// sub-case; the sub-case is written to `refused` for the hint only.
fn preconditions(paths: &Paths, mode: BootstrapMode, refused: &mut Option<PreconditionRefusal>)
    -> Result<Option<Sha256Digest>> {
    let journal = read_journal(&paths.protected)?;
    if journal.is_none() && mode != BootstrapMode::Upgrade { require_unused_host(paths)?; }
    let facts = !facts_present(&paths.facts_root).is_empty();
    precondition_rule(journal.as_ref(), facts, mode).map_err(|case| {
        *refused = Some(case);
        case.error()
    })
}

/// Pure step-2 rule. Rollback is authority only to undo the in-progress run: it
/// needs an uncommitted journal and is bound to that journal's exact generation
/// (checked after step 8), and it never stages anything new (see `stage`). No
/// emergency authorization exists for the bootstrap path (plan §4.1/§4.3), so an
/// ordinary migration authorization can never move a host to another generation.
/// A refusal names its sub-case; every sub-case is `Error::Maintenance` to the caller.
pub(crate) fn precondition_rule(journal: Option<&Journal>, facts: bool, mode: BootstrapMode)
    -> std::result::Result<Option<Sha256Digest>, PreconditionRefusal> {
    match journal {
        Some(journal) if journal.committed => Err(PreconditionRefusal::CompletedInstallation),
        Some(journal) if mode != BootstrapMode::Rollback && journal.mode != mode => Err(PreconditionRefusal::NotResumable),
        Some(journal) => journal.digest().map(Some).map_err(|_| PreconditionRefusal::NotResumable),
        None if mode == BootstrapMode::Rollback => Err(PreconditionRefusal::NotResumable),
        None if facts => Err(PreconditionRefusal::NotResumable),
        None => Ok(None),
    }
}

// Anti-rollback (deferred part of step 8) ----------------------------------------

/// Root-owned history that bounds which release may be staged. `None` = absent.
pub(crate) struct History {
    pub floor: Option<ReleaseVersion>,
    pub pending: Option<ReleaseVersion>,
    pub high_water: Option<HighWater>,
    pub state: Option<State>,
    pub ledger: Option<TrustLedger>,
}

fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The floor file format written by duduclaw-cli `record_floor`/`prepare_version`:
/// one stable `X.Y.Z`, no prefix, no whitespace or newline. Anything else refuses.
pub(crate) fn parse_version_file(bytes: &[u8]) -> Result<ReleaseVersion> {
    if bytes.is_empty() || !bytes.iter().all(|b| b.is_ascii_digit() || *b == b'.') { return Err(Error::Maintenance); }
    crate::parse_version(std::str::from_utf8(bytes).map_err(|_| Error::Maintenance)?).map_err(|_| Error::Maintenance)
}

/// Same rules as duduclaw-cli `protected_linux_install::read_version_file` (regular
/// file, no symlink, root:root, exactly 0600, one link, at most 128 bytes), read
/// through the verified directory fd instead of a pathname.
fn read_version_file(dir: &Directory, name: &str) -> Result<Option<ReleaseVersion>> {
    let Some(bytes) = read_private_file(dir, name, MAX_VERSION_FILE_BYTES)? else { return Ok(None) };
    parse_version_file(&bytes).map(Some)
}
/// Regular root-owned file, exactly 0600, one link, at most `limit` bytes, read
/// through the verified directory fd. NotFound = `None`; anything else refuses.
fn read_private_file(dir: &Directory, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    let Some(file) = optional(dir.read(name))? else { return Ok(None) };
    let metadata = file.metadata()?;
    if metadata.permissions().mode() & 0o7777 != 0o600 || metadata.len() > limit {
        return Err(Error::Maintenance);
    }
    let mut bytes = Vec::new();
    Read::take(&file, limit + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Invalid)? != metadata.len() { return Err(Error::Maintenance); }
    Ok(Some(bytes))
}
/// Strict: size-bounded, `deny_unknown_fields`, schema 1. Corrupt = refuse, never absent.
pub(crate) fn parse_high_water(bytes: &[u8]) -> Result<HighWater> {
    let record: HighWater = serde_json::from_slice(bytes).map_err(|_| Error::Maintenance)?;
    if record.schema_version != 1 { return Err(Error::Maintenance); }
    Ok(record)
}
fn read_high_water(dir: &Directory) -> Result<Option<HighWater>> {
    read_private_file(dir, BOOTSTRAP_HIGH_WATER, MAX_HIGH_WATER_BYTES)?.map(|bytes| parse_high_water(&bytes)).transpose()
}

/// Read the version floor/pending files and the bootstrap high-water record
/// (protected root, 0700) and the updater's state.json/trust-ledger.json (state
/// root, 0700) through the existing dirfd readers (`files::Directory`, the same
/// `json` reader the launcher and `trust_admin::ledger` use). Only NotFound means
/// absent; unreadable or corrupt content refuses.
pub(crate) fn read_history(paths: &Paths) -> Result<History> {
    let (floor, pending, high_water) = match optional(Directory::open(&paths.protected))? {
        None => (None, None, None),
        Some(dir) => {
            if mode_of(&dir)? != 0o700 { return Err(Error::Maintenance); }
            (read_version_file(&dir, VERSION_FLOOR)?, read_version_file(&dir, VERSION_PENDING)?, read_high_water(&dir)?)
        }
    };
    let (state, ledger) = match optional(Directory::open(&paths.state_root))? {
        None => (None, None),
        Some(dir) => {
            if mode_of(&dir)? != 0o700 { return Err(Error::Maintenance); }
            (optional(dir.json::<State>(UPDATER_STATE))?, optional(dir.json::<TrustLedger>(UPDATER_LEDGER))?)
        }
    };
    Ok(History { floor, pending, high_water, state, ledger })
}

/// The high-water record this bundle would set.
pub(crate) fn high_water_of(verified: &Verified, generation: Sha256Digest) -> HighWater {
    HighWater { schema_version: 1, version: verified.manifest.version, serial: verified.manifest.serial,
        digest: generation, bundle_sha256: verified.bundle_sha256 }
}

/// Pure anti-rollback rule. `candidate` is this bundle's record ([`high_water_of`]);
/// `resume` is the uncommitted R3 journal's generation, already proven equal to
/// `candidate.digest` (step 2, deferred half).
/// - Every recorded version (version-floor, version-pending, the high-water record,
///   the updater state's committed floor): a lower version refuses, and an EQUAL
///   version is accepted only as the exact bundle already recorded for it — the
///   identical high-water record, the generation the updater state commits, or the
///   journal's generation (resume of the same bundle).
/// - High-water record: any other bundle needs a strictly higher version AND serial.
/// - Updater state: `State::check_manifest` (version above the committed floor,
///   serial above the committed one, never below the highest accepted serial)
///   unless it already commits this exact generation; a trust ledger must validate
///   and cannot exist without its state (`trust_admin::ledger`).
/// - Mode `Upgrade` migrates a single-binary protected host, identified by its
///   version floor (design §10.0 item 2): a missing floor refuses. On that host the
///   updater state is absent by definition (§10.0 item 3), so its absence is the
///   first-migration case; acceptance there rests on the root-threshold
///   BundleAuthorization of exactly this bundle digest (step 7) and is recorded as
///   the high-water mark before anything runs. Unreadable or corrupt history never
///   counts as absent (`read_history`).
/// - Mode `Install` (fresh host) has no history to compare on first contact; the
///   same authorization binding and high-water record apply.
/// - Mode `Rollback` is bound to the journal's generation and records nothing.
pub(crate) fn check_history(history: &History, mode: BootstrapMode, resume: Option<Sha256Digest>,
    manifest: &ReleaseManifest, candidate: &HighWater, now: u64) -> Result<()> {
    let digest = candidate.digest;
    if candidate.schema_version != 1 || candidate.version != manifest.version || candidate.serial != manifest.serial {
        return Err(Error::Invalid);
    }
    let state_commits = history.state.as_ref().is_some_and(|state| state.committed_digest == digest
        && state.serial == manifest.serial && state.floor == manifest.version && state.product == manifest.product
        && state.arch == manifest.arch);
    let recorded = history.high_water.as_ref() == Some(candidate) || resume == Some(digest) || state_commits;
    if let Some(high) = &history.high_water {
        if high.schema_version != 1 { return Err(Error::Maintenance); }
        if raised_high_water(Some(high), candidate).is_err() { return Err(Error::Rollback); }
    }
    for bound in [history.floor, history.pending].into_iter().flatten() {
        if manifest.version < bound || (manifest.version == bound && !recorded) { return Err(Error::Rollback); }
    }
    if let Some(ledger) = &history.ledger {
        ledger.current(now)?;
        if history.state.is_none() { return Err(Error::Maintenance); }
    }
    if let Some(state) = &history.state {
        state.validate()?;
        if !state_commits { state.check_manifest(manifest, digest, now)?; }
    }
    if mode == BootstrapMode::Upgrade && history.floor.is_none() { return Err(Error::Maintenance); }
    Ok(())
}

/// The high-water record only moves forward: the identical record needs no write
/// (`None`); any other must be strictly newer in version AND serial, else refused.
pub(crate) fn raised_high_water(recorded: Option<&HighWater>, candidate: &HighWater) -> Result<Option<HighWater>> {
    match recorded {
        Some(old) if old == candidate => Ok(None),
        Some(old) if candidate.version <= old.version || candidate.serial <= old.serial => Err(Error::Rollback),
        _ => Ok(Some(*candidate)),
    }
}

/// Locks held from the final anti-rollback re-read until this bundle is staged
/// (install/upgrade) or the staged generation is re-verified (rollback).
///
/// LOCK ORDER — the only order used in this crate; acquired 1 → 3, released 3 → 1
/// (fields drop in declaration order, so `state` goes first and `stage` last):
///   1. `<protected>/bootstrap/update.lock` — the stage lock; taken only by this
///      verifier (acceptance and rollback) and by the creator of the state root.
///   2. `<protected>/version-lock` ([`VERSION_LOCK`]) — duduclaw-cli
///      `protected_linux_install::version_lock` holds it (blocking LOCK_EX) for the whole
///      of install / uninstall / upgrade, which write version-floor and version-pending
///      (`prepare_version`, `record_floor`, also from protected_linux_upgrade.rs).
///   3. `<state_root>/update.lock`, when the state root exists — `files::Directory::lock`
///      (LOCK_EX|LOCK_NB) held by every updater-state writer (service, launcher,
///      trust_init, trust_admin, emergency, bootstrap) and by the CLI's
///      `parse_runtime_tree`.
/// Creating the state root: when it does not exist there is no lock 3 to hold, so its
/// creator must be serialised with acceptance by locks that exist beforehand. The one
/// creator in this crate, `trust_init::publish`, goes through
/// [`create_state_root_locked`]: lock 1, then lock 2 (bounded, like acceptance), then
/// lock 3 if the root already exists, then its acceptance re-check
/// ([`reverify_for_publish`]: stage, history, exact high-water record), and only if
/// that passes create the root (0700) and take its lock 3 (LOCK_NB); all held until it
/// returns. A refused re-check therefore creates no state root.
/// The CLI's install creates it (`protected_linux_layout::DIRECTORIES`) while holding
/// lock 2, which acceptance holds too. As a second line of defence acceptance still
/// refuses (`Busy`) when a root that was absent when its locks were taken exists after
/// the history re-read or after the decision ([`read_unless_state_root_appeared`]).
/// Deadlock check: lock 1 is only ever taken first, while holding nothing, with a
/// bounded wait (acceptance, rollback, the state-root creator). No writer takes an
/// earlier lock while holding a later one: the nested writers take 2 then 3 (CLI
/// install → parse_runtime_tree) or 1, 2, 3 (acceptance, rollback, the creator). Every
/// lock-3 holder except acceptance and rollback fails instead of waiting (LOCK_NB), and
/// those two wait for it only within their deadline. So no cycle can form, and every
/// wait in this crate ends (`Busy`). flock is per open file description: a caller that
/// already holds lock 1 or 2 through another description (e.g. the CLI's version_lock)
/// and then enters acceptance or the creator waits for itself and is refused (`Busy`)
/// after [`LOCK_WAIT`]; it never proceeds unlocked.
/// All three are taken with exclusive flock on the writers' own lock files, opened
/// through the verified dirfds (openat2, O_NOFOLLOW, no symlinks), within one bounded
/// deadline ([`LOCK_WAIT`]): a lock that cannot be had in time refuses (`Busy`), never
/// proceeds unlocked.
struct AcceptanceLocks { state: Option<File>, _version: File, _stage: File }
impl AcceptanceLocks {
    fn acquire(paths: &Paths, protected: &Directory, stages: &Directory, wait: Duration) -> Result<Self> {
        let deadline = Instant::now() + wait;
        let (stage, version) = outer_locks(protected, stages, deadline)?;
        let state = match optional(Directory::open(&paths.state_root))? {
            None => None,
            Some(dir) => {
                if mode_of(&dir)? != 0o700 { return Err(Error::Maintenance); }
                let lock = open_lock(&dir, UPDATE_LOCK, &[UPDATER_STATE, UPDATER_LEDGER])?;
                flock_until(&lock, deadline)?;
                Some(lock)
            }
        };
        Ok(Self { state, _version: version, _stage: stage })
    }
}

/// Locks 1 → 2 of LOCK ORDER ([`AcceptanceLocks`]), each within `deadline`.
fn outer_locks(protected: &Directory, stages: &Directory, deadline: Instant) -> Result<(File, File)> {
    let stage = open_lock(stages, UPDATE_LOCK, &[])?;
    flock_until(&stage, deadline)?;
    let version = open_lock(protected, VERSION_LOCK, &[VERSION_FLOOR, VERSION_PENDING])?;
    flock_until(&version, deadline)?;
    Ok((stage, version))
}

/// What the creator of the state root holds (LOCK ORDER, [`AcceptanceLocks`]): the
/// state root itself and locks 3, 2, 1, released in that order (declaration order).
pub(crate) struct StateRootLocks { pub state: Directory, _state_lock: File, _version: File, _stage: File }

/// Create (or open) the state root only under the bootstrap acceptance locks, and only
/// after `accept` passed under them: lock 1 (`<protected>/bootstrap/update.lock`),
/// lock 2 (`<protected>/version-lock`), lock 3 (`files::Directory::lock`) when the
/// root already exists (so `accept` reads its files serialised with their writers),
/// then `accept`, then — if the root was absent — the root (root 0700, any other mode
/// refused) and its lock 3. When `accept` refuses, nothing but missing lock files is
/// created (and no state root). `protected` must already hold the verified stage
/// directory. flock is per open file description: a caller that already holds lock 1
/// or 2 (e.g. the CLI installer inside its `version_lock`) waits for itself and is
/// refused (`Busy`) after [`LOCK_WAIT`] — it must not call this (nor `trust_init::publish`).
pub(crate) fn create_state_root_locked<T>(protected: &Path, state_root: &Path, accept: impl FnOnce() -> Result<T>)
    -> Result<(StateRootLocks, T)> {
    create_state_root_locked_until(protected, state_root, Instant::now() + LOCK_WAIT, accept)
}

fn create_state_root_locked_until<T>(protected: &Path, state_root: &Path, deadline: Instant,
    accept: impl FnOnce() -> Result<T>) -> Result<(StateRootLocks, T)> {
    let protected = Directory::open(protected)?;
    if mode_of(&protected)? != 0o700 { return Err(Error::Maintenance); }
    let stages = protected.child(STAGE_DIRECTORY)?;
    if mode_of(&stages)? != 0o700 { return Err(Error::Maintenance); }
    let (parent, name) = open_parent(state_root)?;
    accept_then_create(
        || {
            let (stage, version) = outer_locks(&protected, &stages, deadline)?;
            let existing = match optional(parent.child(&name))? {
                None => None,
                Some(dir) => {
                    if mode_of(&dir)? != 0o700 { return Err(Error::Maintenance); }
                    let lock = dir.lock()?;
                    Some((dir, lock))
                }
            };
            Ok((stage, version, existing))
        },
        |_| accept(),
        |(stage, version, existing): (File, File, Option<(Directory, File)>)| {
            let (state, state_lock) = match existing {
                Some(pair) => pair,
                None => {
                    // Absent when the locks were taken and nobody else may create it under
                    // locks 1+2: a root that appeared anyway was not serialised with us.
                    if optional(parent.child(&name))?.is_some() { return Err(Error::Busy); }
                    let state = ensure_dir(&parent, &name, 0o700)?;
                    let lock = state.lock()?;
                    (state, lock)
                }
            };
            Ok(StateRootLocks { state, _state_lock: state_lock, _version: version, _stage: stage })
        })
}

/// Ordering of [`create_state_root_locked`]: take the locks, run the re-check under
/// them, and only when it passes create anything (`create` consumes the guard).
/// Generic only so the ordering is unit-testable.
pub(crate) fn accept_then_create<G, T, S>(lock: impl FnOnce() -> Result<G>, accept: impl FnOnce(&G) -> Result<T>,
    create: impl FnOnce(G) -> Result<S>) -> Result<(S, T)> {
    let guard = lock()?;
    let value = accept(&guard)?;
    Ok((create(guard)?, value))
}

/// The pure publish rule (`trust_init::publish`, R1-1): the staged generation may be
/// published only while it is still the newest accepted bundle — the high-water record
/// must be EXACTLY this stage's (version, serial, generation digest, bundle digest) —
/// and the full anti-rollback rule (`check_history`) still accepts it in the mode it
/// was staged in. A newer acceptance after the receipt (higher mark), a missing or
/// different record, or a rollback receipt refuses.
pub(crate) fn check_publish(history: &History, receipt: &StageReceipt, manifest: &ReleaseManifest, now: u64)
    -> Result<()> {
    if receipt.schema_version != 1 || receipt.mode == BootstrapMode::Rollback { return Err(Error::Maintenance); }
    if receipt.artifacts != manifest.artifacts { return Err(Error::Signature); }
    let candidate = HighWater { schema_version: 1, version: manifest.version, serial: manifest.serial,
        digest: receipt.manifest_digest, bundle_sha256: receipt.bundle_sha256 };
    if history.high_water.as_ref() != Some(&candidate) { return Err(Error::Rollback); }
    check_history(history, receipt.mode, None, manifest, &candidate, now)
}

/// `trust_init::publish`'s re-check, run by [`create_state_root_locked`] under locks
/// 1–3 before anything is created: re-open and fully re-verify the stage from disk
/// (`check_stage`), require it to equal the caller's receipt, re-read the history and
/// apply [`check_publish`]. Returns the re-verified staged files.
pub(crate) fn reverify_for_publish(protected: &Path, state_root: &Path, stage: &StageReceipt, context: &Context)
    -> Result<StagedFiles> {
    let (receipt, staged) = open_stage_at(protected, stage.manifest_digest, context)?;
    if receipt != *stage { return Err(Error::Signature); }
    let paths = Paths { inbox: String::new(), protected: protected.to_path_buf(), facts_root: PathBuf::from("/"),
        state_root: state_root.to_path_buf() };
    check_publish(&read_history(&paths)?, &receipt, &staged.manifest, context.now)?;
    Ok(staged)
}

/// Open the lock file `name` in `dir` the way its writers do. Writers create a lock
/// before the first file it guards and never remove it, so a missing lock beside any
/// `guarded` file refuses; otherwise a missing lock is created (O_EXCL, 0600; an
/// existing one is opened instead). Symlinks and other non-regular files refuse
/// (openat2 O_NOFOLLOW + `files` owner checks), as does anything but root:root, one
/// link and exactly 0600 (the CLI's `version_lock` rule).
fn open_lock(dir: &Directory, name: &str, guarded: &[&str]) -> Result<File> {
    let file = match dir.read(name) {
        Ok(file) => file,
        Err(error) if missing(&error) => {
            for guarded in guarded {
                if optional(dir.read(guarded))?.is_some() { return Err(Error::Maintenance); }
            }
            match dir.create(name) {
                Ok(file) => file,
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => dir.read(name)?,
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    if file.metadata()?.permissions().mode() & 0o7777 != 0o600 { return Err(Error::Maintenance); }
    Ok(file)
}

/// Exclusive flock, polled until `deadline`; `Busy` when it is still held then.
pub(crate) fn flock_until(file: &File, deadline: Instant) -> Result<()> {
    loop {
        // SAFETY: scalar flock on a live descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 { return Ok(()); }
        let error = std::io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EWOULDBLOCK | libc::EINTR)) { return Err(error.into()); }
        let now = Instant::now();
        if now >= deadline { return Err(Error::Busy); }
        std::thread::sleep(LOCK_POLL.min(deadline - now));
    }
}

/// Serialised acceptance: take every lock first (`lock`, in LOCK ORDER), then re-read
/// the history and decide/record (`accept`) — closing the window between the unlocked
/// check and the high-water write. The guard is returned so the caller holds the
/// locks until staging is complete. Generic only so the ordering is unit-testable.
pub(crate) fn accept_locked<G>(lock: impl FnOnce() -> Result<G>, read: impl FnOnce(&G) -> Result<History>,
    accept: impl FnOnce(&History) -> Result<()>) -> Result<G> {
    let guard = lock()?;
    let history = read(&guard)?;
    accept(&history)?;
    Ok(guard)
}

/// Rollback under the same acceptance locks (LOCK ORDER): take them, re-read the
/// history and re-run the anti-rollback check (`check`; rollback records nothing),
/// then re-verify the already staged generation (`reverify`) while they are still
/// held; they are released only after it returns. Generic only so the ordering is
/// unit-testable.
pub(crate) fn rollback_locked<G, T>(lock: impl FnOnce() -> Result<G>, read: impl FnOnce(&G) -> Result<History>,
    check: impl FnOnce(&History) -> Result<()>, reverify: impl FnOnce(&G) -> Result<T>) -> Result<T> {
    let guard = accept_locked(lock, read, check)?;
    let result = reverify(&guard);
    drop(guard);
    result
}

/// `read_history` under [`AcceptanceLocks`] ([`read_unless_state_root_appeared`]).
fn read_history_locked(paths: &Paths, locks: &AcceptanceLocks) -> Result<History> {
    read_unless_state_root_appeared(locks.state.is_some(), &paths.state_root, || read_history(paths))
}

/// Second line of defence (LOCK ORDER): `state_locked` says whether the state root
/// existed, and so had its update.lock taken, when the acceptance locks were taken.
/// A root that was absent then but exists after `read` has a writer this run did not
/// serialise with: refuse (`Busy`). Checked after the read, so a root created at any
/// point up to then is caught; `stage` repeats it after the decision.
pub(crate) fn read_unless_state_root_appeared<T>(state_locked: bool, state_root: &Path,
    read: impl FnOnce() -> Result<T>) -> Result<T> {
    let value = read()?;
    if !state_locked && present(state_root) { return Err(Error::Busy); }
    Ok(value)
}

/// Durably raise the high-water record with `atomic_json` (temp file, fsync,
/// renameat2, directory fsync) and read it back. Called only from `accept_locked`,
/// before the stage is written or reused, so before step 11.
fn record_high_water(protected: &Directory, history: &History, candidate: &HighWater) -> Result<()> {
    if let Some(raised) = raised_high_water(history.high_water.as_ref(), candidate)? {
        protected.atomic_json(BOOTSTRAP_HIGH_WATER, &raised)?;
    }
    if read_high_water(protected)?.as_ref() != Some(candidate) { return Err(Error::Maintenance); }
    Ok(())
}

// Step 3 ------------------------------------------------------------------------

struct Stat { mode: u32, nlink: u32, uid: u32, size: u64 }
fn statx(file: &File) -> Result<Stat> {
    let mask = libc::STATX_TYPE | libc::STATX_MODE | libc::STATX_NLINK | libc::STATX_UID | libc::STATX_GID | libc::STATX_SIZE;
    let mut buffer = MaybeUninit::<libc::statx>::zeroed();
    // SAFETY: empty path with AT_EMPTY_PATH describes the live fd; buffer is writable.
    let rc = unsafe { libc::syscall(libc::SYS_statx, file.as_raw_fd(), c"".as_ptr(),
        libc::AT_EMPTY_PATH | libc::AT_STATX_SYNC_AS_STAT, mask, buffer.as_mut_ptr()) };
    if rc != 0 { return Err(std::io::Error::last_os_error().into()); }
    // SAFETY: the successful syscall initialized the structure (zeroed beforehand).
    let stat = unsafe { buffer.assume_init() };
    if stat.stx_mask & mask != mask { return Err(Error::Maintenance); }
    Ok(Stat { mode: u32::from(stat.stx_mode), nlink: stat.stx_nlink, uid: stat.stx_uid, size: stat.stx_size })
}

struct Inbox { tar: File, tar_size: u64, side: SideFiles }

/// The inbox directory is opened once (openat2: no symlinks, no magic links, no
/// mount crossing) and must be root 0700; each member is opened once beneath it.
fn open_inbox(paths: &Paths, context: &Context) -> Result<Inbox> {
    let slash = File::open("/")?;
    let inbox = files::open_at(&slash, &cstring(&paths.inbox)?, libc::O_RDONLY | libc::O_DIRECTORY, 0, true)?;
    let stat = statx(&inbox)?;
    if stat.mode & libc::S_IFMT != libc::S_IFDIR || stat.uid != 0 || stat.mode & 0o7777 != 0o700 {
        return Err(Error::Maintenance);
    }
    let tar_name = context.tar_name();
    let (tar, tar_size) = open_member(&inbox, &tar_name, MAX_MIGRATION_BUNDLE_BYTES)?;
    let minisig = read_member(&inbox, &format!("{tar_name}.minisig"))?;
    let authorization = read_member(&inbox, &format!("{tar_name}.authorization.json"))?;
    let authorization_signatures = read_member(&inbox, &format!("{tar_name}.authorization.json.signatures.json"))?;
    Ok(Inbox { tar, tar_size, side: SideFiles { minisig: String::from_utf8(minisig).map_err(|_| Error::Signature)?,
        authorization, authorization_signatures } })
}
/// Regular file, one link, uid 0, not group/other writable, 0 < size <= limit.
fn open_member(dir: &File, name: &str, limit: u64) -> Result<(File, u64)> {
    // O_NONBLOCK: a FIFO in place of a member must not block before it is refused.
    let file = files::open_at(dir, &cstring(name)?, libc::O_RDONLY | libc::O_NONBLOCK, 0, true)?;
    let stat = statx(&file)?;
    if stat.mode & libc::S_IFMT != libc::S_IFREG || stat.nlink != 1 || stat.uid != 0 || stat.mode & 0o022 != 0
        || stat.size == 0 || stat.size > limit { return Err(Error::Maintenance); }
    Ok((file, stat.size))
}
fn read_member(dir: &File, name: &str) -> Result<Vec<u8>> {
    let (file, size) = open_member(dir, name, MAX_SIDE_FILE_BYTES)?;
    let mut bytes = Vec::new();
    Read::take(&file, MAX_SIDE_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Invalid)? != size { return Err(Error::Maintenance); }
    Ok(bytes)
}

// Step 4 ------------------------------------------------------------------------

fn memfd(name: &std::ffi::CStr, executable: bool) -> Result<File> {
    let base = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    // SAFETY: name is a valid C string; flags are scalar.
    let mut fd = if executable { unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), (base | MFD_EXEC) as libc::c_uint) } } else { -1 };
    if fd < 0 && (!executable || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL)) {
        // Before Linux 6.3 MFD_EXEC is unknown and every memfd is executable.
        // SAFETY: as above.
        fd = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), base as libc::c_uint) };
    }
    if fd < 0 { return Err(std::io::Error::last_os_error().into()); }
    // SAFETY: a fresh, uniquely owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd as RawFd) })
}
/// Add SEAL|SHRINK|GROW|WRITE and read them back.
fn seal(file: &File) -> Result<()> {
    let seals = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
    // SAFETY: scalar fcntl operations on a live fd.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: as above.
    let actual = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
    if actual < 0 || actual & seals != seals { return Err(Error::Maintenance); }
    Ok(())
}

/// Read-only mapping of a sealed memfd holding the bundle. Seals forbid writes and
/// size changes, so the mapped bytes cannot change and access cannot fault.
pub(crate) struct SealedImage { _memfd: File, map: *mut libc::c_void, len: usize }
impl SealedImage {
    fn copy_from(source: &File, size: u64) -> Result<Self> {
        let len = usize::try_from(size).map_err(|_| Error::Invalid)?;
        if len == 0 { return Err(Error::Invalid); }
        let mut memfd = memfd(c"duduclaw-bundle", false)?;
        let mut reader = source;
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut remaining = size;
        while remaining > 0 {
            let cap = usize::try_from(remaining.min(buffer.len() as u64)).map_err(|_| Error::Invalid)?;
            let count = reader.read(buffer.get_mut(..cap).ok_or(Error::Invalid)?)?;
            if count == 0 { return Err(Error::Signature); }
            memfd.write_all(buffer.get(..count).ok_or(Error::Invalid)?)?;
            remaining -= count as u64;
        }
        // The file grew after statx: refuse instead of choosing a length.
        if reader.read(&mut [0u8; 1])? != 0 { return Err(Error::Signature); }
        seal(&memfd)?;
        if memfd.metadata()?.len() != size { return Err(Error::Signature); }
        // SAFETY: maps `len` readable bytes of a live, sealed memfd of exactly that size.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, memfd.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED { return Err(std::io::Error::last_os_error().into()); }
        Ok(Self { _memfd: memfd, map, len })
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is live for &self, `len` bytes long and never written.
        unsafe { std::slice::from_raw_parts(self.map as *const u8, self.len) }
    }
}
impl Drop for SealedImage {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the region mapped in copy_from.
        unsafe { libc::munmap(self.map, self.len); }
    }
}

// Steps 5–8 ---------------------------------------------------------------------

/// Pure verification over the sealed bytes. BOTH halves of the transition dual
/// signature are required: legacy minisign (5) and root threshold authorization (7).
pub(crate) fn verify_bundle(image: &[u8], side: &SideFiles, context: &Context, step: &mut Step) -> Result<Verified> {
    *step = Step::LegacySignature;
    let bundle_size = u64::try_from(image.len()).map_err(|_| Error::Invalid)?;
    if bundle_size == 0 || bundle_size > MAX_MIGRATION_BUNDLE_BYTES { return Err(Error::Invalid); }
    let bundle_sha256 = Sha256Digest(Sha256::digest(image).into());
    bundle::verify_legacy_signature(image, &side.minisig, &context.release_key, &context.trusted_comment())?;

    *step = Step::Root;
    let entries = bundle::read_ustar(image, &Limits::BOOTSTRAP)?;
    let root_bytes = BundleEntries::data(image, entries.root)?.to_vec();
    let root_signature_bytes = BundleEntries::data(image, entries.root_signatures)?.to_vec();
    let root_signatures = signature_list(&root_signature_bytes)?;
    // SHA-256 == compiled pin, 2-of-3 distinct root keys, expiry, revocation.
    let root = crate::trust::verify_root(&root_bytes, &root_signatures, context.pin, context.now)?;

    *step = Step::Authorization;
    let authorization = bundle::verify_authorization(&root, &side.authorization,
        &signature_list(&side.authorization_signatures)?, bundle_sha256, bundle_size, context.arch,
        context.version, context.now)?;

    *step = Step::Manifest;
    let manifest_bytes = BundleEntries::data(image, entries.manifest)?.to_vec();
    let manifest_signature_bytes = BundleEntries::data(image, entries.manifest_signatures)?.to_vec();
    let manifest = crate::publication::authenticate(&root_bytes, &root_signatures, context.pin, &manifest_bytes,
        &signature_list(&manifest_signature_bytes)?, context.arch, context.now)?;
    crate::publication::validate_fresh_manifest(&manifest)?;
    if manifest.version != authorization.version { return Err(Error::Incompatible); }
    entries.check_manifest(&manifest)?;
    let policy = *entries.artifacts.get(crate::publication::POLICY_ENTRY).ok_or(Error::Incompatible)?;
    crate::publication::verified_external_claude(BundleEntries::data(image, policy)?, &manifest)?;
    Ok(Verified { bundle_sha256, bundle_size, authorization_sha256: Sha256Digest(Sha256::digest(&side.authorization).into()),
        entries, root_bytes, root_signature_bytes, manifest_bytes, manifest_signature_bytes, manifest })
}

// Step 9 ------------------------------------------------------------------------

pub(crate) fn mode_of(dir: &Directory) -> Result<u32> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: live directory fd; the buffer is written on success.
    if unsafe { libc::fstat(dir.raw_fd(), stat.as_mut_ptr()) } != 0 { return Err(std::io::Error::last_os_error().into()); }
    // SAFETY: initialized by the successful fstat.
    Ok(unsafe { stat.assume_init() }.st_mode & 0o7777)
}
/// Open a root-owned child directory with exactly `mode`, creating it if absent.
/// An existing directory with another mode is refused, never repaired.
pub(crate) fn ensure_dir(parent: &Directory, name: &str, mode: u32) -> Result<Directory> {
    let dir = match parent.child(name) {
        Ok(dir) => dir,
        Err(error) if missing(&error) => {
            let dir = parent.create_child(name)?;
            // SAFETY: live directory fd; fixed mode.
            if unsafe { libc::fchmod(dir.raw_fd(), mode as libc::mode_t) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            dir.sync()?;
            parent.sync()?;
            dir
        }
        Err(error) => return Err(error),
    };
    if mode_of(&dir)? != mode { return Err(Error::Maintenance); }
    Ok(dir)
}
fn open_parent(path: &Path) -> Result<(Directory, String)> {
    let parent = path.parent().ok_or(Error::Invalid)?;
    let name = path.file_name().and_then(|name| name.to_str()).ok_or(Error::Invalid)?;
    Ok((Directory::open(parent)?, name.to_owned()))
}

fn same_verification(on_disk: &StageReceipt, fresh: &StageReceipt) -> bool {
    let mut normalized = fresh.clone();
    normalized.verified_at_unix = on_disk.verified_at_unix;
    normalized.mode = on_disk.mode;
    normalized == *on_disk
}

/// Remove an interrupted `<hex>.next` (never a published name) with the bounded,
/// link-refusing cleanup of `files::Directory`.
fn remove_partial(stages: &Directory, next: &str) -> Result<()> {
    let dir = match stages.child(next) {
        Ok(dir) => dir,
        Err(error) if missing(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    match dir.child(STAGE_ARTIFACTS) {
        Ok(_) => dir.remove_artifact_directory(STAGE_ARTIFACTS)?,
        Err(error) if missing(&error) => (),
        Err(error) => return Err(error),
    }
    drop(dir);
    stages.remove_artifact_directory(next)
}

fn stage(paths: &Paths, context: &Context, mode: BootstrapMode, resume: Option<Sha256Digest>, image: &[u8],
    verified: &Verified) -> Result<StageReceipt> {
    let generation = manifest_digest(&verified.manifest_bytes);
    let expected = StageReceipt { schema_version: 1, mode, manifest_digest: generation, root_sha256: context.pin,
        bundle_sha256: verified.bundle_sha256, bundle_size: verified.bundle_size,
        authorization_sha256: verified.authorization_sha256, verifier_pin_kind: context.pin_kind,
        verified_at_unix: context.now, artifacts: verified.manifest.artifacts.clone() };
    let candidate = high_water_of(verified, generation);
    let final_name = hex::encode(generation.0);
    if mode == BootstrapMode::Rollback {
        // Rollback never creates or writes a stage, a directory or a record: it only
        // re-verifies the generation the in-progress run already staged (same
        // receipt), or refuses. It takes the same three acceptance locks (LOCK ORDER),
        // re-reads the history and re-runs check_history under them, so an updater
        // that committed a higher floor or state after the unlocked check makes it
        // refuse; the locks are held until the re-verification is complete.
        let protected = Directory::open(&paths.protected)?;
        if mode_of(&protected)? != 0o700 { return Err(Error::Maintenance); }
        let stages = protected.child(STAGE_DIRECTORY)?;
        if mode_of(&stages)? != 0o700 { return Err(Error::Maintenance); }
        return rollback_locked(|| AcceptanceLocks::acquire(paths, &protected, &stages, LOCK_WAIT),
            |locks| read_history_locked(paths, locks),
            |history| check_history(history, mode, resume, &verified.manifest, &candidate, context.now),
            |locks: &AcceptanceLocks| {
                read_unless_state_root_appeared(locks.state.is_some(), &paths.state_root, || Ok(()))?;
                let (receipt, _) = check_stage(&stages.child(&final_name)?, generation, context)?;
                if !same_verification(&receipt, &expected) { return Err(Error::Maintenance); }
                Ok(receipt)
            });
    }
    let (parent, name) = open_parent(&paths.protected)?;
    let protected = ensure_dir(&parent, &name, 0o700)?;
    let stages = ensure_dir(&protected, STAGE_DIRECTORY, 0o700)?;
    // Accepted under all three acceptance locks (LOCK ORDER, `AcceptanceLocks`), held
    // until this function returns, i.e. until the stage is published or reused. The
    // high-water record is durable before the stage is written or reused, so before
    // any bundle byte can be executed (step 11).
    let locks = accept_locked(|| AcceptanceLocks::acquire(paths, &protected, &stages, LOCK_WAIT),
        |locks| read_history_locked(paths, locks),
        |history| {
            check_history(history, mode, resume, &verified.manifest, &candidate, context.now)?;
            record_high_water(&protected, history, &candidate)
        })?;
    // Second line of defence, after the decision: no unserialised state root appeared.
    read_unless_state_root_appeared(locks.state.is_some(), &paths.state_root, || Ok(()))?;
    match stages.child(&final_name) {
        Ok(existing) => {
            // Never overwritten: the whole stage is re-verified and must agree.
            let (receipt, _) = check_stage(&existing, generation, context)?;
            if !same_verification(&receipt, &expected) { return Err(Error::Maintenance); }
            return Ok(receipt);
        }
        Err(error) if missing(&error) => (),
        Err(error) => return Err(error),
    }
    let total = verified.manifest.artifacts.iter().try_fold(0u64, |sum, artifact| sum.checked_add(artifact.size_bytes))
        .ok_or(Error::Invalid)?;
    stages.reserve_space(total)?;
    let next = format!("{final_name}.next");
    remove_partial(&stages, &next)?;
    let dir = stages.create_child(&next)?;
    let artifacts = dir.create_child(STAGE_ARTIFACTS)?;
    for artifact in &verified.manifest.artifacts {
        let entry = *verified.entries.artifacts.get(&artifact.id).ok_or(Error::Signature)?;
        let mut source = BundleEntries::data(image, entry)?;
        let mut output = artifacts.create(&artifact.id)?;
        copy_artifact(&mut source, &mut output, artifact)?;
        output.set_permissions(std::fs::Permissions::from_mode(u32::from(artifact.mode)))?;
        output.sync_all()?;
        drop(output);
        verify_fd(artifacts.read(&artifact.id)?, artifact.size_bytes, artifact.sha256)?;
    }
    artifacts.sync()?;
    let receipt_bytes = serde_json::to_vec(&expected)?;
    for (file, content) in [(bundle::ROOT_ENTRY, verified.root_bytes.as_slice()),
        (bundle::ROOT_SIGNATURES_ENTRY, verified.root_signature_bytes.as_slice()),
        (bundle::MANIFEST_ENTRY, verified.manifest_bytes.as_slice()),
        (bundle::MANIFEST_SIGNATURES_ENTRY, verified.manifest_signature_bytes.as_slice()),
        (STAGE_RECEIPT, receipt_bytes.as_slice())] {
        let mut output = dir.create(file)?;
        output.write_all(content)?;
        output.sync_all()?;
    }
    dir.sync()?;
    let (written, _) = check_stage(&dir, generation, context)?;
    if written != expected { return Err(Error::Maintenance); }
    drop(artifacts);
    drop(dir);
    // renameat2(NOREPLACE) fsyncs the bootstrap directory; then fsync its parent.
    stages.rename(&next, &stages, &final_name, false)?;
    protected.sync()?;
    let (published, _) = check_stage(&stages.child(&final_name)?, generation, context)?;
    if published != expected { return Err(Error::Maintenance); }
    Ok(published)
}

/// Full re-verification of one staging directory: exact file set, root pin and
/// threshold, target signature, receipt binding, every artifact's mode, size, hash.
fn check_stage(dir: &Directory, generation: Sha256Digest, context: &Context) -> Result<(StageReceipt, StagedFiles)> {
    if mode_of(dir)? != 0o700 { return Err(Error::Maintenance); }
    let mut names = dir.entries(8)?;
    names.sort();
    let mut expected = vec![STAGE_ARTIFACTS, bundle::ROOT_ENTRY, bundle::ROOT_SIGNATURES_ENTRY, bundle::MANIFEST_ENTRY,
        bundle::MANIFEST_SIGNATURES_ENTRY, STAGE_RECEIPT];
    expected.sort_unstable();
    if names != expected { return Err(Error::Signature); }
    let root_bytes = dir.bytes(bundle::ROOT_ENTRY, MAX_METADATA_BYTES)?;
    let root_signatures = signature_list(&dir.bytes(bundle::ROOT_SIGNATURES_ENTRY, MAX_SIDE_FILE_BYTES as usize)?)?;
    let manifest_bytes = dir.bytes(bundle::MANIFEST_ENTRY, MAX_METADATA_BYTES)?;
    let manifest_signatures = signature_list(&dir.bytes(bundle::MANIFEST_SIGNATURES_ENTRY, MAX_SIDE_FILE_BYTES as usize)?)?;
    let manifest = crate::publication::authenticate(&root_bytes, &root_signatures, context.pin, &manifest_bytes,
        &manifest_signatures, context.arch, context.now)?;
    crate::publication::validate_fresh_manifest(&manifest)?;
    if manifest_digest(&manifest_bytes) != generation { return Err(Error::Signature); }
    let receipt: StageReceipt = serde_json::from_slice(&dir.bytes(STAGE_RECEIPT, MAX_RECEIPT_BYTES)?)?;
    if receipt.schema_version != 1 || receipt.manifest_digest != generation || receipt.root_sha256 != context.pin
        || receipt.verifier_pin_kind != context.pin_kind || receipt.artifacts != manifest.artifacts
        || receipt.verified_at_unix > context.now || receipt.bundle_size == 0
        || receipt.bundle_size > MAX_MIGRATION_BUNDLE_BYTES { return Err(Error::Signature); }
    let artifacts = dir.child(STAGE_ARTIFACTS)?;
    if mode_of(&artifacts)? != 0o700 { return Err(Error::Maintenance); }
    let mut ids = artifacts.entries(MAX_ARTIFACTS + 1)?;
    ids.sort();
    let mut expected_ids: Vec<&str> = manifest.artifacts.iter().map(|artifact| artifact.id.as_str()).collect();
    expected_ids.sort_unstable();
    if ids != expected_ids { return Err(Error::Signature); }
    for artifact in &manifest.artifacts {
        let file = artifacts.read(&artifact.id)?;
        if file.metadata()?.permissions().mode() & 0o7777 != u32::from(artifact.mode) { return Err(Error::Signature); }
        verify_fd(file, artifact.size_bytes, artifact.sha256)?;
    }
    crate::publication::verified_external_claude(
        &artifacts.bytes(crate::publication::POLICY_ENTRY, 1024 * 1024)?,
        &manifest,
    )?;
    // publication::authenticate accepted exactly one target signature.
    let manifest_signature = manifest_signatures.into_iter().next().ok_or(Error::Signature)?;
    Ok((receipt, StagedFiles { artifacts, root_bytes, root_signatures, manifest_bytes, manifest_signature, manifest }))
}

/// Open and fully re-verify `<protected>/bootstrap/<generation>`.
pub(crate) fn open_stage_at(protected: &Path, generation: Sha256Digest, context: &Context) -> Result<(StageReceipt, StagedFiles)> {
    let protected = Directory::open(protected)?;
    if mode_of(&protected)? != 0o700 { return Err(Error::Maintenance); }
    let stages = protected.child(STAGE_DIRECTORY)?;
    if mode_of(&stages)? != 0o700 { return Err(Error::Maintenance); }
    check_stage(&stages.child(&hex::encode(generation.0))?, generation, context)
}

// Step 10 -----------------------------------------------------------------------

/// Pin, bundle digest and version for the administrator's second comparison with
/// the published values (design §8 step 3). No paths are printed.
fn announce(context: &Context, staged: &Staged) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{} {}", context.pin_kind.label(), hex::encode(context.pin.0))?;
    writeln!(out, "bundle sha256 {}", hex::encode(staged.receipt.bundle_sha256.0))?;
    writeln!(out, "version {}", crate::version_text(staged.version))?;
    writeln!(out, "請把以上三行與官網及授權 console 公布的值再比對一次；任何一項不一致，請立即停止並聯絡原廠。")?;
    out.flush()?;
    Ok(())
}

// Step 11 -----------------------------------------------------------------------

/// Copy a verified executable into a fresh sealed memfd and re-hash the sealed
/// bytes, so what execveat maps is exactly what was verified.
pub(crate) fn sealed_executable(mut source: File, artifact: &ReleaseArtifact) -> Result<File> {
    source.seek(SeekFrom::Start(0))?;
    let mut memfd = memfd(c"duduclaw-gateway", true)?;
    copy_artifact(&mut source, &mut memfd, artifact)?;
    seal(&memfd)?;
    if memfd.metadata()?.len() != artifact.size_bytes { return Err(Error::Signature); }
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut offset = 0u64;
    while offset < artifact.size_bytes {
        let count = memfd.read_at(&mut buffer, offset)?;
        if count == 0 { return Err(Error::Signature); }
        hash.update(buffer.get(..count).ok_or(Error::Invalid)?);
        offset += count as u64;
    }
    if offset != artifact.size_bytes || hash.finalize().as_slice() != artifact.sha256.0 { return Err(Error::Signature); }
    Ok(memfd)
}

/// Mark every descriptor above stderr close-on-exec, then execveat the sealed fd
/// with AT_EMPTY_PATH. fd 0/1/2 are kept (R5's first-administrator link needs the
/// terminal). Returns only the failure; there is no path-based fallback.
/// `argv` and `envp` are NULL-terminated pointer arrays prepared by the caller,
/// so this is allocation-free and usable after fork.
pub(crate) fn exec_sealed(fd: RawFd, argv: &[*const libc::c_char], envp: &[*const libc::c_char]) -> std::io::Error {
    if argv.last().is_none_or(|last| !last.is_null()) || envp.last().is_none_or(|last| !last.is_null()) {
        return std::io::Error::from(std::io::ErrorKind::InvalidInput);
    }
    // SAFETY: scalar arguments only.
    if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC) } != 0 {
        return std::io::Error::last_os_error();
    }
    // SAFETY: NULL-terminated arrays of live C strings; the fd is live.
    unsafe { libc::syscall(libc::SYS_execveat, fd, c"".as_ptr(), argv.as_ptr(), envp.as_ptr(), libc::AT_EMPTY_PATH); }
    std::io::Error::last_os_error()
}

fn exec_gateway(paths: &Paths, staged: &Staged, mode: BootstrapMode, forwarded: &[String])
    -> Result<std::convert::Infallible> {
    if !forwarded_tail_allowed(mode, forwarded) { return Err(Error::Invalid); }
    let gateway = &staged.gateway;
    let generation = hex::encode(staged.receipt.manifest_digest.0);
    let stage = Directory::open(&paths.protected)?.child(STAGE_DIRECTORY)?.child(&generation)?.child(STAGE_ARTIFACTS)?;
    let source = verify_fd(stage.read(&gateway.id)?, gateway.size_bytes, gateway.sha256)?;
    let memfd = sealed_executable(source, gateway)?;
    let args = ["duduclaw", "service", "bootstrap-continue", "--protected-linux", "--mode", mode.as_str(),
        "--generation", generation.as_str()].into_iter().chain(forwarded.iter().map(String::as_str))
        .map(cstring).collect::<Result<Vec<_>>>()?;
    let env = ["PATH=/usr/sbin:/usr/bin:/sbin:/bin", "LANG=C"].into_iter().map(cstring).collect::<Result<Vec<_>>>()?;
    let mut argv: Vec<*const libc::c_char> = args.iter().map(|value| value.as_ptr()).collect();
    argv.push(std::ptr::null());
    let mut envp: Vec<*const libc::c_char> = env.iter().map(|value| value.as_ptr()).collect();
    envp.push(std::ptr::null());
    Err(exec_sealed(memfd.as_raw_fd(), &argv, &envp).into())
}
