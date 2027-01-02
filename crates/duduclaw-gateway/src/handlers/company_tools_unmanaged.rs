//! Review and adopt local MCP definitions without treating discovery as approval.
use super::*;
use crate::company_tools_install::{InstallReview, install_with_review};
use crate::company_tools_migrate::{RegistryState, registry_status};
use crate::fs_safe::SafeDir;
use crate::handlers::system_update_config::require_live_admin_at_commit;
use crate::skill_lifecycle::security_scanner::SecurityScanResult;
use duduclaw_core::company_tools::fingerprint;
use duduclaw_core::mcp_proxy_rewrite::{is_builtin_slot_name, is_direct_remote_entry};
use duduclaw_security::audit::{AuditEvent, Severity, try_append_audit_event};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_TARGETS: usize = 200;
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const ADMIN_REQUIRED: &str = "admin_required";
pub(super) const UNSAFE_DEFINITION: &str = "Local MCP definition failed security validation.";

fn live_admin(home: &Path, ctx: &UserContext) -> Result<(), String> {
    require_live_admin_at_commit(home, ctx).map_err(|_| ADMIN_REQUIRED.into())
}

pub(super) fn employee_dir(home: &Path, agent: &str) -> std::io::Result<Option<SafeDir>> {
    let Some(agents) = SafeDir::open_root(home)?.child_dir("agents", false)? else {
        return Ok(None);
    };
    agents.child_dir(agent, false)
}

pub(in crate::handlers) fn read_servers(
    home: &Path,
    agent: &str,
) -> Result<Option<serde_json::Map<String, Value>>, &'static str> {
    let Some(dir) = employee_dir(home, agent).map_err(|_| "unsafe_directory")? else {
        return Ok(None);
    };
    let Some(bytes) = dir
        .read_bytes_checked(".mcp.json", MAX_CONFIG_BYTES, true)
        .map_err(|_| "unreadable_file")?
    else {
        return Ok(None);
    };
    let mut document: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid_json")?;
    document
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .map(std::mem::take)
        .map(Some)
        .ok_or("invalid_json")
}

fn valid_server(server: &str) -> bool {
    company_tools::is_valid_server_name(server)
        && !is_builtin_slot_name(server)
        && !matches!(server, "." | "..")
}

fn remote_entry(raw: &Value, def: Option<&McpServerDef>) -> bool {
    is_direct_remote_entry(raw) || def.is_some_and(crate::remote_mcp::bridge_def::is_bridge_def)
}

// Reject Windows executable wrappers and scan the canonical executable too,
// since the configured name may be an alias for an interpreter or shell.
pub(super) fn scan_local(server: &str, def: &McpServerDef) -> SecurityScanResult {
    let mut scanned = def.clone();
    let base = def.command.rsplit(['/', '\\']).next().unwrap_or("");
    let lower = base.to_ascii_lowercase();
    scanned.command = lower.strip_suffix(".exe").unwrap_or(&lower).to_owned();
    crate::mcp_scan::scan_mcp_server_def(server, &scanned)
}

pub(super) fn local_shape_ok(def: &McpServerDef) -> bool {
    use std::path::Component;
    let command = def.command.as_str();
    let path = Path::new(command);
    let base = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        if !path.is_absolute()
            || !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        {
            return false;
        }
    }
    command == command.trim()
        && !command.is_empty()
        && !base.contains(':')
        && !matches!(
            base.trim_end_matches(".exe"),
            "env" | "busybox" | "duduclaw" | "duduclaw-pro"
        )
        && !command
            .chars()
            .any(|c| c.is_control() || matches!(c, ';' | '|' | '&' | '`' | '$' | '<' | '>'))
        && !path
            .components()
            .any(|component| component == Component::ParentDir)
        && (cfg!(windows) || !command.contains('\\'))
        && ![
            ".bat", ".cmd", ".ps1", ".com", ".js", ".vbs", ".wsf", ".msi",
        ]
        .iter()
        .any(|suffix| base.ends_with(suffix))
        && def.args.iter().all(|arg| {
            !arg.chars().any(char::is_control)
                && !arg.split(['/', '\\', '=']).any(|part| part == "..")
        })
        && def.env.iter().all(|(key, value)| {
            let upper = key.to_ascii_uppercase();
            let mut bytes = key.bytes();
            bytes
                .next()
                .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
                && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && !value.contains('\0')
                && !upper.starts_with("DUDUCLAW_")
                && !upper.starts_with("LD_")
                && !upper.starts_with("DYLD_")
                && !matches!(
                    upper.as_str(),
                    "PATH"
                        | "HOME"
                        | "PYTHONPATH"
                        | "PYTHONHOME"
                        | "NODE_OPTIONS"
                        | "NODE_PATH"
                        | "BASH_ENV"
                        | "ENV"
                        | "COMSPEC"
                        | "PATHEXT"
                )
        })
}

pub(super) fn normalize_command(server: &str, def: &mut McpServerDef) -> Result<(), &'static str> {
    if !local_shape_ok(def)
        || !scan_local(server, def).passed
        || !crate::mcp_scan::scan_mcp_server_def(server, def).passed
    {
        return Err("security_scan_failed");
    }
    let command = Path::new(&def.command);
    if command.is_absolute() || def.command.contains(['/', '\\']) {
        let executable = if command.is_absolute() {
            command.to_path_buf()
        } else {
            def.cwd.as_ref().ok_or("invalid_cwd")?.join(command)
        };
        let canonical = executable
            .canonicalize()
            .map_err(|_| "invalid_command_path")?;
        if !canonical.is_file() {
            return Err("invalid_command_path");
        }
        if !command.is_absolute()
            && !def
                .cwd
                .as_ref()
                .and_then(|cwd| cwd.canonicalize().ok())
                .is_some_and(|cwd| canonical.starts_with(cwd))
        {
            return Err("invalid_command_path");
        }
        def.command = canonical.to_str().ok_or("invalid_command_path")?.into();
        if !local_shape_ok(def) || !scan_local(server, def).passed {
            return Err("security_scan_failed");
        }
    }
    Ok(())
}

fn canonical_json(raw: &Value) -> Value {
    match raw {
        Value::Object(fields) => {
            let ordered: BTreeMap<_, _> = fields
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json(value)))
                .collect();
            Value::Object(ordered.into_iter().collect())
        }
        Value::Array(values) => Value::Array(values.iter().map(canonical_json).collect()),
        value => value.clone(),
    }
}

fn digest(raw: &Value) -> String {
    hex::encode(Sha256::digest(canonical_json(raw).to_string().as_bytes()))
}

fn prepare_local(
    home: &Path,
    agent: &str,
    server: &str,
    raw: &Value,
) -> Result<(McpServerDef, String), &'static str> {
    let def: McpServerDef =
        serde_json::from_value(raw.clone()).map_err(|_| "invalid_definition")?;
    if remote_entry(raw, Some(&def)) {
        return Err("remote_workflow_required");
    }
    fingerprint::spawn_cwd(home, agent, raw).map_err(|_| "invalid_cwd")?;
    fingerprint::of_mcp(
        home,
        server,
        raw,
        &duduclaw_core::resolve_duduclaw_bin(),
        None,
    )
    .map_err(|_| "invalid_definition")?;
    let mut def = def;
    normalize_command(server, &mut def)?;
    let employees = home
        .join("agents")
        .canonicalize()
        .map_err(|_| "invalid_command_path")?;
    let agent_dir = employees.join(agent);
    let command = Path::new(&def.command);
    if command.is_absolute() && command.starts_with(&employees) && !command.starts_with(&agent_dir)
    {
        return Err("invalid_command_path");
    }
    def.cwd = None;
    let mut identity = serde_json::to_value(&def).map_err(|_| "invalid_definition")?;
    let env = identity["env"].as_object().ok_or("invalid_definition")?;
    identity["env"] = json!(
        duduclaw_security::mcp_secret_store::resolve_mcp_env(home, agent, server, env)
            .map_err(|_| "invalid_env_reference")?
    );
    let variant = fingerprint::of_mcp(
        home,
        server,
        &identity,
        &duduclaw_core::resolve_duduclaw_bin(),
        None,
    )
    .map_err(|_| "invalid_definition")?;
    Ok((def, variant))
}

fn masked(text: &str, def: &McpServerDef, max: usize) -> String {
    let mut text: String = text.chars().filter(|c| !c.is_control()).collect();
    if def
        .env
        .values()
        .any(|value| !value.is_empty() && text.contains(value))
    {
        return "[redacted]".into();
    }
    text = duduclaw_redaction::token::mask_tokens_for_display(&text);
    duduclaw_core::truncate_chars(&duduclaw_security::credential_detect::mask(&text), max).into()
}

fn preview(def: &McpServerDef) -> Vec<String> {
    // Only expose conventional argument labels and Python module names.
    def.args
        .iter()
        .enumerate()
        .map(|(index, arg)| {
            let is_module = index > 0 && def.args[index - 1] == "-m";
            if (arg.starts_with('-') || is_module)
                && arg.len() <= 120
                && arg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            {
                masked(arg, def, 120)
            } else {
                "[redacted]".into()
            }
        })
        .collect()
}

fn scan_view(scan: SecurityScanResult, passed: bool) -> Value {
    let risk = if passed == scan.passed {
        format!("{:?}", scan.risk_level).to_ascii_lowercase()
    } else {
        "high".into()
    };
    let findings: Vec<_> = scan
        .findings
        .iter()
        .map(|finding| {
            let rule = format!("{:?}", finding.category);
            json!({"severity":format!("{:?}",finding.severity).to_ascii_lowercase(),
            "rule":rule, "message":format!("MCP security check: {rule}")})
        })
        .collect();
    json!({"passed":passed,"risk_level":if risk == "clean" {"low"} else {&risk},"findings":findings})
}

#[derive(Default, serde::Serialize)]
struct Summary {
    blocked_instances: usize,
    affected_agents: usize,
    distinct_servers: usize,
    by_reason: BTreeMap<&'static str, usize>,
}

#[derive(Default)]
struct Group {
    registered: bool,
    variants: BTreeMap<String, Value>,
}

fn review(home: &Path, params: &Value, ctx: &UserContext, detailed: bool) -> Result<Value, String> {
    if detailed {
        live_admin(home, ctx)?;
    }
    let status = registry_status(home).registry_state;
    let mut groups: BTreeMap<(String, &'static str), Group> = BTreeMap::new();
    let mut unreadable = Vec::new();
    let mut summary = Summary::default();
    if status == RegistryState::Ok {
        let registry = registry(home)?;
        let filter_agent = params
            .get("agent_id")
            .filter(|value| !value.is_null())
            .map(|_| agent_param(home, params, ctx))
            .transpose()?;
        let filter_server = params
            .get("server")
            .filter(|value| !value.is_null())
            .map(|_| server_param(params))
            .transpose()?;
        let exe = duduclaw_core::resolve_duduclaw_bin();
        let mut affected_agents = BTreeSet::new();
        let mut distinct_servers = BTreeSet::new();
        for agent in employee_ids(home, false)?
            .into_iter()
            .filter(|a| !ctx.hides_agent(a) && filter_agent.is_none_or(|id| id == a))
        {
            let entries = match read_servers(home, &agent) {
                Ok(Some(entries)) => entries,
                Ok(None) => continue,
                Err(reason) => {
                    if detailed {
                        unreadable.push(json!({"agent_id":agent,"reason":reason}));
                    }
                    continue;
                }
            };
            for (server, raw) in entries {
                if !valid_server(&server) || filter_server.is_some_and(|name| name != server) {
                    continue;
                }
                let fp =
                    crate::company_tools_gate::mcp_fingerprint(home, &agent, &server, &raw, &exe);
                let Some(reason) = registry
                    .source_view(&server, &agent, Some(fp.as_deref().unwrap_or("")))
                    .denial_reason()
                else {
                    continue;
                };
                summary.blocked_instances += 1;
                *summary.by_reason.entry(reason).or_default() += 1;
                affected_agents.insert(agent.clone());
                distinct_servers.insert(server.clone());
                if !detailed {
                    continue;
                }
                let raw_hash = digest(&raw);
                let parsed = serde_json::from_value::<McpServerDef>(raw.clone()).ok();
                let kind = if remote_entry(&raw, parsed.as_ref()) {
                    "remote"
                } else {
                    "stdio"
                };
                let source = registry.source(&server).map_err(registry_error)?;
                let group = groups.entry((server.clone(), kind)).or_default();
                group.registered = source.is_some();
                let checked = prepare_local(home, &agent, &server, &raw);
                let variant_key = checked
                    .as_ref()
                    .map(|(_, id)| id.clone())
                    .unwrap_or_else(|_| raw_hash.clone());
                let cwd_ok = fingerprint::spawn_cwd(home, &agent, &raw).is_ok();
                let variant = group.variants.entry(variant_key.clone()).or_insert_with(|| {
                    let mut reasons = Vec::new();
                    if let Err(code) = checked.as_ref() { reasons.push(*code); }
                    if source.as_ref().is_some_and(|s| s.kind != SourceKind::Stdio) {
                        reasons.push("kind_mismatch");
                    }
                    let adoptable = reasons.is_empty();
                    let scan = parsed.as_ref().map(|def| scan_view(scan_local(&server, def), checked.is_ok()))
                        .unwrap_or_else(|| json!({"passed":false,"risk_level":"high","findings":[]}));
                    reasons.push(reason);
                    json!({"variant_id":duduclaw_core::truncate_chars(&variant_key,16),
                        "command_display":parsed.as_ref().map(|def| masked(
                            def.command.rsplit(['/', '\\']).next().unwrap_or(""), def,64)).unwrap_or_default(),
                        "args_preview":parsed.as_ref().map(preview).unwrap_or_default(),
                        "env_status":parsed.as_ref().map(|def| mcp_template::masked_env(&def.env)).unwrap_or_default(),
                        "cwd_status":if !cwd_ok {"invalid"} else if raw.get("cwd").is_some() {"valid"} else {"missing_will_pin_agent_dir"},
                        "scan":scan, "adoptable":adoptable,"block_reasons":reasons,"agents":[]})
                });
                let reasons = variant["block_reasons"]
                    .as_array_mut()
                    .expect("static array");
                if !reasons.iter().any(|entry| entry == reason) {
                    reasons.push(json!(reason));
                }
                variant["agents"].as_array_mut().expect("static array").push(
                    json!({"agent_id":agent,"reason":reason,"raw_entry_sha256":raw_hash,"cwd_ok":cwd_ok}));
            }
        }
        summary.affected_agents = affected_agents.len();
        summary.distinct_servers = distinct_servers.len();
    }
    if detailed {
        live_admin(home, ctx)?;
    }
    Ok(
        json!({"registry_state":status,"summary":summary,"unreadable_files":unreadable,
        "groups":groups.into_iter().map(|((server, kind), group)| json!({
            "server":server,"kind":kind,"source":"mcp_json","already_registered":group.registered,
            "has_divergence":group.variants.len()>1,"variants":group.variants.into_values().collect::<Vec<_>>()
        })).collect::<Vec<_>>()}),
    )
}

pub(super) fn summary(home: &Path, ctx: &UserContext) -> Result<Value, String> {
    Ok(review(home, &json!({}), ctx, false)?["summary"].take())
}

fn admin_audit(
    home: &Path,
    ctx: &UserContext,
    event: &str,
    mut details: Value,
) -> Result<(), String> {
    details["actor"] = json!(ctx.user_id);
    try_append_audit_event(
        home,
        &AuditEvent::new(event, "system", Severity::Info, details),
    )
    .map_err(|_| "Company tools audit unavailable".into())
}

pub(super) fn scan(home: &Path, params: &Value, ctx: &UserContext) -> Result<Value, String> {
    let result = review(home, params, ctx, true)?;
    admin_audit(
        home,
        ctx,
        "company_tool_unmanaged_scanned",
        json!({
            "registry_state":result["registry_state"],"summary":result["summary"]
        }),
    )?;
    Ok(result)
}

fn checked_entry(
    home: &Path,
    agent: &str,
    server: &str,
    expected: &str,
) -> Result<(McpServerDef, String), &'static str> {
    let raw = read_servers(home, agent)?
        .and_then(|mut servers| servers.remove(server))
        .ok_or("hash_mismatch")?;
    if digest(&raw) != expected {
        return Err("hash_mismatch");
    }
    prepare_local(home, agent, server, &raw)
}

fn failure(agent: &str, code: &str) -> Value {
    let message = match code {
        "hash_mismatch" => "The configuration changed after review. Scan again.",
        "divergent_definition" => "The selected definitions differ. Review the variants again.",
        "disabled" => "The company tool is disabled. Explicitly enable it before adoption.",
        "admin_required" => "Current administrator access is required.",
        _ => {
            "The local MCP definition could not be adopted. Review its security and policy status."
        }
    };
    json!({"agent_id":agent,"code":code,"message":message})
}

pub(super) fn adopt(home: &Path, params: &Value, ctx: &UserContext) -> Result<Value, String> {
    live_admin(home, ctx)?;
    if params["confirmed"] != true {
        return Err("Explicit adoption confirmation is required.".into());
    }
    let server = server_param(params)?;
    if !valid_server(server) {
        return Err("Invalid local MCP server name.".into());
    }
    let mode = params["mode"]
        .as_str()
        .filter(|mode| matches!(*mode, "adopt_exact" | "unify_from_agent"))
        .ok_or("Invalid adoption mode.")?;
    let display_name = params
        .get("display_name")
        .map(|value| {
            value
                .as_str()
                .filter(|name| super::super::config_commit::is_plain_text(name, 200))
                .map(str::to_owned)
                .ok_or("Invalid display name.")
        })
        .transpose()?;
    let entries = params["targets"]
        .as_array()
        .filter(|entries| (1..=MAX_TARGETS).contains(&entries.len()))
        .ok_or("Select between 1 and 200 employees.")?;
    let mut targets = BTreeMap::new();
    for entry in entries {
        let agent = agent_param(home, entry, ctx)?;
        let hash = entry["raw_entry_sha256"]
            .as_str()
            .filter(|hash| fingerprint::is_valid(hash))
            .ok_or("Invalid review hash.")?;
        if targets
            .insert(agent, hash)
            .is_some_and(|previous| previous != hash)
        {
            return Err("Conflicting employee review hashes.".into());
        }
    }
    let enable_if_disabled = params["enable_if_disabled"] == true;
    let overwrite = params["overwrite_divergent_confirmed"] == true;
    let registry = registry(home)?;
    let existing = registry.source(server).map_err(registry_error)?;
    if existing
        .as_ref()
        .is_some_and(|source| source.kind != SourceKind::Stdio)
    {
        return Err("Company tool kind mismatch.".into());
    }
    let base = if mode == "unify_from_agent" {
        let agent = params["source_agent_id"]
            .as_str()
            .ok_or("Select a source employee.")?;
        let hash = targets
            .get(agent)
            .ok_or("Include the source employee in the reviewed targets.")?;
        Some((
            agent,
            checked_entry(home, agent, server, hash).map_err(str::to_owned)?,
        ))
    } else {
        None
    };

    let mut failed = Vec::new();
    let mut checked = BTreeMap::new();
    for (&agent, &hash) in &targets {
        match checked_entry(home, agent, server, hash) {
            Ok(candidate) => {
                checked.insert(agent, candidate);
            }
            Err(code) => failed.push(failure(agent, code)),
        }
    }
    let diverges = if let Some((_, (_, variant))) = &base {
        checked.values().any(|(_, other)| other != variant) && !overwrite
    } else {
        checked
            .values()
            .map(|(_, variant)| variant)
            .collect::<BTreeSet<_>>()
            .len()
            > 1
    };
    let mut succeeded = Vec::new();
    live_admin(home, ctx)?;
    admin_audit(
        home,
        ctx,
        "company_tool_batch_adoption_requested",
        json!({"server":server,"mode":mode,"agents":targets.keys().collect::<Vec<_>>() }),
    )?;
    let mut ordered: Vec<_> = checked.into_iter().collect();
    ordered.sort_by_key(|(agent, _)| {
        (
            base.as_ref().is_some_and(|(source, _)| source == agent),
            *agent,
        )
    });
    for (agent, (reviewed, variant)) in ordered {
        if diverges {
            failed.push(failure(agent, "divergent_definition"));
            continue;
        }
        if !enable_if_disabled && existing.as_ref().is_some_and(|s| !s.enabled) {
            failed.push(failure(agent, "disabled"));
            continue;
        }
        let mut chosen = base
            .as_ref()
            .map(|(_, (def, _))| def.clone())
            .unwrap_or_else(|| reviewed.clone());
        if base.as_ref().is_some_and(|(source, _)| *source != agent) {
            // A source reference is not transferable. Preserve target credentials
            // for matching keys so a failed config commit cannot replace them.
            if chosen.env.iter().any(|(key, value)| {
                value.starts_with("secret://") && !reviewed.env.contains_key(key)
            }) {
                failed.push(failure(agent, "invalid_env_reference"));
                continue;
            }
            for (key, value) in &mut chosen.env {
                if let Some(current) = reviewed.env.get(key) {
                    value.clone_from(current);
                }
            }
        }
        let sealed_template = if chosen
            .env
            .values()
            .all(|value| value.is_empty() || value.starts_with("env://"))
        {
            crate::company_tool_definition::seal(
                home,
                server,
                SourceKind::Stdio,
                &serde_json::to_string(&chosen).map_err(registry_error)?,
            )
            .map(Some)
            .map_err(registry_error)?
        } else {
            None
        };
        let result = install_with_review(
            home,
            agent,
            server,
            &ctx.user_id,
            Origin::Import,
            InstallReview {
                display_name: display_name.clone(),
                enable_if_disabled,
                defer_probe: true,
                sealed_template,
            },
            || {
                let (_, latest) =
                    checked_entry(home, agent, server, targets[agent]).map_err(str::to_owned)?;
                if latest != variant {
                    return Err("hash_mismatch".into());
                }
                if let Some((source, (_, expected))) = &base {
                    let (_, latest_source) = checked_entry(home, source, server, targets[source])
                        .map_err(str::to_owned)?;
                    if &latest_source != expected {
                        return Err("hash_mismatch".into());
                    }
                }
                Ok(chosen)
            },
            || live_admin(home, ctx),
        );
        match result {
            Ok(()) => succeeded.push(agent),
            Err(error) => {
                let code = match error.as_str() {
                    "hash_mismatch" | ADMIN_REQUIRED => error.as_str(),
                    _ => "install_failed",
                };
                failed.push(failure(agent, code));
            }
        }
    }
    admin_audit(
        home,
        ctx,
        "company_tool_batch_adopted",
        json!({"server":server,"mode":mode,
        "succeeded_count":succeeded.len(),"failed_count":failed.len(),"agents":succeeded}),
    )?;
    if let Some(agent) = succeeded.first() {
        crate::company_tools_gate::append_activity(home, agent, server, None);
    }
    Ok(
        json!({"success":!succeeded.is_empty(),"server":server,"succeeded":succeeded,
        "failed":failed,"probe_deferred":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        crate::company_tools_migrate::initialize_fixture(home.path(), |_| Ok(())).unwrap();
        home
    }

    fn employee(home: &Path, agent: &str, args: Value) -> String {
        let dir = home.join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        let def =
            json!({"command":"python3","args":args,"env":{"API_KEY":"fixture-private-value"}});
        let doc = json!({"mcpServers":{"inventory":def}});
        std::fs::write(dir.join(".mcp.json"), doc.to_string()).unwrap();
        digest(&def)
    }

    #[test]
    fn null_scan_filters_are_omitted_without_ignoring_present_filters() {
        let home = fixture();
        let ctx = UserContext::admin_fallback();
        employee(home.path(), "alice", json!(["-m", "inventory"]));
        employee(home.path(), "bob", json!(["-m", "inventory"]));
        let unfiltered = scan(home.path(), &json!({}), &ctx).unwrap();
        assert_eq!(unfiltered["summary"]["blocked_instances"], 2);
        assert_eq!(scan(home.path(), &json!({"agent_id":null,"server":null}), &ctx).unwrap(), unfiltered);
        let by_agent = scan(home.path(), &json!({"agent_id":"alice","server":null}), &ctx).unwrap();
        assert_eq!(by_agent["summary"]["blocked_instances"], 1);
        let other_server = scan(home.path(), &json!({"agent_id":null,"server":"other"}), &ctx).unwrap();
        assert_eq!(other_server["summary"]["blocked_instances"], 0);
        assert!(scan(home.path(), &json!({"agent_id":false}), &ctx).is_err());
        assert!(scan(home.path(), &json!({"server":false}), &ctx).is_err());
    }

    #[test]
    fn batch_adopts_matching_entries_with_employee_local_secrets() {
        let home = fixture();
        let ctx = UserContext::admin_fallback();
        let targets: Vec<_> = (1..=37)
            .map(|index| {
                let id = format!("sales-{index:02}");
                let hash = employee(home.path(), &id, json!(["-m", "inventory"]));
                json!({"agent_id":id,"raw_entry_sha256":hash})
            })
            .collect();
        let review = scan(home.path(), &json!({}), &ctx).unwrap();
        assert_eq!(review["summary"]["blocked_instances"], 37);
        assert_eq!(
            review["groups"][0]["variants"][0]["env_status"]["API_KEY"],
            "set"
        );
        assert_eq!(review["groups"][0]["variants"].as_array().unwrap().len(), 1);
        assert!(!review.to_string().contains("fixture-private-value"));
        let result = adopt(
            home.path(),
            &json!({"server":"inventory","confirmed":true,
            "mode":"adopt_exact","targets":targets}),
            &ctx,
        )
        .unwrap();
        assert_eq!(result["succeeded"].as_array().unwrap().len(), 37);
        assert_eq!(result["probe_deferred"], true);
        let exe = duduclaw_core::resolve_duduclaw_bin();
        for agent in ["sales-01", "sales-37"] {
            let raw = &read_servers(home.path(), agent).unwrap().unwrap()["inventory"];
            assert_eq!(raw["env"]["API_KEY"], "secret://mcp/inventory/API_KEY");
            assert_eq!(
                crate::company_tools_gate::policy_denial(
                    home.path(),
                    agent,
                    "inventory",
                    raw,
                    &exe
                ),
                None
            );
        }
        assert_eq!(summary(home.path(), &ctx).unwrap()["blocked_instances"], 0);
    }

    #[test]
    fn stale_hash_and_divergence_leave_the_registry_unregistered() {
        let home = fixture();
        let ctx = UserContext::admin_fallback();
        let a = employee(home.path(), "alice", json!(["-m", "inventory"]));
        let b = employee(home.path(), "bob", json!(["-m", "warehouse"]));
        let mut request = json!({"server":"inventory","confirmed":true,"mode":"adopt_exact","targets":[
            {"agent_id":"alice","raw_entry_sha256":a},{"agent_id":"bob","raw_entry_sha256":b}
        ]});
        let scan = scan(home.path(), &json!({}), &ctx).unwrap();
        assert_eq!(scan["groups"][0]["has_divergence"], true);
        let result = adopt(home.path(), &request, &ctx).unwrap();
        assert_eq!(result["failed"][0]["code"], "divergent_definition");
        employee(home.path(), "alice", json!(["-m", "changed"]));
        request["targets"].as_array_mut().unwrap().pop();
        let result = adopt(home.path(), &request, &ctx).unwrap();
        assert_eq!(result["failed"][0]["code"], "hash_mismatch");
        assert!(
            registry(home.path())
                .unwrap()
                .source("inventory")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn review_requires_a_readable_admin_authority() {
        let home = tempfile::tempdir().unwrap();
        let ctx = UserContext::admin_fallback();
        assert_eq!(
            scan(home.path(), &json!({}), &ctx).unwrap_err(),
            ADMIN_REQUIRED
        );
        assert_eq!(
            adopt(home.path(), &json!({}), &ctx).unwrap_err(),
            ADMIN_REQUIRED
        );
    }
}
