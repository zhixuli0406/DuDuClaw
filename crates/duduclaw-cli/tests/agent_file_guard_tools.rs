//! Unknown tools must fail closed even when invoked outside the installed matcher.
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn unknown_tools_exit_two_with_a_clear_stderr_reason() {
    for tool in ["WebSearch", "Task", "TodoWrite", "WebFetch", "FileRead", "mcp__example__Read"] {
        // No home or identity is needed: unsupported tools are rejected first.
        let mut child = Command::new(env!("CARGO_BIN_EXE_duduclaw"))
            .args(["hook", "agent-file-guard"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agent-file-guard");
        let envelope = serde_json::json!({
            "tool_name": tool,
            "tool_input": {"query": "fixture"},
        });
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(envelope.to_string().as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{tool}: {stderr}");
        assert!(stderr.contains("agent-file-guard: denied: unsupported tool_name"), "{stderr}");
        assert!(stderr.contains(tool), "{stderr}");
    }
}
