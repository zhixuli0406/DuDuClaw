//! "Is this process running inside an AI employee's turn?" for operator-only
//! commands: `meeting`, `egress-leases`, `memory forget-source`, `memory migrate-namespace`,
//! `responsibility …` and `agent pause|resume|freeze|unfreeze` (present
//! even when empty counts), and
//! `channel-ingress` / `computer-workspaces` (same list, non-empty
//! values count there). One list for all of them.
//!
//! The gateway sets one or more of these variables on every process it
//! spawns for an employee (identity, turn, session, delegation chain, run).
//! Any one of them present, even empty, counts: an operator's own terminal
//! carries none, and operator-only commands fail closed.
//! This is a first line only — an employee with Bash can unset variables —
//! so the Bash lane also refuses these commands for employees. Destructive
//! memory operations additionally need dashboard approval; employee status
//! and evolution switches remain directly available in an operator's terminal.

pub(crate) use duduclaw_isolation::ai_session::AI_SESSION_ENV_VARS;
pub(crate) use duduclaw_isolation::ai_session::markers_with;

/// The marker variables present in this process.
pub(crate) fn markers() -> Vec<&'static str> {
    markers_with(&|k| std::env::var_os(k).is_some())
}

/// Refuse MCP credential changes before touching files or printing a token.
pub(crate) fn refuse_mcp_credentials_in_ai_session(
    command: &str,
    ai_markers: &[&str],
) -> duduclaw_core::error::Result<()> {
    if ai_markers.is_empty() {
        return Ok(());
    }
    // English first: standalone MCP users may not read Chinese.
    Err(duduclaw_core::error::DuDuClawError::Config(format!(
        "{command} refused: this looks like a DuDuClaw AI employee's session, \
         and an AI employee may not issue or revoke MCP keys. \
         If this is your own terminal, unset the variable(s) named below and run it again.\n\
         {command} 只能由操作者在自己的終端機執行，AI 員工的工作階段不能簽發或撤銷 MCP 金鑰。\
         若這是你自己的終端機，請先 unset 下列變數再執行。\n\
         Variables found / 偵測到的變數: {}",
        ai_markers.join(", ")
    )))
}

// Unit tests share process env with unrelated identity tests. Only these
// command paths use the isolated source; raw environment tests keep markers().
pub(crate) fn command_markers() -> Vec<&'static str> {
    markers_with(&command_marker_is_present)
}

pub(crate) fn command_marker_is_present(key: &str) -> bool {
    #[cfg(not(test))]
    {
        std::env::var_os(key).is_some()
    }
    #[cfg(test)]
    {
        test_session_env(key).is_some()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_SESSION_ENV: std::cell::RefCell<Vec<(&'static str, &'static str)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn test_session_env(key: &str) -> Option<&'static str> {
    TEST_SESSION_ENV.with(|env| env.borrow().iter().find(|(k, _)| *k == key).map(|(_, v)| *v))
}

#[cfg(test)]
pub(crate) struct TestSessionGuard {
    previous: Vec<(&'static str, &'static str)>,
    // The override must be restored on the thread that installed it.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(test)]
impl Drop for TestSessionGuard {
    fn drop(&mut self) {
        TEST_SESSION_ENV.with(|env| *env.borrow_mut() = std::mem::take(&mut self.previous));
    }
}

// Use only in synchronous or current-thread async tests, before polling the
// guarded entry point. Spawned tasks get their own default empty environment.
#[cfg(test)]
pub(crate) fn test_session(env: &[(&'static str, &'static str)]) -> TestSessionGuard {
    TestSessionGuard {
        previous: TEST_SESSION_ENV.with(|current| current.replace(env.to_vec())),
        _thread: std::marker::PhantomData,
    }
}

// Explicit utility classification shared by operator commands. An incomplete
// employee environment must never turn a command into a human interaction.
fn utility_employee_identity(marked: bool, agent: Option<&str>) -> Option<String> {
    if !marked {
        return None;
    }
    Some(match agent {
        Some(id) if duduclaw_core::is_valid_agent_id(id)
            && !duduclaw_core::is_system_sender(id)
            && !duduclaw_core::is_reserved_queue_sender(id) => id.to_string(),
        _ => "invalid:utility-caller".to_string(),
    })
}

fn utility_employee() -> Option<String> {
    #[cfg(not(test))]
    {
        utility_employee_identity(!markers().is_empty(), std::env::var(duduclaw_core::ENV_AGENT_ID).ok().as_deref())
    }
    #[cfg(test)]
    {
        utility_employee_identity(!command_markers().is_empty(), test_session_env(duduclaw_core::ENV_AGENT_ID))
    }
}

pub(crate) async fn with_cli_utility_context<F: std::future::Future>(
    home: &std::path::Path,
    target: Option<&str>,
    future: F,
) -> F::Output {
    use duduclaw_gateway::runtime_dispatch::{UtilityContext, with_utility_context};
    match utility_employee() {
        Some(caller) => {
            let target = target.unwrap_or(&caller);
            let callers = vec![caller.clone()];
            with_utility_context(home, UtilityContext::Autonomous { target, callers: &callers }, future).await
        }
        None => with_utility_context(home, UtilityContext::HumanInteractive, future).await,
    }
}

/// MCP and detached work is autonomous even without an employee environment.
/// The caller is additional authority; it never replaces the real target.
pub(crate) async fn with_autonomous_utility_context<F: std::future::Future>(
    home: &std::path::Path,
    target: &str,
    future: F,
) -> F::Output {
    use duduclaw_gateway::runtime_dispatch::{UtilityContext, with_utility_context};
    let callers = utility_employee().into_iter().collect::<Vec<_>>();
    let call = with_utility_context(home, UtilityContext::Autonomous { target, callers: &callers }, future);
    if crate::mcp_isolation::current().is_some() {
        call.await
    } else {
        let caller = callers.first().map(String::as_str).unwrap_or(target);
        duduclaw_gateway::model_tier::remote::scope(caller.to_owned(),
            std::env::var(duduclaw_core::ENV_MCP_API_KEY).unwrap_or_default(),
            std::env::var(duduclaw_core::ENV_AGENT_TOKEN).unwrap_or_default(), call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_session_is_thread_local_and_restored_after_unwind() {
        assert!(command_markers().is_empty());
        assert_eq!(utility_employee(), None);
        let session = test_session(&[(duduclaw_core::ENV_AGENT_ID, "alice")]);
        assert_eq!(command_markers(), vec![duduclaw_core::ENV_AGENT_ID]);
        assert_eq!(utility_employee(), Some("alice".into()));
        std::thread::spawn(|| {
            assert!(command_markers().is_empty());
            assert_eq!(utility_employee(), None);
        }).join().unwrap();
        let result = std::panic::catch_unwind(|| {
            let _nested = test_session(&[(duduclaw_core::ENV_AGENT_TOKEN, "")]);
            assert_eq!(utility_employee(), Some("invalid:utility-caller".into()));
            panic!("restore the outer session");
        });
        assert!(result.is_err());
        assert_eq!(command_markers(), vec![duduclaw_core::ENV_AGENT_ID]);
        assert_eq!(utility_employee(), Some("alice".into()));
        drop(session);
        assert!(command_markers().is_empty());
        assert_eq!(utility_employee(), None);
    }

    #[test]
    fn utility_context_requires_an_unmarked_operator_or_an_employee_identity() {
        assert_eq!(utility_employee_identity(false, None), None);
        assert_eq!(utility_employee_identity(true, Some("alice")), Some("alice".into()));
        for agent in [None, Some(""), Some("../alice"), Some("heartbeat-scheduler")] {
            assert_eq!(utility_employee_identity(true, agent), Some("invalid:utility-caller".into()));
        }
    }

    #[test]
    fn any_single_marker_counts_and_none_means_operator() {
        assert!(markers_with(&|_| false).is_empty());
        for k in AI_SESSION_ENV_VARS {
            let found = markers_with(&|v| v == *k);
            assert_eq!(found, vec![*k]);
        }
        assert!(AI_SESSION_ENV_VARS.contains(&"DUDUCLAW_TURN_ID"));
        assert!(AI_SESSION_ENV_VARS.contains(&"DUDUCLAW_SESSION_ID"));
        assert!(AI_SESSION_ENV_VARS.contains(&"DUDUCLAW_TASK_ID"));
        assert!(AI_SESSION_ENV_VARS.contains(&"DUDUCLAW_ON_BEHALF_OF"));
        assert!(AI_SESSION_ENV_VARS.contains(&"DUDUCLAW_LANE"));
    }
}
