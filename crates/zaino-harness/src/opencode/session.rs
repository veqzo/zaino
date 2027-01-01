use super::{config, rules};
use crate::harness::SessionConfigSlot;
use crate::plan::{
    CommandFilter, CommandKind, PlannedCommand, selects_hook, selects_mcp, selects_rule,
    selects_skill,
};
use crate::{
    ConfigRoot, GenerationContext, GenerationPlan, Harness, JsonMcp, LoginBinding, LoginError,
    LoginMode, ResolvedLogin, SessionConfigError, SessionConfigFile, SessionConfigFiles,
    SessionInputs, SessionPlan, SharedPart,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use zaino_config::{ConditionContext, ExpansionMode, expand_json_value};

const AGENT: Harness = Harness::OpenCode;
pub(super) const CONFIG_SLOT: SessionConfigSlot = SessionConfigSlot {
    login: |input| match input.mode {
        LoginMode::Shared => Ok(LoginBinding::NativeHome),
        LoginMode::Private => Err(LoginError::Unsupported),
    },
    launch,
    plan,
    credential_links: |_, _| Vec::new(),
};

fn native(home: &Path, key: &str, fallback: &str) -> PathBuf {
    if ["HOME", "USERPROFILE"]
        .iter()
        .any(|k| std::env::var_os(k).as_deref() == Some(home.as_os_str()))
        && let Some(path) = std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    {
        return path;
    }
    home.join(fallback)
}

fn launch(
    input: &SessionInputs<'_>,
    login: &ResolvedLogin<'_>,
) -> Result<SessionPlan, SessionConfigError> {
    let home = login.home();
    let root = input.root;
    let data = native(home, "XDG_DATA_HOME", ".local/share");
    let state = native(home, "XDG_STATE_HOME", ".local/state");
    let mut spec = super::acp_launch_spec();
    for (key, path) in [
        ("HOME", root.join("home")),
        ("USERPROFILE", root.join("home")),
        ("XDG_CONFIG_HOME", root.join("config")),
        ("XDG_CACHE_HOME", root.join("cache")),
        ("XDG_RUNTIME_DIR", root.join("run")),
        ("OPENCODE_CONFIG_DIR", root.join("cfg")),
        ("XDG_DATA_HOME", data.clone()),
        ("XDG_STATE_HOME", state.clone()),
    ] {
        spec.env
            .insert(key.into(), std::path::absolute(path)?.display().to_string());
    }
    for key in [
        "OPENCODE_DISABLE_AUTOUPDATE",
        "OPENCODE_DISABLE_MODELS_FETCH",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
    ] {
        spec.env.insert(key.into(), "1".into());
    }
    let git = home.join(".gitconfig");
    if git.try_exists()? {
        spec.env
            .insert("GIT_CONFIG_GLOBAL".into(), git.display().to_string());
    }
    // Include future config overrides as well as CONFIG_CONTENT, PERMISSION and TEST_HOME.
    for (key, _) in std::env::vars_os() {
        if let Ok(key) = key.into_string()
            && key.to_ascii_uppercase().starts_with("OPENCODE_")
            && !spec.env.contains_key(&key)
        {
            spec.remove_env.push(key);
        }
    }
    let mut result = SessionPlan::private(
        root,
        login,
        spec,
        Value::Null,
        JsonMcp {
            mcp_path: "cfg/opencode.json",
            servers: "mcp.servers",
            http_server: |url, auth| json!({"type":"remote","url":url,"headers":{"Authorization":auth}}),
        },
    );
    result.fresh_dirs = &["cfg", "home", "config", "cache", "run"];
    result.loads_project_config = false;
    result.root = ConfigRoot::Shared {
        home: home.into(),
        side_dir: root.into(),
    };
    for name in ["login", "history", "saved approvals"] {
        result.always_loaded.push(SharedPart {
            name: name.into(),
            path: data.join("opencode/opencode.db"),
        });
    }
    result.always_loaded.push(SharedPart {
        name: "login locks".into(),
        path: state.join("opencode/locks"),
    });
    let system = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:/Windows".into()))
            .join("..")
            .join("ProgramData")
            .join("opencode")
    } else if cfg!(target_os = "macos") {
        "/Library/Application Support/opencode".into()
    } else {
        "/etc/opencode".into()
    };
    if system.try_exists()? {
        result.always_loaded.push(SharedPart {
            name: "system configuration".into(),
            path: system,
        });
    }
    for name in [
        "project AGENTS.md",
        "project Skills",
        "native HOME and SSH config",
    ] {
        result.unavailable_parts.push(SharedPart {
            name: name.into(),
            path: if name.starts_with("project") {
                PathBuf::from(".")
            } else {
                home.into()
            },
        });
    }
    if let Some(ctx) = input.generate {
        for hook in &ctx.store.structured.hooks {
            if hook.enabled && selects_hook(ctx, AGENT, hook) {
                result.unavailable_parts.push(SharedPart {
                    name: format!("hook: {}", hook.name),
                    path: PathBuf::from(&hook.store_path),
                });
            }
        }
    }
    Ok(result)
}

fn settings(
    ctx: &GenerationContext<'_>,
    allow: &mut CommandFilter<'_>,
) -> Result<Value, SessionConfigError> {
    let mut servers = Vec::new();
    let mut settings = Vec::new();
    let mut pending = Vec::new();
    for server in &ctx.store.structured.mcp_servers {
        if !server.enabled || !selects_mcp(ctx, AGENT, server) {
            continue;
        }
        if !allow(PlannedCommand {
            harness: AGENT,
            store_path: &server.store_path,
            name: &server.name,
            kind: CommandKind::McpServer,
            value: &crate::mcp::mcp_approval_template(&server.config),
        }) {
            pending.push(server.store_path.clone());
            continue;
        }
        servers.push(server);
    }
    if let Some(section) = ctx.store.structured.settings.as_ref().and_then(|s| {
        s.resolve_for_machine(ctx.machine)
            .harnesses
            .remove(AGENT.as_str())
    }) {
        for (key, value) in section {
            if !allow(PlannedCommand {
                harness: AGENT,
                store_path: "settings.toml",
                name: &key,
                kind: CommandKind::GuardedSetting,
                value: &value,
            }) {
                pending.push(format!("settings.toml opencode.{key}"));
                continue;
            }
            settings.push((key, value));
        }
    }
    if !pending.is_empty() {
        return Err(SessionConfigError::Unapproved(pending.join(", ")));
    }
    let mut out = json!({"mcp":{"servers":{}}});
    for server in servers {
        let (expanded, _) =
            crate::mcp::expand_mcp_entry(server, ctx.secrets, ExpansionMode::Substitute, AGENT)?;
        out["mcp"]["servers"][&server.name] =
            config::render_opencode_mcp(expanded).ok_or_else(|| {
                std::io::Error::other(format!(
                    "unsupported MCP transport in {}",
                    server.store_path
                ))
            })?;
    }
    for (key, value) in settings {
        if config::RESERVED_KEYS.contains(&key.as_str()) {
            return Err(std::io::Error::other(format!("reserved setting opencode.{key}")).into());
        }
        out[&key] = expand_json_value(&value, ctx.secrets, ExpansionMode::Substitute)
            .map_err(|source| crate::EntryGenerationError {
                harness: AGENT,
                store_path: "settings.toml".into(),
                entry: format!("opencode.{key}"),
                source,
            })?
            .0;
    }
    Ok(out)
}

fn plan(
    ctx: &GenerationContext<'_>,
    dir: &Path,
    allow: &mut CommandFilter<'_>,
) -> Result<SessionConfigFiles, SessionConfigError> {
    let root = dir.join("cfg");
    let cond = ConditionContext {
        harness: Some(AGENT.as_str()),
        role: ctx.role.map(|r| r.id.as_str()),
        machine: Some(ctx.machine.as_str()),
    };
    let mut config = settings(ctx, allow)?;
    let mut generation = GenerationPlan::default();
    let permissions = rules::plan_permissions(ctx, &mut generation)?;
    if let Some(error) = generation.entry_errors.into_iter().next() {
        return Err(error.into());
    }
    if let Some(p) = permissions {
        config["permissions"] = p.rules;
    }
    let ask = config["permissions"]
        .as_array()
        .is_some_and(|rules| rules.iter().any(|r| r["effect"] == "ask"));
    let mut files: Vec<_> = crate::markdown::plan_skills(
        AGENT,
        &ctx.store.markdown.skills,
        &cond,
        &root.join("skills"),
        |s| selects_skill(ctx, AGENT, s) && AGENT.supports_skill(s),
    )?
    .into_iter()
    .map(|f| SessionConfigFile {
        path: f.target_path,
        contents: f.contents,
    })
    .collect();
    let mut text = Vec::new();
    for rule in &ctx.store.markdown.rules {
        if selects_rule(ctx, AGENT, rule) {
            if !rule.is_root && rule.paths.as_ref().is_some_and(|p| !p.is_empty()) {
                return Err(std::io::Error::other(format!(
                    "unsupported scoped rule {}",
                    rule.store_path
                ))
                .into());
            }
            text.push(crate::markdown::evaluate_body(
                &rule.store_path,
                &rule.doc.body,
                &cond,
            )?);
        }
    }
    if let Some(role) = ctx.role
        && let Some(body) = &role.instructions
    {
        text.push(crate::markdown::evaluate_body(
            &role.store_path,
            body,
            &cond,
        )?);
    }
    files.push(SessionConfigFile {
        path: root.join(super::ROOT_INSTRUCTION_NAME),
        contents: text.join("\n\n").into_bytes(),
    });
    files.push(SessionConfigFile {
        path: root.join(super::CONFIG_FILE_NAME),
        contents: config.to_string().into_bytes(),
    });
    Ok(SessionConfigFiles {
        files,
        hook_scripts: None,
        applied_policies: generation.applied_policies,
        policy_rules_unenforced: ask || !generation.warnings.is_empty(),
    })
}

pub(super) fn normalize_acp_update(update: &mut Value) {
    if update["_meta"]["opencode/retry"].is_object() && update["content"].is_null() {
        update["sessionUpdate"] = json!("agent_message_chunk");
        update["content"] = json!({"type":"text", "text":"Retrying…\n"});
    }
}

fn is_limit(error: &Value) -> bool {
    error["status"] == 429
        || matches!(
            error["type"].as_str(),
            Some("provider.rate-limit" | "provider.quota")
        )
}

pub(super) fn limit_signal(code: i64, data: &Value) -> Option<crate::LimitSignal> {
    let retry = &data["_meta"]["opencode/retry"];
    (is_limit(retry)
        || is_limit(&retry["error"])
        || (code != 0 && (is_limit(data) || is_limit(&data["error"]))))
    .then(|| crate::LimitSignal {
        window: None,
        resets_at_epoch_seconds: None,
        observed_at_epoch_ms: crate::usage::unix_epoch_ms(),
    })
}
