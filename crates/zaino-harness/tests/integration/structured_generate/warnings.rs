use std::fs;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, SecretMap, StoreRoot, init_store};
use zaino_harness::load_store;
use zaino_harness::{
    GenerationContext, GenerationWarning, Harness, TargetPlatform, plan_generation,
};

use super::{find_file, find_patch};

#[test]
fn warns_when_claude_mcp_passthrough_var_is_only_in_dotenv() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    fs::write(
        store_root.as_path().join("mcp").join("01-stdio.toml"),
        "command = \"npx\"\nargs = [\"--a=${DOTENV_ONLY}\", \"--b=${BOTH_VAR}\", \"--c=${PROC_ONLY}\"]\n[env]\nDUP = \"${DOTENV_ONLY}\"\nESC = \"$${DOTENV_ONLY_LIT}\"\n",
    )
    .expect("write stdio mcp");
    fs::write(
        store_root.as_path().join("mcp").join("02-http.toml"),
        "url = \"https://example.com/mcp\"\n[headers]\nAuthorization = \"Bearer ${DOTENV_HTTP}\"\n",
    )
    .expect("write http mcp");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    secrets.insert_dotenv("DOTENV_ONLY".to_owned(), "dotenv-val-1".to_owned());
    secrets.insert_dotenv("DOTENV_HTTP".to_owned(), "dotenv-val-2".to_owned());
    secrets.insert_dotenv("BOTH_VAR".to_owned(), "dotenv-shadowed".to_owned());
    secrets.insert_env("BOTH_VAR".to_owned(), "env-wins".to_owned());
    secrets.insert_env("PROC_ONLY".to_owned(), "env-only-val".to_owned());

    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &ws,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect("plan generation");

    let dotenv_warnings: Vec<_> = plan
        .warnings
        .iter()
        .filter_map(|w| match w {
            GenerationWarning::McpDotenvOnlyVar {
                harness: Harness::Claude,
                server_name,
                var_name,
                ..
            } => Some((server_name.as_str(), var_name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        dotenv_warnings,
        vec![("01-stdio", "DOTENV_ONLY"), ("02-http", "DOTENV_HTTP")]
    );

    for warning in &plan.warnings {
        let rendered = warning.to_string();
        assert!(!rendered.contains("dotenv-val-1"));
        assert!(!rendered.contains("dotenv-val-2"));
    }
}

#[test]
fn warns_when_inline_hook_substitutes_env_var_without_changing_output() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    let script_path = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("safe.sh");
    fs::create_dir_all(script_path.parent().expect("parent")).expect("mkdir scripts");
    fs::write(&script_path, "#!/bin/sh\n").expect("write script");

    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("01-inline-var.toml"),
        "event = \"SessionStart\"\ncommand = \"echo inline-{harness} ${INLINE_VAR} ${INLINE_VAR} $${ESCAPED_VAR}\"\n",
    )
    .expect("write inline var hook");
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("02-inline-escaped.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo $${ONLY_ESCAPED}\"\n",
    )
    .expect("write escaped inline hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-script-var.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nscript = \"safe.sh\"\nargs = [\"${SCRIPT_VAR}\"]\n",
    )
    .expect("write script var hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    secrets.insert_env("INLINE_VAR".to_owned(), "inline-runtime-val".to_owned());
    secrets.insert_env("SCRIPT_VAR".to_owned(), "script-runtime-val".to_owned());

    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &ws,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect("plan generation");

    let inline_warnings: Vec<_> = plan
        .warnings
        .iter()
        .filter_map(|w| match w {
            GenerationWarning::InlineHookVarSubstitution {
                harness,
                hook_name,
                var_name,
                ..
            } => Some((*harness, hook_name.as_str(), var_name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        inline_warnings,
        vec![
            (Harness::Claude, "01-inline-var", "INLINE_VAR"),
            (Harness::Agy, "01-inline-var", "INLINE_VAR"),
            (Harness::Codex, "01-inline-var", "INLINE_VAR"),
        ]
    );

    for warning in &plan.warnings {
        if matches!(warning, GenerationWarning::InlineHookVarSubstitution { .. }) {
            let rendered = warning.to_string();
            assert!(
                rendered.contains("$INLINE_VAR"),
                "expected $INLINE_VAR recommendation in: {rendered}"
            );
            assert!(!rendered.contains("inline-runtime-val"));
        }
    }

    // Substitution behavior remains unchanged.
    let claude_settings =
        find_patch(&plan, &home.join(".claude").join("settings.json")).expect("claude settings");
    assert_eq!(
        claude_settings.sections["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        json!("echo inline-claude inline-runtime-val inline-runtime-val ${ESCAPED_VAR}")
    );
    let agy_hooks: Value = serde_json::from_slice(
        &find_file(
            &plan,
            &home.join(".gemini").join("config").join("hooks.json"),
        )
        .expect("agy hooks.json")
        .contents,
    )
    .expect("parse agy hooks");
    assert_eq!(
        agy_hooks["01-inline-var"]["SessionStart"][0]["command"],
        json!("echo inline-agy inline-runtime-val inline-runtime-val ${ESCAPED_VAR}")
    );
}
