//! Private Claude Code configuration and ACP launch overrides (ADR 0003).

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::json;
use zaino_config::{ConditionContext, ExpansionMode};

use crate::harness::SessionConfigSlot;
use crate::plan::{CommandFilter, CommandKind};
use crate::{
    GenerationContext, GenerationPlan, Harness, SessionConfigError, SessionConfigFile,
    SessionConfigFiles, SessionPlan,
};

use super::{ClaudePaths, ENV_NATIVE_CONFIG_DIR, ROOT_INSTRUCTION_NAME, acp_launch_spec};

pub(super) const LOGIN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const SESSION_SETTINGS: &str = "session-settings.json";

pub(super) const CONFIG_SLOT: SessionConfigSlot = SessionConfigSlot {
    default_login_mode: crate::LoginMode::Private,
    login: |input| match input.mode {
        crate::LoginMode::Private => Ok(crate::LoginBinding::SecretEnv(LOGIN_VAR)),
        crate::LoginMode::Shared => Err(crate::LoginError::Unsupported),
    },
    launch: |input, login| Ok(launch_session(input.root, login)),
    plan: plan_session,
    credential_links: |_, _| Vec::new(),
};

fn plan_session(
    ctx: &GenerationContext<'_>,
    root: &Path,
    allow: &mut CommandFilter<'_>,
) -> Result<SessionConfigFiles, SessionConfigError> {
    let paths = ClaudePaths::from_override(root);
    let ctx = GenerationContext {
        native_paths: &paths,
        ..*ctx
    };
    let mut plan = GenerationPlan::default();
    let mut pending = BTreeSet::new();
    super::plan::plan_config(
        &ctx,
        &mut plan,
        &mut |command| {
            let entry = match command.kind {
                CommandKind::GuardedSetting => {
                    // A quoted TOML key can hold line breaks and backticks. Keep it on one
                    // line inside its own backticks.
                    let name =
                        crate::visible_approval_spaces(&command.name.escape_debug().to_string());
                    format!("{} (`{}`)", command.store_path, name.replace('`', "\\`"))
                }
                CommandKind::McpServer | CommandKind::Hook { .. } => {
                    crate::visible_approval_spaces(&command.store_path.escape_debug().to_string())
                }
            };
            let approved = allow(command);
            if !approved {
                pending.insert(entry);
            }
            approved
        },
        ExpansionMode::Substitute,
        Some("standard-dev"),
    )?;
    // Generate skips unapproved entries. A Session must not start without a selected Guard.
    if !pending.is_empty() {
        return Err(SessionConfigError::Unapproved(
            pending.into_iter().collect::<Vec<_>>().join(", "),
        ));
    }
    if let Some(error) = plan.entry_errors.into_iter().next() {
        return Err(SessionConfigError::Entry(error));
    }

    let memory_path = root.join(ROOT_INSTRUCTION_NAME);
    let mut files: Vec<_> = plan
        .files
        .into_iter()
        .map(|file| (file.target_path, file.contents))
        .collect();
    if let Some(role) = ctx.role
        && let Some(instructions) = &role.instructions
    {
        let instructions = crate::markdown::evaluate_body(
            &role.store_path,
            instructions,
            &ConditionContext {
                harness: Some(Harness::Claude.as_str()),
                role: Some(&role.id),
                machine: Some(ctx.machine.as_str()),
            },
        )?;
        if let Some((_, contents)) = files.iter_mut().find(|(path, _)| path == &memory_path) {
            contents.extend_from_slice(b"\n\n");
            contents.extend_from_slice(instructions.as_bytes());
        } else {
            files.push((memory_path, instructions.into_bytes()));
        }
    }
    let excludes = ClaudePaths::from_home(ctx.home_dir).root_dir.join("**");
    let excludes = excludes.to_string_lossy();
    #[cfg(windows)]
    let excludes = excludes.replace('\\', "/");
    let mut override_settings = json!({"claudeMdExcludes": [excludes]});
    for mut patch in plan.json_patches {
        if patch.target_path == paths.settings_path() {
            if let Some(permissions) = patch.sections.get("permissions") {
                override_settings["permissions"] = permissions.clone();
            }
            if let Some(env) = patch
                .sections
                .get_mut("env")
                .and_then(serde_json::Value::as_object_mut)
            {
                env.remove(LOGIN_VAR);
                env.remove(ENV_NATIVE_CONFIG_DIR);
            }
        }
        if !patch.sections.is_empty() {
            files.push((
                patch.target_path,
                json!(patch.sections).to_string().into_bytes(),
            ));
        }
    }
    files.push((
        root.join(SESSION_SETTINGS),
        override_settings.to_string().into_bytes(),
    ));
    Ok(SessionConfigFiles {
        files: files
            .into_iter()
            .map(|(path, contents)| SessionConfigFile { path, contents })
            .collect(),
        hook_scripts: plan.hook_scripts,
        applied_policies: plan.applied_policies,
        policy_rules_unenforced: false,
    })
}

fn launch_session(root: &Path, login: &crate::ResolvedLogin<'_>) -> SessionPlan {
    let mut launch = acp_launch_spec();
    launch
        .env
        .insert(ENV_NATIVE_CONFIG_DIR.to_owned(), root.display().to_string());
    let settings = root.join(SESSION_SETTINGS);
    launch
        .args
        .extend(["--settings".to_owned(), settings.display().to_string()]);
    // The ACP adapter forwards SDK options to Claude Code. Its own argv does
    // not forward settings to the SDK when running in ACP mode.
    let metadata = json!({"claudeCode": {"options": {"settings": settings}}});
    SessionPlan::private(
        root,
        login,
        launch,
        metadata,
        crate::JsonMcp {
            servers: "mcpServers",
            mcp_path: ".claude.json",
            http_server: |url, auth| json!({"type":"http","url":url,"headers":{"Authorization":auth}}),
        },
    )
}
