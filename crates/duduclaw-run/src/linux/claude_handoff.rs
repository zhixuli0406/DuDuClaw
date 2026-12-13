//! One isolated Claude launch, one verified peer, one anonymous MCP endpoint.
//! No registry defaults, filesystem sockets or retry after a peer is accepted.
use crate::{Error, Result, linux::fd, validation::Identity};
use rustix::net::{
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg, sockopt::socket_peercred,
};
use std::{
    fs,
    io::{ErrorKind, IoSlice},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        linux::net::SocketAddrExt,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::{SocketAddr, UnixListener},
        },
    },
    time::{Duration, Instant},
};

use duduclaw_isolation::claude_bridge::{ACK, ADDRESS, COMMAND, FLAG, OFFER};

fn io<T, E>(r: std::result::Result<T, E>) -> Result<T> {
    r.map_err(|_| Error::Descriptors)
}
fn ensure(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Descriptors) }
}
fn value<'a>(status: &'a str, key: &str) -> Result<&'a str> {
    status
        .lines()
        .find_map(|s| s.strip_prefix(key))
        .map(str::trim)
        .ok_or(Error::Process)
}
fn check_exec(pid: i32, image: Identity) -> Result<()> {
    let file = io(fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(format!("/proc/{pid}/exe")))?;
    ensure(fd::observe(file.as_raw_fd())?.identity == image)
}
fn process(pid: i32, parent: i32, image: Identity, uid: u32, gid: u32) -> Result<u64> {
    ensure(pid > 1 && pid != parent)?;
    let path = format!("/proc/{pid}");
    let status = io(fs::read_to_string(format!("{path}/status")))?;
    ensure(io(value(&status, "PPid:")?.parse::<i32>())? == parent)?;
    for (key, id) in [("Uid:", uid), ("Gid:", gid)] {
        let values = value(&status, key)?
            .split_whitespace()
            .map(str::parse::<u32>);
        ensure(io(values.collect::<std::result::Result<Vec<_>, _>>())? == [id; 4])?;
    }
    ensure(value(&status, "NoNewPrivs:")? == "1")?;
    ensure(value(&status, "Seccomp:")? == "2")?;
    for name in ["pid", "net", "mnt", "user"] {
        let n = io(fs::metadata(format!("{path}/ns/{name}")))?;
        let own = io(fs::metadata(format!("/proc/self/ns/{name}")))?;
        ensure((n.dev(), n.ino()) == (own.dev(), own.ino()))?;
    }
    ensure(io(fs::read(format!("{path}/cgroup")))? == io(fs::read("/proc/self/cgroup"))?)?;
    check_exec(pid, image)?;
    let raw = io(fs::read_to_string(format!("{path}/stat")))?;
    let tail = raw.rsplit_once(')').ok_or(Error::Process)?.1;
    let started = io(tail
        .split_ascii_whitespace()
        .nth(19)
        .ok_or(Error::Process)?
        .parse::<u64>())?;
    ensure(started != 0)?;
    Ok(started)
}

pub struct Handoff {
    listener: UnixListener,
    runtime: Identity,
    bridge: Identity,
    uid: u32,
    gid: u32,
}

impl Handoff {
    pub fn bind(runtime: Identity, bridge: Identity, uid: u32, gid: u32) -> Result<Self> {
        ensure(
            uid != 0
                && gid != 0
                && uid == unsafe { libc::geteuid() }
                && gid == unsafe { libc::getegid() },
        )?;
        ensure(bridge.inode != 0 && runtime.inode != 0 && bridge != runtime)?;
        let address = io(SocketAddr::from_abstract_name(ADDRESS))?;
        let listener = io(UnixListener::bind_addr(&address))?;
        io(listener.set_nonblocking(true))?;
        Ok(Self {
            listener,
            runtime,
            bridge,
            uid,
            gid,
        })
    }
    fn observe(&self, runtime: i32, bridge: i32, endpoint: BorrowedFd<'_>) -> Result<(u64, u64)> {
        let a = process(
            runtime,
            std::process::id() as i32,
            self.runtime,
            self.uid,
            self.gid,
        )?;
        let b = process(bridge, runtime, self.bridge, self.uid, self.gid)?;
        ensure(
            io(fs::read(format!("/proc/{bridge}/cmdline")))?
                == format!("{COMMAND}\0{FLAG}\0").as_bytes(),
        )?;
        let expected = io(fs::read_link(format!(
            "/proc/self/fd/{}",
            endpoint.as_raw_fd()
        )))?;
        ensure(io(fs::read_link(format!("/proc/{runtime}/fd/3")))? == expected)?;
        Ok((a, b))
    }
    pub fn deliver(
        self,
        runtime: i32,
        endpoint: BorrowedFd<'_>,
        deadline: Instant,
        stopped: impl Fn() -> bool,
    ) -> Result<u32> {
        fd::socketpair_endpoint(endpoint.as_raw_fd())?;
        let live = || ensure(Instant::now() < deadline && !stopped());
        let peer = loop {
            live()?;
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    check_exec(runtime, self.runtime)?;
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => return Err(Error::Process),
            }
        };
        let creds = io(socket_peercred(&peer))?;
        ensure(creds.uid.as_raw() == self.uid && creds.gid.as_raw() == self.gid)?;
        let bridge = creds.pid.as_raw_nonzero().get();
        let witness = self.observe(runtime, bridge, endpoint)?;
        let mut storage = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut storage);
        let rights = [endpoint.as_fd()];
        ensure(control.push(SendAncillaryMessage::ScmRights(&rights)))?;
        ensure(self.observe(runtime, bridge, endpoint)? == witness)?;
        live()?;
        let sent = io(sendmsg(
            &peer,
            &[IoSlice::new(&[OFFER])],
            &mut control,
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        ))?;
        ensure(sent == 1)?;
        io(peer.shutdown(std::net::Shutdown::Write))?;
        // Require the measured child to acknowledge validation before readiness.
        // The listener is consumed regardless of outcome. No second accept.
        let mut ack = [0u8; 2];
        let mut acknowledged = false;
        loop {
            live()?;
            let mut empty = rustix::net::RecvAncillaryBuffer::default();
            let packet = rustix::net::recvmsg(
                &peer,
                &mut [std::io::IoSliceMut::new(&mut ack)],
                &mut empty,
                rustix::net::RecvFlags::DONTWAIT,
            );
            match packet {
                Ok(msg)
                    if msg.flags.intersects(
                        rustix::net::ReturnFlags::CTRUNC | rustix::net::ReturnFlags::TRUNC,
                    ) =>
                {
                    return Err(Error::Descriptors);
                }
                Ok(msg) if !acknowledged && msg.bytes == 1 && ack[0] == ACK => acknowledged = true,
                Ok(msg) if acknowledged && msg.bytes == 0 => break,
                Err(rustix::io::Errno::AGAIN) => std::thread::sleep(Duration::from_millis(3)),
                _ => return Err(Error::Descriptors),
            }
        }
        ensure(self.observe(runtime, bridge, endpoint)? == witness)?;
        // The peer must hold the exact anonymous socket in slot 3 after its acknowledgement.
        // Re-establish both process identities around the kernel descriptor readback.
        let received = io(fs::read_link(format!("/proc/{bridge}/fd/3")))?;
        ensure(
            received
                == io(fs::read_link(format!(
                    "/proc/self/fd/{}",
                    endpoint.as_raw_fd()
                )))?,
        )?;
        ensure(self.observe(runtime, bridge, endpoint)? == witness)?;
        drop(self.listener);
        live()?;
        u32::try_from(bridge).map_err(|_| Error::Process)
    }
}
