//! Live evidence for a signed fresh installation. Legacy installations still
//! read their existing receipt format. No result can be supplied by a caller.
use super::*;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    zvariant::OwnedObjectPath,
};

const BUS: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const SELFTEST: &str = duduclaw_isolation::ids::ISOLATION_SELFTEST_UNIT;
const PROBE_TEMPLATE: &str = "duduclaw-isolation-probe@.service";
const SELFTEST_TEXT: &str =
    include_str!("../../../scripts/linux-protected/spawnd/duduclaw-isolation-selftest.service");
const PROBE_TEXT: &str =
    include_str!("../../../scripts/linux-protected/spawnd/duduclaw-isolation-probe@.service");
const EGRESS_TEXT: &str = include_str!("../../duduclaw-egress/systemd/duduclaw-egress.service");
const FRESH_SSHD: &str = "/usr/sbin/sshd";
type ExecStart = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);

pub(super) struct FreshAccounts {
    // Existing account verification does its own effective config readback.
    // Cache only a positive invocation under the same live listener and
    // fully expanded account-specific sshd config. Bound the cache by UID range.
    ssh: Mutex<BTreeMap<String, SshObservation>>,
}

struct SshObservation {
    generation: Sha256Digest,
    listener: (String, u32, u64),
    configuration: Sha256Digest,
    until: Instant,
}

impl FreshAccounts {
    pub(super) fn new() -> Self {
        Self {
            ssh: Mutex::new(BTreeMap::new()),
        }
    }
}

impl crate::accounts::InstallationEvidence for FreshAccounts {
    fn external_nss_range_reserved_and_enumerable(&self, _: UidRange) -> io::Result<()> {
        // This installation mode supports local system identities. An
        // external IAM reservation still requires its own trusted authority.
        Err(denied())
    }

    fn no_existing_file_owner(&self, uid: u32) -> io::Result<()> {
        let range = crate::registry::Registry::default().range;
        if !(range.first..=range.last).contains(&uid)
            || crate::owner_inventory::scan_installed(range)?
                .occupied()
                .contains(&uid)
        {
            return Err(denied());
        }
        Ok(())
    }

    fn ssh_public_key_and_forwarding_denied(&self, account: &str) -> io::Result<()> {
        use duduclaw_isolation::{ids, ssh_config::SshdEffective};
        if !ids::employee_account_name_valid(account) {
            return Err(denied());
        }
        let context = format!("user={account},host=localhost,addr=127.0.0.1");
        let effective = crate::accounts::linux::success(FRESH_SSHD, &["-T", "-C", &context])?;
        let facts = SshdEffective::parse(&effective);
        if !facts.denies_employees()
            || effective
                .lines()
                .filter(|line| line.starts_with("port "))
                .count()
                != 1
        {
            return Err(denied());
        }
        let port = facts.port.ok_or_else(denied)?;
        let instance = ids::probe_instance_text(account, port).ok_or_else(denied)?;
        let name = format!("{}{instance}.service", ids::ISOLATION_PROBE_UNIT_PREFIX);
        let (generation, manifest) = committed_generation()?;
        let config = Sha256Digest(Sha256::digest(effective.as_bytes()).into());
        let bus = Bus::connect()?;
        let listener = bus.ssh_listener()?;
        let mut cache = self.ssh.lock().map_err(|_| denied())?;
        let now = Instant::now();
        cache.retain(|_, entry| now < entry.until);
        if cache.get(account).is_some_and(|entry| {
            entry.generation == generation
                && entry.listener == listener
                && entry.configuration == config
        }) {
            return Ok(());
        }
        if cache.len() >= 30_000 {
            return Err(denied());
        }
        let program = "/usr/lib/duduclaw/duduclaw-isolation-probe";
        verify_program(&manifest, InstallTarget::IsolationProbe, program)?;
        bus.run_fixed(&name, PROBE_TEMPLATE, PROBE_TEXT, program, Some(&instance))?;
        if bus.ssh_listener()? != listener
            || crate::accounts::linux::success(FRESH_SSHD, &["-T", "-C", &context])? != effective
            || live_generation()?.generation != generation
        {
            return Err(denied());
        }
        cache.insert(
            account.into(),
            SshObservation {
                generation,
                listener,
                configuration: config,
                until: now + Duration::from_secs(60),
            },
        );
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct FreshTrampoline {
    snapshot: Arc<Mutex<Option<(Sha256Digest, Instant, crate::bootstrap::TrampolineReadiness)>>>,
    worker: Option<std::sync::mpsc::Sender<()>>,
}

impl crate::native_trampoline::Installation for FreshTrampoline {
    fn readback(&mut self) -> Result<crate::bootstrap::TrampolineReadiness> {
        if self.worker.is_none() {
            let (shutdown, stop) = std::sync::mpsc::channel();
            let snapshot = self.snapshot.clone();
            os(std::thread::Builder::new()
                .name("protected-linux-selftest".into())
                .spawn(move || {
                    let mut passed = None;
                    loop {
                        let observed = inspect_selftest(&mut passed).ok();
                        if let Ok(mut value) = snapshot.lock() {
                            *value = observed;
                        }
                        if stop.recv_timeout(Duration::from_secs(2))
                            != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        {
                            break;
                        }
                    }
                }))?;
            self.worker = Some(shutdown);
        }
        let generation = os(live_generation())?.generation;
        let snapshot = self
            .snapshot
            .lock()
            .map_err(|_| ErrorCode::IsolationUnavailable)?;
        snapshot
            .as_ref()
            .filter(|(observed, at, _)| {
                *observed == generation && at.elapsed() < Duration::from_secs(7)
            })
            .map(|(_, _, ready)| *ready)
            .ok_or(ErrorCode::IsolationUnavailable)
    }
}

fn inspect_selftest(
    passed: &mut Option<Sha256Digest>,
) -> io::Result<(Sha256Digest, Instant, crate::bootstrap::TrampolineReadiness)> {
    let (generation, manifest) = committed_generation()?;
    verify_program(
        &manifest,
        InstallTarget::Trampoline,
        "/usr/lib/duduclaw/duduclaw-run",
    )?;
    let program = "/usr/lib/duduclaw/duduclaw-run-selftest";
    verify_program(&manifest, InstallTarget::TrampolineSelftest, program)?;
    verify_fragment(SELFTEST, SELFTEST_TEXT)?;
    if *passed != Some(generation) {
        Bus::connect()?.run_fixed(SELFTEST, SELFTEST, SELFTEST_TEXT, program, None)?;
        *passed = Some(generation);
    }
    if live_generation()?.generation != generation {
        return Err(denied());
    }
    let host = io(duduclaw_run::linux::probe::probe())?;
    let ready = crate::bootstrap::TrampolineReadiness {
        version: 1,
        executable_verified: true,
        landlock_self_test: true,
        namespace_self_test: true,
        detected_landlock_abi: host.landlock_abi,
        selected_landlock_abi: host.landlock_ruleset_abi,
    };
    io(ready.check())?;
    Ok((generation, Instant::now(), ready))
}

pub(super) struct FreshDns;
impl crate::host::DnsEvidence for FreshDns {
    fn verify(&mut self) -> Result<crate::readiness::EgressSecondLayer> {
        // Primary DNS verification is the signed-name query through the
        // credential-checked egress control socket. BPF status is supplemental.
        os(verify_fragment("duduclaw-egress.service", EGRESS_TEXT))?;
        os(Bus::connect().and_then(|bus| bus.egress_unit()))?;
        Ok(crate::readiness::EgressSecondLayer::Unavailable)
    }

    fn signed_probe(&mut self) -> Result<Option<(String, duduclaw_isolation::egress::DnsRoute)>> {
        let policy = os(bundle())?.policy;
        let name = policy
            .dns_probe_name
            .ok_or(ErrorCode::IsolationUnavailable)?;
        Ok(Some((
            name,
            duduclaw_isolation::egress::DnsRoute::ResolvedVarlink,
        )))
    }
}

fn verify_program(manifest: &ReleaseManifest, target: InstallTarget, path: &str) -> io::Result<()> {
    let mut artifacts = manifest
        .artifacts
        .iter()
        .filter(|artifact| artifact.install_target == target);
    let artifact = artifacts.next().ok_or_else(denied)?;
    if artifacts.next().is_some() {
        return Err(denied());
    }
    let path = Path::new(path);
    let directory = io(Directory::open(path.parent().ok_or_else(denied)?))?;
    let file = io(directory.read(
        path.file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(denied)?,
    ))?;
    if file.metadata()?.mode() & 0o7777 != u32::from(artifact.mode) {
        return Err(denied());
    }
    io(duduclaw_updated::linux::files::verify_fd(
        file,
        artifact.size_bytes,
        artifact.sha256,
    ))?;
    Ok(())
}

fn verify_fragment(fragment: &str, text: &str) -> io::Result<()> {
    verify_fragment_at("/etc/systemd/system", fragment, text)
}

fn verify_fragment_at(root: &str, fragment: &str, text: &str) -> io::Result<()> {
    let directory = io(Directory::open(Path::new(root)))?;
    let file = io(directory.read(fragment))?;
    if file.metadata()?.mode() & 0o7777 != 0o644
        || io(directory.bytes(fragment, text.len()))? != text.as_bytes()
    {
        return Err(denied());
    }
    Ok(())
}

struct Bus(Connection);
impl Bus {
    fn connect() -> io::Result<Self> {
        Ok(Self(io(io(Builder::system())?
            .method_timeout(Duration::from_secs(5))
            .build())?))
    }

    fn manager(&self) -> io::Result<Proxy<'_>> {
        io(Proxy::new(
            &self.0,
            BUS,
            "/org/freedesktop/systemd1",
            MANAGER,
        ))
    }

    fn load_matches(&self, unit: &Proxy<'_>, name: &str, fragment: &str) -> io::Result<()> {
        self.load_matches_at(unit, name, "/etc/systemd/system", fragment)
    }

    fn load_matches_at(&self, unit: &Proxy<'_>, name: &str, root: &str, fragment: &str) -> io::Result<()> {
        let expected = format!("{root}/{fragment}");
        let dropins: Vec<String> = io(unit.get_property("DropInPaths"))?;
        if io(unit.get_property::<String>("Id"))? != name
            || io(unit.get_property::<String>("LoadState"))? != "loaded"
            || io(unit.get_property::<String>("FragmentPath"))? != expected
            || !dropins.is_empty()
            || io(unit.get_property::<bool>("NeedDaemonReload"))?
            || io(unit.get_property::<bool>("Transient"))?
        {
            return Err(denied());
        }
        Ok(())
    }

    fn run_fixed(
        &self,
        name: &str,
        fragment: &str,
        text: &str,
        executable: &str,
        arg: Option<&str>,
    ) -> io::Result<()> {
        self.run_fixed_at("/etc/systemd/system", name, fragment, text, executable, arg)
    }

    fn run_fixed_at(
        &self,
        root: &str,
        name: &str,
        fragment: &str,
        text: &str,
        executable: &str,
        arg: Option<&str>,
    ) -> io::Result<()> {
        verify_fragment_at(root, fragment, text)?;
        let manager = self.manager()?;
        let path: OwnedObjectPath = io(manager.call("LoadUnit", &(name,)))?;
        let unit = io(Proxy::new(&self.0, BUS, path.as_str(), UNIT))?;
        io(unit.call::<_, _, ()>("Ref", &()))?;
        let result = (|| {
            let service = io(Proxy::new(&self.0, BUS, path.as_str(), SERVICE))?;
            self.load_matches_at(&unit, name, root, fragment)?;
            let argv: Vec<_> = std::iter::once(executable).chain(arg).collect();
            let expected_user = arg
                .map(|_| duduclaw_isolation::ids::SELFTEST_USER)
                .unwrap_or("");
            if io(service.get_property::<String>("User"))? != expected_user
                || io(service.get_property::<String>("Group"))? != expected_user
                || io(service.get_property::<String>("Type"))? != "oneshot"
                || !io(service.get_property::<bool>("NoNewPrivileges"))?
                || io(service.get_property::<bool>("RemainAfterExit"))?
            {
                return Err(denied());
            }
            let previous = start_record(&service, executable, &argv)?;
            let state: String = io(unit.get_property("ActiveState"))?;
            if state == "failed" {
                io(manager.call::<_, _, ()>("ResetFailedUnit", &(name,)))?;
            } else if state != "inactive" {
                return Err(denied());
            }
            let before: Vec<u8> = io(unit.get_property("InvocationID"))?;
            let _: OwnedObjectPath = io(manager.call("StartUnit", &(name, "fail")))?;
            let until = Instant::now() + Duration::from_secs(38);
            loop {
                let invocation: Vec<u8> = io(unit.get_property("InvocationID"))?;
                let state: String = io(unit.get_property("ActiveState"))?;
                if invocation.len() == 16
                    && invocation.iter().any(|byte| *byte != 0)
                    && invocation != before
                    && matches!(state.as_str(), "inactive" | "failed")
                {
                    self.load_matches_at(&unit, name, root, fragment)?;
                    let recorded = start_record(&service, executable, &argv)?;
                    if state != "inactive"
                        || io(service.get_property::<String>("Result"))? != "success"
                        || io(service.get_property::<i32>("ExecMainCode"))? != 1
                        || io(service.get_property::<i32>("ExecMainStatus"))? != 0
                        || recorded.4 <= previous.4
                        || recorded.6 < recorded.4
                        || recorded.7 == 0
                        || recorded.8 != 1
                        || recorded.9 != 0
                    {
                        return Err(denied());
                    }
                    return verify_fragment_at(root, fragment, text);
                }
                if Instant::now() >= until {
                    let _: zbus::Result<OwnedObjectPath> =
                        manager.call("StopUnit", &(name, "replace"));
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        })();
        let released = io(unit.call::<_, _, ()>("Unref", &()));
        result.and(released)
    }

    fn ssh_listener(&self) -> io::Result<(String, u32, u64)> {
        let manager = self.manager()?;
        let mut listener = None;
        for name in ["ssh.service", "sshd.service"] {
            let path: OwnedObjectPath = match manager.call("GetUnit", &(name,)) {
                Ok(path) => path,
                Err(zbus::Error::MethodError(name, _, _))
                    if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit" =>
                {
                    continue;
                }
                Err(_) => return Err(denied()),
            };
            let unit = io(Proxy::new(&self.0, BUS, path.as_str(), UNIT))?;
            if io(unit.get_property::<String>("ActiveState"))? != "active" {
                continue;
            }
            let id: String = io(unit.get_property("Id"))?;
            if !matches!(id.as_str(), "ssh.service" | "sshd.service")
                || io(unit.get_property::<bool>("NeedDaemonReload"))?
            {
                return Err(denied());
            }
            let service = io(Proxy::new(&self.0, BUS, path.as_str(), SERVICE))?;
            let records: Vec<ExecStart> = io(service.get_property("ExecStart"))?;
            let [record] = records.as_slice() else {
                return Err(denied());
            };
            if record.0 != FRESH_SSHD
                || !matches!(
                    record
                        .1
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .as_slice(),
                    [FRESH_SSHD, "-D"] | [FRESH_SSHD, "-D", "$SSHD_OPTS"]
                )
            {
                return Err(denied());
            }
            if record.1.len() == 3 {
                let environment: Vec<String> = io(service.get_property("Environment"))?;
                let files: Vec<(String, bool)> = io(service.get_property("EnvironmentFiles"))?;
                if environment
                    .iter()
                    .any(|entry| entry.starts_with("SSHD_OPTS="))
                    || !matches!(files.as_slice(), [(path, _)] if path == "/etc/default/ssh")
                    || crate::accounts::linux::sshd_extra_options()?
                {
                    return Err(denied());
                }
            }
            let pid: u32 = io(service.get_property("MainPID"))?;
            let started: u64 = io(service.get_property("ExecMainStartTimestampMonotonic"))?;
            if pid <= 1 || started == 0 {
                return Err(denied());
            }
            let next = (id, pid, started);
            if listener.as_ref().is_some_and(|prior| prior != &next) {
                return Err(denied());
            }
            listener = Some(next);
        }
        listener.ok_or_else(denied)
    }

    fn egress_unit(&self) -> io::Result<()> {
        let name = "duduclaw-egress.service";
        let path: OwnedObjectPath = io(self.manager()?.call("GetUnit", &(name,)))?;
        let unit = io(Proxy::new(&self.0, BUS, path.as_str(), UNIT))?;
        self.load_matches(&unit, name, name)?;
        if io(unit.get_property::<String>("ActiveState"))? != "active" {
            return Err(denied());
        }
        let service = io(Proxy::new(&self.0, BUS, path.as_str(), SERVICE))?;
        verify_egress_ip_rules(&service)
    }
}

fn verify_egress_ip_rules(service: &Proxy<'_>) -> io::Result<()> {
    for key in ["IPAddressAllow", "IPAddressDeny"] {
        type Rule = (i32, Vec<u8>, u32);
        let mut actual: Vec<Rule> = io(service.get_property(key))?;
        let mut expected = Vec::new();
        for value in EGRESS_TEXT
            .lines()
            .filter_map(|line| {
                let (directive, value) = line.split_once('=')?;
                (directive == key).then_some(value)
            })
            .flat_map(str::split_whitespace)
        {
            let (address, length) = value.split_once('/').ok_or_else(denied)?;
            let prefix = io(length.parse::<u32>())?;
            let entry = match io(address.parse::<std::net::IpAddr>())? {
                std::net::IpAddr::V4(address) => {
                    (libc::AF_INET, address.octets().to_vec(), prefix)
                }
                std::net::IpAddr::V6(address) => {
                    (libc::AF_INET6, address.octets().to_vec(), prefix)
                }
            };
            expected.push(entry);
        }
        if actual.len() != expected.len() {
            return Err(denied());
        }
        actual.sort_unstable();
        expected.sort_unstable();
        if actual != expected {
            return Err(denied());
        }
    }
    Ok(())
}

#[cfg(all(feature = "claude-presign", debug_assertions))]
pub(super) const PRESIGN_SSH_PROBE: &str = "/usr/local/libexec/duduclaw-claude-presign-ssh-probe";

#[cfg(all(feature = "claude-presign", debug_assertions))]
pub(super) fn presign_ssh_denied(account: &str, measure: impl Fn() -> io::Result<()>) -> io::Result<()> {
    use duduclaw_isolation::{ids, ssh_config::SshdEffective};

    if !ids::employee_account_name_valid(account) { return Err(denied()); }
    let context = format!("user={account},host=localhost,addr=127.0.0.1");
    let read_config = || crate::accounts::linux::success(FRESH_SSHD, &["-T", "-C", &context]);
    let config = read_config()?;
    let facts = SshdEffective::parse(&config);
    if !facts.denies_employees() || config.lines().filter(|line| line.starts_with("port ")).count() != 1 {
        return Err(denied());
    }
    let instance = ids::probe_instance_text(account, facts.port.ok_or_else(denied)?).ok_or_else(denied)?;
    let name = format!("{}{instance}.service", ids::ISOLATION_PROBE_UNIT_PREFIX);
    let bus = Bus::connect()?;
    let listener = bus.ssh_listener()?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let started = Instant::now();
    measure()?;
    let fragment = PROBE_TEXT.replace(
        "ExecStart=/usr/lib/duduclaw/duduclaw-isolation-probe %i",
        &format!("ExecStart={PRESIGN_SSH_PROBE} %i"),
    );
    bus.run_fixed_at("/run/systemd/system", &name, PROBE_TEMPLATE, &fragment, PRESIGN_SSH_PROBE, Some(&instance))?;
    measure()?;
    if started.elapsed() >= Duration::from_secs(60) || fs::read_to_string("/proc/sys/kernel/random/boot_id")? != boot
        || bus.ssh_listener()? != listener || read_config()? != config {
        return Err(denied());
    }
    Ok(())
}

#[cfg(all(feature = "claude-presign", debug_assertions))]
pub(super) const PRESIGN_EGRESS: &str = "/usr/local/libexec/duduclaw-claude-presign-egress";

#[cfg(all(feature = "claude-presign", debug_assertions))]
pub(super) fn presign_egress_unit() -> io::Result<(u32, u64)> {
    const ROOT: &str = "/run/systemd/system";
    const SOCKET: &str = "duduclaw-egress.socket";
    const SERVICE_NAME: &str = "duduclaw-egress.service";
    let service_text = EGRESS_TEXT.replace("/opt/duduclaw/bin/duduclaw-egress", PRESIGN_EGRESS);
    let socket_text = include_str!("../../duduclaw-egress/systemd/duduclaw-egress.socket");
    verify_fragment_at(ROOT, SOCKET, socket_text)?;
    verify_fragment_at(ROOT, SERVICE_NAME, &service_text)?;
    let bus = Bus::connect()?;
    let socket_path: OwnedObjectPath = io(bus.manager()?.call("GetUnit", &(SOCKET,)))?;
    let socket = io(Proxy::new(&bus.0, BUS, socket_path.as_str(), UNIT))?;
    bus.load_matches_at(&socket, SOCKET, ROOT, SOCKET)?;
    let service_path: OwnedObjectPath = io(bus.manager()?.call("GetUnit", &(SERVICE_NAME,)))?;
    let service_unit = io(Proxy::new(&bus.0, BUS, service_path.as_str(), UNIT))?;
    bus.load_matches_at(&service_unit, SERVICE_NAME, ROOT, SERVICE_NAME)?;
    for unit in [socket, service_unit] {
        if io(unit.get_property::<String>("ActiveState"))? != "active" {
            return Err(denied());
        }
    }
    let service = io(Proxy::new(&bus.0, BUS, service_path.as_str(), SERVICE))?;
    let identity = duduclaw_isolation::ids::EGRESS_USER;
    if io(service.get_property::<String>("User"))? != identity
        || io(service.get_property::<String>("Group"))? != identity
        || !io(service.get_property::<bool>("NoNewPrivileges"))?
    {
        return Err(denied());
    }
    verify_egress_ip_rules(&service)?;
    start_record(&service, PRESIGN_EGRESS, &[PRESIGN_EGRESS])?;
    let pid: u32 = io(service.get_property("MainPID"))?;
    let started: u64 = io(service.get_property("ExecMainStartTimestampMonotonic"))?;
    if pid <= 1 || started == 0 {
        return Err(denied());
    }
    Ok((pid, started))
}

fn start_record(service: &Proxy<'_>, path: &str, argv: &[&str]) -> io::Result<ExecStart> {
    let records: Vec<ExecStart> = io(service.get_property("ExecStart"))?;
    let [record] = records.as_slice() else {
        return Err(denied());
    };
    if record.0 != path || record.1.iter().map(String::as_str).ne(argv.iter().copied()) || record.2
    {
        return Err(denied());
    }
    Ok(record.clone())
}
