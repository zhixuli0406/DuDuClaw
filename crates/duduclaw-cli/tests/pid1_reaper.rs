//! Run with `cargo test -p duduclaw-cli --test pid1_reaper` on Linux.
//! A harness-free helper keeps signal masking and environment scrubbing single-threaded.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../src/pid1_init.rs"]
mod pid1_init;

#[cfg(not(target_os = "linux"))]
fn main() {
    // Implement nextest's custom-harness discovery and test-filter protocol.
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("pid1_reaper: test");
        }
        return;
    }
    if args.iter().any(|arg| !arg.starts_with('-') && !"pid1_reaper".contains(arg)) {
        return;
    }
    println!("pid1_reaper test skipped: Linux only");
}

#[cfg(target_os = "linux")]
fn main() {
    use std::process::Command;
    use std::time::{Duration, Instant};
    const HELPER: &str = "DUDUCLAW_TEST_PID1_REAPER";
    if let Some(mode) = std::env::var_os(HELPER) {
        if mode == "early_signal" {
            pid1_init::linux::prepare_signals().unwrap();
            assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        }
        // This harness-free executable has no libtest threads to consume blocked signals.
        use std::os::fd::IntoRawFd;
        let fd = std::fs::File::open("/dev/null").unwrap().into_raw_fd();
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
        let temp = tempfile::tempdir().unwrap();
        let adopted = temp.path().join("adopted");
        let mut cmd = Command::new("sh");
        let script = if mode == "signal" {
            "kill -TERM \"$PPID\"; exec sleep 5".to_string()
        } else if mode == "early_signal" {
            "exec sleep 5".to_string()
        } else {
            format!("test -r /proc/self/fd/{fd} || exit 98; \
                grep -q '^SigBlk:[[:space:]]*0000000000000000$' /proc/$$/status || exit 99; \
                sh -c '\"$@\" &' launcher sh -c \"$2\" orphan \"$1\"; \
                sleep 2; test -f \"$1\" || exit 96; exit 7")
        };
        let orphan = format!("sleep 0.2; \
            grep -q '^PPid:[[:space:]]*{}$' /proc/$$/status || exit 95; : > \"$1\"",
            std::process::id());
        cmd.args(["-c", &script, "fixture"]).arg(&adopted).arg(orphan);
        let code = pid1_init::linux::run_reaper(cmd, Some(fd)).unwrap();
        assert_eq!(code, if mode == "orphans" { 7 } else { 143 });
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
        let me = std::process::id().to_string();
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else { continue };
            let parent = status.lines().find_map(|s| s.strip_prefix("PPid:")).map(str::trim);
            let zombie = status.lines().any(|s| s.starts_with("State:\tZ"));
            assert!(!(parent == Some(me.as_str()) && zombie), "unreaped child: {status}");
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
        drop(temp);
        std::process::exit(code);
    }
    // Implement nextest's custom-harness discovery and test-filter protocol.
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("pid1_reaper: test");
        }
        return;
    }
    if args.iter().any(|arg| !arg.starts_with('-') && !"pid1_reaper".contains(arg)) {
        return;
    }
    for (mode, expected) in [("orphans", 7), ("signal", 143), ("early_signal", 143)] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(HELPER, mode).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(expected));
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("PID 1 reaper helper exceeded 10 seconds ({mode})");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
