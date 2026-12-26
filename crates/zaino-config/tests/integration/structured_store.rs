use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::json;
use tempfile::TempDir;
use zaino_config::{
    HookCommand, HookEvent, HookMatcher, HookTool, MachineName, McpServerConfig, PolicyMode,
    StoreLoadError, StoreRoot, StructuredStoreError, builtin_policies, init_store, load_store,
    load_structured_store,
};

#[test]
fn settings_accept_only_registered_harnesses_at_both_levels() {
    let tmp = TempDir::new().expect("create temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");
    let path = root.as_path().join("settings.toml");
    for section in ["cluade", "machines.work.cluade"] {
        fs::write(&path, format!("[{section}]\nmodel = 'test'\n")).expect("write typo");
        let err = load_structured_store(&root, &["sample"]).expect_err("unknown Harness");
        assert!(err.to_string().contains("cluade"), "{err}");
    }
    fs::write(
        &path,
        "[sample]\nmodel = 'base'\n[machines.work.sample]\nmodel = 'custom'\n",
    )
    .expect("write settings");
    let settings = load_structured_store(&root, &["sample"])
        .expect("registered Harness")
        .settings
        .expect("settings");
    let resolved = settings.resolve_for_machine(&MachineName::new("work").expect("Machine"));
    assert_eq!(resolved.harnesses["sample"]["model"], "custom");
}

#[test]
fn loads_mcp_policies_hooks_scripts_and_settings_with_machine_overrides() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    write_machine_overrides(&root).expect("structured fixture");
    let snapshot = load_store(&root, &["claude", "agy"]).expect("load full store");
    let structured = snapshot.structured;

    assert_eq!(structured.mcp_servers.len(), 3);
    assert_mcp_servers(&structured);
    let custom_std = structured
        .resolve_policy("standard-dev")
        .expect("override resolves");
    assert_eq!(custom_std.mode, PolicyMode::AcceptEdits);
    assert_eq!(
        custom_std.store_path.as_deref(),
        Some("policies/standard-dev.toml")
    );
    let builtin_ro = structured
        .resolve_policy("readonly-audit")
        .expect("builtin readonly-audit resolves");
    assert_eq!(builtin_ro.mode, PolicyMode::Plan);
    assert_eq!(builtin_ro.store_path, None);

    assert_eq!(structured.hooks.len(), 2);
    assert_eq!(structured.hooks[0].event, HookEvent::PreToolUse);
    assert_eq!(
        structured.hooks[0].matcher,
        Some(HookMatcher::Tool(HookTool::Shell))
    );
    assert!(matches!(
        structured.hooks[0].command,
        HookCommand::Script(ref spec) if spec.script == "lib/bash-guard.js"
    ));
    assert_eq!(structured.hooks[1].event, HookEvent::SessionEnd);
    assert_eq!(
        structured.hooks[1].matcher,
        Some(HookMatcher::Raw("custom-raw".to_owned()))
    );
    assert!(structured.hook_scripts.contains("lib/bash-guard.js"));

    assert_machine_settings(&structured).expect("structured fixture");
}

#[test]
fn rejects_invalid_mcp_hooks_and_reserved_settings_keys() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");

    fs::write(
        root.as_path().join("mcp").join("bad.toml"),
        "command = \"npx\"\nurl = \"https://example.com\"\n",
    )
    .expect("write bad mcp");
    let mcp_err = load_structured_store(&root, &[]).expect_err("ambiguous mcp must fail");
    assert!(matches!(
        mcp_err,
        StoreLoadError::Structured {
            store_path,
            source: StructuredStoreError::AmbiguousMcpTransport,
        } if store_path == "mcp/bad.toml"
    ));
    fs::remove_file(root.as_path().join("mcp").join("bad.toml")).expect("cleanup bad mcp");

    fs::write(
        root.as_path().join("hooks").join("bad-hook.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\nmatcher = \"Bash\"\ncommand = \"echo hi\"\n",
    )
    .expect("write bad hook");
    let hook_err = load_structured_store(&root, &[]).expect_err("conflicting matcher must fail");
    assert!(matches!(
        hook_err,
        StoreLoadError::Structured {
            source: StructuredStoreError::ConflictingHookMatcher,
            ..
        }
    ));
    fs::remove_file(root.as_path().join("hooks").join("bad-hook.toml")).expect("cleanup hook");

    fs::write(
        root.as_path().join("hooks").join("traversal.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"../escape.sh\"\n",
    )
    .expect("write traversal hook");
    let path_err = load_structured_store(&root, &[]).expect_err("traversal script path must fail");
    assert!(matches!(
        path_err,
        StoreLoadError::Structured {
            source: StructuredStoreError::InvalidHookCommand { .. },
            ..
        }
    ));
    fs::remove_file(root.as_path().join("hooks").join("traversal.toml")).expect("cleanup hook");

    fs::write(
        root.as_path().join("settings.toml"),
        "[claude]\npermissions = { defaultMode = \"auto\" }\n",
    )
    .expect("write reserved claude key");
    let settings_err =
        load_structured_store(&root, &["claude"]).expect_err("reserved claude key must fail");
    assert!(matches!(
        settings_err,
        StoreLoadError::Structured {
            source: StructuredStoreError::ReservedSettingKey { ref key, .. },
            ..
        } if key == "permissions"
    ));
}

fn try_symlink_file(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(original, link) {
            Ok(()) => Ok(true),
            // Creating symlinks on Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege (1314).
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }
}

fn try_symlink_dir(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(original, link) {
            Ok(()) => Ok(true),
            // Creating symlinks on Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege (1314).
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }
}

#[test]
fn rejects_symlinks_in_structured_store_and_hook_scripts() {
    let tmp = TempDir::new().expect("temp dir");
    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, "secret\n").expect("write outside");

    // 1. File symlink in hooks/scripts/
    let root1 = StoreRoot::new(tmp.path().join("store-script-file"));
    init_store(&root1).expect("init store1");
    let script_link = root1
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("evil.sh");
    if !try_symlink_file(&outside, &script_link).expect("create script symlink") {
        return;
    }
    let err1 = load_structured_store(&root1, &[]).expect_err("script symlink must fail");
    assert!(matches!(
        err1,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &script_link
    ));

    // 2. Directory loop symlink in hooks/scripts/loop -> ..
    let root2 = StoreRoot::new(tmp.path().join("store-script-loop"));
    init_store(&root2).expect("init store2");
    let loop_link = root2.as_path().join("hooks").join("scripts").join("loop");
    if !try_symlink_dir(Path::new(".."), &loop_link).expect("create script loop symlink") {
        return;
    }
    let err2 = load_structured_store(&root2, &[]).expect_err("script dir loop must fail");
    assert!(matches!(
        err2,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &loop_link
    ));

    // 3. Symlinked mcp/<name>.toml
    let root3 = StoreRoot::new(tmp.path().join("store-mcp-link"));
    init_store(&root3).expect("init store3");
    let mcp_link = root3.as_path().join("mcp").join("leak.toml");
    if !try_symlink_file(&outside, &mcp_link).expect("create mcp symlink") {
        return;
    }
    let err3 = load_structured_store(&root3, &[]).expect_err("mcp symlink must fail");
    assert!(matches!(
        err3,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &mcp_link
    ));

    // 4. Symlinked settings.toml
    let root4 = StoreRoot::new(tmp.path().join("store-settings-link"));
    init_store(&root4).expect("init store4");
    let settings_link = root4.as_path().join("settings.toml");
    if !try_symlink_file(&outside, &settings_link).expect("create settings symlink") {
        return;
    }
    let err4 = load_structured_store(&root4, &[]).expect_err("settings.toml symlink must fail");
    assert!(matches!(
        err4,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &settings_link
    ));
}

fn write_machine_overrides(root: &StoreRoot) -> Result<(), Box<dyn std::error::Error>> {
    init_store(root)?;

    fs::write(
        root.as_path().join("mcp").join("01-stdio.toml"),
        r#"
harnesses = ["claude", "agy"]
roles = ["implementer"]
machines = ["workstation"]
command = "npx"
args = ["-y", "example-mcp"]

[env]
API_TOKEN = "${EXAMPLE_TOKEN}"
"#,
    )?;

    fs::write(
        root.as_path().join("mcp").join("02-http.toml"),
        r#"
enabled = false
url = "https://mcp.example.com/mcp"

[headers]
Authorization = "Bearer ${HTTP_TOKEN}"
"#,
    )?;

    fs::write(
        root.as_path().join("mcp").join("03-sse.toml"),
        r#"
transport = "sse"
url = "https://legacy.example.com/sse"
"#,
    )?;

    fs::write(
        root.as_path().join("policies").join("standard-dev.toml"),
        r#"
name = "Custom Standard Dev"
description = "Overrides built-in standard-dev"
mode = "accept_edits"
allow = ["Bash(cargo test*)"]
ask = ["Bash(git push *)"]
deny = ["Read(~/.claude.json)"]
"#,
    )?;

    fs::write(
        root.as_path().join("hooks").join("01-guard.toml"),
        r#"
harnesses = ["claude", "agy"]
event = "PreToolUse"
tool = "shell"
timeout = 60

[command]
runtime = "node"
script = "lib/bash-guard.js"
args = ["--agent={harness}"]
"#,
    )?;

    fs::write(
        root.as_path().join("hooks").join("02-inline.toml"),
        r#"
event = "SessionEnd"
matcher = "custom-raw"
command = "echo done"
"#,
    )?;

    fs::create_dir_all(root.as_path().join("hooks").join("scripts").join("lib"))?;
    fs::write(
        root.as_path()
            .join("hooks")
            .join("scripts")
            .join("lib")
            .join("bash-guard.js"),
        "console.log('{}');\n",
    )?;

    fs::write(
        root.as_path().join("settings.toml"),
        r#"
default_policy = "standard-dev"

[claude]
model = "sonnet"
disableAllHooks = false

[claude.env]
BASE_ENV = "base"
OVERRIDE_ENV = "from-base"

[agy]
theme = "dark"

[agy.nested]
keep = true
flip = false

[machines.vps]
default_policy = "readonly-audit"

[machines.vps.claude]
model = "opus"

[machines.vps.claude.env]
OVERRIDE_ENV = "from-vps"
VPS_ONLY = "${VPS_SECRET}"

[machines.vps.agy.nested]
flip = true
"#,
    )?;
    Ok(())
}

fn assert_machine_settings(
    structured: &zaino_config::StructuredStore,
) -> Result<(), Box<dyn std::error::Error>> {
    let settings = structured.settings.as_ref().ok_or("settings.toml loaded")?;
    let ws = MachineName::new("workstation")?;
    let ws_resolved = settings.resolve_for_machine(&ws);
    assert_eq!(ws_resolved.default_policy.as_deref(), Some("standard-dev"));
    assert_eq!(
        ws_resolved.harnesses["claude"].get("model"),
        Some(&json!("sonnet"))
    );
    assert_eq!(
        ws_resolved.harnesses["claude"].get("env"),
        Some(&json!({
            "BASE_ENV": "base",
            "OVERRIDE_ENV": "from-base"
        }))
    );

    let vps = MachineName::new("vps")?;
    let vps_resolved = settings.resolve_for_machine(&vps);
    assert_eq!(
        vps_resolved.default_policy.as_deref(),
        Some("readonly-audit")
    );
    assert_eq!(
        vps_resolved.harnesses["claude"].get("model"),
        Some(&json!("opus"))
    );
    assert_eq!(
        vps_resolved.harnesses["claude"].get("env"),
        Some(&json!({
            "BASE_ENV": "base",
            "OVERRIDE_ENV": "from-vps",
            "VPS_ONLY": "${VPS_SECRET}"
        }))
    );
    assert_eq!(
        vps_resolved.harnesses["agy"].get("nested"),
        Some(&json!({
            "keep": true,
            "flip": true
        }))
    );
    Ok(())
}

fn assert_mcp_servers(structured: &zaino_config::StructuredStore) {
    assert_eq!(structured.mcp_servers[0].name, "01-stdio");
    assert!(structured.mcp_servers[0].enabled);
    assert_eq!(
        structured.mcp_servers[0].config,
        McpServerConfig::Stdio {
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "example-mcp".to_owned()],
            env: BTreeMap::from([("API_TOKEN".to_owned(), "${EXAMPLE_TOKEN}".to_owned())]),
        }
    );
    assert!(!structured.mcp_servers[1].enabled);
    assert_eq!(
        structured.mcp_servers[1].config,
        McpServerConfig::Http {
            url: "https://mcp.example.com/mcp".to_owned(),
            headers: BTreeMap::from([(
                "Authorization".to_owned(),
                "Bearer ${HTTP_TOKEN}".to_owned()
            )]),
        }
    );
    assert_eq!(
        structured.mcp_servers[2].config,
        McpServerConfig::Sse {
            url: "https://legacy.example.com/sse".to_owned(),
            headers: BTreeMap::new(),
        }
    );

    assert_eq!(builtin_policies().len(), 2);
}
