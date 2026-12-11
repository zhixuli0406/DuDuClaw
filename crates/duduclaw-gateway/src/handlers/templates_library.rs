//! Admin template library. Resolved files never come from client-supplied paths.
use super::*;
use crate::company_templates as company;
use crate::premium_templates::{self as pt, AssembledRole, RoleKind};
use std::collections::BTreeMap;

const BUILTINS: &[(&str, &str, &str, &str)] = &[
    ("restaurant", include_str!("../../../../templates/restaurant/agent.toml"), include_str!("../../../../templates/restaurant/SOUL.md"), include_str!("../../../../templates/restaurant/CONTRACT.toml")),
    ("manufacturing", include_str!("../../../../templates/manufacturing/agent.toml"), include_str!("../../../../templates/manufacturing/SOUL.md"), include_str!("../../../../templates/manufacturing/CONTRACT.toml")),
    ("trading", include_str!("../../../../templates/trading/agent.toml"), include_str!("../../../../templates/trading/SOUL.md"), include_str!("../../../../templates/trading/CONTRACT.toml")),
    ("evaluator", include_str!("../../../../templates/evaluator/agent.toml"), include_str!("../../../../templates/evaluator/SOUL.md"), include_str!("../../../../templates/evaluator/CONTRACT.toml")),
];

struct LibraryRole {
    role: AssembledRole,
    skills: Option<BTreeMap<String, String>>,
    premium: bool,
    disabled_skills: Vec<String>,
    revision: Option<u64>,
}

fn role_from_files(id: &str, name: &str, description: &str, config: String, soul: String, contract: String) -> AssembledRole {
    AssembledRole {
        role_id: id.into(), kind: RoleKind::Worker, name: name.into(), display_name: name.into(),
        trigger: String::new(), reports_to: String::new(), summary: description.into(),
        soul_md: soul, contract_toml: contract, agent_toml: config, extras_dir: None,
    }
}

pub(super) fn bundled_skills() -> BTreeMap<String,String> {
    use duduclaw_agent::builtin_skills::{BUILTIN_SKILLS, BUILTIN_SKILL_FILES};
    let mut skills: BTreeMap<_,_> = BUILTIN_SKILLS.iter().map(|(name,body)|(name.to_string(),body.to_string())).collect();
    for (name, files) in BUILTIN_SKILL_FILES {
        if let Some((_,body)) = files.iter().find(|(path,_)|*path=="SKILL.md") {
            skills.insert(name.to_string(),body.to_string());
        }
    }
    skills
}

fn detail(id: &str, value: &LibraryRole) -> Result<Value, String> {
    let table: toml::Table = value.role.agent_toml.parse().map_err(|_| "Invalid template configuration")?;
    let field = |section: &str, key: &str| table.get(section).and_then(|v| v.get(key)).cloned();
    Ok(json!({
        "id":id, "kind":"agent", "source":if value.revision.is_some() {"company"} else {"builtin"},
        "name":value.role.display_name, "description":value.role.summary,
        "soul_md":value.role.soul_md,
        "contract_toml":value.role.contract_toml,
        "skill_contents":value.skills,
        "skills":value.skills.as_ref().map(|s|s.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
        "allowed_tools":field("capabilities","allowed_tools").unwrap_or(toml::Value::Array(vec![])),
        "denied_tools":field("capabilities","denied_tools").unwrap_or(toml::Value::Array(vec![])),
        "permissions":table.get("permissions"),
        "model":field("model","preferred").and_then(|v|v.as_str().map(str::to_owned)).unwrap_or_default(),
        "runtime":field("runtime","provider").and_then(|v|v.as_str().map(str::to_owned)).unwrap_or_default(),
        "revision":value.revision, "premium":value.premium,
    }))
}

fn read_profile_file(dir: &Path, name: &str, optional: bool) -> Result<String, String> {
    let path = dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 512 * 1024 =>
            company::read_portable_file(&path).map_err(|_| format!("{name} 無法安全讀取，已拒絕複製。")),
        _ => Err(format!("{name} 必須是可安全讀取且大小受限的一般檔案，已拒絕複製。")),
    }
}

impl MethodHandler {
    async fn library_role(&self, id: &str) -> Result<LibraryRole, String> {
        let parts: Vec<_> = id.split(':').collect();
        let result = match parts.as_slice() {
            ["builtin", slug] => {
                let (_, config, soul, contract) = BUILTINS.iter().find(|(key, ..)| key == slug).ok_or("Unknown template")?;
                let table: toml::Table = config.parse().map_err(|_| "Invalid template")?;
                let name = table.get("agent").and_then(|v|v.get("display_name")).and_then(|v|v.as_str()).unwrap_or(slug);
                let config = company::project(config)?;
                LibraryRole { role: role_from_files(id, name, &duduclaw_core::truncate_chars(soul, 180), config.clone(), soul.to_string(), contract.to_string()),
                    skills: Some(bundled_skills()), premium: false, disabled_skills: vec![], revision: None }
            }
            ["company", key] => {
                let item = company::get(&self.home_dir, key)?;
                if !item.members.is_empty() { return Err("Choose a team template".into()); }
                if item.premium && !self.premium_templates_unlocked().await { return Err("Premium templates are locked".into()); }
                LibraryRole { role: role_from_files(id, &item.name, &item.description, item.agent_toml, item.soul_md, item.contract_toml),
                    skills: Some(item.skills), premium: item.premium, disabled_skills: item.disabled_skills, revision: Some(item.revision) }
            }
            ["premium", industry, role_id] => {
                let dir = self.premium_dir_unlocked().await.map_err(|_| "Premium templates are locked")?;
                let role = self.assemble_template_role(&dir, &json!({"industry":industry}), role_id).await?;
                LibraryRole { role, skills: Some(bundled_skills()), premium: true, disabled_skills: vec![], revision: None }
            }
            _ => return Err("Unknown template".into()),
        };
        self.validate_template_policy(&result.role)?;
        Ok(result)
    }

    async fn library_team(&self, id: &str) -> Result<(String, Vec<LibraryRole>), String> {
        if let Some(key) = id.strip_prefix("company:") {
            let item = company::get(&self.home_dir,key)?;
            if item.members.is_empty() { return Err("Not a team template".into()); }
            if item.premium && !self.premium_templates_unlocked().await { return Err("Premium templates are locked".into()); }
            let mut roles = vec![];
            for member in &item.members {
                let mut role = Self::company_library_role(member.clone(),item.revision);
                role.role.reports_to = member.parent_index.map(|p|item.members[p].id.clone()).unwrap_or_default();
                self.validate_template_policy(&role.role)?;
                roles.push(role);
            }
            return Ok((item.name,roles));
        }
        let parts: Vec<_> = id.split(':').collect();
        let ["team", industry] = parts.as_slice() else { return Err("Unknown team template".into()); };
        let dir = self.premium_dir_unlocked().await.map_err(|_| "Premium templates are locked")?;
        let manifest = pt::load_team_manifest(&dir, industry)?;
        let mut roles = vec![];
        for role_id in std::iter::once(pt::FRONT_DESK_ROLE_ID).chain(manifest.workers.iter().map(|w|w.name.as_str())) {
            roles.push(self.library_role(&format!("premium:{industry}:{role_id}")).await?);
        }
        Ok((manifest.label, roles))
    }

    async fn library_catalog(&self) -> Result<Value, String> {
        let mut entries = vec![];
        // A failed policy read must not expose a catalog that cannot be used.
        crate::product_policy::load(&self.home_dir)?;
        for (key, ..) in BUILTINS {
            let id = format!("builtin:{key}");
            if let Ok(role) = self.library_role(&id).await { entries.push(detail(&id, &role)?); }
        }
        let unlocked = self.premium_templates_unlocked().await;
        for item in company::list(&self.home_dir)? {
            let policy = crate::product_policy::load(&self.home_dir)?;
            let table: toml::Table = item.agent_toml.parse().map_err(|_| "Invalid template")?;
            if crate::product_policy::validate_table(crate::product_policy::load(&self.home_dir)?, &table).is_err() { continue; }
            if item.members.iter().any(|m| m.agent_toml.parse::<toml::Table>().ok().is_none_or(|t|
                crate::product_policy::validate_table(policy, &t).is_err())) { continue; }
            entries.push(json!({"id":format!("company:{}",item.id),"kind":if item.members.is_empty() {"agent"} else {"team"},"source":"company",
                "name":item.name,"description":item.description,"locked":item.premium && !unlocked}));
        }
        if unlocked {
            if let Some(dir) = pt::find_premium_templates_dir() {
                if pt::ceo_available(&dir) {
                    let id = "premium:_:ceo";
                    if let Ok(role) = self.library_role(id).await { entries.push(detail(id,&role)?); }
                }
                for team in pt::list_team_industries(&dir) {
                    let id = format!("team:{}", team.industry);
                    if let Ok((name, roles)) = self.library_team(&id).await {
                        entries.push(json!({"id":id,"kind":"team","source":"builtin","name":name,"description":"","member_count":roles.len()}));
                        for role in roles {
                            let role_id = format!("premium:{}:{}", team.industry,role.role.role_id);
                            entries.push(detail(&role_id,&role)?);
                        }
                    }
                }
            }
        }
        Ok(json!({"templates":entries,"premium_locked":!unlocked}))
    }

    async fn library_get(&self, id: &str) -> Result<Value, String> {
        if id.split(':').next() == Some("team") || self.is_company_team(id)? {
            let company = id.strip_prefix("company:").map(|key|company::get(&self.home_dir,key)).transpose()?;
            let (name, roles) = if let Some(item) = &company {
                if item.premium && !self.premium_templates_unlocked().await { return Err("Premium templates are locked".into()); }
                let mut roles = vec![];
                for member in &item.members {
                    let role = Self::company_library_role(member.clone(),item.revision);
                    self.validate_template_policy(&role.role)?;
                    roles.push(role);
                }
                (item.name.clone(),roles)
            } else { self.library_team(id).await? };
            let members: Result<Vec<Value>,String> = roles.iter().enumerate().map(|(index,r)| {
                let mut value = detail(&r.role.role_id,r)?;
                value["parent_id"] = company.as_ref().and_then(|t|t.members[index].parent_index.map(|p|t.members[p].id.clone())).into();
                Ok(value)
            }).collect();
            return Ok(json!({"id":id,"kind":"team","source":if company.is_some() {"company"} else {"builtin"},
                "name":name,"description":company.as_ref().map(|t|t.description.as_str()).unwrap_or(""),
                "revision":company.as_ref().map(|t|t.revision),
                "soul_md":"","contract_toml":"","skill_contents":{},"skills":[],"allowed_tools":[],"denied_tools":[],"model":"","runtime":"","members":members?}));
        }
        detail(id, &self.library_role(id).await?)
    }

    async fn capture_library_employee(&self, agent: &str, name: &str, description: &str) -> Result<LibraryRole,String> {
        if !is_valid_agent_id(agent) { return Err("Invalid employee".into()); }
        let dir = self.registry.read().await.get(agent).ok_or("Employee not found")?.dir.clone();
        let meta = std::fs::symlink_metadata(&dir).map_err(|_|"Employee profile unavailable")?;
        if !meta.is_dir() || meta.file_type().is_symlink() { return Err("Invalid employee directory".into()); }
        let origin = read_profile_file(&dir,".template-origin.json",true)?;
        // Older employees have no provenance marker. They are already
        // installed, not a route for reading locked distribution assets.
        let premium = if origin.is_empty() { false } else {
            serde_json::from_str::<Value>(&origin).map_err(|_|"Invalid template origin")?
                .get("premium").and_then(Value::as_bool).ok_or("Invalid template origin")?
        };
        if premium && !self.premium_templates_unlocked().await { return Err("Premium templates are locked".into()); }
        let raw: toml::Table = read_profile_file(&dir,"agent.toml",false)?.parse().map_err(|_| "Invalid employee configuration")?;
        let bindings = duduclaw_core::preset::load_bindings_checked(&self.home_dir).map_err(|_| "Cannot read employee preset bindings")?;
        let directory_id = dir.file_name().and_then(|v|v.to_str()).ok_or("Invalid employee directory")?;
        let (mut effective, resolution) = duduclaw_core::preset::resolve_for_agent_with_bindings(&self.home_dir,directory_id,&raw,&bindings);
        if matches!(resolution,duduclaw_core::preset::PresetResolution::Unresolved{..}) {
            return Err("Employee preset could not be resolved".into());
        }
        effective.remove("preset"); // Display mirror; authority was resolved above.
        let config = company::project(&toml::to_string(&effective).map_err(|_| "Invalid effective configuration")?)?;
        let disabled = duduclaw_agent::skill_state::read_disabled(&self.home_dir,agent);
        if disabled.error().is_some() { return Err("Cannot read employee skill switches".into()); }
        let mut skills = company::capture_skills(&dir)?;
        skills.retain(|name,_|!disabled.is_disabled(name));
        Ok(LibraryRole { role: role_from_files(agent,name,description,config,
            read_profile_file(&dir,"SOUL.md",false)?,read_profile_file(&dir,"CONTRACT.toml",true)?),
            skills:Some(skills), premium, disabled_skills:disabled.names(), revision:None })
    }

    fn company_library_role(item: company::CompanyTemplate, revision: u64) -> LibraryRole {
        let mut role = role_from_files(&item.id, &item.name, &item.description, item.agent_toml, item.soul_md, item.contract_toml);
        role.name = item.id;

        LibraryRole { role, skills:Some(item.skills), premium:item.premium, disabled_skills:item.disabled_skills, revision:Some(revision) }
    }

    fn is_company_team(&self, id: &str) -> Result<bool,String> {
        match id.strip_prefix("company:") {
            Some(key) => Ok(!company::get(&self.home_dir,key)?.members.is_empty()),
            None => Ok(false),
        }
    }

    async fn library_copy(&self, params: &Value) -> Result<Value, String> {
        let name = params.get("name").and_then(Value::as_str).ok_or("Template name required")?;
        let description = params.get("description").and_then(Value::as_str).unwrap_or("");
        let source_count = ["agent","team_agent","template_id"].iter().filter(|k|params.get(**k).is_some()).count();
        if source_count != 1 { return Err("Choose one employee, team or template".into()); }
        let template_id = params.get("template_id").and_then(Value::as_str);
        let mut team_roles = None;
        if let Some(root) = params.get("team_agent").and_then(Value::as_str) {
            if !is_valid_agent_id(root) { return Err("Invalid team root".into()); }
            let registry = self.registry.read().await;
            if registry.get(root).is_none() { return Err("Team root not found".into()); }
            let mut names = vec![root.to_string()];
            let mut index = 0;
            while index < names.len() {
                let mut children = registry.list().into_iter().filter(|a| a.config.agent.reports_to == names[index])
                    .map(|a|a.config.agent.name.clone()).collect::<Vec<_>>();
                children.sort();
                for child in children {
                    if names.contains(&child) { return Err("Cyclic team hierarchy".into()); }
                    names.push(child);
                    if names.len() > 50 { return Err("Too many team members".into()); }
                }
                index += 1;
            }
            drop(registry);
            let mut roles = vec![];
            for employee in names {
                let mut role = self.capture_library_employee(&employee,&employee,"").await?;
                self.validate_template_policy(&role.role)?;
                // Preserve the employee's presentation without copying identity.
                let registry = self.registry.read().await;
                let source = registry.get(&employee).ok_or("Employee changed")?;
                role.role.display_name = if source.config.agent.display_name.trim().is_empty() { employee.clone() } else { source.config.agent.display_name.clone() };
                role.role.reports_to = source.config.agent.reports_to.clone();
                roles.push(role);
            }
            team_roles = Some(roles);
        } else if let Some(id) = template_id {
            if id.split(':').next() == Some("team") || self.is_company_team(id)? {
                team_roles = Some(self.library_team(id).await?.1);
            }
        }
        if let Some(roles) = team_roles {
            let mut members = vec![];
            let role_ids = roles.iter().map(|r|r.role.role_id.clone()).collect::<Vec<_>>();
            for (index, item) in roles.into_iter().enumerate() {
                let mut member = company::draft(&item.role.display_name,&item.role.summary,&item.role.agent_toml,
                    &item.role.soul_md,&item.role.contract_toml,item.skills.unwrap_or_default(),item.premium,item.disabled_skills)?;
                member.parent_index = if index == 0 {None} else {
                    // Company roles use stable member ids; installed employees use their ids.
                    Some(role_ids.iter().position(|id|id == &item.role.reports_to).unwrap_or(0))
                };
                members.push(member);
            }
            let draft = company::draft_team(name,description,members)?;
            return self.review_library_copy(params, draft);
        }
        let role = match (params.get("agent").and_then(Value::as_str), params.get("template_id").and_then(Value::as_str)) {
            (Some(agent), None) => {
                self.capture_library_employee(agent,name,description).await?
            }
            (None, Some(id)) => self.library_role(id).await?,
            _ => return Err("Choose one employee or template".into()),
        };
        self.validate_template_policy(&role.role)?;
        let draft = company::draft(name, description, &role.role.agent_toml,
            &role.role.soul_md, &role.role.contract_toml, role.skills.unwrap_or_default(), role.premium, role.disabled_skills)?;
        self.review_library_copy(params, draft)
    }

    fn review_library_copy(&self, params: &Value, draft: company::CompanyTemplate) -> Result<Value, String> {
        use sha2::{Digest, Sha256};
        // A newly generated id is not part of the reviewed content. Member ids
        // are deterministic, and all policy, content and hierarchy are bound.
        let mut normalized = draft.clone();
        normalized.id = "review".into();
        let bytes = serde_json::to_vec(&normalized).map_err(|_| "無法產生範本審閱摘要")?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        if params.get("preview").and_then(Value::as_bool) == Some(true) {
            let mut preview = detail("preview", &Self::company_library_role(draft.clone(), 1))?;
            if !draft.members.is_empty() {
                preview["kind"] = json!("team");
                let members = draft.members.iter().map(|member| {
                    detail(&member.id, &Self::company_library_role(member.clone(), 1))
                }).collect::<Result<Vec<_>, _>>()?;
                preview["members"] = json!(members);
            }
            return Ok(json!({"preview":preview,"review_digest":digest}));
        }
        require_review(params)?;
        if params.get("review_digest").and_then(Value::as_str) != Some(digest.as_str()) {
            return Err("來源內容已變更或尚未審閱，請重新取得全文預覽並確認。".into());
        }
        company::save_new(&self.home_dir, &draft)?;
        Ok(json!({"id":format!("company:{}",draft.id)}))
    }

    /// Exact dispatch scope table: every method requires a live Admin. The
    /// outer dispatcher performs current identity and edition resolution.
    pub(crate) async fn handle_template_library(&self, method: &str, params: Value, caller: &UserContext) -> WsFrame {
        if !caller.is_admin() { return WsFrame::error_response("", "Administrator required"); }
        let id = params.get("id").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "templates.catalog" => self.library_catalog().await,
            "templates.get" => self.library_get(id).await,
            "templates.copy" => self.library_copy(&params).await,
            "templates.save" => self.library_save(&params).await,
            "templates.apply" => self.library_apply(&params,caller).await,
            _ => Err("Unknown template method".into()),
        };
        if matches!(method,"templates.copy"|"templates.save"|"templates.apply") {
            duduclaw_security::audit::append_audit_event(&self.home_dir,
                &duduclaw_security::audit::AuditEvent::new("template_change", &caller.user_id,
                    duduclaw_security::audit::Severity::Info,
                    json!({"method":method,"template":id,"success":result.as_ref().is_ok_and(|v|v.get("success").and_then(Value::as_bool)!=Some(false)),
                        "preview":params.get("preview").and_then(Value::as_bool)==Some(true),
                        "result_id":result.as_ref().ok().and_then(|v|v.get("id")),
                        "agents":result.as_ref().ok().and_then(|v|v.get("agents"))})));
        }
        match result { Ok(v) => WsFrame::ok_response("",v), Err(e) => WsFrame::error_response("",&e) }
    }

    async fn library_save(&self, params: &Value) -> Result<Value,String> {
        require_review(params)?;
        let id = params.get("id").and_then(Value::as_str).ok_or("Template required")?;
        let key = id.strip_prefix("company:").ok_or("Built-in templates are read-only; copy first")?;
        // Check current product/license restrictions before accepting an edit.
        if self.is_company_team(id)? {
            self.library_team(id).await?;
            let edits: Vec<company::MemberEdit> = serde_json::from_value(params.get("members").cloned().ok_or("Team members required")?)
                .map_err(|_|"Invalid team member edits")?;
            company::update_team(&self.home_dir,key,
                params.get("revision").and_then(Value::as_u64).ok_or("Template revision required")?,
                params.get("name").and_then(Value::as_str).ok_or("Name required")?,
                params.get("description").and_then(Value::as_str).ok_or("Description required")?,edits)?;
            return self.library_get(id).await;
        }
        self.library_role(id).await?;
        let revision = params.get("revision").and_then(Value::as_u64).ok_or("Template revision required")?;
        let strings = |key: &str| -> Result<Vec<String>,String> {
            serde_json::from_value(params.get(key).cloned().ok_or("Missing template field")?).map_err(|_|"Invalid template field".into())
        };
        company::update(&self.home_dir,key,revision,company::TemplateEdit {
            name:params.get("name").and_then(Value::as_str).ok_or("Name required")?.into(),
            description:params.get("description").and_then(Value::as_str).ok_or("Description required")?.into(),
            skills:strings("skills")?,allowed_tools:strings("allowed_tools")?,denied_tools:strings("denied_tools")?,
        })?;
        self.library_get(id).await
    }

    async fn library_apply(&self, params: &Value, caller: &UserContext) -> Result<Value,String> {
        self.library_apply_members(params, caller, |_| std::future::ready(())).await
    }

    async fn library_apply_members<F, Fut>(&self, params: &Value, caller: &UserContext, mut after_member: F) -> Result<Value,String>
    where F: FnMut(usize) -> Fut, Fut: std::future::Future<Output = ()> {
        require_review(params)?;
        let id = params.get("id").and_then(Value::as_str).ok_or("Template required")?;
        let name = params.get("name").and_then(Value::as_str).ok_or("Employee name required")?;
        let department = params.get("department").and_then(Value::as_str).unwrap_or("").trim();
        if !department.is_empty() && !duduclaw_core::is_valid_department(department) { return Err("Invalid department".into()); }
        let users: Vec<String> = serde_json::from_value(params.get("bound_users").cloned().unwrap_or(json!([]))).map_err(|_|"Invalid users")?;
        if users.len() > 100 { return Err("Too many bound users".into()); }
        if !users.is_empty() {
            if self.resolve_edition_profile().await.is_personal() { return Err("User bindings require the company edition".into()); }
            let db = self.user_db.read().await.clone().ok_or("User system unavailable")?;
            for user in &users {
                let account = db.get_user(user)?.ok_or("User not found")?;
                if account.status != duduclaw_auth::models::UserStatus::Active { return Err("User is inactive".into()); }
            }
        }
        let is_team = id.split(':').next() == Some("team") || self.is_company_team(id)?;
        let roles = if is_team { self.library_team(id).await?.1 } else { vec![self.library_role(id).await?] };
        if let Some(revision) = roles.first().and_then(|r|r.revision) {
            if params.get("revision").and_then(Value::as_u64) != Some(revision) {
                return Err("Template changed; reload before applying".into());
            }
        }
        let bindings = duduclaw_core::preset::load_bindings_checked(&self.home_dir).map_err(|_|"Cannot read employee preset bindings")?;
        let mut names = vec![];
        for item in &roles {
            let target = if is_team { format!("{name}-{}",item.role.name) } else { name.to_string() };
            if !is_valid_agent_id(&target) || duduclaw_core::is_reserved_agent_id(&target) { return Err("Invalid or reserved employee name".into()); }
            if bindings.contains(&target) { return Err("Employee name has an existing preset binding".into()); }
            if names.contains(&target) { return Err("Duplicate team member name".into()); }
            names.push(target);
        }
        let reg = self.registry.read().await;
        for name in &names {
            if reg.list().iter().any(|a|a.config.agent.name==*name || a.dir.file_name().and_then(|v|v.to_str())==Some(name.as_str()))
                || reg.agents_dir().join(name).exists() { return Err("Employee name already exists".into()); }
        }
        drop(reg);
        // Licence seats (RM-149): the whole batch must fit before anything is
        // written, and it is admitted all-or-nothing — the seat admission
        // lock is taken once here and held until every member is published
        // (each member's create reuses it instead of taking its own), so no
        // other create, restore or import can take a seat in between. The
        // refusal carries the counted employees for the (Admin) dashboard.
        let batch_admission = match self.admit_agent_seats(names.len(), None).await {
            Ok(admission) => admission,
            Err(refusal) => {
                let mut result = seat_refusal_result(refusal);
                result["steps"] = json!(names.iter().map(|agent|
                    json!({"agent":agent,"status":"skipped","error_code":"seat_limit"})).collect::<Vec<_>>());
                return Ok(result);
            }
        };
        let premium_dir = if roles.iter().any(|r|r.premium) {
            self.premium_dir_unlocked().await.map_err(|_|"Premium templates are locked")?
        } else { self.home_dir.join("company_templates") };
        let role_targets: BTreeMap<String,String> = roles.iter().zip(&names).map(|(r,n)|(r.role.role_id.clone(),n.clone())).collect();
        // Revalidate after taking admission: an earlier creator could have
        // published between the preview check and the batch reservation.
        for target in &names {
            if self.home_dir.join("agents").join(target).symlink_metadata().is_ok() {
                return Err("Employee name already exists".into());
            }
        }
        let mut journal = crate::expert_replace_journal::ReplaceJournal::creation(&self.home_dir, id)
            .map_err(|e| e.to_string())?;
        journal.team_creation = true;
        journal.save(&self.home_dir).map_err(|e| e.to_string())?;
        let mut created = vec![];
        let mut attempted = 0;
        let outcome: Result<(), (&str, Value)> = async {
        for (index, mut item) in roles.into_iter().enumerate() {
            attempted = index;
            // Reload and validate from disk before each employee creation. A
            // concurrent narrowing or unreadable/tampered template stops the batch.
            if let Some(key) = id.strip_prefix("company:") {
                let refusal = match company::get(&self.home_dir, key) {
                    Ok(current) if Some(current.revision) == item.revision => None,
                    Ok(_) => Some("範本版本已變更，請重新審閱。".to_string()),
                    Err(error) => Some(error),
                };
                if let Some(error) = refusal {
                    return Err(("template_changed", json!(error)));
                }
            }
            // A new team has its own front desk; no accidental link back to
            // the original template's or another team's employee ids.
            {
                let mut table: toml::Table = item.role.agent_toml.parse().map_err(|_|("creation_failed", json!("Invalid template")))?;
                let agent = table.get_mut("agent").and_then(toml::Value::as_table_mut).ok_or(("creation_failed", json!("Invalid template identity")))?;
                agent.insert("reports_to".into(),toml::Value::String(if !is_team || index==0 {String::new()} else {role_targets.get(&item.role.reports_to).cloned().unwrap_or_else(||names[0].clone())}));
                agent.insert("role".into(),toml::Value::String("specialist".into()));
                agent.insert("department".into(),toml::Value::String(department.into()));
                item.role.agent_toml=toml::to_string(&table).map_err(|_|("creation_failed", json!("Invalid template")))?;
            }
            let display_name = if is_team { format!("{} · {}",params.get("display_name").and_then(Value::as_str).unwrap_or(name),item.role.display_name) }
                else {params.get("display_name").and_then(Value::as_str).unwrap_or(name).to_string()};
            let create_params = json!({"name":names[index],"display_name":display_name,"department":department});
            // Intent is persisted before the writer can publish a directory.
            // Seat admission excludes concurrent employee creation/reuse.
            journal.record_new_agent(&self.home_dir, &names[index])
                .map_err(|e| ("journal_failed", json!(e.to_string())))?;
            for path in [self.home_dir.join("skill_state").join(format!("{}.json", names[index])),
                self.home_dir.join("evals").join(&names[index])] {
                if !path.exists() {
                    journal.record_new_path(&self.home_dir, &path)
                        .map_err(|e| ("journal_failed", json!(e.to_string())))?;
                }
            }
            let response = self.create_template_with_skills(&create_params,caller,&premium_dir,&item.role.role_id,&item.role,item.skills.as_ref(),item.premium,item.premium && item.revision.is_none(), &item.disabled_skills, Some(&batch_admission)).await;
            if !matches!(response,WsFrame::Response{ok:true,..}) {
                let error = match response { WsFrame::Response { error, .. } => error, _ => None };
                return Err(("creation_failed", error.unwrap_or(json!("Employee creation failed"))));
            }
            created.push(names[index].clone());
            for user in &users {
                journal.record_binding(&self.home_dir, user, &names[index])
                    .map_err(|e| ("journal_failed", json!(e.to_string())))?;
                let response = self.bind_user_agent_under(json!({"user_id":user,"agent_name":names[index],"access_level":"operator"}),caller,&batch_admission).await;
                if !matches!(response,WsFrame::Response{ok:true,..}) {
                    return Err(("binding_failed", json!("Employee user binding failed")));
                }
            }
            after_member(index).await;
        }
        batch_admission.recount(self.effective_agent_cap().await)
            .map_err(|error| ("seat_limit", json!(error)))?;
        Ok(())
        }.await;
        if let Err((warning, error)) = outcome {
            return Ok(self.rollback_team_creation(&journal, &names, &created, attempted,
                warning, error, caller, &batch_admission).await);
        }
        if let Err(error) = journal.finish_creation(&self.home_dir) {
            return Ok(self.rollback_team_creation(&journal, &names, &created, attempted,
                "journal_failed", json!(error.to_string()), caller, &batch_admission).await);
        }
        Ok(json!({"success":true,"agents":created,"steps":names.iter().map(|agent|
            json!({"agent":agent,"status":"created","error_code":null})).collect::<Vec<_>>()}))
    }
    /// Called before this handler is published to request/background workers.
    pub(super) async fn recover_team_creations(&self) {
        for journal in crate::expert_replace_journal::list(&self.home_dir) {
            if journal.creation_finished { journal.remove(&self.home_dir); continue; }
            if !journal.team_creation || duduclaw_core::platform::process_alive(journal.pid) { continue; }
            let Ok(admission) = self.acquire_seat_admission().await else { continue; };
            if !journal.path(&self.home_dir).is_file() { continue; }
            let names = journal.written_agents.clone();
            let result = self.rollback_team_creation(&journal, &names, &names, names.len(),
                "creation_interrupted", json!("Team creation interrupted"),
                &UserContext::admin_fallback(), &admission).await;
            tracing::warn!(steps = %result["steps"], "interrupted team creation recovered");
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn rollback_team_creation(&self, journal: &crate::expert_replace_journal::ReplaceJournal,
        names: &[String], created: &[String], attempted: usize, warning: &str, error: Value,
        caller: &UserContext, admission: &duduclaw_core::agent_seats::SeatAdmission) -> Value {
        let mut pending = std::collections::BTreeSet::new();
        // Run the normal employee lifecycle in reverse publication order.
        // A writer can fail after publishing but before returning success, so
        // use the journal's ids rather than only its successful responses.
        for agent in journal.written_agents.iter().rev() {
            if self.home_dir.join("agents").join(agent).symlink_metadata().is_ok() {
                let frame = self.remove_agent_under_with_fence(json!({"agent_id":agent}), admission, true).await;
                if !matches!(frame, WsFrame::Response { ok:true, .. }) {
                    pending.insert(agent.clone());
                    let _ = duduclaw_core::employee_incarnation::mark_cleanup_pending(&self.home_dir, agent);
                }
            }
        }
        let undo = if pending.is_empty() {
            crate::expert_replace_journal::undo_creation(&self.home_dir, journal, admission)
        } else {
            // Keep directories available to the lifecycle retry. Deleted status
            // already releases their seats; failed lifecycle cleanup must not
            // lose the files its retry needs.
            crate::expert_replace_journal::UndoOutcome::default()
        };
        if !undo.failures.is_empty() {
            pending.extend(journal.written_agents.iter().cloned());
        }
        // Preserve the journal and fence when a lifecycle cleanup is pending,
        // even if moving the directory aside successfully released its seat.
        for agent in journal.written_agents.iter().filter(|_| !pending.is_empty()) {
            if let Err(e) = duduclaw_core::employee_incarnation::mark_cleanup_pending(&self.home_dir, agent) {
                tracing::warn!(%agent, %e, "team rollback cleanup fence failed");
            }
        }
        if pending.is_empty() && journal.finish_creation(&self.home_dir).is_err() {
            pending.extend(journal.written_agents.iter().cloned());
        }
        let _ = self.registry.write().await.scan().await;
        let steps: Vec<Value> = names.iter().enumerate().map(|(index, agent)| {
            let status = if pending.contains(agent) { "cleanup_pending" }
                else if created.contains(agent) { "rolled_back" }
                else if index == attempted { "failed" } else { "skipped" };
            json!({"agent":agent,"status":status,"error_code":match status {
                "cleanup_pending" => Some("cleanup_failed"), "failed" => Some(warning), _ => None,
            }})
        }).collect();
        duduclaw_security::audit::append_audit_event(&self.home_dir,
            &duduclaw_security::audit::AuditEvent::new("team_apply_rollback", &caller.user_id,
                duduclaw_security::audit::Severity::Warning,
                json!({"steps":steps,"cleanup_errors":undo.failures,"backup":journal.backup})));
        json!({"success":false,"agents":[],"warning":warning,"error":error,"steps":steps})
    }

}

/// `templates.apply` result for a seat refusal (RM-149): the batch shape the
/// dashboard already handles (`success: false`, `warning`, string `error`)
/// plus the structured refusal under `seat_limit`.
fn seat_refusal_result(refusal: Value) -> Value {
    json!({
        "success": false,
        "agents": [],
        "warning": "seat_limit",
        "error": refusal.get("message").cloned().unwrap_or(Value::Null),
        "seat_limit": refusal,
    })
}

fn require_review(params: &Value) -> Result<(), String> {
    if params.get("reviewed").and_then(Value::as_bool) != Some(true) {
        return Err("請先審閱完整 SOUL.md、CONTRACT.toml 與所有技能內容，確認無秘密或個資後勾選確認（reviewed: true）。".into());
    }
    Ok(())
}

#[cfg(test)]
mod revision_tests {
    use super::*;

    #[tokio::test]
    async fn templates_library_concurrent_update_between_members_stops_apply() {
        let home = tempfile::tempdir().unwrap();
        let config = include_str!("../../../../templates/evaluator/agent.toml");
        let member = company::draft("Member", "", config, "Helpful", "", BTreeMap::new(), false, vec![]).unwrap();
        let team = company::create_team(home.path(), "Team", "", vec![member.clone(), member]).unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        let params = json!({"id":format!("company:{}", team.id),"revision":1,"name":"concurrent","reviewed":true});
        let result = handler.library_apply_members(&params, &UserContext::admin_fallback(), |_| {
            let path = home.path().to_path_buf();
            let team = team.clone();
            async move {
                // Run an actual concurrent update at the boundary after the
                // first registry-visible commit, before the second member.
                tokio::task::spawn_blocking(move || {
                    let edits = team.members.iter().map(|m| company::MemberEdit {
                        id: m.id.clone(), edit: company::TemplateEdit {
                            name: m.name.clone(), description: m.description.clone(), skills: vec![],
                            allowed_tools: vec!["Read".into()], denied_tools: vec!["Bash".into()],
                        },
                    }).collect();
                    company::update_team(&path, &team.id, 1, "Narrowed", "", edits).unwrap();
                }).await.unwrap();
            }
        }).await.unwrap();
        assert_eq!(result["success"], false);
        assert_eq!(result["warning"], "template_changed");
        assert_eq!(result["agents"], json!([]));
        assert_eq!(result["steps"][0]["status"], "rolled_back");
        assert_eq!(company::get(home.path(), &team.id).unwrap().revision, 2);
        assert!(handler.registry.read().await.get("concurrent-member-0").is_none());
        assert!(!home.path().join("agents/concurrent-member-1").exists());
    }

    /// RM-149 round 2 (H1): a team is admitted all-or-nothing. The seat
    /// admission is taken once for the whole batch and held until the last
    /// member is published, so no other admission (dashboard create,
    /// restore, MCP `create_agent`, pack import — any process) gets in
    /// between members; a team that does not fit writes nothing.
    #[tokio::test]
    async fn templates_apply_admits_the_whole_team_under_one_held_admission() {
        use duduclaw_core::agent_seats::{SeatAdmission, SEAT_LIMIT_ERROR_CODE};
        let home = tempfile::tempdir().unwrap();
        let config = include_str!("../../../../templates/evaluator/agent.toml");
        let member = company::draft("Member", "", config, "Helpful", "", BTreeMap::new(), false, vec![]).unwrap();
        let team = company::create_team(home.path(), "Team", "", vec![member.clone(), member]).unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_agent_cap_fixture(Some(3)).await;
        // One seat in use: the team of two fills the cap exactly.
        assert!(matches!(handler.handle_agents_create(json!({"name":"solo"})).await, WsFrame::Response { ok: true, .. }));

        let params = json!({"id":format!("company:{}", team.id),"revision":1,"name":"batch","reviewed":true});
        let path = home.path().to_path_buf();
        let result = handler.library_apply_members(&params, &UserContext::admin_fallback(), |_| {
            let path = path.clone();
            async move {
                let other = tokio::task::spawn_blocking(move || {
                    SeatAdmission::acquire_within(&path, std::time::Duration::from_millis(200)).map(|_| ())
                }).await.unwrap();
                assert_eq!(other.unwrap_err().kind(), std::io::ErrorKind::TimedOut, "admission must be held between members");
            }
        }).await.unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(result["agents"], json!(["batch-member-0", "batch-member-1"]));

        // Full now: a later create is refused.
        match handler.handle_agents_create(json!({"name":"late"})).await {
            WsFrame::Response { ok: false, error: Some(e), .. } => assert_eq!(e["code"], SEAT_LIMIT_ERROR_CODE),
            other => panic!("expected a seat refusal, got {other:?}"),
        }
        // A team that does not fit is refused as a whole.
        let params = json!({"id":format!("company:{}", team.id),"revision":1,"name":"over","reviewed":true});
        let result = handler.library_apply(&params, &UserContext::admin_fallback()).await.unwrap();
        assert_eq!(result["warning"], "seat_limit", "{result}");
        assert_eq!(result["agents"], json!([]));
        assert!(!home.path().join("agents/over-member-0").exists());
        assert!(!home.path().join("agents/over-member-1").exists());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn failed_batch(break_cleanup: bool) -> (tempfile::TempDir, Value) {
        let home = tempfile::tempdir().unwrap();
        let config = include_str!("../../../../templates/evaluator/agent.toml");
        let member = company::draft("Member", "", config, "Helpful", "", BTreeMap::new(), false, vec![]).unwrap();
        let team = company::create_team(home.path(), "Team", "", vec![member.clone(), member.clone(), member]).unwrap();
        // A pre-existing employee is never one of the journal's owned ids.
        let existing = home.path().join("agents/existing");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("agent.toml"), config.replace("evaluator", "existing")).unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        let params = json!({"id":format!("company:{}", team.id),"revision":1,"name":"batch","reviewed":true});
        let result = handler.library_apply_members(&params, &UserContext::admin_fallback(), |_| {
            let path = home.path().to_path_buf();
            let team = team.clone();
            async move {
                let edits = team.members.iter().map(|m| company::MemberEdit {
                    id: m.id.clone(), edit: company::TemplateEdit {
                        name: m.name.clone(), description: m.description.clone(), skills: vec![],
                        allowed_tools: vec!["Read".into()], denied_tools: vec!["Bash".into()],
                    },
                }).collect();
                company::update_team(&path, &team.id, 1, "Changed", "", edits).unwrap();
                if break_cleanup {
                    // Make the normal soft-delete write fail after creation;
                    // its durable cleanup fence must survive the error.
                    let target = path.join("agents/batch-member-0/agent.toml");
                    std::fs::remove_file(&target).unwrap();
                    std::fs::create_dir(&target).unwrap();
                }
            }
        }).await.unwrap();
        assert!(existing.join("agent.toml").is_file());
        (home, result)
    }

    #[tokio::test]
    async fn mid_batch_failure_rolls_back() {
        let (home, result) = failed_batch(false).await;
        assert_eq!(result["success"], false);
        assert_eq!(result["agents"], json!([]));
        assert!(!home.path().join("agents/batch-member-0").exists());
        assert!(!home.path().join("agents/batch-member-1").exists());
        assert!(duduclaw_core::agent_seats::seat_holders(home.path()).unwrap().iter()
            .all(|seat| seat.id != "batch-member-0"));
        assert!(crate::expert_replace_journal::list(home.path()).is_empty());

    }

    #[tokio::test]
    async fn rollback_failure_marks_cleanup_pending() {
        let (home, result) = failed_batch(true).await;
        assert_eq!(result["steps"][0]["status"], "cleanup_pending");
        assert!(duduclaw_core::employee_incarnation::cleanup_pending(home.path(), "batch-member-0").unwrap());
        assert_eq!(crate::expert_replace_journal::list(home.path()).len(), 1);
    }

    #[tokio::test]
    async fn steps_reported() {
        let (_, result) = failed_batch(false).await;
        assert_eq!(result["steps"], json!([
            {"agent":"batch-member-0","status":"rolled_back","error_code":null},
            {"agent":"batch-member-1","status":"failed","error_code":"template_changed"},
            {"agent":"batch-member-2","status":"skipped","error_code":null}
        ]));
    }

    #[tokio::test]
    async fn interrupted_creation_recovered_on_boot() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        let config = include_str!("../../../../templates/evaluator/agent.toml");
        let member = company::draft("Member", "", config, "Helpful", "", BTreeMap::new(), false, vec![]).unwrap();
        company::save_new(home.path(), &member).unwrap();
        let role = member;
        let params = json!({"id":format!("company:{}", role.id),"name":"interrupted","reviewed":true,"revision":1});
        assert_eq!(handler.library_apply(&params, &UserContext::admin_fallback()).await.unwrap()["success"], true);
        let mut journal = crate::expert_replace_journal::ReplaceJournal::creation(home.path(), "fixture").unwrap();
        // Reconstruct the persisted intent at the crash boundary.
        journal.team_creation = true;
        journal.pid = 0;
        journal.note_agent(home.path(), "interrupted");
        journal.save(home.path()).unwrap();
        drop(handler);
        let recovered = MethodHandler::new(home.path().into()).await;
        assert!(recovered.registry.read().await.get("interrupted").is_none());
        assert!(!home.path().join("agents/interrupted").exists());
        assert!(crate::expert_replace_journal::list(home.path()).is_empty());
    }
}
