//! Codex shared-login Session planning (ADR 0003 exception, #342, #408, #411).

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use zaino_config::{ConditionContext, ExpansionMode};

use crate::harness::SessionConfigSlot;
use crate::mcp::{ExpandedMcp, mcp_approval_template};
use crate::plan::{
    CommandFilter, CommandKind, PlannedCommand, selects_hook, selects_mcp, selects_skill,
};
use crate::usage::{LimitSignal, unix_epoch_ms};
use crate::{
    AcpMcp, AcpMcpServer, ConfigRoot, GenerationContext, Harness, LoginBinding, LoginError,
    LoginMode, McpInjection, ResolvedLogin, SessionConfigError, SessionConfigFiles, SessionInputs,
    SessionPlan, SharedPart,
};

use super::{
    CONFIG_FILE_NAME, HOOKS_FILE_NAME, ROOT_INSTRUCTION_NAME, ROOT_OVERRIDE_NAME, acp_launch_spec,
};

const ORCHESTRATION_DEFAULT_NAME: &str = "orchestration";
const ORCHESTRATION_FALLBACK_PREFIX: &str = "zaino_orchestration";
const DISPLAY_DEFAULT_NAME: &str = "display";
const DISPLAY_FALLBACK_PREFIX: &str = "zaino_display";
const AUTH_LOGIN_MESSAGE: &str = "Codex login required. Sign in with `codex login`.";
/// Matches `MAX_SCAN_DEPTH` in `openai/codex` (`rust-v0.180.0`, `codex-rs/ext/skills/src/loader/mod.rs`).
const MAX_SKILL_SCAN_DEPTH: usize = 6;
/// Matches `MAX_SKILLS_DIRS_PER_ROOT` in `openai/codex` (`rust-v0.180.0`).
const MAX_SKILL_DIRS_PER_ROOT: usize = 2000;

pub(super) const CONFIG_SLOT: SessionConfigSlot = SessionConfigSlot {
    login: |input| match input.mode {
        LoginMode::Shared => Ok(LoginBinding::NativeHome),
        LoginMode::Private => Err(LoginError::Unsupported),
    },
    launch: launch_session,
    plan: plan_session,
    credential_links: |_, _| Vec::new(),
};

pub(super) fn limit_signal(code: i64, _data: &Value) -> Option<LimitSignal> {
    (code == -32003).then(|| LimitSignal {
        window: None,
        resets_at_epoch_seconds: None,
        observed_at_epoch_ms: unix_epoch_ms(),
    })
}

pub(super) fn auth_error_message(code: i64, message: &str) -> Option<&'static str> {
    (code == -32000 && message.to_ascii_lowercase().contains("authentication"))
        .then_some(AUTH_LOGIN_MESSAGE)
}

fn launch_session(
    input: &SessionInputs<'_>,
    login: &ResolvedLogin<'_>,
) -> Result<SessionPlan, SessionConfigError> {
    let home = login.home();
    let codex_home = super::root_dir(home);
    let config_mcp_names = read_config_mcp_names(&codex_home)?;
    let selected_skills = selected_skill_names(input.generate);
    let disabled_skills = collect_disabled_skill_paths(home, &codex_home, &selected_skills);

    let mut codex_config = Map::new();
    codex_config.insert("history".to_owned(), json!({ "persistence": "none" }));

    if !disabled_skills.is_empty() {
        let entries: Vec<Value> = disabled_skills
            .into_iter()
            .map(|path| json!({ "path": path, "enabled": false }))
            .collect();
        codex_config.insert("skills".to_owned(), json!({ "config": entries }));
    }

    if !config_mcp_names.is_empty() {
        let disabled: Map<String, Value> = config_mcp_names
            .iter()
            .map(|name| (name.clone(), json!({ "enabled": false })))
            .collect();
        codex_config.insert("mcp_servers".to_owned(), Value::Object(disabled));
    }

    let codex_config_json = serde_json::to_string(&Value::Object(codex_config))
        .map_err(|err| std::io::Error::new(ErrorKind::InvalidData, err))?;

    let mut launch = acp_launch_spec();
    launch.env.insert(
        "CODEX_PATH".to_owned(),
        super::ADAPTER.native_program.to_owned(),
    );
    launch
        .env
        .insert("CODEX_HOME".to_owned(), codex_home.display().to_string());
    launch.env.insert("NO_BROWSER".to_owned(), "1".to_owned());
    launch
        .env
        .insert("CODEX_CONFIG".to_owned(), codex_config_json);
    // Prevent silent fallback to API-key billing in subscription Sessions.
    launch.remove_env.push("OPENAI_API_KEY".to_owned());
    launch.remove_env.push("CODEX_API_KEY".to_owned());

    let mut used_names = config_mcp_names;
    let orchestration_name = pick_unique_name(
        ORCHESTRATION_DEFAULT_NAME,
        ORCHESTRATION_FALLBACK_PREFIX,
        &mut used_names,
    );
    let display_name = pick_unique_name(
        DISPLAY_DEFAULT_NAME,
        DISPLAY_FALLBACK_PREFIX,
        &mut used_names,
    );
    let servers = build_acp_mcp_servers(input.generate, input.allow, &mut used_names)?;
    let system_prompt = resolve_system_prompt(input.generate)?;
    let always_loaded = collect_always_loaded(&codex_home);
    let unavailable_parts = collect_unavailable_role_parts(input.generate);

    Ok(SessionPlan {
        fresh_dirs: &[],
        loads_project_config: true,
        root: ConfigRoot::Shared {
            home: codex_home,
            side_dir: input.root.to_path_buf(),
        },
        login: login.binding().clone(),
        mcp: McpInjection::AcpSession(AcpMcp {
            orchestration_name,
            display_name,
            servers,
        }),
        launch,
        metadata: Value::Null,
        system_prompt,
        native_program_env: Some("CODEX_PATH"),
        always_loaded,
        unavailable_parts,
        files: Vec::new(),
        hook_scripts: None,
        applied_policies: Vec::new(),
        policy_rules_unenforced: false,
    })
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "matches SessionConfigSlot::plan function pointer signature"
)]
fn plan_session(
    ctx: &GenerationContext<'_>,
    _root: &Path,
    _allow: &mut CommandFilter<'_>,
) -> Result<SessionConfigFiles, SessionConfigError> {
    // Role policies cannot be isolated to one Session in shared `rules/*.rules`.
    let policy_rules_unenforced = ctx
        .role
        .and_then(|role| role.policy.as_deref())
        .is_some_and(|policy_id| {
            ctx.store
                .structured
                .resolve_policy(policy_id)
                .is_none_or(|policy| {
                    !policy.allow.is_empty() || !policy.ask.is_empty() || !policy.deny.is_empty()
                })
        });

    Ok(SessionConfigFiles {
        files: Vec::new(),
        hook_scripts: None,
        applied_policies: Vec::new(),
        policy_rules_unenforced,
    })
}

fn read_config_mcp_names(codex_home: &Path) -> Result<BTreeSet<String>, SessionConfigError> {
    let path = codex_home.join(CONFIG_FILE_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => {
            return Err(SessionConfigError::Path(std::io::Error::new(
                err.kind(),
                format!("failed to read `{}`: {err}", path.display()),
            )));
        }
    };
    let doc = super::config::parse_toml_object(&bytes).map_err(|err| {
        SessionConfigError::Path(std::io::Error::new(
            ErrorKind::InvalidData,
            format!("failed to parse `{}`: {err}", path.display()),
        ))
    })?;
    Ok(doc
        .get("mcp_servers")
        .and_then(Value::as_object)
        .map_or_default(|servers| servers.keys().cloned().collect()))
}

fn selected_skill_names(generate: Option<&GenerationContext<'_>>) -> BTreeSet<String> {
    let Some(ctx) = generate else {
        return BTreeSet::new();
    };
    ctx.store
        .markdown
        .skills
        .iter()
        .filter(|skill| {
            selects_skill(ctx, Harness::Codex, skill) && Harness::Codex.supports_skill(skill)
        })
        .map(|skill| skill.native_name().to_owned())
        .collect()
}

fn collect_disabled_skill_paths(
    home: &Path,
    codex_home: &Path,
    selected: &BTreeSet<String>,
) -> Vec<String> {
    let mut disabled = BTreeSet::new();
    // Zaino never writes to `~/.agents/skills`, so every Skill discovered there is foreign.
    let mut visited_home = BTreeSet::new();
    let mut dirs_home = 0_usize;
    walk_skill_dir(
        &home.join(".agents").join("skills"),
        0,
        false,
        selected,
        &mut dirs_home,
        &mut visited_home,
        &mut disabled,
    );
    let mut visited_codex = BTreeSet::new();
    let mut dirs_codex = 0_usize;
    walk_skill_dir(
        &codex_home.join("skills"),
        0,
        true,
        selected,
        &mut dirs_codex,
        &mut visited_codex,
        &mut disabled,
    );
    disabled.into_iter().collect()
}

/// Walks a Codex skill root following `openai/codex` `rust-v0.180.0` discovery rules:
/// depth up to `MAX_SKILL_SCAN_DEPTH`, directory symlinks followed with cycle guards,
/// and hidden directories (including bundled `.system`) skipped.
fn walk_skill_dir(
    dir: &Path,
    depth: usize,
    is_codex_root: bool,
    selected: &BTreeSet<String>,
    dirs_seen: &mut usize,
    visited_canon: &mut BTreeSet<PathBuf>,
    disabled: &mut BTreeSet<String>,
) {
    if depth > MAX_SKILL_SCAN_DEPTH || *dirs_seen >= MAX_SKILL_DIRS_PER_ROOT {
        return;
    }
    let Ok(canon) = std::fs::canonicalize(dir) else {
        return;
    };
    if !visited_canon.insert(canon) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    *dirs_seen += 1;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            let next_depth = depth + 1;
            let skill_md = path.join("SKILL.md");
            let exempt = is_codex_root && next_depth == 1 && selected.contains(&file_name);
            if !exempt && skill_md.is_file() {
                disabled.insert(skill_md.display().to_string());
            }
            walk_skill_dir(
                &path,
                next_depth,
                is_codex_root,
                selected,
                dirs_seen,
                visited_canon,
                disabled,
            );
        }
    }
}

fn pick_unique_name(preferred: &str, fallback_prefix: &str, used: &mut BTreeSet<String>) -> String {
    if used.insert(preferred.to_owned()) {
        return preferred.to_owned();
    }
    if used.insert(fallback_prefix.to_owned()) {
        return fallback_prefix.to_owned();
    }
    let mut index = 2_usize;
    loop {
        let candidate = format!("{fallback_prefix}_{index}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        index += 1;
    }
}

fn build_acp_mcp_servers(
    generate: Option<&GenerationContext<'_>>,
    allow: &dyn Fn(PlannedCommand<'_>) -> bool,
    used_names: &mut BTreeSet<String>,
) -> Result<Vec<AcpMcpServer>, SessionConfigError> {
    let Some(ctx) = generate else {
        return Ok(Vec::new());
    };
    let mut approved = Vec::new();
    let mut pending = BTreeSet::new();

    for server in &ctx.store.structured.mcp_servers {
        if !server.enabled || !selects_mcp(ctx, Harness::Codex, server) {
            continue;
        }
        if !super::supports_mcp(&server.config) {
            return Err(SessionConfigError::Path(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "Codex Session does not support transport for MCP server `{}` ({})",
                    server.name, server.store_path
                ),
            )));
        }
        let template = mcp_approval_template(&server.config);
        let command = PlannedCommand {
            harness: Harness::Codex,
            store_path: &server.store_path,
            name: &server.name,
            kind: CommandKind::McpServer,
            value: &template,
        };
        if !allow(command) {
            pending.insert(crate::visible_approval_spaces(
                &server.store_path.escape_debug().to_string(),
            ));
            continue;
        }
        approved.push(server);
    }

    if !pending.is_empty() {
        return Err(SessionConfigError::Unapproved(
            pending.into_iter().collect::<Vec<_>>().join(", "),
        ));
    }

    let mut out = Vec::with_capacity(approved.len());
    for server in approved {
        let (expanded, _) = crate::mcp::expand_mcp_entry(
            server,
            ctx.secrets,
            ExpansionMode::Substitute,
            Harness::Codex,
        )?;
        let fallback = format!("zaino_{}", server.name);
        let name = pick_unique_name(&server.name, &fallback, used_names);
        let payload = match expanded {
            ExpandedMcp::Http { url, headers } => {
                let header_list: Vec<Value> = headers
                    .into_iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "type": "http",
                    "name": name,
                    "url": url,
                    "headers": header_list,
                })
            }
            ExpandedMcp::Stdio { command, args, env } => {
                let env_list: Vec<Value> = env
                    .into_iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "name": name,
                    "command": command,
                    "args": args,
                    "env": env_list,
                })
            }
            ExpandedMcp::Sse { .. } => {
                return Err(SessionConfigError::Path(std::io::Error::new(
                    ErrorKind::InvalidInput,
                    format!(
                        "Codex Session does not support SSE MCP server `{}` ({})",
                        server.name, server.store_path
                    ),
                )));
            }
        };
        out.push(AcpMcpServer { name, payload });
    }

    Ok(out)
}

fn resolve_system_prompt(
    generate: Option<&GenerationContext<'_>>,
) -> Result<Option<String>, SessionConfigError> {
    let Some(ctx) = generate else {
        return Ok(None);
    };
    let Some(role) = ctx.role else {
        return Ok(None);
    };
    let Some(instructions) = role.instructions.as_deref() else {
        return Ok(None);
    };
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Codex.as_str()),
        role: Some(&role.id),
        machine: Some(ctx.machine.as_str()),
    };
    let evaluated = crate::markdown::evaluate_body(&role.store_path, instructions, &cond_ctx)?;
    let trimmed = evaluated.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

fn collect_unavailable_role_parts(generate: Option<&GenerationContext<'_>>) -> Vec<SharedPart> {
    let Some(ctx) = generate else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for skill in &ctx.store.markdown.skills {
        if selects_skill(ctx, Harness::Codex, skill)
            && Harness::Codex.supports_skill(skill)
            && !super::is_shared_routing(ctx, &skill.doc.routing)
        {
            parts.push(SharedPart {
                name: format!("skill: {}", skill.native_name()),
                path: PathBuf::from(&skill.store_path),
            });
        }
    }
    for hook in &ctx.store.structured.hooks {
        if hook.enabled
            && selects_hook(ctx, Harness::Codex, hook)
            && !super::is_shared_routing(ctx, &hook.routing)
        {
            parts.push(SharedPart {
                name: format!("hook: {}", hook.name),
                path: PathBuf::from(&hook.store_path),
            });
        }
    }
    parts
}

fn collect_always_loaded(codex_home: &Path) -> Vec<SharedPart> {
    let mut parts = Vec::new();
    let override_path = codex_home.join(ROOT_OVERRIDE_NAME);
    let agents_path = codex_home.join(ROOT_INSTRUCTION_NAME);
    if override_path.is_file() {
        parts.push(SharedPart {
            name: ROOT_OVERRIDE_NAME.to_owned(),
            path: override_path,
        });
    } else if agents_path.is_file() {
        parts.push(SharedPart {
            name: ROOT_INSTRUCTION_NAME.to_owned(),
            path: agents_path,
        });
    }

    let rules_dir = codex_home.join("rules");
    if let Ok(entries) = std::fs::read_dir(&rules_dir) {
        let mut rule_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "rules"))
            .collect();
        rule_paths.sort();
        for path in rule_paths {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                parts.push(SharedPart {
                    name: format!("rules/{name}"),
                    path,
                });
            }
        }
    }

    let hooks_path = codex_home.join(HOOKS_FILE_NAME);
    if hooks_path.is_file() {
        parts.push(SharedPart {
            name: HOOKS_FILE_NAME.to_owned(),
            path: hooks_path,
        });
    }

    let config_path = codex_home.join(CONFIG_FILE_NAME);
    if config_path.is_file() {
        parts.push(SharedPart {
            name: CONFIG_FILE_NAME.to_owned(),
            path: config_path,
        });
    }
    parts
}
