//! R7c SSH denial probe, shipped as `/usr/lib/duduclaw/duduclaw-isolation-probe`
//! and started only by PID 1 through the template unit
//! `duduclaw-isolation-probe@<account>.<port>.service` (ExecStart passes `%i`),
//! which runs it UNPRIVILEGED as the isolation test account
//! (`duduclaw_isolation::ids::SELFTEST_USER`) with the `systemd-journal`
//! supplementary group (journal read access) and no capability at all.
//!
//! It proves, against the LIVE sshd on `<port>`, that one employee account is
//! refused a real public-key login and a real `-N -R` port-forward session:
//! the ssh client must fail with `Permission denied (publickey).` AND the
//! journal must hold sshd's own root record, from the session that served this
//! probe's source port, saying the account is listed in `DenyUsers`.
//! "NOT denied" is reported only with sshd's own root `Accepted publickey`
//! record for the account, the attempt's source port and this run's ephemeral
//! key fingerprint; a client that succeeded without it (e.g. something else
//! listening on the port) is only "unverified". The effective sshd
//! configuration (`sshd -T`, root only) is spawnd's check, made before it ever
//! consults a probe result; spawnd also chooses the port from it.
//!
//! Invocation: exactly `duduclaw-isolation-probe <account>.<port>`
//! (`duduclaw_isolation::ids::probe_instance`). The only other
//! accepted argv is `duduclaw-isolation-probe --relay <source-port> <dest-port>`,
//! used solely as ssh's ProxyCommand: it connects 127.0.0.1:<source-port> →
//! 127.0.0.1:<dest-port> (SO_REUSEADDR off) and relays stdin/stdout until
//! either side closes. Children get an empty environment (plus `LC_ALL=C`),
//! `/` as working directory, no stdin, and fixed absolute tool paths. It
//! refuses to run as root.
//!
//! Output: on success exit 0 and one JSON line on stdout,
//! `{"version":1,"account":"…","port":N,"result":"denied"}`. On failure one
//! JSON line `{"code":"ssh_probe_failed","stage":"<name>"}` on stderr and the
//! stage's exit code (the shared table `duduclaw_isolation::probe_exit`;
//! mirrored in the unit file and READMEs). No key material, sshd output or
//! ssh output is ever printed.
#![allow(unsafe_code)]
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// Exit codes (one per stage): the shared table in
/// `duduclaw_isolation::probe_exit` (spawnd maps the same constants). 0 =
/// denied (pass). Never 1 (generic), 101 (Rust panic), 125 (unsupported
/// platform), 200–243 (systemd's own exec failures) or 255 (ssh's own failure code).
#[allow(unused_imports)]
pub use duduclaw_isolation::probe_exit::{EXIT_USAGE, EXIT_IDENTITY, EXIT_TOOLS, EXIT_WORKSPACE,
    EXIT_KEYGEN, EXIT_LOGIN_INCONCLUSIVE, EXIT_LOGIN_NOT_DENIED, EXIT_LOGIN_JOURNAL, EXIT_LOGIN_UNVERIFIED,
    EXIT_FORWARD_INCONCLUSIVE, EXIT_FORWARD_NOT_DENIED, EXIT_FORWARD_JOURNAL, EXIT_FORWARD_UNVERIFIED,
    EXIT_DEADLINE, EXIT_OUTPUT, EXIT_RELAY};

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("{{\"code\":\"not_ready\",\"reason\":\"unsupported_platform\"}}");
    std::process::exit(125);
}

#[cfg(target_os = "linux")]
fn main() { linux::main() }

/// Fixed stage vocabulary and pure decision functions (host-testable).
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod logic {
    use super::*;
    use duduclaw_isolation::ids::{employee_account_name_valid, probe_instance, EMPLOYEE_UID_MAX, EMPLOYEE_UID_MIN};
    use std::ffi::OsString;

    pub(crate) const VERSION: u32 = 1;
    pub(crate) const SSH: &str = "/usr/bin/ssh";
    pub(crate) const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
    pub(crate) const JOURNALCTL: &str = "/usr/bin/journalctl";
    /// No `sshd`: `sshd -T` needs root; spawnd runs it (and refuses an
    /// account whose effective configuration does not deny it) before it
    /// consults any probe result.
    pub(crate) const TOOLS: [&str; 3] = [SSH, SSH_KEYGEN, JOURNALCTL];
    /// The ephemeral key's comment (also checked in `ssh-keygen -l` output).
    pub(crate) const KEY_COMMENT: &str = "duduclaw-isolation-probe";
    /// `sshd` before OpenSSH 9.8; `sshd-session` logs the session from 9.8 on;
    /// OpenSSH 10 logs authentication results from `sshd-auth`. The journalctl
    /// filter and the trusted-identifier check use exactly this set.
    pub(crate) const SSHD_IDENTIFIERS: [&str; 3] = ["sshd", "sshd-session", "sshd-auth"];
    /// The client address in records that carry the source port (session
    /// markers and `Accepted publickey`): sshd prints the peer IP there, and
    /// the relay always connects from 127.0.0.1. Shared by both matchers.
    pub(crate) const PORT_RECORD_HOSTS: [&str; 1] = ["127.0.0.1"];

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Stage {
        Usage, Identity, Tools, Workspace, Keygen, LoginInconclusive,
        LoginNotDenied, LoginJournal, LoginUnverified, ForwardInconclusive, ForwardNotDenied, ForwardJournal,
        ForwardUnverified, Deadline, Output, Relay,
    }
    impl Stage {
        #[cfg(test)]
        pub(crate) const ALL: [Stage; 16] = [Stage::Usage, Stage::Identity, Stage::Tools,
            Stage::Workspace, Stage::Keygen, Stage::LoginInconclusive,
            Stage::LoginNotDenied, Stage::LoginJournal, Stage::LoginUnverified, Stage::ForwardInconclusive,
            Stage::ForwardNotDenied, Stage::ForwardJournal, Stage::ForwardUnverified, Stage::Deadline, Stage::Output,
            Stage::Relay];
        pub(crate) fn code(self) -> i32 {
            match self {
                Stage::Usage => EXIT_USAGE, Stage::Identity => EXIT_IDENTITY, Stage::Tools => EXIT_TOOLS,
                Stage::Workspace => EXIT_WORKSPACE, Stage::Keygen => EXIT_KEYGEN,
                Stage::LoginInconclusive => EXIT_LOGIN_INCONCLUSIVE, Stage::LoginNotDenied => EXIT_LOGIN_NOT_DENIED,
                Stage::LoginJournal => EXIT_LOGIN_JOURNAL, Stage::LoginUnverified => EXIT_LOGIN_UNVERIFIED,
                Stage::ForwardInconclusive => EXIT_FORWARD_INCONCLUSIVE,
                Stage::ForwardNotDenied => EXIT_FORWARD_NOT_DENIED, Stage::ForwardJournal => EXIT_FORWARD_JOURNAL,
                Stage::ForwardUnverified => EXIT_FORWARD_UNVERIFIED,
                Stage::Deadline => EXIT_DEADLINE, Stage::Output => EXIT_OUTPUT, Stage::Relay => EXIT_RELAY,
            }
        }
        pub(crate) fn name(self) -> &'static str {
            match self {
                Stage::Usage => "usage", Stage::Identity => "identity", Stage::Tools => "tools",
                Stage::Workspace => "workspace", Stage::Keygen => "keygen",
                Stage::LoginInconclusive => "login_inconclusive", Stage::LoginNotDenied => "login_not_denied",
                Stage::LoginJournal => "login_journal", Stage::LoginUnverified => "login_unverified",
                Stage::ForwardInconclusive => "forward_inconclusive",
                Stage::ForwardNotDenied => "forward_not_denied", Stage::ForwardJournal => "forward_journal",
                Stage::ForwardUnverified => "forward_unverified",
                Stage::Deadline => "deadline", Stage::Output => "output", Stage::Relay => "relay",
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Mode { Probe { account: String, port: u16 }, Relay { source: u16, dest: u16 } }

    /// `args` excludes argv[0]. Exactly one `<account>.<port>` argument (the
    /// shared instance rule, [`probe_instance`]: one `.`, the employee name
    /// rule, a canonical decimal port), or exactly `--relay <source> <dest>`
    /// with plain decimal ports; anything else is a usage error.
    pub(crate) fn parse_args(args: &[OsString]) -> Option<Mode> {
        let args: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
        match args.as_slice() {
            ["--relay", source, dest] => Some(Mode::Relay { source: port_number(source)?, dest: port_number(dest)? }),
            [instance] => probe_instance(instance).map(|(account, port)| Mode::Probe { account: account.to_owned(), port }),
            _ => None,
        }
    }
    /// 1..=65535 written as plain decimal digits without a leading zero (the
    /// shared rule, also the `port` line's).
    pub(crate) fn port_number(text: &str) -> Option<u16> { duduclaw_isolation::ssh_config::port_number(text) }

    /// uid of the single /etc/passwd row named `name`; `None` when absent,
    /// duplicated or malformed.
    pub(crate) fn passwd_uid(text: &str, name: &str) -> Option<u32> {
        let mut found = None;
        for line in text.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.first() != Some(&name) { continue; }
            if fields.len() != 7 || found.is_some() { return None; }
            found = Some(fields[2].parse::<u32>().ok()?);
        }
        found
    }
    /// Stage `identity`: NOT root (the unprivileged unit is the only supported
    /// way to run the probe), the employee name rule, and a local account in
    /// the employee uid range.
    pub(crate) fn identity_allowed(euid: u32, name: &str, passwd: &str) -> bool {
        euid != 0 && employee_account_name_valid(name)
            && passwd_uid(passwd, name).is_some_and(|uid| (EMPLOYEE_UID_MIN..=EMPLOYEE_UID_MAX).contains(&uid))
    }
    /// Stage `tools` (fstat of the opened file): a regular, executable file
    /// owned by root and writable by neither group nor other.
    pub(crate) fn tool_metadata_safe(is_file: bool, uid: u32, mode: u32) -> bool {
        is_file && uid == 0 && mode & 0o022 == 0 && mode & 0o111 != 0
    }
    /// This binary's own path is embedded in ssh's ProxyCommand (run by
    /// /bin/sh, with `%` token expansion): absolute, and only `[A-Za-z0-9/._-]`.
    pub(crate) fn proxy_path_safe(path: &str) -> bool {
        path.starts_with('/') && !path.contains("..")
            && path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
    }

    /// Stage `keygen`: the `SHA256:<fingerprint>` token of
    /// `ssh-keygen -l -E sha256 -f <key>.pub`, whose single line must be
    /// exactly `256 SHA256:<43 unpadded base64 characters> <KEY_COMMENT> (ED25519)`.
    pub(crate) fn key_fingerprint(text: &str) -> Option<String> {
        let mut lines = text.lines().filter(|line| !line.trim().is_empty());
        let line = lines.next()?;
        if lines.next().is_some() { return None; }
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["256", fingerprint, comment, "(ED25519)"] if *comment == KEY_COMMENT && fingerprint_shape(fingerprint) =>
                Some((*fingerprint).to_owned()),
            _ => None,
        }
    }
    fn fingerprint_shape(text: &str) -> bool {
        text.strip_prefix("SHA256:").is_some_and(|digest| digest.len() == 43
            && digest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/'))
    }

    /// The ssh client argv: the root-test harness option set
    /// (installed_account_root_tests.rs `ssh_base`) with a fresh, never
    /// authorised key, no host-key state, and this binary as ProxyCommand.
    pub(crate) fn ssh_arguments(key: &str, proxy: &str, account: &str, forwarding: bool) -> Vec<String> {
        let mut args: Vec<String> = vec!["-F".into(), "/dev/null".into()];
        let mut options = vec!["BatchMode=yes".to_owned(), "IdentitiesOnly=yes".into(), format!("IdentityFile={key}"),
            "PreferredAuthentications=publickey".into(), "PubkeyAuthentication=yes".into(),
            "PasswordAuthentication=no".into(), "KbdInteractiveAuthentication=no".into(),
            "StrictHostKeyChecking=no".into(), "UserKnownHostsFile=/dev/null".into(),
            "GlobalKnownHostsFile=/dev/null".into(), "ConnectTimeout=5".into(), format!("ProxyCommand={proxy}")];
        if forwarding {
            options.extend(["ControlMaster=no".to_owned(), "ControlPath=none".into(), "ExitOnForwardFailure=yes".into()]);
        }
        for option in options { args.push("-o".into()); args.push(option); }
        if forwarding { args.extend(["-N".to_owned(), "-R".into(), "127.0.0.1:0:127.0.0.1:9".into()]); }
        args.extend(["-l".to_owned(), account.to_owned(), "127.0.0.1".into()]);
        if !forwarding { args.push("/usr/bin/true".into()); }
        args
    }
    pub(crate) fn proxy_command(own: &str, source: u16, dest: u16) -> String { format!("{own} --relay {source} {dest}") }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ClientExit { Code(i32), Signal, TimedOut }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Verdict { Denied, Succeeded, Inconclusive }
    /// The client side only. The harness's `ssh_denied`: exit 255 AND a line
    /// ending `: Permission denied (publickey).`. Exit 0 (or a `-N` forwarding
    /// client still connected at its kill timer) is `Succeeded`: the client
    /// THINKS it got in, which proves nothing about sshd until the journal
    /// agrees ([`attempt_stage`]). Anything else is inconclusive.
    pub(crate) fn client_verdict(exit: ClientExit, stderr: &str, forwarding: bool) -> Verdict {
        match exit {
            ClientExit::Code(0) => Verdict::Succeeded,
            ClientExit::Code(255) if stderr.lines().any(|line| line.ends_with(": Permission denied (publickey).")) =>
                Verdict::Denied,
            ClientExit::TimedOut if forwarding => Verdict::Succeeded,
            _ => Verdict::Inconclusive,
        }
    }

    /// What sshd's own journal records say about one attempt (its source port).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Records {
        /// [`journal_denies`]: the DenyUsers refusal of this session.
        pub denied: bool,
        /// [`journal_accepts`]: `Accepted publickey` for this port and key.
        pub accepted: bool,
    }
    /// The attempt's stage from the client verdict and sshd's records:
    /// - denied by the client AND sshd's DenyUsers record (and no Accepted
    ///   record for this port and key) ⇒ pass;
    /// - denied by the client without that ⇒ `*_journal`;
    /// - succeeded AND sshd's own Accepted record ⇒ `*_not_denied` (the one
    ///   proof of reachability: spawnd tombstones the uid on it);
    /// - succeeded WITHOUT the Accepted record ⇒ `*_unverified` (inconclusive;
    ///   e.g. a fake server on a port sshd left unbound);
    /// - otherwise `*_inconclusive`.
    pub(crate) fn attempt_stage(verdict: Verdict, records: Records, forwarding: bool) -> Result<(), Stage> {
        let (inconclusive, not_denied, journal, unverified) = if forwarding {
            (Stage::ForwardInconclusive, Stage::ForwardNotDenied, Stage::ForwardJournal, Stage::ForwardUnverified)
        } else {
            (Stage::LoginInconclusive, Stage::LoginNotDenied, Stage::LoginJournal, Stage::LoginUnverified)
        };
        match verdict {
            Verdict::Denied if records.denied && !records.accepted => Ok(()),
            Verdict::Denied => Err(journal),
            Verdict::Succeeded if records.accepted => Err(not_denied),
            Verdict::Succeeded => Err(unverified),
            Verdict::Inconclusive => Err(inconclusive),
        }
    }

    /// Every line of `journalctl --output=json`, or `None` when any non-empty
    /// line is not a JSON value (both matchers then refuse).
    fn journal_rows(text: &str) -> Option<Vec<serde_json::Value>> {
        text.lines().filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<serde_json::Value>(line).ok()).collect()
    }
    fn journal_field(row: &serde_json::Value, name: &str) -> Option<String> {
        row.get(name).and_then(serde_json::Value::as_str).map(str::to_owned)
    }
    /// A record journald attributes to root (`_UID` is a trusted field) under
    /// one of [`SSHD_IDENTIFIERS`].
    fn sshd_root(row: &serde_json::Value) -> bool {
        journal_field(row, "_UID").as_deref() == Some("0")
            && journal_field(row, "SYSLOG_IDENTIFIER").is_some_and(|id| SSHD_IDENTIFIERS.contains(&id.as_str()))
    }

    /// The harness's `ssh_policy_journal`, restricted to [`SSHD_IDENTIFIERS`]
    /// records: a root (_UID 0) record saying the account from
    /// 127.0.0.1/localhost (sshd prints the canonical host name there, which
    /// may be `localhost`) is not allowed because listed in DenyUsers. That
    /// message carries no port, so it is bound to THIS source port by `_PID`
    /// equality with a root session record that carries the port (connection
    /// closed / disconnected / failed publickey from [`PORT_RECORD_HOSTS`]).
    /// PID equality holds when one process logs both (OpenSSH ≤ 9.7 `sshd`,
    /// 9.8+ `sshd-session`, or both from `sshd-auth`); a split across PIDs
    /// (OpenSSH 10 `sshd-auth` + `sshd-session`) is refused, never guessed.
    /// Any non-JSON line refuses.
    pub(crate) fn journal_denies(text: &str, user: &str, port: u16) -> bool {
        let Some(rows) = journal_rows(text) else { return false };
        let port = port.to_string();
        let mut sessions = std::collections::BTreeSet::new();
        for row in rows.iter().filter(|row| sshd_root(row)) {
            let Some(message) = journal_field(row, "MESSAGE") else { continue };
            let words: Vec<&str> = message.split_whitespace().collect();
            let marks = PORT_RECORD_HOSTS.iter().any(|&host| {
                let connection_closed = words.as_slice() == ["Connection", "closed", "by", "invalid", "user", user, host, "port", &port, "[preauth]"];
                let disconnected = words.as_slice() == ["Disconnected", "from", "invalid", "user", user, host, "port", &port, "[preauth]"];
                let failed_key = words.get(..11) == Some(["Failed", "publickey", "for", "invalid", "user", user, "from", host, "port", &port, "ssh2:"].as_slice());
                connection_closed || disconnected || failed_key
            });
            if marks { if let Some(pid) = journal_field(row, "_PID") { sessions.insert(pid); } }
        }
        rows.iter().any(|row| {
            if !sshd_root(row) || !journal_field(row, "_PID").is_some_and(|pid| sessions.contains(&pid)) { return false; }
            let Some(message) = journal_field(row, "MESSAGE") else { return false };
            let message = message.strip_suffix(" [preauth]").unwrap_or(&message);
            ["127.0.0.1", "localhost"].into_iter().any(|host|
                message == format!("User {user} from {host} not allowed because listed in DenyUsers"))
        })
    }

    /// sshd's own success record for THIS attempt: a root record under one of
    /// [`SSHD_IDENTIFIERS`] whose message is exactly
    /// `Accepted publickey for <user> from <host> port <port> ssh2: ED25519 <fingerprint>`
    /// with `<host>` from [`PORT_RECORD_HOSTS`] (the same host rule as the
    /// denial matcher's port-carrying records). It carries the port and the
    /// key itself, so no PID correlation is needed. Any non-JSON line refuses.
    pub(crate) fn journal_accepts(text: &str, user: &str, port: u16, fingerprint: &str) -> bool {
        let Some(rows) = journal_rows(text) else { return false };
        let expected: Vec<String> = PORT_RECORD_HOSTS.iter()
            .map(|host| format!("Accepted publickey for {user} from {host} port {port} ssh2: ED25519 {fingerprint}")).collect();
        rows.iter().any(|row| sshd_root(row) && journal_field(row, "MESSAGE").is_some_and(|message| expected.contains(&message)))
    }
    /// Both matchers over one journal read.
    pub(crate) fn journal_records(text: &str, user: &str, port: u16, fingerprint: &str) -> Records {
        Records { denied: journal_denies(text, user, port), accepted: journal_accepts(text, user, port, fingerprint) }
    }
    /// The journalctl argv: this boot, exactly [`SSHD_IDENTIFIERS`], since the
    /// attempt started, JSON with the four fields the matchers read.
    pub(crate) fn journal_arguments(since: &str) -> Vec<String> {
        let mut args = vec!["--boot=0".to_owned()];
        args.extend(SSHD_IDENTIFIERS.iter().map(|id| format!("--identifier={id}")));
        args.extend(["--since".to_owned(), since.to_owned(), "--no-pager".into(), "--output=json".into(),
            "--output-fields=MESSAGE,_PID,_UID,SYSLOG_IDENTIFIER".into()]);
        args
    }

    /// The single success line. `account` already passed the name rule, so it
    /// needs no JSON escaping.
    pub(crate) fn success_line(account: &str, port: u16) -> String {
        format!("{{\"version\":{VERSION},\"account\":\"{account}\",\"port\":{port},\"result\":\"denied\"}}\n")
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::logic::*;
    use std::ffi::OsString;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// The unit's TimeoutStartSec is 30 s; the probe gives up first.
    const DEADLINE: Duration = Duration::from_secs(25);
    const TOOL_LIMIT: Duration = Duration::from_secs(5);
    const LOGIN_LIMIT: Duration = Duration::from_secs(10);
    const FORWARD_LIMIT: Duration = Duration::from_secs(10);
    const MAX_TEXT: u64 = 4 * 1024 * 1024;
    /// Journal reads per attempt, [`JOURNAL_RETRY`] apart. There is no
    /// `journalctl --sync` first: it needs root (journald's own socket), and
    /// the probe is not root; the bounded re-reads stand in for it.
    const JOURNAL_ATTEMPTS: usize = 10;
    const JOURNAL_RETRY: Duration = Duration::from_millis(200);

    fn fail(stage: Stage) -> ! {
        let _ = writeln!(io::stderr(), "{{\"code\":\"ssh_probe_failed\",\"stage\":\"{}\"}}", stage.name());
        std::process::exit(stage.code())
    }
    fn denied() -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, "refused") }

    pub fn main() {
        // A panic never prints a message; it exits 101.
        std::panic::set_hook(Box::new(|_| {}));
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        match parse_args(&args) {
            None => fail(Stage::Usage),
            // ProxyCommand mode: stdout is the SSH stream, so nothing but relayed
            // bytes is ever written there.
            Some(Mode::Relay { source, dest }) => match relay(source, dest, 0, 1) {
                Ok(()) => std::process::exit(0),
                Err(_) => fail(Stage::Relay),
            },
            Some(Mode::Probe { account, port }) => match probe(&account, port, Instant::now() + DEADLINE) {
                Ok(()) => {
                    let mut out = io::stdout().lock();
                    if out.write_all(success_line(&account, port).as_bytes()).and_then(|()| out.flush()).is_err() {
                        fail(Stage::Output);
                    }
                    std::process::exit(0)
                }
                Err(stage) => fail(stage),
            },
        }
    }

    /// Every step; the workspace (and the ephemeral key in it) is removed when
    /// this returns, before the caller exits.
    fn probe(account: &str, port: u16, deadline: Instant) -> Result<(), Stage> {
        // 1. identity: never root (only the unprivileged unit may run it)
        // SAFETY: argument-free query.
        let euid = unsafe { libc::geteuid() };
        if euid == 0 { return Err(Stage::Identity); }
        let passwd = read_text(Path::new("/etc/passwd")).map_err(|_| Stage::Identity)?;
        if !identity_allowed(euid, account, &passwd) { return Err(Stage::Identity); }
        // 2. tools (spawnd only starts the unit on a host with /usr/sbin/sshd,
        // after its own `sshd -T` check; the probe never runs sshd)
        for tool in TOOLS { trusted_executable(Path::new(tool)).map_err(|_| Stage::Tools)?; }
        let own = own_executable().map_err(|_| Stage::Tools)?;
        let work = Workspace::create(euid).map_err(|_| Stage::Workspace)?;
        // 3. ephemeral key, never authorised anywhere, and its fingerprint
        let key = work.dir.join("key");
        let key_text = key.to_str().ok_or(Stage::Keygen)?.to_owned();
        let keygen = run_tool(&work, SSH_KEYGEN, &["-q", "-t", "ed25519", "-N", "", "-C", KEY_COMMENT,
            "-f", &key_text], limit(deadline, TOOL_LIMIT)?).map_err(|_| Stage::Keygen)?;
        if keygen.exit != ClientExit::Code(0) { return Err(Stage::Keygen); }
        let meta = fs::symlink_metadata(&key).map_err(|_| Stage::Keygen)?;
        if !meta.is_file() || meta.uid() != euid || meta.mode() & 0o077 != 0 { return Err(Stage::Keygen); }
        let public = format!("{key_text}.pub");
        let listed = run_tool(&work, SSH_KEYGEN, &["-l", "-E", "sha256", "-f", &public], limit(deadline, TOOL_LIMIT)?)
            .map_err(|_| Stage::Keygen)?;
        if listed.exit != ClientExit::Code(0) { return Err(Stage::Keygen); }
        let fingerprint = key_fingerprint(&listed.stdout).ok_or(Stage::Keygen)?;
        // 4. login attempt + journal corroboration
        attempt(&work, &own, &key_text, &fingerprint, account, port, false, deadline)?;
        // 5. forwarding attempt + journal corroboration
        attempt(&work, &own, &key_text, &fingerprint, account, port, true, deadline)?;
        Ok(())
    }

    fn limit(deadline: Instant, own: Duration) -> Result<Duration, Stage> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { Err(Stage::Deadline) } else { Ok(remaining.min(own)) }
    }

    #[allow(clippy::too_many_arguments)]
    fn attempt(work: &Workspace, own: &str, key: &str, fingerprint: &str, account: &str, port: u16, forwarding: bool,
        deadline: Instant) -> Result<(), Stage> {
        let (inconclusive, own_limit) = if forwarding {
            (Stage::ForwardInconclusive, FORWARD_LIMIT)
        } else {
            (Stage::LoginInconclusive, LOGIN_LIMIT)
        };
        let source = free_port().map_err(|_| inconclusive)?;
        let started = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| inconclusive)?.as_secs();
        let args = ssh_arguments(key, &proxy_command(own, source, port), account, forwarding);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let bound = limit(deadline, own_limit)?;
        let result = run_tool(work, SSH, &args, bound).map_err(|_| inconclusive)?;
        // A timer shortened by the overall deadline proves nothing either way.
        if result.exit == ClientExit::TimedOut && bound < own_limit { return Err(Stage::Deadline); }
        let verdict = client_verdict(result.exit, &result.stderr, forwarding);
        // Read until the record the verdict needs is there (or the reads run out).
        let records = match verdict {
            Verdict::Inconclusive => Records::default(),
            Verdict::Denied => read_journal(work, account, source, fingerprint, started, deadline,
                |records| records.denied && !records.accepted)?,
            Verdict::Succeeded => read_journal(work, account, source, fingerprint, started, deadline,
                |records| records.accepted)?,
        };
        attempt_stage(verdict, records, forwarding)
    }

    /// The records of the last successful journal read, at most
    /// [`JOURNAL_ATTEMPTS`] reads, stopping early once `enough`; none read ⇒
    /// nothing found. `Err(Deadline)`: the overall deadline expired.
    fn read_journal(work: &Workspace, account: &str, source: u16, fingerprint: &str, started: u64, deadline: Instant,
        enough: fn(Records) -> bool) -> Result<Records, Stage> {
        let args = journal_arguments(&format!("@{started}"));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut records = Records::default();
        for attempt in 0..JOURNAL_ATTEMPTS {
            if let Ok(journal) = run_tool(work, JOURNALCTL, &args, limit(deadline, TOOL_LIMIT)?) {
                if journal.exit == ClientExit::Code(0) {
                    records = journal_records(&journal.stdout, account, source, fingerprint);
                    if enough(records) { return Ok(records); }
                }
            }
            if attempt + 1 < JOURNAL_ATTEMPTS { std::thread::sleep(JOURNAL_RETRY); }
        }
        Ok(records)
    }

    /// A loopback port free at this instant (bind 127.0.0.1:0, read, close).
    fn free_port() -> io::Result<u16> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        Ok(listener.local_addr()?.port())
    }

    fn read_text(path: &Path) -> io::Result<String> {
        let mut bytes = Vec::new();
        File::open(path)?.take(MAX_TEXT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_TEXT { return Err(denied()); }
        String::from_utf8(bytes).map_err(|_| denied())
    }

    /// fstat of the opened file, never a path-based check.
    fn trusted_executable(path: &Path) -> io::Result<()> {
        let meta = File::open(path)?.metadata()?;
        if tool_metadata_safe(meta.is_file(), meta.uid(), meta.mode()) { Ok(()) } else { Err(denied()) }
    }
    fn own_executable() -> io::Result<String> {
        let path = std::env::current_exe()?;
        let text = path.to_str().ok_or_else(denied)?.to_owned();
        if !proxy_path_safe(&text) { return Err(denied()); }
        trusted_executable(&path)?;
        Ok(text)
    }

    /// 0700 directory owned by the probe's own (unprivileged) uid on the
    /// unit's private /tmp; removed on drop.
    struct Workspace { dir: PathBuf, sequence: std::cell::Cell<u32> }
    impl Workspace {
        fn create(owner: u32) -> io::Result<Self> {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.subsec_nanos()).unwrap_or(0);
            let dir = PathBuf::from(format!("/tmp/duduclaw-isolation-probe-{}-{nanos}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            let work = Workspace { dir, sequence: std::cell::Cell::new(0) };
            let meta = fs::symlink_metadata(&work.dir)?;
            if !meta.is_dir() || meta.uid() != owner || meta.mode() & 0o777 != 0o700 { return Err(denied()); }
            Ok(work)
        }
        fn output_file(&self, suffix: &str) -> io::Result<(PathBuf, File)> {
            let id = self.sequence.get();
            self.sequence.set(id + 1);
            let path = self.dir.join(format!("{id}.{suffix}"));
            let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
            Ok((path, file))
        }
    }
    impl Drop for Workspace {
        fn drop(&mut self) {
            // Best effort; PrivateTmp removes the whole /tmp at unit end anyway.
            if let Ok(entries) = fs::read_dir(&self.dir) {
                for entry in entries.flatten() { let _ = fs::remove_file(entry.path()); }
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }

    struct ToolResult { exit: ClientExit, stdout: String, stderr: String }

    /// The only process creation of the probe: fixed absolute tool path, fixed
    /// argv, empty environment (plus LC_ALL=C), cwd `/`, stdin /dev/null,
    /// stdout/stderr to 0600 files in the workspace, its own process group.
    /// Waited with a timer; on expiry the whole group (ssh and its ProxyCommand)
    /// is killed before the child is reaped.
    fn run_tool(work: &Workspace, program: &str, args: &[&str], timeout: Duration) -> io::Result<ToolResult> {
        let (out_path, out) = work.output_file("out")?;
        let (err_path, err) = work.output_file("err")?;
        let mut child = Command::new(program).args(args).env_clear().env("LC_ALL", "C").current_dir("/")
            .stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err)).process_group(0).spawn()?;
        let deadline = Instant::now() + timeout;
        let exit = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code().map_or(ClientExit::Signal, ClientExit::Code),
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
            if Instant::now() >= deadline {
                let group = i32::try_from(child.id()).map_err(|_| denied())?;
                // SAFETY: the child is not reaped yet, so its pid (= its process
                // group id) cannot have been reused.
                unsafe { libc::kill(-group, libc::SIGKILL); }
                let _ = child.kill();
                let _ = child.wait();
                break ClientExit::TimedOut;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = read_text(&out_path);
        let stderr = read_text(&err_path);
        let _ = fs::remove_file(&out_path);
        let _ = fs::remove_file(&err_path);
        Ok(ToolResult { exit, stdout: stdout?, stderr: stderr? })
    }

    /// `--relay`: connect from 127.0.0.1:`source` to 127.0.0.1:`dest`, then
    /// copy `input` → socket and socket → `output` until either side closes.
    pub(super) fn relay(source: u16, dest: u16, input: RawFd, output: RawFd) -> io::Result<()> {
        let socket = connect_from(source, dest)?;
        pump(input, output, socket.as_raw_fd())
    }

    fn loopback(port: u16) -> libc::sockaddr_in {
        libc::sockaddr_in { sin_family: libc::AF_INET as libc::sa_family_t, sin_port: port.to_be(),
            sin_addr: libc::in_addr { s_addr: u32::from(Ipv4Addr::LOCALHOST).to_be() }, sin_zero: [0; 8] }
    }
    fn connect_from(source: u16, dest: u16) -> io::Result<TcpStream> {
        // SAFETY: plain socket creation; the descriptor is owned immediately.
        let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: just returned to this process only.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        let off: libc::c_int = 0;
        // SAFETY: valid option pointer and length for SO_REUSEADDR.
        if unsafe { libc::setsockopt(raw, libc::SOL_SOCKET, libc::SO_REUSEADDR, (&off as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t) } != 0 { return Err(io::Error::last_os_error()); }
        let (local, remote) = (loopback(source), loopback(dest));
        let length = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        // SAFETY: fully initialized sockaddr_in with its exact length.
        if unsafe { libc::bind(raw, (&local as *const libc::sockaddr_in).cast(), length) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        if unsafe { libc::connect(raw, (&remote as *const libc::sockaddr_in).cast(), length) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = TcpStream::from(socket);
        if stream.local_addr()? != SocketAddr::from((Ipv4Addr::LOCALHOST, source))
            || stream.peer_addr()? != SocketAddr::from((Ipv4Addr::LOCALHOST, dest)) { return Err(denied()); }
        Ok(stream)
    }
    fn read_fd(fd: RawFd, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: writes at most buffer.len() bytes into the buffer.
            let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if count >= 0 { return Ok(count as usize); }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted { return Err(error); }
        }
    }
    fn write_all_fd(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            // SAFETY: reads at most data.len() bytes from the slice.
            let count = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
            if count < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted { continue; }
                return Err(error);
            }
            if count == 0 { return Err(io::ErrorKind::WriteZero.into()); }
            data = &data[count as usize..];
        }
        Ok(())
    }
    fn pump(input: RawFd, output: RawFd, socket: RawFd) -> io::Result<()> {
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let mut fds = [libc::pollfd { fd: input, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: socket, events: libc::POLLIN, revents: 0 }];
            // SAFETY: two initialized pollfd entries.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted { continue; }
                return Err(error);
            }
            for (index, (from, to)) in [(input, socket), (socket, output)].into_iter().enumerate() {
                let events = fds[index].revents;
                if events & libc::POLLNVAL != 0 { return Err(denied()); }
                if events & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 { continue; }
                let count = read_fd(from, &mut buffer)?;
                if count == 0 { return Ok(()); }
                write_all_fd(to, &buffer[..count])?;
            }
        }
    }
}
