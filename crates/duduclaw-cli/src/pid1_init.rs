//! Single-threaded container init; never run this reaper inside the gateway.

use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;

fn should_run(pid: u32, _child: Option<&OsStr>, disable: Option<&OsStr>) -> bool {
    pid == 1 && disable != Some(OsStr::new("1"))
}

fn parse_key_fd(value: &OsStr) -> Option<i32> {
    let value = value.to_str()?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) { return None; }
    value.parse::<i32>().ok().filter(|fd| *fd > 2)
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[cfg(target_os = "linux")]
pub(super) fn maybe_run() {
    use std::os::unix::process::CommandExt;
    if !should_run(std::process::id(), std::env::var_os("DUDUCLAW_PID1_CHILD").as_deref(),
        std::env::var_os("DUDUCLAW_DISABLE_PID1_REAPER").as_deref()) { return; }
    // Harden before inspecting the key descriptor or preparing the child.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == -1 {
        eprintln!("duduclaw PID 1 init hardening failed: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    if let Err(error) = linux::prepare_signals() {
        eprintln!("duduclaw PID 1 init signal setup failed: {error}");
        std::process::exit(1);
    }
    // No threads or logging may be started before this entry point.
    let fd = std::env::var_os("DUDUCLAW_ROOT_KEY_FD").as_deref().and_then(parse_key_fd);
    // Inherit environ directly: Command::env would copy all credentials into a
    // temporary allocation that cannot be scrubbed after spawning.
    unsafe { std::env::set_var("DUDUCLAW_PID1_CHILD", "1"); }
    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new("/proc/self/exe");
    if let Some(arg0) = args.next() { cmd.arg0(arg0); }
    cmd.args(args);
    match linux::run_reaper(cmd, fd) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("duduclaw PID 1 init failed: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use super::exit_code;
    use std::io;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    const SIGNALS: [i32; 8] = [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT,
        libc::SIGHUP, libc::SIGQUIT, libc::SIGUSR1, libc::SIGUSR2, libc::SIGWINCH];

    extern "C" fn pending_signal(_: i32) {}

    fn check(result: i32) -> io::Result<()> {
        if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    // Repeated setup preserves pending signals and leaves them blocked.
    pub(crate) fn prepare_signals() -> io::Result<libc::sigset_t> {
        unsafe {
            let mut signals: libc::sigset_t = std::mem::zeroed();
            check(libc::sigemptyset(&mut signals))?;
            for signal in SIGNALS { check(libc::sigaddset(&mut signals, signal))?; }
            check(libc::sigprocmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut()))?;
            let mut action: libc::sigaction = std::mem::zeroed();
            check(libc::sigemptyset(&mut action.sa_mask))?;
            // PID 1 accepts external signals only when a handler is installed.
            // They remain blocked and are consumed synchronously below.
            action.sa_sigaction = pending_signal as *const () as usize;
            for signal in SIGNALS {
                check(libc::sigaction(signal, &action, std::ptr::null_mut()))?;
            }
            Ok(signals)
        }
    }

    // The caller owns the entire process and must exit when this returns.
    // In production it runs on the original main thread, before any other thread.
    pub(crate) fn run_reaper(mut cmd: Command, root_key_fd: Option<i32>) -> io::Result<i32> {
        unsafe {
            // Protect inherited credentials before doing any spawn work.
            check(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0))?;
            check(libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0))?;
            let signals = prepare_signals()?;
            cmd.pre_exec(|| {
                let mut action: libc::sigaction = std::mem::zeroed();
                libc::sigemptyset(&mut action.sa_mask);
                action.sa_sigaction = libc::SIG_DFL;
                for signal in 1..=libc::SIGRTMAX() {
                    if signal == libc::SIGKILL || signal == libc::SIGSTOP { continue; }
                    if libc::sigaction(signal, &action, std::ptr::null_mut()) == -1 {
                        let error = io::Error::last_os_error();
                        // glibc reserves signal numbers 32 and 33.
                        if error.raw_os_error() != Some(libc::EINVAL) { return Err(error); }
                    }
                }
                // std::process::Command deliberately inherits the signal mask.
                let mut empty: libc::sigset_t = std::mem::zeroed();
                check(libc::sigemptyset(&mut empty))?;
                check(libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut()))
            });
            let child = cmd.spawn()?;
            let pid = child.id() as libc::pid_t;
            drop(child); // waitpid below is the sole owner of exit statuses.
            drop(cmd);
            if let Some(fd) = root_key_fd {
                // Never read the key. On Linux close must not be retried on EINTR.
                libc::close(fd);
            }
            scrub_environment();
            let mut main_status = None;
            loop {
                reap(pid, &mut main_status)?;
                if let Some(status) = main_status {
                    reap(pid, &mut main_status)?;
                    return Ok(exit_code(std::process::ExitStatus::from_raw(status)));
                }
                let timeout = libc::timespec { tv_sec: 1, tv_nsec: 0 };
                let signal = libc::sigtimedwait(&signals, std::ptr::null_mut(), &timeout);
                if signal == -1 {
                    let error = io::Error::last_os_error();
                    if matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) { continue; }
                    return Err(error);
                }
                if signal != libc::SIGCHLD && libc::kill(pid, signal) == -1 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) { return Err(error); }
                }
            }
        }
    }

    fn reap(main_pid: libc::pid_t, main_status: &mut Option<i32>) -> io::Result<()> {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid > 0 {
                if pid == main_pid { *main_status = Some(status); }
            } else if pid == 0 {
                return Ok(());
            } else {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECHILD) => return Ok(()),
                    _ => return Err(error),
                }
            }
        }
    }

    unsafe fn scrub_environment() {
        unsafe extern "C" { static mut environ: *mut *mut libc::c_char; }
        // clearenv alone leaves the original strings visible in /proc/1/environ.
        // There are no concurrent environment readers in this init process.
        let mut entry = unsafe { environ };
        while !entry.is_null() && !unsafe { *entry }.is_null() {
            let mut byte = unsafe { *entry };
            while unsafe { *byte } != 0 {
                unsafe { std::ptr::write_volatile(byte, 0); byte = byte.add(1); }
            }
            entry = unsafe { entry.add(1) };
        }
        unsafe { libc::clearenv(); }
    }
}

#[cfg(test)]
#[path = "pid1_init_tests.rs"]
mod tests;
