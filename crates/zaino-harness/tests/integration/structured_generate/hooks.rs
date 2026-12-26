use std::fs;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, SecretMap, StoreRoot, init_store};
use zaino_harness::load_store;
use zaino_harness::{
    GenerationContext, Harness, HarnessGenerationError, TargetPlatform, plan_generation,
    plan_harness_generation,
};

use super::{decode_powershell_encoded_command, find_file, find_patch};

#[test]
fn claude_script_hooks_use_exec_form_without_shell_quoting_across_platforms() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join("my $store").join(".zaino"));
    init_store(&store_root).expect("init store");

    let script_with_runtime = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("sub dir")
        .join("check $1.js");
    fs::create_dir_all(script_with_runtime.parent().expect("parent")).expect("mkdir script dir");
    fs::write(&script_with_runtime, "console.log('ok');\n").expect("write runtime script");

    let direct_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("direct $2.sh");
    fs::write(&direct_script, "#!/bin/sh\n").expect("write direct script");

    fs::write(
        store_root.as_path().join("hooks").join("01-runtime.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nruntime = \"node\"\nscript = \"sub dir/check $1.js\"\nargs = [\"--agent={harness}\", \"--val=${DANGEROUS}\"]\n",
    )
    .expect("write runtime hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-direct.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"direct $2.sh\"\n",
    )
    .expect("write direct hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-inline.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo inline-{harness} ${DANGEROUS}\"\n",
    )
    .expect("write inline hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    let dangerous = "$(whoami) 'single' \"double\"";
    secrets.insert_env("DANGEROUS".to_owned(), dangerous.to_owned());

    for platform in [TargetPlatform::Windows, TargetPlatform::Unix] {
        let native_paths = zaino_harness::ClaudePaths::from_home(home);
        let plan = plan_harness_generation(
            Harness::Claude,
            &GenerationContext {
                store: &store,
                store_root: &store_root,
                hook_script_dir: None,
                machine: &ws,
                role: None,
                home_dir: home,
                native_paths: &native_paths,
                secrets: &secrets,
                platform,
            },
        )
        .expect("plan claude hooks");

        let settings_patch = find_patch(&plan, &home.join(".claude").join("settings.json"))
            .expect("claude settings patch");
        let hooks = &settings_patch.sections["hooks"];

        let runtime_handler = &hooks["PreToolUse"][0]["hooks"][0];
        assert_eq!(runtime_handler["command"], json!("node"));
        assert_eq!(
            runtime_handler["args"],
            json!([
                script_with_runtime.to_string_lossy(),
                "--agent=claude",
                format!("--val={dangerous}")
            ])
        );

        let direct_handler = &hooks["SessionStart"][0]["hooks"][0];
        assert_eq!(direct_handler["command"], json!("bash"));
        assert_eq!(
            direct_handler["args"],
            json!([direct_script.to_string_lossy()])
        );

        let inline_handler = &hooks["SessionEnd"][0]["hooks"][0];
        assert_eq!(
            inline_handler["command"],
            json!(format!("echo inline-claude {dangerous}"))
        );
        assert!(inline_handler.get("args").is_none());
    }
}

#[test]
fn agy_windows_script_hooks_forward_exit_code_while_inline_stays_verbatim() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    let runtime_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("sub'dir")
        .join("check $1.js");
    fs::create_dir_all(runtime_script.parent().expect("parent")).expect("mkdir script dir");
    fs::write(&runtime_script, "console.log('ok');\n").expect("write runtime script");

    let direct_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("direct.sh");
    fs::write(&direct_script, "#!/bin/sh\n").expect("write direct script");

    fs::write(
        store_root.as_path().join("hooks").join("01-runtime.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nruntime = \"node\"\nscript = \"sub'dir/check $1.js\"\nargs = [\"--agent={harness}\", \"it's ok\"]\n",
    )
    .expect("write runtime hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-direct.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"direct.sh\"\n",
    )
    .expect("write direct hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-inline.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo inline-{harness}\"\n",
    )
    .expect("write inline hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let secrets = SecretMap::new();
    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let plan = plan_harness_generation(
        Harness::Agy,
        &GenerationContext {
            store: &store,
            store_root: &store_root,
            hook_script_dir: None,
            machine: &ws,
            role: None,
            home_dir: home,
            native_paths: &native_paths,
            secrets: &secrets,
            platform: TargetPlatform::Windows,
        },
    )
    .expect("plan agy windows hooks");

    let agy_hooks: Value = serde_json::from_slice(
        &find_file(
            &plan,
            &home.join(".gemini").join("config").join("hooks.json"),
        )
        .expect("agy hooks.json")
        .contents,
    )
    .expect("parse agy hooks");

    let decoded_runtime = decode_powershell_encoded_command(
        agy_hooks["01-runtime"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .expect("runtime cmd"),
    )
    .expect("decode runtime cmd");
    assert_eq!(
        decoded_runtime,
        format!(
            "& 'node' '{}' '--agent=agy' 'it''s ok'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
            runtime_script.to_string_lossy().replace('\'', "''")
        )
    );

    let decoded_direct = decode_powershell_encoded_command(
        agy_hooks["02-direct"]["SessionStart"][0]["command"]
            .as_str()
            .expect("direct cmd"),
    )
    .expect("decode direct cmd");
    assert_eq!(
        decoded_direct,
        format!(
            "& 'bash' '{}'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
            direct_script.to_string_lossy().replace('\'', "''")
        )
    );

    let decoded_inline = decode_powershell_encoded_command(
        agy_hooks["03-inline"]["Stop"][0]["command"]
            .as_str()
            .expect("inline cmd"),
    )
    .expect("decode inline cmd");
    assert_eq!(decoded_inline, "echo inline-agy");
}

#[test]
fn resolves_script_hook_interpreters_by_extension_and_rejects_unknown_without_runtime() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    let scripts_dir = store_root.as_path().join("hooks").join("scripts");
    fs::create_dir_all(&scripts_dir).expect("mkdir scripts");
    for name in [
        "a.sh",
        "b.js",
        "c.mjs",
        "d.cjs",
        "e.py",
        "f.ps1",
        "g.rb",
        "unknown.rb",
        "unknown.cmd",
        "noext",
    ] {
        fs::write(scripts_dir.join(name), "# stub\n").expect("write script");
    }

    fs::write(
        store_root.as_path().join("hooks").join("01-sh.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"a.sh\"\nargs = [\"{harness}\"]\n",
    )
    .expect("write sh hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-js.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"b.js\"\n",
    )
    .expect("write js hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-mjs.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"c.mjs\"\n",
    )
    .expect("write mjs hook");
    fs::write(
        store_root.as_path().join("hooks").join("04-cjs.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"d.cjs\"\n",
    )
    .expect("write cjs hook");
    fs::write(
        store_root.as_path().join("hooks").join("05-py.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"e.py\"\n",
    )
    .expect("write py hook");
    fs::write(
        store_root.as_path().join("hooks").join("06-ps1.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"f.ps1\"\nargs = [\"{harness}\"]\n",
    )
    .expect("write ps1 hook");
    fs::write(
        store_root.as_path().join("hooks").join("07-ruby.toml"),
        "event = \"SessionStart\"\n[command]\nruntime = \"ruby\"\nscript = \"g.rb\"\n",
    )
    .expect("write ruby hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("machine");
    let secrets = SecretMap::new();

    for platform in [TargetPlatform::Windows, TargetPlatform::Unix] {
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
            platform,
        })
        .expect("plan known extensions and explicit runtime");

        assert_claude_interpreters(&plan, home, &scripts_dir).expect("structured fixture");

        let agy_hooks: Value = serde_json::from_slice(
            &find_file(
                &plan,
                &home.join(".gemini").join("config").join("hooks.json"),
            )
            .expect("agy hooks.json")
            .contents,
        )
        .expect("parse agy hooks");
        let ps1_raw = agy_hooks["06-ps1"]["SessionStart"][0]["command"]
            .as_str()
            .expect("ps1 cmd");
        let ps1_cmd = if platform == TargetPlatform::Windows {
            decode_powershell_encoded_command(ps1_raw).expect("decode ps1 cmd")
        } else {
            ps1_raw.to_owned()
        };
        assert!(ps1_cmd.contains("powershell"));
        assert!(ps1_cmd.contains("-NoProfile"));
        assert!(ps1_cmd.contains("-File"));
        assert!(ps1_cmd.contains("f.ps1"));
    }

    for (bad_script, hook_file) in [
        ("unknown.rb", "bad-rb.toml"),
        ("unknown.cmd", "bad-cmd.toml"),
        ("noext", "bad-noext.toml"),
    ] {
        let hook_path = store_root.as_path().join("hooks").join(hook_file);
        fs::write(
            &hook_path,
            format!("event = \"SessionStart\"\n[command]\nscript = \"{bad_script}\"\n"),
        )
        .expect("write bad hook");
        let bad_store = load_store(&store_root).expect("load store with bad hook");
        for platform in [TargetPlatform::Windows, TargetPlatform::Unix] {
            for harness in [Harness::Claude, Harness::Agy] {
                let native_paths = zaino_harness::ClaudePaths::from_home(home);
                let err = plan_harness_generation(
                    harness,
                    &GenerationContext {
                        store: &bad_store,
                        store_root: &store_root,
                        hook_script_dir: None,
                        machine: &ws,
                        role: None,
                        home_dir: home,
                        native_paths: &native_paths,
                        secrets: &secrets,
                        platform,
                    },
                )
                .expect_err("unknown extension without runtime must fail");
                assert!(matches!(
                    err,
                    HarnessGenerationError::UnsupportedHookScriptExtension { ref script, .. }
                        if script == bad_script
                ));
                assert!(err.to_string().contains(bad_script));
            }
        }
        fs::remove_file(hook_path).expect("cleanup bad hook");
    }
}

fn assert_claude_interpreters(
    plan: &zaino_harness::GenerationPlan,
    home: &std::path::Path,
    scripts_dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let claude_settings =
        find_patch(plan, &home.join(".claude").join("settings.json")).ok_or("claude settings")?;
    let claude_handlers = claude_settings.sections["hooks"]["SessionStart"][0]["hooks"]
        .as_array()
        .ok_or("claude SessionStart handlers")?;
    assert_eq!(claude_handlers[0]["command"], json!("bash"));
    assert_eq!(
        claude_handlers[0]["args"],
        json!([scripts_dir.join("a.sh").to_string_lossy(), "claude"])
    );
    assert_eq!(claude_handlers[1]["command"], json!("node"));
    assert_eq!(
        claude_handlers[1]["args"],
        json!([scripts_dir.join("b.js").to_string_lossy()])
    );
    assert_eq!(claude_handlers[2]["command"], json!("node"));
    assert_eq!(
        claude_handlers[2]["args"],
        json!([scripts_dir.join("c.mjs").to_string_lossy()])
    );
    assert_eq!(claude_handlers[3]["command"], json!("node"));
    assert_eq!(
        claude_handlers[3]["args"],
        json!([scripts_dir.join("d.cjs").to_string_lossy()])
    );
    assert_eq!(claude_handlers[4]["command"], json!("python"));
    assert_eq!(
        claude_handlers[4]["args"],
        json!([scripts_dir.join("e.py").to_string_lossy()])
    );
    assert_eq!(claude_handlers[5]["command"], json!("powershell"));
    assert_eq!(
        claude_handlers[5]["args"],
        json!([
            "-NoProfile",
            "-File",
            scripts_dir.join("f.ps1").to_string_lossy(),
            "claude"
        ])
    );
    assert_eq!(claude_handlers[6]["command"], json!("ruby"));
    assert_eq!(
        claude_handlers[6]["args"],
        json!([scripts_dir.join("g.rb").to_string_lossy()])
    );
    Ok(())
}
