//! Shared CLI process-tree ownership and bounded output collection.
//!
//! Stdio MCP clients use the same core helper, including the Windows Job Object.
pub use duduclaw_core::process_tree::{BackendChild, GroupKillGuard, ManagedChild, isolate, spawn_guarded};

use duduclaw_core::execution_gate::ExecutionClass;

/// The initiating host path chooses the class; nested runtime failover keeps it.
pub(crate) fn execution_class(default: ExecutionClass) -> ExecutionClass {
    duduclaw_core::execution_gate::capture_class_or(default)
}

pub(crate) fn with_class<F: std::future::Future>(class: ExecutionClass, future: F)
    -> impl std::future::Future<Output = F::Output>
{
    duduclaw_core::execution_gate::with_class(class, Box::pin(future))
}

pub(crate) fn request_class(request: crate::cost_telemetry::RequestType) -> ExecutionClass {
    use crate::cost_telemetry::RequestType;
    execution_class(match request {
        RequestType::Chat => ExecutionClass::EmployeeMain,
        RequestType::Cron => ExecutionClass::Scheduled,
        RequestType::Dispatch => ExecutionClass::Dispatch,
        RequestType::Evolution => ExecutionClass::Judge,
    })
}

pub(crate) use duduclaw_execution::command::spawn_failure::SpawnResourceExhausted;

tokio::task_local! {
    static MODEL_SPAWN_FAILURE: std::cell::RefCell<Option<SpawnResourceExhausted>>;
}

/// Typed transport across legacy String APIs, isolated to one runtime attempt.
/// Nested captures and background tasks cannot lend their failures to a caller.
pub(crate) fn capture_spawn_failure<T, E>(
    future: impl std::future::Future<Output = Result<T, E>>,
) -> impl std::future::Future<Output = (Result<T, E>, Option<SpawnResourceExhausted>)> {
    // Allocate before returning; async fn would retain the original future inline.
    let future = Box::pin(future);
    Box::pin(MODEL_SPAWN_FAILURE.scope(std::cell::RefCell::new(None), async move {
        let result = future.await;
        let failure = MODEL_SPAWN_FAILURE.with(|slot| slot.borrow_mut().take());
        let failure = if result.is_err() { failure } else { None };
        (result, failure)
    }))
}

pub(crate) fn current_spawn_failure() -> Option<SpawnResourceExhausted> {
    MODEL_SPAWN_FAILURE.try_with(|slot| slot.borrow().clone()).ok().flatten()
}

/// Observe only an AI launch. Probes, pipe I/O, post-spawn identity binding,
/// remote backends and provider text cannot manufacture native spawn metadata.
pub(crate) fn spawn_model_bound(
    cmd: &mut tokio::process::Command, class: ExecutionClass,
    binding: Option<duduclaw_core::run_credential::SpawnBinding>,
) -> impl std::future::Future<Output = std::io::Result<BackendChild>> + '_ {
    // Keep the wrapper small while clearing the slot only when first polled.
    Box::pin(async move {
        let _ = MODEL_SPAWN_FAILURE.try_with(|slot| *slot.borrow_mut() = None);
        duduclaw_core::model_handoff::revalidate().map_err(std::io::Error::other)?;
        let (result, failure) = duduclaw_execution::command::spawn_failure::capture(
            BackendChild::spawn_class_bound(cmd, class, binding),
        ).await;
        if result.is_err() {
            let _ = MODEL_SPAWN_FAILURE.try_with(|slot| *slot.borrow_mut() = failure);
        }
        result
    })
}

/// A protected spawn refusal is an installation/capability failure, never an
/// account failure. Reuse the terminal spawn-gate envelope at runtime boundaries.
pub(crate) fn backend_error(error: std::io::Error, operation: &str) -> String {
    render_backend_error(duduclaw_core::execution_gate::isolation_required(), error, operation)
}

fn render_backend_error(required: bool, error: std::io::Error, operation: &str) -> String {
    let detail = error.to_string();
    if crate::entry_gate::background_refusal_code(&detail).is_some() { return detail; }
    if required {
        duduclaw_agent::mcp_spawn_gate::spawn_gate_error(&format!(
            "受保護模式無法執行此工作，請由管理員檢查隔離服務與執行授權：{detail}"
        ))
    } else if operation.is_empty() {
        detail
    } else {
        format!("{operation}: {detail}")
    }
}

/// A canonical result owns success or failure. The entire cleanup shares one
/// deadline; dropping the owner on expiry uses the backend's detached cleanup.
pub(crate) async fn finish_terminal(
    child: &mut BackendChild, total_deadline: tokio::time::Instant, failed: bool,
) -> Option<std::process::ExitStatus> {
    finish_terminal_with(child, total_deadline, failed).await
}

#[async_trait::async_trait]
trait TerminalChild: Send {
    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus>;
    async fn kill_and_reap(&mut self);
    fn disarm(&mut self);
}

#[async_trait::async_trait]
impl TerminalChild for BackendChild {
    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> { self.child().wait().await }
    async fn kill_and_reap(&mut self) { BackendChild::kill_and_reap(self).await; }
    fn disarm(&mut self) { BackendChild::disarm(self); }
}

async fn finish_terminal_with(
    child: &mut impl TerminalChild, total_deadline: tokio::time::Instant, failed: bool,
) -> Option<std::process::ExitStatus> {
    let deadline = total_deadline.min(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
    tokio::time::timeout_at(deadline, async {
        if failed {
            child.kill_and_reap().await;
            return None;
        }
        match child.wait().await {
            Ok(status) if status.success() => { child.disarm(); Some(status) }
            Ok(status) => { child.kill_and_reap().await; Some(status) }
            Err(_) => { child.kill_and_reap().await; None }
        }
    }).await.ok().flatten()
}

#[derive(Debug)]
pub enum OutputError {
    Timeout,
    Io(std::io::Error),
}

const MAX_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Always consume EOF, retaining either a bounded prefix (stdout) or bounded
/// tail (diagnostics). Returning early on overflow would deadlock the writer.
pub(crate) async fn drain_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    retained: &mut Vec<u8>,
    limit: usize,
    tail: bool,
) -> std::io::Result<bool> {
    use tokio::io::AsyncReadExt;
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 { return Ok(truncated); }
        let bytes = &buffer[..count];
        if retained.len().saturating_add(count) > limit && !truncated {
            truncated = true;
            tracing::warn!(limit, stream = if tail { "stderr" } else { "stdout" },
                "CLI output retention exceeded; continuing to drain the pipe");
        }
        if tail {
            let remove = retained.len().saturating_add(count).saturating_sub(limit).min(retained.len());
            retained.drain(..remove);
            retained.extend_from_slice(&bytes[count.saturating_sub(limit)..]);
        } else {
            let keep = count.min(limit.saturating_sub(retained.len()));
            retained.extend_from_slice(&bytes[..keep]);
        }
    }
}

/// Retain a bounded transcript and use offsets into it instead of an unbounded
/// `read_line` buffer. On either overflow, stop observing but drain through EOF.
pub(crate) async fn drain_stdout_lines<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    retained: &mut Vec<u8>,
    observer: &mut (dyn FnMut(&str) + Send),
) -> std::io::Result<bool> {
    use tokio::io::AsyncReadExt;
    const MAX_LINE_BYTES: usize = 1024 * 1024;
    let mut buffer = [0u8; 8192];
    let mut line_start = 0;
    let mut truncated = false;
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            if !truncated && line_start < retained.len() {
                let line = String::from_utf8_lossy(&retained[line_start..]);
                observer(&duduclaw_core::run_credential::redact(&line));
            }
            return Ok(truncated);
        }
        let start = retained.len();
        let keep = count.min(MAX_STDOUT_BYTES.saturating_sub(start));
        retained.extend_from_slice(&buffer[..keep]);
        if truncated { continue; }
        for index in start..retained.len() {
            if retained[index] == b'\n' {
                let line = String::from_utf8_lossy(&retained[line_start..index]);
                observer(&duduclaw_core::run_credential::redact(&line));
                line_start = index + 1;
            } else if index - line_start >= MAX_LINE_BYTES {
                truncated = true;
                break;
            }
        }
        truncated |= keep < count;
    }
}

/// Collect a CLI while keeping ownership of its leader. The deadline includes
/// writing stdin and draining both pipes, so a stalled reader cannot outlive it.
/// Version probes use this path: it does not take an autonomy lease.
pub async fn output(
    cmd: &mut tokio::process::Command,
    input: Option<&[u8]>,
    timeout: std::time::Duration,
) -> Result<std::process::Output, OutputError> {
    Box::pin(collect_output(cmd, input, timeout, false, None, None)).await
}

/// Model spawn. One admission lease is held across `spawn` and released before
/// stdin or pipe draining, so a pause cannot land between the check and a
/// running process, and the lease is not held for the whole deadline.
pub async fn output_for_model(
    cmd: &mut tokio::process::Command,
    input: Option<&[u8]>,
    timeout: std::time::Duration,
) -> Result<std::process::Output, OutputError> {
    Box::pin(output_for_model_bound(cmd, input, timeout, None)).await
}

pub async fn output_for_model_bound(
    cmd: &mut tokio::process::Command, input: Option<&[u8]>, timeout: std::time::Duration,
    binding: Option<duduclaw_core::run_credential::SpawnBinding>,
) -> Result<std::process::Output, OutputError> {
    Box::pin(output_for_model_bound_lines(cmd, input, timeout, binding, None)).await
}

/// Observe complete, bounded JSONL lines while preserving model spawn ownership,
/// credential redaction, deadlines, and the existing total stdout retention cap.
pub(crate) async fn output_for_model_bound_lines(
    cmd: &mut tokio::process::Command, input: Option<&[u8]>, timeout: std::time::Duration,
    binding: Option<duduclaw_core::run_credential::SpawnBinding>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
) -> Result<std::process::Output, OutputError> {
    let mut output = Box::pin(collect_output(cmd, input, timeout, true, binding, observer)).await?;
    output.stdout = duduclaw_core::run_credential::redact(&String::from_utf8_lossy(&output.stdout)).into_owned().into_bytes();
    output.stderr = duduclaw_core::run_credential::redact(&String::from_utf8_lossy(&output.stderr)).into_owned().into_bytes();
    Ok(output)
}

async fn collect_output(
    cmd: &mut tokio::process::Command,
    input: Option<&[u8]>,
    timeout: std::time::Duration,
    admit: bool,
    binding: Option<duduclaw_core::run_credential::SpawnBinding>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
) -> Result<std::process::Output, OutputError> {
    use tokio::io::AsyncWriteExt;
    use std::process::Stdio;
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped()).stderr(Stdio::piped());
    let admission = if admit {
        Some(
            Box::pin(crate::autonomous_runtime::admit_current())
                .await
                .map_err(|error| OutputError::Io(std::io::Error::other(error)))?,
        )
    } else {
        None
    };
    let class = if admit { execution_class(ExecutionClass::EmployeeMain) }
        else { duduclaw_core::execution_gate::ExecutionClass::ModelProbe };
    let mut managed = if admit {
        spawn_model_bound(cmd, class, binding).await
    } else {
        BackendChild::spawn_class_bound(cmd, class, binding).await
    }.map_err(OutputError::Io)?;
    if admission.is_some() {
        crate::autonomous_runtime::mark_handoff();
    }
    drop(admission);
    let mut stdin = managed.child().stdin.take();
    let mut stdout = managed.child().stdout.take().expect("piped stdout");
    let mut stderr = managed.child().stderr.take().expect("piped stderr");
    let mut out = Vec::new();
    let mut err = Vec::new();
    // Box the joined pipes so this frame holds a pointer. Unoptimised poll
    // copies the future; the drains are constructed one level down.
    let result = tokio::time::timeout(timeout, Box::pin(async {
        tokio::try_join!(
            async {
                if let (Some(sink), Some(bytes)) = (stdin.as_mut(), input) {
                    // A CLI may close stdin early after reading its prompt.
                    let _ = sink.write_all(bytes).await;
                    let _ = sink.shutdown().await;
                }
                drop(stdin.take());
                Ok::<(), std::io::Error>(())
            },
            async {
                if let Some(observer) = observer {
                    drain_stdout_lines(&mut stdout, &mut out, observer).await
                } else {
                    drain_bounded(&mut stdout, &mut out, MAX_STDOUT_BYTES, false).await
                }
            },
            drain_bounded(&mut stderr, &mut err, MAX_STDERR_BYTES, true),
            async {
                let status = managed.child().wait().await?;
                managed.leader_exited();
                Ok::<_, std::io::Error>(status)
            },
        )
    })).await;
    match result {
        Ok(Ok((_, stdout_truncated, _, status))) => {
            if status.success() && !stdout_truncated { managed.disarm(); }
            else { managed.kill_and_reap().await; }
            if stdout_truncated {
                // A partial JSON/text reply must never be accepted as a complete
                // utility answer, even if the subprocess reported exit zero.
                return Err(OutputError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData, "CLI stdout exceeded the 8 MiB retention limit or 1 MiB JSONL line limit",
                )));
            }
            Ok(std::process::Output { status, stdout: out, stderr: err })
        }
        result => {
            managed.kill_and_reap().await;
            match result {
                Err(_) => Err(OutputError::Timeout),
                Ok(Err(error)) => Err(OutputError::Io(error)),
                _ => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    struct HungTerminalChild {
        kill_started: bool,
        disarmed: bool,
    }

    #[async_trait::async_trait]
    impl TerminalChild for HungTerminalChild {
        async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            std::future::pending().await
        }
        async fn kill_and_reap(&mut self) {
            self.kill_started = true;
            // A protected backend can hang in cancel, before it even reaches wait.
            std::future::pending().await
        }
        fn disarm(&mut self) { self.disarmed = true; }
    }

    #[tokio::test(start_paused = true)]
    async fn max_turns_survives_hung_kill_within_cleanup_and_total_bounds() {
        for seconds_left in [60, 1, 0] {
            let mut child = HungTerminalChild { kill_started: false, disarmed: false };
            let error = crate::work_outcome::result_error(&serde_json::json!({
                "type":"result", "subtype":"error_max_turns", "is_error":true,
            }), 17, "partial").unwrap();
            let started = tokio::time::Instant::now();
            let deadline = started + std::time::Duration::from_secs(seconds_left);
            let outcome: Result<(), String> = tokio::time::timeout(
                std::time::Duration::from_secs(6), async {
                    finish_terminal_with(&mut child, deadline, true).await;
                    Err(error)
                },
            ).await.expect("terminal error must not wait for a hung backend");
            assert_eq!(crate::work_outcome::WorkOutcome::decode(&outcome.unwrap_err()),
                Some(crate::work_outcome::WorkOutcome::MaxTurns { limit:17, partial:"partial".into() }));
            assert_eq!(tokio::time::Instant::now() - started,
                std::time::Duration::from_secs(seconds_left.min(5)));
            assert!(child.kill_started);
            assert!(!child.disarmed, "the backend owner must retain detached cleanup responsibility");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_success_does_not_disarm_a_child_that_never_exits() {
        let mut child = HungTerminalChild { kill_started: false, disarmed: false };
        let started = tokio::time::Instant::now();
        let status = finish_terminal_with(&mut child,
            started + std::time::Duration::from_secs(60), false).await;
        assert!(status.is_none());
        assert_eq!(tokio::time::Instant::now() - started, std::time::Duration::from_secs(5));
        assert!(!child.disarmed);
    }

    #[test]
    fn isolation_backend_error_is_terminal_across_runtime_fallbacks() {
        let error = render_backend_error(true, std::io::Error::other("execution unavailable"), "spawn");
        assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error));
        assert!(duduclaw_agent::mcp_spawn_gate::spawn_gate_user_message(&error).unwrap().contains("隔離服務"));
        assert_eq!(render_backend_error(false, std::io::Error::other("fixture"), "spawn"), "spawn: fixture");
    }

    #[cfg(unix)]
    #[test]
    fn spawn_resource_error_preserves_os_error_in_diagnostics() {
        for errno in [libc::EAGAIN, libc::ENOMEM] {
            for required in [false, true] {
                let error = std::io::Error::from_raw_os_error(errno);
                let expected = error.to_string();
                let diagnostic = render_backend_error(required, error, "claude CLI spawn error");
                assert!(diagnostic.contains(&expected));
                assert!(!diagnostic.contains("[spawn_resource_exhausted:"));
                if required {
                    assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&diagnostic));
                }
            }
        }
        let diagnostic = render_backend_error(false,
            std::io::Error::from_raw_os_error(libc::ENOENT), "claude CLI spawn error");
        assert!(diagnostic.contains(&std::io::Error::from_raw_os_error(libc::ENOENT).to_string()));
    }

    #[tokio::test]
    async fn execution_classes_follow_host_paths_and_do_not_cross_tasks() {
        use crate::cost_telemetry::RequestType;
        assert_eq!(request_class(RequestType::Cron), ExecutionClass::Scheduled);
        assert_eq!(request_class(RequestType::Dispatch), ExecutionClass::Dispatch);
        assert_eq!(request_class(RequestType::Evolution), ExecutionClass::Judge);
        for class in [ExecutionClass::Mail, ExecutionClass::Reminder, ExecutionClass::Heartbeat] {
            with_class(class, async {
                assert_eq!(request_class(RequestType::Cron), class);
                assert_eq!(request_class(RequestType::Dispatch), class);
                assert_eq!(tokio::spawn(async { request_class(RequestType::Cron) }).await.unwrap(),
                    ExecutionClass::Scheduled);
            }).await;
        }
    }


    #[tokio::test]
    async fn bounded_readers_drain_all_bytes_and_keep_prefix_or_tail() {
        let bytes = vec![b'x'; 20000];
        let mut source = bytes.as_slice();
        let mut prefix = Vec::new();
        assert!(drain_bounded(&mut source, &mut prefix, 16, false).await.unwrap());
        assert!(source.is_empty(), "overflow must not stop draining");
        assert_eq!(prefix, vec![b'x'; 16]);

        let bytes = [bytes, b"last diagnostic".to_vec()].concat();
        let mut source = bytes.as_slice();
        let mut tail = Vec::new();
        assert!(drain_bounded(&mut source, &mut tail, 15, true).await.unwrap());
        assert!(source.is_empty());
        assert_eq!(tail, b"last diagnostic");
    }

    #[tokio::test]
    async fn bounded_reader_preserves_normal_bytes_and_exact_limit() {
        for tail in [false, true] {
            let mut source = &b"normal output"[..];
            let mut retained = Vec::new();
            assert!(!drain_bounded(&mut source, &mut retained, 13, tail).await.unwrap());
            assert_eq!(retained, b"normal output");
            assert!(source.is_empty());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn alive(pid: i32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
    }

    #[tokio::test]
    async fn output_stdout_overflow_drains_pipe_then_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.env_clear().env("HOME", dir.path()).current_dir(dir.path())
            .args(["-c", "/bin/dd if=/dev/zero bs=1048576 count=9 2>/dev/null; printf drained > finished"]);
        let error = output(&mut cmd, None, std::time::Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(error, OutputError::Io(ref error) if error.kind() == std::io::ErrorKind::InvalidData), "{error:?}");
        assert_eq!(std::fs::read(dir.path().join("finished")).unwrap(), b"drained");
    }

    #[tokio::test]
    async fn output_stderr_overflow_keeps_tail_and_valid_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.env_clear().env("HOME", dir.path()).current_dir(dir.path())
            .args(["-c", "/bin/dd if=/dev/zero bs=65536 count=4 >&2 2>/dev/null; printf tail >&2; printf ok"]);
        let result = output(&mut cmd, None, std::time::Duration::from_secs(5)).await.unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"ok");
        assert_eq!(result.stderr.len(), MAX_STDERR_BYTES);
        assert!(result.stderr.ends_with(b"tail"));
    }

    async fn assert_gone(pid: i32) {
        for _ in 0..100 {
            if !alive(pid) { return; }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("grandchild {pid} survived process cleanup");
    }

    fn hanging_tree(dir: &std::path::Path) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.env_clear().env("HOME", dir).current_dir(dir)
            .args(["-c", "/bin/sleep 30 & echo $! > pid; wait"]);
        cmd
    }

    #[tokio::test]
    async fn output_timeout_kills_grandchild_and_reaps_leader() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = hanging_tree(dir.path());
        assert!(matches!(output(&mut cmd, None, std::time::Duration::from_millis(300)).await,
            Err(OutputError::Timeout)));
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap().trim().parse().unwrap();
        assert_gone(pid).await;
    }

    #[tokio::test]
    async fn output_cancellation_kills_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = hanging_tree(dir.path());
        let task = tokio::spawn(async move { output(&mut cmd, None, std::time::Duration::from_secs(60)).await });
        let mut pid = None;
        for _ in 0..100 {
            pid = std::fs::read_to_string(dir.path().join("pid")).ok()
                .and_then(|text| text.trim().parse().ok());
            if pid.is_some() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let pid = pid.expect("fixture grandchild started");
        assert!(alive(pid));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_gone(pid).await;
    }

    #[tokio::test]
    async fn output_nonzero_exit_kills_detached_pipe_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.env_clear().env("HOME", dir.path()).current_dir(dir.path())
            .args(["-c", "/bin/sleep 30 </dev/null >/dev/null 2>&1 & echo $! > pid; exit 1"]);
        let result = output(&mut cmd, None, std::time::Duration::from_secs(2)).await.unwrap();
        assert!(!result.status.success());
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap().trim().parse().unwrap();
        assert_gone(pid).await;
    }

    /// A grandchild (`sleep` started by the shell) dies with the group.
    #[tokio::test]
    async fn dropping_an_armed_guard_kills_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(format!("/bin/sleep 30 & echo $! > '{}'; wait", pidfile.display()))
            .kill_on_drop(true);
        let (child, guard) = spawn_guarded(&mut cmd).unwrap();
        let mut grandchild = 0;
        for _ in 0..100 {
            if let Some(p) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                grandchild = p;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(grandchild > 0 && alive(grandchild));
        drop(guard);
        drop(child);
        // The killed sleep is reparented and reaped by init; wait for it.
        let mut gone = false;
        for _ in 0..100 {
            if !alive(grandchild) {
                gone = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(gone, "grandchild {grandchild} survived the group kill");
    }

    #[tokio::test]
    async fn a_disarmed_guard_signals_nothing() {
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.arg("-c").arg("exit 0");
        let (mut child, mut guard) = spawn_guarded(&mut cmd).unwrap();
        assert!(child.wait().await.unwrap().success());
        guard.disarm();
        drop(guard); // no panic, no signal
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const ROLE: &str = "DUDUCLAW_WINDOWS_JOB_TEST_ROLE";
    const PIDFILE: &str = "DUDUCLAW_WINDOWS_JOB_TEST_PIDFILE";
    const FIXTURE: &str = "process_group::windows_tests::tree_fixture";

    // Run the test executable itself to avoid shell/PowerShell availability,
    // quoting, or Start-Process detachment semantics in the regression fixture.
    #[test]
    fn tree_fixture() {
        let Ok(role) = std::env::var(ROLE) else { return; };
        if role == "sleeper" {
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        assert!(role == "leader" || role == "middle");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", FIXTURE, "--nocapture"])
            .env(ROLE, if role == "leader" { "middle" } else { "sleeper" })
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        if role == "middle" {
            std::fs::write(std::env::var_os(PIDFILE).unwrap(), child.id().to_string()).unwrap();
            // Intentionally leave the sleeping descendant alive after its
            // parent and grandparent have exited. The job must retain it.
        } else {
            assert!(child.wait().unwrap().success());
        }
    }

    #[tokio::test]
    async fn job_kills_grandchild_after_leader_exit_on_kill_and_drop() {
        for explicit_kill in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("grandchild.pid");
            let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", FIXTURE, "--nocapture"])
                .env(ROLE, "leader").env(PIDFILE, &pidfile)
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            let mut managed = ManagedChild::spawn(&mut cmd).unwrap();
            let status = tokio::time::timeout(Duration::from_secs(15), managed.child().wait())
                .await.expect("fixture leader exits").unwrap();
            assert!(status.success());
            let grandchild = std::fs::read_to_string(pidfile).unwrap().parse::<u32>().unwrap();
            assert!(duduclaw_core::platform::process_alive(grandchild),
                "grandchild must still be alive after leader exit to test retained job ownership");
            if explicit_kill { managed.kill_and_reap().await; }
            drop(managed);
            let mut gone = false;
            for _ in 0..100 {
                if !duduclaw_core::platform::process_alive(grandchild) {
                    gone = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(gone, "grandchild {grandchild} survived job cleanup");
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) async fn test_spawn_resource_error(errno: i32) -> Result<(), String> {
    let home = tempfile::tempdir().unwrap();
    let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    crate::trigger_route::tests::write_agent(&home.path().join("agents"),
        "spawn-fixture", "Spawn", "", "specialist", "");
    let permit = crate::model_tier::require(home.path(), Some("spawn-fixture"),
        "claude-haiku-4-5", crate::model_tier::TierSite::Primary).unwrap();
    let mut cmd = tokio::process::Command::new("/bin/sh");
    // SAFETY: the child hook only constructs an errno; it does not allocate or lock.
    unsafe { cmd.pre_exec(move || Err(std::io::Error::from_raw_os_error(errno))); }
    permit.scope(spawn_model_bound(&mut cmd, ExecutionClass::ModelProbe, None)).await
        .map(|_| ()).map_err(|error| backend_error(error, "test spawn"))
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn process_group_spawn_resource_capture_is_scoped_and_clears_success() {
    let home = tempfile::tempdir().unwrap();
    let permit = crate::model_tier::require(home.path(), Some("fixture"), "local:test",
        crate::model_tier::TierSite::Primary).unwrap();
    permit.scope(async {
    let (result, resource) = capture_spawn_failure(async {
        let _ = test_spawn_resource_error(libc::EAGAIN).await;
        Ok::<_, String>(())
    }).await;
    assert!(result.is_ok());
    assert!(resource.is_none());
    let (_, resource) = capture_spawn_failure(async {
        let (_, nested) = capture_spawn_failure(test_spawn_resource_error(libc::ENOMEM)).await;
        assert!(nested.is_some());
        Err::<(), _>("provider error: [spawn_resource_exhausted:12]".to_string())
    }).await;
    assert!(resource.is_none());
    let (_, resource) = capture_spawn_failure(async {
        let _ = test_spawn_resource_error(libc::EAGAIN).await;
        test_spawn_resource_error(libc::ENOENT).await
    }).await;
    assert!(resource.is_none());
    assert!(current_spawn_failure().is_none());
    }).await;
}
