//! Receive exactly one socket from the runtime's direct supervisor.
use duduclaw_isolation::claude_bridge::{ACK, ADDRESS, OFFER};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, recvmsg,
    sockopt::socket_peercred,
};
use std::os::fd::AsRawFd;
use std::{
    fs,
    io::{self, IoSliceMut, Read},
    mem::MaybeUninit,
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixStream},
    },
    time::Duration,
};

fn reject() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn parent(pid: i32) -> io::Result<i32> {
    fs::read_to_string(format!("/proc/{pid}/status"))?
        .lines()
        .find_map(|s| s.strip_prefix("PPid:"))
        .and_then(|s| s.trim().parse().ok())
        .filter(|p| *p > 0)
        .ok_or_else(reject)
}

pub fn receive() -> io::Result<UnixStream> {
    // Fail on ambiguous delivery. Never fall back from an inherited channel.
    if unsafe { libc::fcntl(3, libc::F_GETFD) } != -1
        || io::Error::last_os_error().raw_os_error() != Some(libc::EBADF)
    {
        return Err(reject());
    }
    let me = std::process::id() as i32;
    let runtime = parent(me)?;
    let launcher = parent(runtime)?;
    let address = SocketAddr::from_abstract_name(ADDRESS)?;
    let control = UnixStream::connect_addr(&address)?;
    // Leave slot 3 free for the kernel to place the single CLOEXEC right.
    // Reject a racing descriptor allocation instead of replacing an unknown fd.
    if control.as_raw_fd() != 3 || unsafe { libc::geteuid() } == 0 {
        return Err(reject());
    }
    let mut channel = control.try_clone()?;
    drop(control);
    channel.set_read_timeout(Some(Duration::from_secs(4)))?;
    let peer = socket_peercred(&channel)?;
    if peer.pid.as_raw_nonzero().get() != launcher
        || peer.uid.as_raw() != unsafe { libc::geteuid() }
        || peer.gid.as_raw() != unsafe { libc::getegid() }
    {
        return Err(reject());
    }
    let mut buf = [0; 2];
    let mut storage = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut storage);
    let msg = recvmsg(
        &channel,
        &mut [IoSliceMut::new(&mut buf)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg.bytes != 1
        || buf[0] != OFFER
        || msg
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(reject());
    }
    let mut controls = ancillary.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut rights)) = controls.next() else {
        return Err(reject());
    };
    let fd = rights.next().ok_or_else(reject)?;
    if fd.as_raw_fd() != 3
        || rights.next().is_some()
        || controls.next().is_some()
        || channel.read(&mut buf)? != 0
        || parent(me)? != runtime
        || parent(runtime)? != launcher
    {
        return Err(reject());
    }
    let endpoint = UnixStream::from(fd);
    duduclaw_mcp_boundary::socket::validate(&endpoint).map_err(|_| reject())?;
    channel.set_write_timeout(Some(Duration::from_secs(1)))?;
    std::io::Write::write_all(&mut channel, &[ACK])?;
    channel.shutdown(std::net::Shutdown::Write)?;
    Ok(endpoint)
}
