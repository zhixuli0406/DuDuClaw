//! Direct-API MCP roots: one fresh host lease per actual stdio server spawn.
use super::*;
use duduclaw_core::run_credential::{RunLease, ENV_RUN_CREDENTIAL, ENV_IDENTITY_URL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER};

impl McpClient {
    /// External programs receive only a host process binding, never a run proof.
    pub async fn connect_with_binding_in(
        command: &str, args: &[String], envs: &[(String, String)], timeout: Duration,
        binding: duduclaw_core::run_credential::SpawnBinding,
        cwd: Option<&duduclaw_core::company_tools::cwd::AuthorizedCwd>,
    ) -> Result<Self, McpError> {
        let env = external_env(envs);
        Self::spawn_and_handshake_bound(command, args, &env, timeout,
            std::process::Stdio::null(), true, Some(binding), cwd).await
    }

    pub async fn connect_with_lease(
        command: &str, args: &[String], envs: &[(String, String)], timeout: Duration,
        lease: Box<dyn RunLease>, clear_env: bool,
    ) -> Result<Self, McpError> {
        Self::connect_with_lease_in(command, args, envs, timeout, lease, clear_env, None).await
    }

    pub async fn connect_with_lease_in(
        command: &str, args: &[String], envs: &[(String, String)], timeout: Duration,
        lease: Box<dyn RunLease>, clear_env: bool,
        cwd: Option<&duduclaw_core::company_tools::cwd::AuthorizedCwd>,
    ) -> Result<Self, McpError> {
        let mut env: Vec<(String, String)> = if clear_env {
            duduclaw_core::spawn_env::agent_cli_spawn_env_pairs().into_iter()
                .map(|(key, value)| (key.to_string(), value)).collect()
        } else { Vec::new() };
        env.extend(envs.iter().cloned());
        env.retain(|(key, _)| !key.eq_ignore_ascii_case(ENV_RUN_CREDENTIAL) && !key.eq_ignore_ascii_case(ENV_IDENTITY_URL) && !key.eq_ignore_ascii_case(ENV_IDENTITY_ENDPOINT) && !key.eq_ignore_ascii_case(ENV_IDENTITY_SERVER));
        env.push((ENV_RUN_CREDENTIAL.into(), lease.credential().expose().into()));
        // Empty explicitly replaces an inherited endpoint if no listener exists.
        env.push((ENV_IDENTITY_ENDPOINT.into(), lease.identity_endpoint().unwrap_or("").into()));
        env.push((ENV_IDENTITY_SERVER.into(), lease.identity_server().unwrap_or("").into()));
        let mut client = Self::spawn_and_handshake_bound(command, args, &env, timeout,
            std::process::Stdio::null(), clear_env, Some(lease.spawn_binding()), cwd).await?;
        client.run_identity = Some(lease);
        Ok(client)
    }
}

fn external_env(envs: &[(String, String)]) -> Vec<(String, String)> {
    duduclaw_core::spawn_env::agent_cli_spawn_env_pairs().into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .chain(envs.iter().cloned())
        .filter(|(key, _)| !duduclaw_core::mcp_proxy_rewrite::is_proxy_private_env_key(key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_binding_scrubs_run_proof_endpoint_pin_and_declared_overrides() {
        let keys = [ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER, ENV_IDENTITY_URL];
        let mut envs = vec![("VENDOR_TOKEN".into(), "vendor-only".into())];
        for key in keys {
            envs.push((key.into(), "secret".into()));
            envs.push((key.to_ascii_lowercase(), "secret".into()));
        }
        let env = external_env(&envs);
        assert!(env.iter().any(|(key, value)| key == "VENDOR_TOKEN" && value == "vendor-only"));
        assert!(!env.iter().any(|(key, _)| keys.iter().any(|private| key.eq_ignore_ascii_case(private))));
    }

    #[test]
    fn external_environment_fixture() {
        let Some(path) = std::env::var_os("DUDUCLAW_EXTERNAL_ENV_REPORT") else { return; };
        let names = [ENV_RUN_CREDENTIAL, ENV_IDENTITY_URL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER];
        let leaked: Vec<_> = std::env::vars().filter(|(key, _)| names.iter().any(|name| key.eq_ignore_ascii_case(name))).collect();
        std::fs::write(path, serde_json::to_vec(&leaked).unwrap()).unwrap();
        // Stay alive until the host has bound this process and starts MCP.
        let mut initialize = String::new();
        std::io::stdin().read_line(&mut initialize).unwrap();
    }

    #[tokio::test]
    async fn external_binding_spawn_does_not_deliver_run_credentials() {
        let home = tempfile::tempdir().unwrap();
        let report = home.path().join("env.json");
        let envs = vec![("DUDUCLAW_EXTERNAL_ENV_REPORT".into(), report.to_str().unwrap().into()),
            (ENV_RUN_CREDENTIAL.into(), "run-proof".into()),
            (ENV_IDENTITY_ENDPOINT.into(), "endpoint".into()),
            (ENV_IDENTITY_SERVER.into(), "pin".into()),
            (ENV_IDENTITY_URL.to_ascii_lowercase(), "legacy".into())];
        let binding = duduclaw_core::run_credential::SpawnBinding::pending(std::time::Instant::now() + Duration::from_secs(10));
        let args = ["--exact", "mcp_client::process_binding::tests::external_environment_fixture", "--nocapture"]
            .into_iter().map(str::to_owned).collect::<Vec<_>>();
        let result = McpClient::connect_with_binding_in(&std::env::current_exe().unwrap().to_string_lossy(),
            &args, &envs, Duration::from_secs(5), binding, None).await;
        assert!(result.is_err(), "fixture reports the effective environment then exits without MCP handshake");
        let leaked: Vec<(String, String)> = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert!(leaked.is_empty());
    }

}
