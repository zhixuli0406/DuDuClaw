//! Deliver exactly the admitted memfd bytes before the V2 readiness barrier.
//! The gateway never receives a second writer. Positional reads leave FD 4 alone.
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use std::{
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::fs::FileExt,
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) struct PromptFeed {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl PromptFeed {
    pub(super) fn start(
        input: OwnedFd,
        writer: OwnedFd,
        bytes: u64,
        fence: Arc<AtomicBool>,
        deadline: Instant,
    ) -> io::Result<Self> {
        if !(1..=duduclaw_isolation::ipc::MAX_PROMPT_BYTES).contains(&bytes) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        crate::fds::validate_sealed(input.as_fd(), bytes)?;
        fcntl(writer.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("sealed-stdin".into())
            .spawn(move || {
                let source = File::from(input);
                let mut pipe = File::from(writer);
                let mut at = 0;
                let mut buffer = [0u8; 16384];
                while at < bytes {
                    let size = (bytes - at).min(buffer.len() as u64) as usize;
                    source.read_exact_at(&mut buffer[..size], at)?;
                    let mut pending = &buffer[..size];
                    while !pending.is_empty() {
                        if cancel.load(Ordering::Acquire) || fence.load(Ordering::Acquire) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        if Instant::now() >= deadline {
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        match pipe.write(pending) {
                            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                            Ok(n) => pending = &pending[n..],
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                thread::park_timeout(Duration::from_millis(2))
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    at += size as u64;
                }
                drop(pipe);
                Ok(())
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }

    pub(super) fn finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
        self.worker
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .join()
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?
    }
}

impl Drop for PromptFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek};

    fn start(
        input: &OwnedFd,
        size: u64,
        stop: bool,
        expired: bool,
    ) -> (File, io::Result<PromptFeed>) {
        let (read, write) = nix::unistd::pipe2(OFlag::O_CLOEXEC).unwrap();
        fcntl(write.as_raw_fd(), FcntlArg::F_SETPIPE_SZ(4096)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(if expired { 0 } else { 5 });
        (
            File::from(read),
            PromptFeed::start(
                input.try_clone().unwrap(),
                write,
                size,
                Arc::new(AtomicBool::new(stop)),
                deadline,
            ),
        )
    }

    #[test]
    fn sealed_input_is_exact_and_eof_preserves_shared_position() {
        let bytes: Vec<_> = (0..200_000).map(|n| (n % 251) as u8).collect();
        let input = crate::fds::sealed_plan(&bytes).unwrap();
        let mut original = File::from(input.try_clone().unwrap());
        original.seek(io::SeekFrom::Start(4)).unwrap();
        let (mut reader, feed) = start(&input, bytes.len() as u64, false, false);
        let feed = feed.unwrap();
        let mut output = vec![];
        reader.read_to_end(&mut output).unwrap();
        feed.finish().unwrap();
        assert!(output == bytes);
        assert_eq!(original.stream_position().unwrap(), 4);
    }

    #[test]
    fn rejects_bad_input_and_stale_or_cancelled_run() {
        let input = crate::fds::sealed_plan(b"abc").unwrap();
        for n in [0, 4, u64::MAX] {
            assert!(start(&input, n, false, false).1.is_err());
        }
        for (stop, expired) in [(true, false), (false, true)] {
            let (mut reader, feed) = start(&input, 3, stop, expired);
            assert!(feed.unwrap().finish().is_err());
            assert_eq!(reader.read(&mut [0u8; 1]).unwrap(), 0);
        }
    }

    #[test]
    fn backpressure_can_be_cancelled_and_broken_pipe_is_not_success() {
        let input = crate::fds::sealed_plan(&vec![1; 200_000]).unwrap();
        let (mut reader, feed) = start(&input, 200_000, false, false);
        let feed = feed.unwrap();
        reader.read_exact(&mut [0u8; 1]).unwrap();
        drop(feed);
        let mut bytes = Vec::new();
        assert!(reader.read_to_end(&mut bytes).unwrap() < 199_999);
        let (reader, feed) = start(&input, 200_000, false, false);
        drop(reader);
        assert!(feed.unwrap().finish().is_err());
    }
}
