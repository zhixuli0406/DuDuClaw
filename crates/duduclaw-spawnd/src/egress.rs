//! Root-to-egress control. Acknowledgement precedes release of the forwarder fd.
use std::{io, os::fd::{BorrowedFd, AsFd, OwnedFd}};
use duduclaw_isolation::{egress::{EgressControl, EgressControlResponse, ProfileId},
    ids::{RunId, RequestId}, ipc::{self, Envelope}};
use crate::transport::Seqpacket;

fn unavailable() -> io::Error { io::Error::other("egress unavailable") }
pub struct EgressControlClient {
    socket: Option<Seqpacket>,
    peer: (u32, u32),
}
impl EgressControlClient {
    pub fn connect() -> io::Result<Self> {
        let peer = crate::server::named_identity(c"duduclaw-egress")?;
        Ok(Self { socket: Some(Seqpacket::connect_fixed_egress()?), peer })
    }
    pub fn register(&mut self, request: RequestId, run: RunId, profile: ProfileId, fd: BorrowedFd<'_>) -> io::Result<()> {
        match self.exchange(request, EgressControl::Register { run_id: run, profile_id: profile }, &[fd])? {
            EgressControlResponse::Registered => Ok(()), _ => { self.socket = None; Err(unavailable()) }
        }
    }
    pub fn unregister(&mut self, request: RequestId, run: RunId) -> io::Result<()> {
        match self.exchange(request, EgressControl::Unregister { run_id: run }, &[])? {
            EgressControlResponse::Unregistered => Ok(()), _ => { self.socket = None; Err(unavailable()) }
        }
    }
    pub fn probe_dns(&mut self, request: RequestId, name: String) -> io::Result<EgressControlResponse> {
        match self.exchange(request, EgressControl::ProbeDns { name }, &[])? {
            response @ (EgressControlResponse::DnsProbed { .. } | EgressControlResponse::Refused { .. }) => Ok(response),
            _ => { self.socket = None; Err(unavailable()) }
        }
    }
    fn exchange(&mut self, request_id: RequestId, message: EgressControl, descriptors: &[BorrowedFd<'_>])
        -> io::Result<EgressControlResponse> {
        let bytes = ipc::encode(&Envelope { version: ipc::PROTOCOL_VERSION, request_id, message }).map_err(|_| unavailable())?;
        // A partial send, invalid ancillary data or invalid reply leaves no
        // control channel to reuse, including on the cleanup path.
        let socket = self.socket.take().ok_or_else(unavailable)?;
        socket.send(&bytes, descriptors)?;
        let packet = socket.recv_egress(self.peer.0, self.peer.1)?;
        let response = ipc::decode::<EgressControlResponse>(&packet.bytes).map_err(|_| unavailable())?;
        if response.request_id != request_id { return Err(unavailable()); }
        self.socket = Some(socket);
        Ok(response.message)
    }
    pub fn register_owned(&mut self, request: RequestId, run: RunId, profile: ProfileId, fd: OwnedFd) -> io::Result<()> {
        self.register(request, run, profile, fd.as_fd())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duduclaw_isolation::ids::Sha256Digest;

    fn unprivileged_client(socket: Seqpacket) -> EgressControlClient {
        let peer = (nix::unistd::getuid().as_raw(), nix::unistd::getgid().as_raw());
        assert!(peer.0 != 0 && peer.1 != 0, "run this test as an unprivileged account");
        socket.enable_sender_credentials().unwrap();
        EgressControlClient { socket: Some(socket), peer }
    }

    #[test]
    fn run_profile_registration_and_revocation_use_exact_control_binding() {
        if nix::unistd::getuid().is_root() || nix::unistd::getgid().as_raw() == 0 {
            return;
        }
        let (client, server) = Seqpacket::pair().unwrap();
        let run = RunId([1; 16]);
        let profile = ProfileId(Sha256Digest([2; 32]));
        let peer = std::thread::spawn(move || {
            let packet = server.recv().unwrap();
            assert_eq!(packet.fds.len(), 1);
            let request = ipc::decode::<EgressControl>(&packet.bytes).unwrap();
            assert_eq!(request.message, EgressControl::Register { run_id: run, profile_id: profile });
            // The root endpoint receives the registered socket, not a path or
            // authority supplied in a data frame by the employee forwarder.
            let received = packet.fds.into_iter().next().unwrap();
            assert_eq!(nix::sys::socket::getsockopt(&received, nix::sys::socket::sockopt::SockType).unwrap(),
                nix::sys::socket::SockType::Stream);
            server.send(&ipc::encode(&Envelope { version: ipc::PROTOCOL_VERSION,
                request_id: request.request_id, message: EgressControlResponse::Registered }).unwrap(), &[]).unwrap();
            let packet = server.recv().unwrap();
            assert!(packet.fds.is_empty());
            let request = ipc::decode::<EgressControl>(&packet.bytes).unwrap();
            assert_eq!(request.message, EgressControl::Unregister { run_id: run });
            drop(received);
            server.send(&ipc::encode(&Envelope { version: ipc::PROTOCOL_VERSION,
                request_id: request.request_id, message: EgressControlResponse::Unregistered }).unwrap(), &[]).unwrap();
        });
        let pair = crate::channels::RevocablePair::new().unwrap();
        let mut client = unprivileged_client(client);
        client.register_owned(RequestId([3; 16]), run, profile, pair.gateway).unwrap();
        client.unregister(RequestId([4; 16]), run).unwrap();
        peer.join().unwrap();
    }

    #[test]
    fn wrong_or_descriptor_bearing_acknowledgement_refuses_egress_lifecycle() {
        if nix::unistd::getuid().is_root() || nix::unistd::getgid().as_raw() == 0 {
            return;
        }
        for case in 0..5 {
            let (client, server) = Seqpacket::pair().unwrap();
            let mut client = unprivileged_client(client);
            if case == 4 { client.peer.1 += 1; }
            let peer = std::thread::spawn(move || {
                let packet = server.recv().unwrap();
                let request = ipc::decode::<EgressControl>(&packet.bytes).unwrap();
                let response = Envelope { version: ipc::PROTOCOL_VERSION,
                    request_id: if case == 0 { RequestId([9; 16]) } else { request.request_id },
                    message: if case == 1 { EgressControlResponse::Registered }
                        else { EgressControlResponse::Unregistered } };
                if case == 3 { return; }
                let extra = crate::channels::RevocablePair::new().unwrap();
                let descriptors = if case == 2 { vec![extra.gateway.as_fd()] } else { vec![] };
                server.send(&ipc::encode(&response).unwrap(), &descriptors).unwrap();
            });
            assert!(client.unregister(RequestId([4; 16]), RunId([1; 16])).is_err());
            assert!(client.socket.is_none());
            peer.join().unwrap();
        }
    }

    fn require_systemd_test_vm() {
        use std::{fs, process::Command};
        assert_eq!(nix::unistd::getuid().as_raw(), 0);
        assert_eq!(nix::unistd::geteuid().as_raw(), 0);
        assert_eq!(std::env::var("DUDUCLAW_ISO_DISPOSABLE").as_deref(), Ok("1"));
        assert_eq!(fs::read_link("/proc/1/exe").unwrap().file_name(), Some(std::ffi::OsStr::new("systemd")));
        assert!(std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS").is_none());
        for path in duduclaw_isolation::update::ISOLATION_FACTS {
            assert!(matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound));
        }
        assert!(crate::systemd::linux::Systemd::connect().unwrap().list_runs().unwrap().is_empty());
        for unit in ["duduclaw-egress.socket", "duduclaw-egress.service"] {
            assert!(Command::new("/usr/bin/systemctl").env_clear()
                .args(["is-active", "--quiet", unit]).status().unwrap().success());
        }
    }

    #[test]
    #[ignore = "Requires a disposable native systemd VM with the real egress socket, daemon and DNS profile"]
    fn iso_root_systemd_egress_authenticates_dns_register_and_cleanup() {
        use duduclaw_isolation::egress::{DnsRoute, EgressError};
        require_systemd_test_vm();
        let name = std::env::var("DUDUCLAW_ISO_EGRESS_TEST_DNS_NAME").unwrap();
        duduclaw_isolation::egress::validate_dns_probe_name(&name).unwrap();
        let profile: ProfileId = serde_json::from_str(&std::env::var("DUDUCLAW_ISO_EGRESS_TEST_PROFILE").unwrap()).unwrap();
        let mut client = EgressControlClient::connect().unwrap();
        // Measure the creator separately. This identity does not authorize data.
        assert_eq!(client.socket.as_ref().unwrap().peer_ids().unwrap(), (0, 0));
        let request = || RequestId(crate::server::random_id().unwrap());
        assert!(matches!(client.probe_dns(request(), name).unwrap(),
            EgressControlResponse::DnsProbed { route: DnsRoute::ResolvedVarlink, resolved: true, public_addresses: 1..=64 }));
        assert_eq!(client.probe_dns(request(), "_".into()).unwrap(),
            EgressControlResponse::Refused { code: EgressError::InvalidRequest });
        let run = RunId(crate::server::random_id().unwrap());
        let pair = crate::channels::RevocablePair::new().unwrap();
        client.register_owned(request(), run, profile, pair.gateway).unwrap();
        client.unregister(request(), run).unwrap();
    }

    #[test]
    #[ignore = "Requires a disposable native systemd VM with the real egress socket and daemon"]
    fn iso_root_systemd_egress_refuses_wrong_service_group() {
        require_systemd_test_vm();
        let mut client = EgressControlClient::connect().unwrap();
        assert_eq!(client.socket.as_ref().unwrap().peer_ids().unwrap(), (0, 0));
        client.peer.1 = client.peer.1.checked_add(1).unwrap();
        let error = client.probe_dns(RequestId(crate::server::random_id().unwrap()), "_".into()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(client.socket.is_none());
    }
}
