//! Independent, generation-bound service observations for the fresh Claude policy.
use super::OWNER;
use crate::isolation_readiness::{
    IntegrationComponent, IntegrationProbe, ProbeError, PtyRequirement, ServiceObservation,
    ServiceObservationCache, install_integration_probe,
};
use duduclaw_isolation::{execution::RuntimeKind, ids::Sha256Digest};
use duduclaw_spawnd::installed::GatewayPublication;
use std::{
    io::Read,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
enum Source {
    ParseWorker,
    Claude,
}

struct Probe {
    source: Source,
    cache: Arc<ServiceObservationCache>,
}

impl IntegrationProbe for Probe {
    fn verify_producers(&self) -> Result<(), ProbeError> {
        let owner = OWNER
            .get()
            .filter(|owner| owner.boundary.healthy())
            .ok_or(ProbeError::Unavailable)?;
        match self.source {
            Source::ParseWorker
                if duduclaw_parse_worker::client::required()
                    && duduclaw_parse_worker::client::launcher_installed() =>
            {
                Ok(())
            }
            Source::Claude if owner.product_authority.is_some() && super::a_producers_ready() => {
                Ok(())
            }
            _ => Err(ProbeError::Unavailable),
        }
    }

    fn verify_service(&self, generation: Sha256Digest) -> Result<ServiceObservation, ProbeError> {
        self.cache.read(generation)
    }
}

pub(super) fn install() -> Result<(), ProbeError> {
    let owner = OWNER.get().ok_or(ProbeError::Unavailable)?;
    let parse = Arc::new(ServiceObservationCache::default());
    let claude = Arc::new(ServiceObservationCache::default());
    install_integration_probe(
        IntegrationComponent::ParseWorker,
        Arc::new(Probe {
            source: Source::ParseWorker,
            cache: parse.clone(),
        }),
    )?;
    install_integration_probe(
        IntegrationComponent::RuntimeAdapters,
        Arc::new(Probe {
            source: Source::Claude,
            cache: claude.clone(),
        }),
    )?;
    std::thread::Builder::new()
        .name("protected-claude-readback".into())
        .spawn(move || {
            while owner.boundary.healthy() {
                let started = Instant::now();
                let publication = GatewayPublication::read(nix::unistd::getegid().as_raw())
                    .map_err(|_| ProbeError::Unavailable)
                    .and_then(|publication| {
                        if publication.generation != owner.generation
                            || !publication.fresh_claude
                            || crate::isolation_readiness::verified_generation()
                                != Some(owner.generation)
                        {
                            return Err(ProbeError::Unavailable);
                        }
                        Ok(publication)
                    });
                let _ = parse.record(publication.as_ref().map_err(|error| *error).and_then(|_| {
                    parse_socket()?;
                    Ok(ServiceObservation::checked(owner.generation, started))
                }));
                let _ = claude.record(publication.and_then(|publication| {
                    let [runtime] = publication.runtimes.as_slice() else {
                        return Err(ProbeError::Unavailable);
                    };
                    if runtime.runtime != RuntimeKind::Claude || !runtime.mcp || runtime.pty_allowed
                    {
                        return Err(ProbeError::Unavailable);
                    }
                    owner
                        .registry
                        .registration(&RuntimeKind::Claude)
                        .map_err(|_| ProbeError::Unavailable)?;
                    Ok(ServiceObservation::checked_runtime(
                        owner.generation,
                        started,
                        PtyRequirement::NotRequired,
                    ))
                }));
                if let Err(error) = publish_gateway_readiness(owner) {
                    tracing::debug!(%error, "protected Claude readiness report unavailable");
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = parse.record(Err(ProbeError::Unavailable));
            let _ = claude.record(Err(ProbeError::Unavailable));
        })
        .map_err(|_| ProbeError::Unavailable)?;
    Ok(())
}

fn parse_socket() -> Result<(), ProbeError> {
    let fail = |_| ProbeError::Unavailable;
    let socket = Path::new(duduclaw_parse_worker::policy::SOCKET_PATH);
    let gid = nix::unistd::getegid().as_raw();
    for path in socket.ancestors().skip(1) {
        let metadata = std::fs::symlink_metadata(path).map_err(fail)?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(ProbeError::Unavailable);
        }
    }
    let metadata = std::fs::symlink_metadata(socket).map_err(fail)?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != 0
        || metadata.gid() != gid
        || metadata.mode() & 0o7777 != 0o660
    {
        return Err(ProbeError::Unavailable);
    }
    let lease = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(duduclaw_parse_worker::retirement::LEASE_PATH)
        .map_err(fail)?;
    let lease = lease.metadata().map_err(fail)?;
    if !lease.is_file()
        || lease.uid() != 0
        || lease.gid() != gid
        || lease.nlink() != 1
        || lease.mode() & 0o7777 != 0o660
        || lease.len() > 64
    {
        return Err(ProbeError::Unavailable);
    }
    // A connection would activate a worker outside its retirement lease.
    let mut table = String::new();
    const LIMIT: u64 = 1024 * 1024;
    std::fs::File::open("/proc/net/unix")
        .map_err(fail)?
        .take(LIMIT + 1)
        .read_to_string(&mut table)
        .map_err(fail)?;
    if table.len() as u64 > LIMIT
        || !table.lines().skip(1).any(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            fields.len() == 8
                && Some(fields[7]) == socket.to_str()
                && fields[4] == "0005"
                && fields[5] == "01"
                && u32::from_str_radix(fields[3], 16).is_ok_and(|flags| flags & 0x0001_0000 != 0)
        })
    {
        return Err(ProbeError::Unavailable);
    }
    Ok(())
}

fn publish_gateway_readiness(owner: &super::BootOwner) -> std::io::Result<()> {
    use duduclaw_isolation::update::FreshGatewayReadiness;
    use std::io::Write;

    if crate::isolation_readiness::verified_generation() != Some(owner.generation)
        || !crate::isolation_readiness::status().is_some_and(|status| status.ready)
    {
        return Ok(());
    }
    let observation = FreshGatewayReadiness {
        generation: owner.generation,
        pid: std::process::id(),
        boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .to_owned(),
        checked_boottime_ms: duduclaw_spawnd::host::boottime_ms()?,
    };
    let scratch = owner.home.join(format!(
        ".fresh-claude-readiness-{}.tmp",
        uuid::Uuid::new_v4()
    ));
    let mut out = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&scratch)?;
    let result = (|| {
        serde_json::to_writer(&mut out, &observation)?;
        out.flush()?;
        std::fs::rename(&scratch, owner.home.join(".fresh-claude-readiness.json"))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(scratch);
    }
    result?;
    Ok(())
}
