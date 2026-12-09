//! Team skill sharing. Conflict errors carry the dialog contract in `error`:
//! {code, skill_name, shared_by, suggested_name, can_replace, resolutions}.
//! Both writes accept on_conflict=error|rename|replace (default error), an
//! optional new_name for rename, and require confirm=true for replacement.

use super::*;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use crate::fs_safe::{EntryKind, SafeDir};

const MAX_SKILL_BYTES: usize = 5 * 1024 * 1024;
const MAX_SKILL_FILES: usize = 64;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

// Open the complete parent walk without following links. Actual reads and
// writes stay relative to these pinned handles, including on Windows.
fn parent_dir(home: &Path, path: &Path) -> io::Result<SafeDir> {
    let relative = path.strip_prefix(home).map_err(|_| invalid("path outside home"))?;
    if !relative.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(invalid("unsafe skill path"));
    }
    SafeDir::open_nofollow(path.parent().ok_or_else(|| invalid("missing parent"))?, false)
}

fn leaf(path: &Path) -> io::Result<&str> {
    path.file_name().and_then(|name| name.to_str()).ok_or_else(|| invalid("invalid skill path"))
}

fn present(home: &Path, path: &Path, expected: EntryKind) -> io::Result<bool> {
    let dir = match parent_dir(home, path) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match dir.entry(leaf(path)?)? {
        Some(entry) if entry.kind != expected => Err(invalid("skill path has an unexpected type (link or name collision)")),
        Some(_) => Ok(true),
        None => Ok(false),
    }
}

// Flat and folder forms share one logical namespace. Ambiguous installations
// fail closed rather than choosing a file that the caller did not confirm.
fn locate(home: &Path, root: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    let flat = root.join(format!("{name}.md"));
    let folder = root.join(name);
    match (present(home, &flat, EntryKind::File)?, present(home, &folder, EntryKind::Dir)?) {
        (true, true) => Err(invalid("ambiguous flat and folder skill")),
        (true, false) => Ok(Some(flat)),
        (false, true) => Ok(Some(folder)),
        _ => Ok(None),
    }
}

fn read_file(dir: &SafeDir, name: &str, limit: usize) -> io::Result<(Vec<u8>, u32)> {
    let file = dir.open_read_checked(name, true)?.ok_or_else(|| invalid("skill file disappeared"))?;
    let meta = file.metadata()?;
    if meta.len() > limit as u64 { return Err(invalid("skill exceeds 5 MB")); }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        // Keep executable resources executable without inheriting setuid or
        // group/world write permissions from an imported skill.
        0o600 | (meta.permissions().mode() & 0o111)
    };
    #[cfg(not(unix))]
    let mode = 0;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit { return Err(invalid("skill exceeds 5 MB")); }
    Ok((bytes, mode))
}

struct SkillCopy {
    folder: bool,
    directories: Vec<PathBuf>,
    files: Vec<(PathBuf, Vec<u8>, u32)>,
}

impl SkillCopy {
    fn read(home: &Path, source: &Path) -> io::Result<Self> {
        let parent = parent_dir(home, source)?;
        let name = leaf(source)?;
        let entry = parent.entry(name)?.ok_or_else(|| invalid("skill not found"))?;
        let folder = entry.kind == EntryKind::Dir;
        let mut copy = Self { folder, directories: Vec::new(), files: Vec::new() };
        if !folder {
            let (bytes, mode) = read_file(&parent, name, MAX_SKILL_BYTES)?;
            copy.files.push((PathBuf::new(), bytes, mode));
        } else {
            let root = parent.child_dir(name, false)?.ok_or_else(|| invalid("skill not found"))?;
            let mut pending = vec![(root, PathBuf::new())];
            let mut bytes = 0;
            while let Some((dir, relative)) = pending.pop() {
                if relative.components().count() > 32 || copy.directories.len() >= 256 {
                    return Err(invalid("skill directory limit exceeded"));
                }
                copy.directories.push(relative.clone());
                let (entries, truncated) = dir.list_bounded(MAX_SKILL_FILES + 256)?;
                if truncated { return Err(invalid("skill entry limit exceeded")); }
                for entry in entries {
                    let name = entry.name;
                    // Validate each relative component before copying, on all OSes.
                    if name.is_empty() || name.contains(['\\', ':']) || name.ends_with(['.', ' '])
                        || !Path::new(&name).components().all(|c| matches!(c, Component::Normal(_))) {
                        return Err(invalid("unsafe skill path"));
                    }
                    let path = relative.join(&name);
                    match entry.kind {
                        EntryKind::Dir => {
                            if pending.len() + copy.directories.len() >= 256 {
                                return Err(invalid("skill directory limit exceeded"));
                            }
                            pending.push((dir.child_dir(&name, false)?
                                .ok_or_else(|| invalid("skill directory disappeared"))?, path));
                        }
                        EntryKind::File => {
                            if copy.files.len() >= MAX_SKILL_FILES { return Err(invalid("skill file limit exceeded")); }
                            let (data, mode) = read_file(&dir, &name, MAX_SKILL_BYTES - bytes)?;
                            bytes += data.len();
                            copy.files.push((path, data, mode));
                        }
                        EntryKind::Other => return Err(invalid("skill symlink or special file refused")),
                    }
                }
            }
        }
        copy.main()?;
        Ok(copy)
    }

    fn main(&self) -> io::Result<&str> {
        let key = if self.folder { Path::new("SKILL.md") } else { Path::new("") };
        let bytes = &self.files.iter().find(|(path, _, _)| path == key)
            .ok_or_else(|| invalid("folder skill requires SKILL.md"))?.1;
        std::str::from_utf8(bytes).map_err(|_| invalid("SKILL.md must be UTF-8"))
    }

    fn set_main(&mut self, content: String) -> io::Result<()> {
        let key = if self.folder { Path::new("SKILL.md") } else { Path::new("") };
        let current = self.files.iter().find(|(path, _, _)| path == key).unwrap().1.len();
        let total: usize = self.files.iter().map(|(_, data, _)| data.len()).sum();
        if total - current + content.len() > MAX_SKILL_BYTES { return Err(invalid("skill exceeds 5 MB")); }
        self.files.iter_mut().find(|(path, _, _)| path == key).unwrap().1 = content.into_bytes();
        Ok(())
    }

    // Stage the whole copy first. Renaming the previous entry into the private
    // staging directory also handles flat <-> folder replacement on Windows.
    fn publish(&self, home: &Path, root: &Path, name: &str, old: Option<&Path>) -> io::Result<()> {
        let dir = SafeDir::open_nofollow(root, true)?;
        let stage_name = crate::fs_safe::tmp_name("sharing");
        let stage = dir.child_dir(&stage_name, true)?.ok_or_else(|| invalid("missing staging directory"))?;
        // Cleanup is restricted to this randomly named staging tree. All writes
        // and renames use pinned directory handles, never joined OS paths.
        let result = (|| {
            let payload_dir = if self.folder { stage.child_dir("payload", true)? } else { None };
            if let Some(payload) = &payload_dir {
                for path in self.directories.iter().filter(|p| !p.as_os_str().is_empty()) {
                    let parts = path.iter().map(|p| p.to_str().ok_or_else(|| invalid("invalid path")))
                        .collect::<io::Result<Vec<_>>>()?;
                    payload.open_path(&parts, true)?;
                }
            }
            for (relative, data, mode) in &self.files {
                let file_dir = if let Some(payload) = &payload_dir {
                    let parts = relative.parent().unwrap_or(Path::new("")).iter()
                        .map(|p| p.to_str().ok_or_else(|| invalid("invalid path")))
                        .collect::<io::Result<Vec<_>>>()?;
                    if parts.is_empty() { None } else { payload.open_path(&parts, false)? }
                } else { None };
                let target_dir = file_dir.as_ref().or(payload_dir.as_ref()).unwrap_or(&stage);
                let name = if self.folder { leaf(relative)? } else { "payload" };
                let mut file = target_dir.open_create_new(name)?;
                file.write_all(data)?;
                #[cfg(unix)] {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(*mode))?;
                }
                #[cfg(not(unix))]
                let _ = mode;
                file.sync_all()?;
            }
            drop(payload_dir); // Windows directory handles intentionally deny delete sharing.
            let destination = if self.folder { name.to_string() } else { format!("{name}.md") };
            let current = locate(home, root, name)?;
            if current.as_deref() != old { return Err(invalid("skill changed; retry conflict resolution")); }
            if let Some(old) = old {
                Self::read(home, old)?;
                dir.rename_noreplace(leaf(old)?, &stage, "previous")?;
            }
            if let Err(error) = stage.rename_noreplace("payload", &dir, &destination) {
                if let Some(old) = old {
                    if stage.rename_noreplace("previous", &dir, leaf(old)?).is_err() {
                        return Err(invalid("skill publish and rollback failed; backup preserved"));
                    }
                }
                return Err(error);
            }
            Ok(())
        })();
        // Never remove recovery data after an unsuccessful publish.
        if result.is_ok() {
            if let Err(error) = clear_stage(&stage) {
                tracing::warn!(%error, "skill published; staging cleanup failed");
            } else {
                drop(stage);
                if let Err(error) = dir.remove_dir(&stage_name) {
                    tracing::warn!(%error, "skill published; staging directory cleanup failed");
                }
            }
        }
        result
    }
}

// Cleanup through the same handles as publication; never follow a swapped
// parent pathname while removing a previous version.
fn clear_stage(dir: &SafeDir) -> io::Result<()> {
    for entry in dir.list()? {
        if entry.kind == EntryKind::Dir {
            let child = dir.child_dir(&entry.name, false)?.ok_or_else(|| invalid("missing staging entry"))?;
            clear_stage(&child)?;
            drop(child);
            dir.remove_dir(&entry.name)?;
        } else {
            dir.remove_file(&entry.name)?;
        }
    }
    Ok(())
}

// Only the FIRST frontmatter block is trusted metadata. A skill's own YAML or
// body must never be able to forge the original sharing principal.
fn envelope(content: &str) -> io::Result<(&str, &str)> {
    let rest = content.strip_prefix("---\n").ok_or_else(|| invalid("missing shared metadata"))?;
    rest.split_once("\n---\n").ok_or_else(|| invalid("invalid shared metadata"))
}

fn field(header: &str, key: &str) -> String {
    let prefix = format!("{key}:");
    header.lines().find_map(|line| line.strip_prefix(&prefix)).unwrap_or("").trim().to_string()
}

fn metadata(header: &str, body: &str, owner: &str, adopted: &str, usage: u64) -> String {
    format!("---\nshared_by: {owner}\nshared_at: {}\ndescription: {}\ntags: {}\nadopted_by: {adopted}\nusage_count: {usage}\n---\n{body}",
        Utc::now().to_rfc3339(), field(header, "description"), field(header, "tags"))
}

fn conflict(name: &str, owner: &str, suggested: &str, can_replace: bool) -> WsFrame {
    WsFrame::Response { id: String::new(), ok: false, payload: None, error: Some(json!({
        "code": "skill_name_conflict", "message": "A skill with this name already exists",
        "skill_name": name, "shared_by": owner, "suggested_name": suggested,
        "can_replace": can_replace, "confirm_required": true,
        "resolutions": if can_replace { vec!["rename", "replace"] } else { vec!["rename"] },
    })) }
}

fn suggested_name(home: &Path, root: &Path, name: &str, agent: &str) -> io::Result<String> {
    for index in 1..=1000 {
        let suffix = if index == 1 { format!("-{agent}") } else { format!("-{agent}-{index}") };
        let candidate = format!("{}{}", duduclaw_core::truncate_bytes(name, 128_usize.saturating_sub(suffix.len())), suffix);
        if is_valid_skill_name(&candidate) && locate(home, root, &candidate)?.is_none() { return Ok(candidate); }
    }
    Err(invalid("no available skill name"))
}

// All RPCs use the same cross-process lock for conflict resolution, publishing
// and adoption counters. Never hold it across an await.
fn locked(home: &Path, action: impl FnOnce() -> io::Result<WsFrame>) -> WsFrame {
    let result = (|| {
        let root = home.join("shared").join("skills");
        let dir = SafeDir::open_nofollow(&root, true)?;
        let lock = match dir.open_create_new(".sharing.lock") {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => dir.open_read_checked(".sharing.lock", true)?
                .ok_or_else(|| invalid("sharing lock disappeared"))?,
            Err(error) => return Err(error),
        };
        let _guard = duduclaw_core::fs_lock::lock_handle_within(lock, std::time::Duration::from_secs(30))?;
        action()
    })();
    result.unwrap_or_else(|error| WsFrame::error_response("", &error.to_string()))
}

impl MethodHandler {
    pub(crate) async fn handle_skills_shared_list(&self) -> WsFrame {
        let home = self.home_dir.clone();
        tokio::task::spawn_blocking(move || locked(&home, || {
            let root = home.join("shared/skills");
            let mut skills = Vec::new();
            let dir = SafeDir::open_nofollow(&root, false)?;
            for entry in dir.list()? {
                if entry.name.starts_with('.') { continue; } // Internal staging and lock files.
                if entry.kind == EntryKind::Other { return Err(invalid("skill symlink refused")); }
                let path = root.join(&entry.name);
                let name = if entry.kind == EntryKind::Dir {
                    Some(entry.name.as_str())
                } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
                    path.file_stem().and_then(|s| s.to_str())
                } else { None };
                let Some(name) = name.filter(|name| is_valid_skill_name(name)) else { continue; };
                let source = locate(&home, &root, name)?.ok_or_else(|| invalid("missing skill"))?;
                let copy = SkillCopy::read(&home, &source)?;
                let (header, _) = envelope(copy.main()?)?;
                let list = |key| field(header, key).split(',').map(str::trim)
                    .filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
                skills.push(json!({"name": name, "description": field(header, "description"),
                    "shared_by": field(header, "shared_by"), "shared_at": field(header, "shared_at"),
                    "tags": list("tags"), "adopted_by": list("adopted_by"),
                    "usage_count": field(header, "usage_count").parse::<u64>().unwrap_or(0),
                    "format": if copy.folder { "folder" } else { "file" }}));
            }
            skills.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            Ok(WsFrame::ok_response("", json!({"skills": skills})))
        })).await.unwrap_or_else(|_| WsFrame::error_response("", "skill worker failed"))
    }

    pub(crate) async fn handle_skills_share(&self, params: Value, ctx: &UserContext) -> WsFrame {
        self.write_team_skill(params, ctx, false).await
    }

    pub(crate) async fn handle_skills_adopt(&self, params: Value, ctx: &UserContext) -> WsFrame {
        self.write_team_skill(params, ctx, true).await
    }

    async fn write_team_skill(&self, params: Value, ctx: &UserContext, adopt: bool) -> WsFrame {
        let name = params.get("skill_name").and_then(Value::as_str).unwrap_or("");
        let agent = params.get(if adopt { "target_agent_id" } else { "agent_id" }).and_then(Value::as_str).unwrap_or("");
        if !is_valid_skill_name(name) || !is_valid_agent_id(agent) {
            return WsFrame::error_response("", "Invalid skill_name or agent_id");
        }
        let mode = match params.get("on_conflict") {
            None => "error",
            Some(Value::String(mode)) if matches!(mode.as_str(), "error" | "rename" | "replace") => mode,
            _ => return WsFrame::error_response("", "Invalid on_conflict"),
        }.to_string();
        if let Some(new_name) = params.get("new_name") {
            if mode != "rename" || !new_name.as_str().is_some_and(is_valid_skill_name) {
                return WsFrame::error_response("", "Invalid new_name");
            }
        }
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        let name = name.to_string();
        let agent = agent.to_string();
        tokio::task::spawn_blocking(move || locked(&home, || {
            crate::agent_files::flow::require_live_agent_access(&home, &ctx, &agent, AccessLevel::Owner)
                .map_err(|_| invalid("permission denied"))?;
            let shared = home.join("shared/skills");
            let local = home.join("agents").join(&agent).join("SKILLS");
            let (source, destination) = if adopt {
                (locate(&home, &shared, &name)?, &local)
            } else {
                let source = match locate(&home, &local, &name)? {
                    Some(source) => Some(source),
                    None => locate(&home, &home.join("skills"), &name)?,
                };
                (source, &shared)
            };
            let source = source.ok_or_else(|| invalid("skill not found"))?;
            let mut copy = SkillCopy::read(&home, &source)?;
            let existing = locate(&home, destination, &name)?;
            let mut owner = String::new();
            let mut adopted = String::new();
            let mut usage = 0;
            let mut can_replace = true; // Adoption already checked target Owner.
            if let Some(path) = &existing {
                let previous = SkillCopy::read(&home, path)?;
                if !adopt {
                    let (header, _) = envelope(previous.main()?)?;
                    owner = field(header, "shared_by");
                    adopted = field(header, "adopted_by");
                    usage = field(header, "usage_count").parse::<u64>().map_err(|_| invalid("invalid usage_count"))?;
                    can_replace = is_valid_agent_id(&owner) && crate::agent_files::flow::require_live_agent_access(
                        &home, &ctx, &owner, AccessLevel::Owner).is_ok();
                }
            }
            let suggested = suggested_name(&home, destination, &name, &agent)?;
            let target_name = if mode == "rename" && (existing.is_some() || params.get("new_name").is_some()) {
                params.get("new_name").and_then(Value::as_str).unwrap_or(&suggested).to_string()
            } else { name.clone() };
            let target = locate(&home, destination, &target_name)?;
            if target.is_some() && (mode != "replace" || !can_replace
                || params.get("confirm").and_then(Value::as_bool) != Some(true)) {
                if target_name != name {
                    let previous = SkillCopy::read(&home, target.as_ref().unwrap())?;
                    if !adopt {
                        owner = field(envelope(previous.main()?)?.0, "shared_by");
                        can_replace = is_valid_agent_id(&owner) && crate::agent_files::flow::require_live_agent_access(
                            &home, &ctx, &owner, AccessLevel::Owner).is_ok();
                    }
                }
                return Ok(conflict(&target_name, &owner, &suggested, can_replace));
            }
            if adopt {
                let original = copy.main()?.to_string();
                let (header, body) = envelope(&original)?;
                let count = field(header, "usage_count").parse::<u64>().map_err(|_| invalid("invalid usage_count"))?;
                let mut agents: Vec<String> = field(header, "adopted_by").split(',').map(str::trim)
                    .filter(|s| !s.is_empty()).map(str::to_string).collect();
                if !agents.iter().any(|id| id == &agent) { agents.push(agent.clone()); }
                let updated = update_frontmatter_field(&format!("---\n{header}\n---\n"), "usage_count", |_| count.saturating_add(1).to_string());
                let updated = update_frontmatter_field(&updated, "adopted_by", |_| agents.join(", "));
                let updated = format!("{updated}\n{body}");
                let mut shared_copy = SkillCopy::read(&home, &source)?;
                shared_copy.set_main(updated)?;
                copy.set_main(body.to_string())?;
                crate::approval::standing_send::lifecycle::invalidate(&home, "agent", &agent, "技能已採用或更新")
                    .map_err(|_| invalid("failed to invalidate skill approval"))?;
                copy.publish(&home, destination, &target_name, target.as_deref())?;
                if let Err(error) = shared_copy.publish(&home, &shared, &name, Some(&source)) {
                    tracing::warn!(%error, "skill adopted but shared metadata update failed");
                    return Ok(WsFrame::Response { id: String::new(), ok: false, payload: None,
                        error: Some(json!({"code": "skill_adopt_metadata_failed", "adopted": true,
                            "skill_name": target_name, "message": "Skill adopted; shared usage update failed"})) });
                }
            } else {
                if mode == "rename" { adopted.clear(); usage = 0; }
                let content = metadata("", copy.main()?, &agent, &adopted, usage);
                copy.set_main(content)?;
                copy.publish(&home, destination, &target_name, target.as_deref())?;
            }
            Ok(WsFrame::ok_response("", json!({"success": true, "skill_name": target_name,
                "format": if copy.folder { "folder" } else { "file" }})))
        })).await.unwrap_or_else(|_| WsFrame::error_response("", "skill worker failed"))
    }
}
