//! Fresh signed bootstrap coordinator. Configuration and activation are separate
//! durable phases so retries never republish trust while the updater is running.
use super::*;
use duduclaw_isolation::{
    egress::{DnsRoute, ProfileId},
    ids::{DOWNLOAD_USER, RequestId, SELFTEST_USER, Sha256Digest},
    update::{InstallTarget, ReleaseManifest},
};
use duduclaw_updated::{
    bootstrap_cli::Forwarded,
    linux::{
        bootstrap_verify::{BootstrapMode, FreshPhase, FreshTransaction},
        files::{Directory, copy_artifact, verify_fd},
    },
};
use std::{
    io::Read,
    time::{Duration, Instant},
};

const HOME: &str = "/var/lib/duduclaw";
const DATA: &str = "/var/lib/duduclaw/.duduclaw";
const MARKER: &str = duduclaw_isolation::update::FRESH_CLAUDE_MARKER;
const PARSE_TMPFILES: &str = "/usr/lib/tmpfiles.d/duduclaw-fresh-parse.conf";
const PARSE_TMPFILES_TEXT: &str = "d /run/duduclaw-parse 0755 root root -\nf /run/duduclaw-parse/retirement.lease 0660 root duduclaw - clean\\n\n";
const UPDATER: &str = "duduclaw-updated.service";
const SPAWND: &str = "duduclaw-spawnd.service";
const EGRESS: &str = "duduclaw-egress.service";
const SERVICES: &[&str] = &[
    "duduclaw-egress.socket",
    EGRESS,
    UPDATER,
    "duduclaw-parse.socket",
    "duduclaw-spawnd.socket",
    SPAWND,
    UNIT,
];
const PROGRAMS: &[(&str, InstallTarget)] = &[
    (BINARY, InstallTarget::Gateway),
    ("/usr/lib/duduclaw/duduclaw-spawnd", InstallTarget::Spawnd),
    ("/usr/lib/duduclaw/duduclaw-run", InstallTarget::Trampoline),
    (
        "/usr/lib/duduclaw/duduclaw-run-selftest",
        InstallTarget::TrampolineSelftest,
    ),
    (
        "/usr/lib/duduclaw/duduclaw-isolation-probe",
        InstallTarget::IsolationProbe,
    ),
    ("/opt/duduclaw/bin/duduclaw-egress", InstallTarget::Egress),
    (
        "/usr/libexec/duduclaw/duduclaw-parse-worker",
        InstallTarget::ParseWorker,
    ),
    (
        "/usr/lib/duduclaw/current/duduclaw-import",
        InstallTarget::Importer,
    ),
    (
        "/usr/lib/duduclaw/current/duduclaw-migrate",
        InstallTarget::Migration,
    ),
    (
        "/usr/lib/duduclaw/current/duduclaw-mcp-bridge",
        InstallTarget::McpBridge,
    ),
    (
        "/usr/libexec/duduclaw-updated-launch",
        InstallTarget::UpdateSlot,
    ),
];
const PROBE_UNITS: &[(&str, &str)] = &[
    (
        "duduclaw-isolation-probe@.service",
        include_str!(
            "../../../../scripts/linux-protected/spawnd/duduclaw-isolation-probe@.service"
        ),
    ),
    (
        "duduclaw-isolation-selftest.service",
        include_str!(
            "../../../../scripts/linux-protected/spawnd/duduclaw-isolation-selftest.service"
        ),
    ),
];

pub(super) fn run(
    mode: BootstrapMode,
    digest: Sha256Digest,
    options: duduclaw_updated::bootstrap_cli::Forwarded,
) -> Result<()> {
    if mode == BootstrapMode::Install {
        if !options.enable_now {
            return Err(refused("請明確指定 --enable-now 以完成啟用及即時讀回。"));
        }
        if options.dns_upstream.is_some() {
            return Err(refused(
                "此版本的新機啟用需要主機的 systemd-resolved Varlink。",
            ));
        }
    }
    let mut transaction = FreshTransaction::open(mode, digest, &options.args()).map_err(refused)?;
    if mode == BootstrapMode::Rollback {
        transaction.cancel_preparation().map_err(refused)?;
        println!("已取消尚未啟用的準備交易。");
        return Ok(());
    }
    if transaction.phase() == FreshPhase::Prepared {
        if !fresh::host_has_no_legacy_install() {
            return Err(refused("此流程只接受全新主機。"));
        }
        preflight(&transaction, &options)?;
        transaction
            .advance(FreshPhase::Configuring)
            .map_err(refused)?;
    }
    if transaction.phase() == FreshPhase::Configuring {
        let profile = preflight(&transaction, &options)?;
        configure(&transaction, digest, profile, &options)?;
        transaction.advance(FreshPhase::Services).map_err(refused)?;
    }
    let _version = version_lock()?;
    let result = (|| {
        activate(&transaction, digest, &options)?;
        let version = env!("CARGO_PKG_VERSION");
        prepare_version(version)?;
        record_floor(version)?;
        transaction.advance(FreshPhase::Committed).map_err(refused)
    })();
    if let Err(error) = result {
        stop_owned_services()?;
        return Err(error);
    }
    println!("已啟用並讀回同一簽章世代 {}。", hex::encode(digest.0));
    Ok(())
}

fn preflight(tx: &FreshTransaction, options: &Forwarded) -> Result<ProfileId> {
    let path = Path::new(duduclaw_egress::resolver::RESOLVED_SOCKET);
    let service = String::from_utf8(checked("getent", &["passwd", "systemd-resolve"])?.stdout)
        .map_err(refused)?;
    let resolver_uid = service
        .split(':')
        .nth(2)
        .and_then(|uid| uid.parse::<u32>().ok())
        .filter(|uid| *uid != 0)
        .ok_or_else(|| refused("systemd-resolved 缺少有效服務身分。"))?;
    use std::os::unix::fs::FileTypeExt;
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !matches!(metadata.uid(), 0) && metadata.uid() != resolver_uid
            || if ancestor == path {
                !metadata.file_type().is_socket()
            } else {
                !metadata.is_dir() || metadata.mode() & 0o022 != 0
            }
        {
            return Err(refused("主機缺少受信任的 systemd-resolved Varlink。"));
        }
    }
    let nss = Directory::open(Path::new("/etc")).map_err(refused)?;
    let nss = String::from_utf8(nss.bytes("nsswitch.conf", 128 * 1024).map_err(refused)?)
        .map_err(refused)?;
    if duduclaw_spawnd::accounts::external_nss(&nss).map_err(refused)? {
        return Err(refused("外部 NSS 須先取得獨立的 UID/GID 保留證據。"));
    }
    if !Path::new("/sys/fs/cgroup/cgroup.controllers").is_file() {
        return Err(refused("需要 cgroup v2。"));
    }
    checked("systemctl", &["is-active", "systemd-resolved.service"])?;
    let defs = login_definitions()?;
    layout::system_id_limit(&defs, "SYS_UID_MAX").map_err(refused)?;
    layout::system_id_limit(&defs, "SYS_GID_MAX").map_err(refused)?;
    license()?;
    let profile = signed_profile(tx)?;
    egress_config(profile, options)?;
    Ok(profile)
}

fn signed_profile(tx: &FreshTransaction) -> Result<ProfileId> {
    let target = InstallTarget::RuntimeEntry {
        registry_id: "isolation-policy-v1".into(),
    };
    let policy = artifact(tx.manifest(), &target)?;
    let mut bytes = Vec::new();
    tx.artifact_file(policy)
        .map_err(refused)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(refused("簽章政策超出大小限制。"));
    }
    duduclaw_spawnd::installed::fresh_claude_profile(&bytes, tx.manifest()).map_err(refused)
}

fn login_definitions() -> Result<String> {
    let dir = Directory::open(Path::new("/etc")).map_err(refused)?;
    String::from_utf8(dir.bytes("login.defs", 128 * 1024).map_err(refused)?).map_err(refused)
}

fn license() -> Result<Vec<u8>> {
    let license = Directory::open(Path::new("/root/duduclaw-migrate")).map_err(|_| {
        refused("需要 root 控管的團隊版授權檔 /root/duduclaw-migrate/license.json。")
    })?;
    let mut file = license.read("license.json").map_err(refused)?;
    if !matches!(file.metadata()?.mode() & 0o7777, 0o600 | 0o644) {
        return Err(refused("授權檔權限應為 0600 或 0644。"));
    }
    let mut bytes = Vec::new();
    (&mut file).take(64 * 1024 + 1).read_to_end(&mut bytes)?;
    validate_license(&bytes)?;
    Ok(bytes)
}

fn validate_license(bytes: &[u8]) -> Result<()> {
    use duduclaw_license::{EMBEDDED_FEATURES_TOML, FeatureGate, License, fingerprint_candidates};
    let invalid = || refused("需要有效且綁定此主機的團隊版授權。");
    if bytes.len() > 64 * 1024 {
        return Err(invalid());
    }
    let license: License = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let gate = FeatureGate::from_str(EMBEDDED_FEATURES_TOML).map_err(|_| invalid())?;
    duduclaw_gateway::license_runtime::production_registry()
        .verify(&license)
        .map_err(|_| invalid())?;
    license
        .validate_any(
            &fingerprint_candidates(),
            gate.phone_home_interval_days(license.tier),
            gate.grace_period_days(license.tier),
        )
        .map_err(|_| invalid())?;
    license
        .validate_tier_deployment_binding(true)
        .map_err(|_| invalid())?;
    if duduclaw_core::EditionProfile::from_tier_key(license.tier.as_toml_key()).is_personal() {
        return Err(invalid());
    }
    Ok(())
}

fn configure(
    tx: &FreshTransaction,
    digest: Sha256Digest,
    profile: ProfileId,
    options: &Forwarded,
) -> Result<()> {
    for path in [
        "/opt/duduclaw",
        "/opt/duduclaw/bin",
        "/usr/local/libexec",
        "/usr/local/libexec/duduclaw",
        "/usr/libexec",
        "/usr/libexec/duduclaw",
    ] {
        ensure_dir(path, 0o755)?;
    }
    for (path, mode) in layout::DIRECTORIES {
        ensure_dir(path, *mode)?;
    }
    ensure_dir("/usr/lib/duduclaw/current", 0o755)?;
    for anchor in [
        "etc-state",
        "projections",
        "snapshots",
        "images",
        "storage",
        "work-anchors",
    ] {
        ensure_dir(&format!("/var/lib/duduclaw-spawnd/{anchor}"), 0o700)?;
    }
    let defs = login_definitions()?;
    fixed_text(
        duduclaw_core::protected_mode::MODE_MARKER,
        0o644,
        "native-systemd\n",
    )?;
    let owner = service_accounts(&defs)?;
    let (uid, gid) = isolation_account(DOWNLOAD_USER, &defs)?;
    let downloader = duduclaw_updated::linux::download::Downloader::new(uid, gid)
        .map_err(refused)?;
    tx.register_claude(&downloader).map_err(refused)?;
    prepare_gateway_home(owner, &license()?)?;
    for (path, target) in PROGRAMS {
        program(tx, path, target)?;
    }
    fixed_text(LAUNCHER, 0o755, LAUNCHER_TEXT)?;
    let config = egress_config(profile, options)?;
    fixed_text(duduclaw_egress::daemon::CONFIG_PATH, 0o644, &config)?;
    let publication = serde_json::json!({"version": 1, "generation": digest, "entitlements": []});
    fixed_text(
        "/var/lib/duduclaw-spawnd/publication.json",
        0o600,
        &publication.to_string(),
    )?;

    if duduclaw_updated::linux::trust_init::publish(tx.receipt()).map_err(refused)? != digest {
        return Err(refused("發布後的簽章世代不符。"));
    }
    parse_runtime_tree(true)?;
    let gateway = gateway_unit();
    for (name, text) in layout::UNITS.iter().chain(PROBE_UNITS) {
        fixed_text(
            &format!("/etc/systemd/system/{name}"),
            0o644,
            &unit_contents(name, text),
        )?;
    }
    fixed_text(UNIT_PATH, 0o644, &gateway)?;
    ensure_dir("/usr/lib/tmpfiles.d", 0o755)?;
    fixed_text(PARSE_TMPFILES, 0o644, PARSE_TMPFILES_TEXT)?;
    fixed_text(MARKER, 0o444, &format!("{}\n", hex::encode(digest.0)))?;
    Ok(())
}

fn ensure_dir(path: &str, mode: u32) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            parents(Path::new(path))?;
            trusted(Path::new(path), true)?;
            if meta.mode() & 0o7777 != mode {
                return Err(refused(format!("目錄權限不符（{path}）。")));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => mkdir(path, mode),
        Err(error) => Err(error.into()),
    }
}

fn fixed_text(path: &str, mode: u32, value: &str) -> Result<()> {
    if absent(path)? {
        atomic_install(path, mode, |file| {
            file.write_all(value.as_bytes())?;
            Ok(())
        })?;
    }
    verify_text(path, mode, value)
}

fn verify_text(path: &str, mode: u32, value: &str) -> Result<()> {
    parents(Path::new(path))?;
    trusted(Path::new(path), false)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    let mut bytes = Vec::new();
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != 0
        || meta.gid() != 0
        || meta.mode() & 0o7777 != mode
        || meta.len() != value.len() as u64
    {
        return Err(refused(format!("既有設定不符（{path}）。")));
    }
    file.take(value.len() as u64 + 1).read_to_end(&mut bytes)?;
    if bytes != value.as_bytes() {
        return Err(refused(format!("既有設定不符（{path}）。")));
    }
    Ok(())
}

fn absent(path: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn artifact<'a>(
    manifest: &'a ReleaseManifest,
    target: &InstallTarget,
) -> Result<&'a duduclaw_isolation::update::ReleaseArtifact> {
    let mut matches = manifest
        .artifacts
        .iter()
        .filter(|a| &a.install_target == target);
    let artifact = matches
        .next()
        .ok_or_else(|| refused("簽章清單缺少必要元件。"))?;
    if matches.next().is_some() {
        return Err(refused("簽章清單含有重複元件。"));
    }
    Ok(artifact)
}

fn program(tx: &FreshTransaction, path: &str, target: &InstallTarget) -> Result<()> {
    let artifact = artifact(tx.manifest(), target)?;
    if artifact.mode != 0o755 {
        return Err(refused("簽章執行檔權限不符。"));
    }
    if absent(path)? {
        let mut input = tx.artifact_file(artifact).map_err(refused)?;
        atomic_install(path, 0o755, |file| {
            copy_artifact(&mut input, file, artifact).map_err(refused)
        })?;
    }
    verify_program(tx.manifest(), path, target)
}

fn verify_program(manifest: &ReleaseManifest, path: &str, target: &InstallTarget) -> Result<()> {
    let artifact = artifact(manifest, target)?;
    parents(Path::new(path))?;
    trusted(Path::new(path), false)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.gid() != 0
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o755
    {
        return Err(refused(format!("既有執行檔權限不符（{path}）。")));
    }
    verify_fd(file, artifact.size_bytes, artifact.sha256).map_err(refused)?;
    Ok(())
}

fn egress_config(profile: ProfileId, options: &Forwarded) -> Result<String> {
    let document = serde_json::json!({
        "profiles": [{"id": profile, "allowed_connect_ports": [443], "dns_route": DnsRoute::ResolvedVarlink,
            "limits": duduclaw_egress::budget::default_limits()}],
        "run_caps": {"total_bytes": 4_u64 * 1024 * 1024 * 1024, "total_connections": 4096},
        "max_runs": 32, "host_public_addresses": options.host_public_addresses,
    });
    let bytes = serde_json::to_string(&document).map_err(refused)?;
    let config: duduclaw_egress::daemon::Config = serde_json::from_str(&bytes).map_err(refused)?;
    config
        .validate()
        .map_err(|_| refused("隔離網路設定不符。"))?;
    Ok(bytes)
}

fn service_accounts(defs: &str) -> Result<(u32, u32)> {
    if command("getent", &["passwd", "duduclaw"])?.status.code() == Some(2) {
        let uid = format!(
            "SYS_UID_MAX={}",
            layout::system_id_limit(defs, "SYS_UID_MAX").map_err(refused)? - 1
        );
        let gid = format!(
            "SYS_GID_MAX={}",
            layout::system_id_limit(defs, "SYS_GID_MAX").map_err(refused)? - 1
        );
        checked(
            "useradd",
            &[
                "--system",
                "--user-group",
                "--no-create-home",
                "--no-log-init",
                "--key",
                &uid,
                "--key",
                &gid,
                "--key",
                "SUB_UID_COUNT=0",
                "--key",
                "SUB_GID_COUNT=0",
                "--home-dir",
                HOME,
                "--shell",
                "/usr/sbin/nologin",
                "--password",
                "!*",
                "duduclaw",
            ],
        )?;
    }
    let owner = gateway_identity(defs)?;
    checked("loginctl", &["disable-linger", "duduclaw"])?;
    let mut identities = vec![(String::from("duduclaw"), owner)];
    for name in layout::ACCOUNTS
        .iter()
        .copied()
        .chain(std::iter::once(SELFTEST_USER))
    {
        identities.push((name.to_owned(), isolation_account(name, defs)?));
    }
    let passwd = String::from_utf8(checked("getent", &["passwd"])?.stdout).map_err(refused)?;
    let group = String::from_utf8(checked("getent", &["group"])?.stdout).map_err(refused)?;
    for (name, (uid, gid)) in identities {
        for (database, id) in [(&passwd, uid), (&group, gid)] {
            let aliases: Vec<_> = database
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split(':');
                    let local = fields.next()?;
                    fields
                        .nth(1)?
                        .parse::<u32>()
                        .ok()
                        .filter(|value| *value == id)
                        .map(|_| local)
                })
                .collect();
            if aliases != [name.as_str()] {
                return Err(refused("服務帳號或群組的身分有重複。"));
            }
        }
    }
    Ok(owner)
}

fn gateway_identity(defs: &str) -> Result<(u32, u32)> {
    let text =
        String::from_utf8(checked("getent", &["passwd", "duduclaw"])?.stdout).map_err(refused)?;
    let [name, _, uid, gid, _, home, shell]: [&str; 7] = text
        .trim_end_matches('\n')
        .split(':')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| refused("Gateway 帳號格式無效。"))?;
    if name != "duduclaw" || home != HOME {
        return Err(refused("Gateway 帳號與家目錄不符。"));
    }
    let (uid, gid) = (uid.parse().map_err(refused)?, gid.parse().map_err(refused)?);
    layout::validate_system_ids(uid, gid, defs).map_err(refused)?;
    let names = String::from_utf8(checked("id", &["-Gn", name])?.stdout).map_err(refused)?;
    validate_account(uid, gid, shell, &names)?;
    let shadow =
        String::from_utf8(checked("getent", &["shadow", name])?.stdout).map_err(refused)?;
    if !shadow
        .split(':')
        .nth(1)
        .is_some_and(|password| matches!(password.as_bytes().first(), Some(b'!' | b'*')))
    {
        return Err(refused("Gateway 帳號密碼尚未鎖定。"));
    }
    Ok((uid, gid))
}

fn prepare_gateway_home(owner: (u32, u32), license: &[u8]) -> Result<()> {
    ensure_dir(HOME, 0o711)?;
    if absent(DATA)? {
        // Publish the completed home atomically. An interruption before rename
        // drops the scratch directory without exposing a root-owned partial home.
        let staging = tempfile::tempdir_in(HOME)?;
        let temp = staging.path().join("license.json");
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(license)?;
        set_owner(&file, owner)?;
        file.sync_all()?;
        let directory = fs::File::open(staging.path())?;
        set_owner(&directory, owner)?;
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        directory.sync_all()?;
        fs::rename(staging.path(), DATA)?;
        fs::File::open(HOME)?.sync_all()?;
    }
    let dir = gateway_data(owner)?;
    let bytes = gateway_file(&dir, c"license.json", owner, 64 * 1024)?;
    validate_license(&bytes)
}

fn set_owner(file: &fs::File, (uid, gid): (u32, u32)) -> Result<()> {
    if unsafe { libc::fchown(file.as_raw_fd(), uid, gid) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn gateway_data((uid, gid): (u32, u32)) -> Result<fs::File> {
    parents(Path::new(DATA))?;
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(DATA)?;
    let meta = dir.metadata()?;
    if meta.uid() != uid || meta.gid() != gid || meta.mode() & 0o7777 != 0o700 {
        return Err(refused("Gateway 資料目錄身分或權限不符。"));
    }
    Ok(dir)
}

fn gateway_file(
    dir: &fs::File,
    name: &std::ffi::CStr,
    (uid, gid): (u32, u32),
    limit: u64,
) -> Result<Vec<u8>> {
    use std::os::fd::FromRawFd;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let file = unsafe { fs::File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.gid() != gid
        || meta.nlink() != 1
        || meta.mode() & 0o7777 != 0o600
        || meta.len() > limit
    {
        return Err(refused("Gateway 檔案權限或格式不符。"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(refused("Gateway 檔案超出大小限制。"));
    }
    Ok(bytes)
}

pub(super) fn unit_contents(name: &str, text: &str) -> String {
    match name {
        UPDATER => text.replace("After=duduclaw-gateway.service duduclaw-spawnd.service duduclaw-egress.service\n",
            "Before=duduclaw-gateway.service duduclaw-spawnd.service\n"),
        SPAWND => text.replace("After=duduclaw-spawnd.socket dbus.service\n",
            "After=duduclaw-spawnd.socket dbus.service duduclaw-updated.service duduclaw-egress.service duduclaw-employees.slice\nRequires=duduclaw-updated.service duduclaw-egress.service\nWants=duduclaw-employees.slice\n")
            .replace("ProtectHome=yes\n", "ProtectHome=yes\nMountFlags=private\n")
            .replace("RestrictSUIDSGID=yes\n", ""),
        _ => text.to_owned(),
    }
}

fn gateway_unit() -> String {
    duduclaw_core::root_key::recovery::fresh_protected_unit_text()
}

fn expected_unit(name: &str) -> Result<String> {
    if name == UNIT {
        return Ok(gateway_unit());
    }
    layout::UNITS
        .iter()
        .chain(PROBE_UNITS)
        .find(|(unit, _)| *unit == name)
        .map(|(_, text)| unit_contents(name, text))
        .ok_or_else(|| refused("未知的隔離服務。"))
}

fn unit(name: &str, require_active: bool) -> Result<String> {
    verify_text(
        &format!("/etc/systemd/system/{name}"),
        0o644,
        &expected_unit(name)?,
    )?;
    let view = String::from_utf8(
        checked(
            "systemctl",
            &[
                "show",
                name,
                "-p",
                "LoadState,ActiveState,MainPID,FragmentPath,NeedDaemonReload,DropInPaths,Transient",
            ],
        )?
        .stdout,
    )
    .map_err(refused)?;
    let fragment = format!("FragmentPath=/etc/systemd/system/{name}");
    for row in [
        "LoadState=loaded",
        "NeedDaemonReload=no",
        "DropInPaths=",
        "Transient=no",
        fragment.as_str(),
    ] {
        if !view.lines().any(|actual| actual == row) {
            return Err(refused(format!("服務單元讀回不符（{name}）。")));
        }
    }
    if require_active && !view.lines().any(|row| row == "ActiveState=active") {
        return Err(refused(format!("服務尚未就緒（{name}）。")));
    }
    Ok(view)
}

fn stop_owned_services() -> Result<()> {
    let mut failed = Vec::new();
    for name in SERVICES.iter().rev() {
        if unit(name, false).is_ok() && checked("systemctl", &["stop", name]).is_err() {
            failed.push(*name);
        }
    }
    if !failed.is_empty() {
        return Err(refused(format!(
            "無法停止已驗證的服務（{}）。",
            failed.join(", ")
        )));
    }
    Ok(())
}

fn await_ready(mut read: impl FnMut() -> Result<()>) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(40);
    loop {
        match read() {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= until => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

fn activate(tx: &FreshTransaction, digest: Sha256Digest, options: &Forwarded) -> Result<()> {
    if duduclaw_updated::linux::bootstrap_verify::fresh_marker().map_err(refused)? != Some(digest) {
        return Err(refused("啟用標記與簽章世代不符。"));
    }
    duduclaw_updated::linux::external_runtime::registered(digest, tx.manifest())
        .map_err(refused)?;
    for (path, target) in PROGRAMS {
        verify_program(tx.manifest(), path, target)?;
    }
    verify_text(LAUNCHER, 0o755, LAUNCHER_TEXT)?;
    verify_text(
        duduclaw_egress::daemon::CONFIG_PATH,
        0o644,
        &egress_config(signed_profile(tx)?, options)?,
    )?;
    verify_text(PARSE_TMPFILES, 0o644, PARSE_TMPFILES_TEXT)?;
    parse_runtime_tree(false)?;

    let defs = login_definitions()?;
    let owner = gateway_identity(&defs)?;
    validate_license(&gateway_file(
        &gateway_data(owner)?,
        c"license.json",
        owner,
        64 * 1024,
    )?)?;
    checked("systemctl", &["daemon-reload"])?;
    for name in SERVICES {
        unit(name, false)?;
    }
    let bounds = checked(
        "systemctl",
        &[
            "show",
            UNIT,
            "-p",
            "StartLimitIntervalUSec,StartLimitBurst,RestartForceExitStatus",
        ],
    )?;
    if !duduclaw_core::root_key::recovery::protected_properties_bounded(
        std::str::from_utf8(&bounds.stdout).map_err(refused)?,
    ) {
        return Err(refused("Gateway 重啟限制讀回不符。"));
    }
    fixed_text(RECOVERY_BOUND, 0o644, &gateway_unit())?;
    checked("systemd-tmpfiles", &["--create", PARSE_TMPFILES])?;
    for name in SERVICES {
        checked("systemctl", &["start", name])?;
        unit(name, true)?;
        match *name {
            UPDATER => await_ready(|| updater(tx.manifest(), digest))?,
            SPAWND => await_ready(|| spawnd(digest, owner.1))?,
            _ => {}
        }
    }
    await_ready(|| verify(tx.manifest(), digest).map(|_| ()))?;
    // Enable only after readback. Socket activation and unit dependencies
    // restore the same start order after reboot.
    checked(
        "systemctl",
        &[
            "enable",
            UNIT,
            "duduclaw-spawnd.socket",
            "duduclaw-egress.socket",
            "duduclaw-parse.socket",
        ],
    )?;
    Ok(())
}

fn updater(manifest: &ReleaseManifest, digest: Sha256Digest) -> Result<()> {
    let reply = duduclaw_updated::client::probe(RequestId(*uuid::Uuid::new_v4().as_bytes()))
        .map_err(refused)?;
    if reply.generation != digest
        || reply.product != manifest.product
        || reply.version != manifest.version
        || reply.protocols != manifest.protocols
    {
        return Err(refused("更新服務回報的簽章世代不符。"));
    }
    Ok(())
}

fn spawnd(digest: Sha256Digest, gid: u32) -> Result<()> {
    duduclaw_spawnd::host::EvidenceReport::read(gid)?
        .check()
        .map_err(|_| refused("spawnd 正式就緒檢查仍未通過。"))?;
    let publication = duduclaw_spawnd::installed::GatewayPublication::read(gid)?;
    if publication.generation != digest || !publication.fresh_claude {
        return Err(refused("spawnd 回報的簽章世代不符。"));
    }
    Ok(())
}

fn live_program(manifest: &ReleaseManifest, service: &str, target: InstallTarget) -> Result<u32> {
    let view = unit(service, true)?;
    let pid = view
        .lines()
        .find_map(|row| row.strip_prefix("MainPID="))
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid > 1)
        .ok_or_else(|| refused("服務缺少有效主程序。"))?;
    let artifact = artifact(manifest, &target)?;
    // /proc/<pid>/exe intentionally follows the kernel's executable link.
    let file = fs::File::open(format!("/proc/{pid}/exe"))?;
    verify_fd(file, artifact.size_bytes, artifact.sha256).map_err(refused)?;
    if unit(service, true)? != view {
        return Err(refused("檢查期間服務程序已變更。"));
    }
    Ok(pid)
}

pub(super) fn verify(
    manifest: &ReleaseManifest,
    digest: Sha256Digest,
) -> Result<duduclaw_updated::publication::ExternalClaude> {
    duduclaw_updated::linux::external_runtime::registered(digest, manifest).map_err(refused)?;
    for name in SERVICES {
        unit(name, true)?;
    }
    updater(manifest, digest)?;
    let owner = gateway_identity(&login_definitions()?)?;
    spawnd(digest, owner.1)?;
    live_program(manifest, SPAWND, InstallTarget::Spawnd)?;
    live_program(manifest, EGRESS, InstallTarget::Egress)?;
    let pid = live_program(manifest, UNIT, InstallTarget::Gateway)?;
    let bytes = gateway_file(
        &gateway_data(owner)?,
        c".fresh-claude-readiness.json",
        owner,
        4096,
    )?;
    let observation: duduclaw_isolation::update::FreshGatewayReadiness =
        serde_json::from_slice(&bytes).map_err(refused)?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let now = duduclaw_spawnd::host::boottime_ms()?;
    if !observation.matches(digest, pid, boot.trim(), now)
        || duduclaw_updated::linux::activation::read_current().map_err(refused)? != digest
    {
        return Err(refused("Gateway 完整就緒證據與簽章世代不符。"));
    }
    spawnd(digest, owner.1)?;
    updater(manifest, digest)?;
    Ok(duduclaw_updated::linux::external_runtime::registered(digest, manifest)
        .map_err(refused)?.descriptor)
}
