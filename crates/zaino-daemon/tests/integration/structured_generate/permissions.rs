use std::fs;

use tempfile::TempDir;

use super::{daemon_cmd, stderr_text, write_file};

#[cfg(windows)]
fn check_windows_user_only(path: &std::path::Path) -> std::io::Result<bool> {
    let status = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r"
            $ErrorActionPreference = 'Stop'
            $acl = Get-Acl -LiteralPath $env:ZAINO_TEST_ACL_PATH
            $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
            $rules = $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
            if (-not $acl.AreAccessRulesProtected -or $rules.Count -ne 1 -or
                $rules[0].IdentityReference -ne $sid -or
                $rules[0].AccessControlType -ne 'Allow' -or
                $rules[0].FileSystemRights -ne 'FullControl') { exit 1 }
        ",
        ])
        // PowerShell 7 module paths break module autoload in Windows PowerShell.
        .env_remove("PSModulePath")
        .env("ZAINO_TEST_ACL_PATH", path)
        .status()?;
    Ok(status.success())
}

#[cfg(windows)]
pub(crate) fn assert_windows_user_only(path: &std::path::Path) {
    let result = check_windows_user_only(path);
    assert!(
        matches!(result, Ok(true)),
        "expected protected user-only ACL on {}: {result:?}",
        path.display()
    );
}

#[cfg(windows)]
#[test]
fn windows_staging_file_denies_second_open_before_acl_restriction() {
    let tmp = TempDir::new().expect("temp dir");
    let parent = tmp.path().join("secrets");
    fs::create_dir_all(&parent).expect("create staging parent");

    zaino_daemon::probe_windows_staging_file(&parent, |staging| {
        assert!(
            fs::metadata(staging).is_ok(),
            "staging file must exist before the ACL is restricted"
        );
        let second_open = fs::OpenOptions::new().read(true).open(staging);
        let error = second_open
            .expect_err("a second open of the staging file must fail before the ACL is restricted");
        assert!(
            error.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(error.raw_os_error(), Some(5 | 32)),
            "expected access denied or sharing violation, got {error:?}"
        );
    })
    .expect("probe exclusive staging file");

    let leftovers = fs::read_dir(&parent)
        .expect("read staging parent")
        .flatten()
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    assert!(
        leftovers.is_empty(),
        "staging file must be removed after the probe: {leftovers:?}"
    );
}

#[cfg(any(unix, windows))]
#[test]
fn substituted_files_get_user_only_permissions() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/svc.toml",
        b"command = \"npx\"\n[env]\nTOK = \"${UNIX_SECRET}\"\n",
    )
    .expect("write mcp");
    write_file(
        &store,
        "hooks/hk.toml",
        b"event = \"SessionStart\"\ncommand = \"echo ${UNIX_SECRET}\"\n",
    )
    .expect("write hook");
    write_file(
        &store,
        "settings.toml",
        b"[claude.env]\nTOK = \"${UNIX_SECRET}\"\n[agy]\nkey = \"${UNIX_SECRET}\"\n",
    )
    .expect("write settings.toml");

    let first_value = ["permission", "fixture", "first"].join("-");
    let out = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("UNIX_SECRET", &first_value)
            .arg("generate"),
        daemon_cmd(&tmp),
    )
    .expect("run generate");
    assert!(out.status.success(), "{}", stderr_text(&out));

    for path in [
        tmp.path().join(".claude").join("settings.json"),
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("mcp_config.json"),
        tmp.path().join(".gemini").join("config").join("hooks.json"),
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("config.json"),
    ] {
        #[cfg(unix)]
        {
            let mode = fs::metadata(&path).expect("stat file").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0600 on {}", path.display());
        }
        #[cfg(windows)]
        assert_windows_user_only(&path);
    }

    #[cfg(unix)]
    {
        let claude_json_mode = fs::metadata(tmp.path().join(".claude.json"))
            .expect("stat .claude.json")
            .permissions()
            .mode()
            & 0o777;
        assert_ne!(claude_json_mode, 0o600);
    }

    #[cfg(windows)]
    {
        let settings = tmp.path().join(".claude/settings.json");
        let bytes = fs::read(&settings).expect("generated settings");
        fs::remove_file(&settings).expect("remove protected file");
        fs::write(&settings, bytes).expect("seed existing settings with inherited ACL");
        assert!(!check_windows_user_only(&settings).expect("inspect inherited Windows ACL"));

        let next_value = ["permission", "fixture", "next"].join("-");
        let out = daemon_cmd(&tmp)
            .env("UNIX_SECRET", &next_value)
            .arg("generate")
            .output()
            .expect("replace settings");
        assert!(out.status.success(), "{}", stderr_text(&out));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &fs::read(&settings).expect("read settings")
            )
            .expect("parse settings")["env"]["TOK"],
            next_value
        );
        assert_windows_user_only(&settings);
    }
}

#[cfg(unix)]
#[test]
fn unix_manifest_gets_0600_and_daemon_dirs_get_0700() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/plain.md", b"# Plain rule\n").expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    let manifest_path = data_dir.join("state-manifest.json");

    let config_mode = fs::metadata(&config_dir)
        .expect("stat config dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        config_mode,
        0o700,
        "expected 0700 on {}",
        config_dir.display()
    );

    let data_mode = fs::metadata(&data_dir)
        .expect("stat data dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(data_mode, 0o700, "expected 0700 on {}", data_dir.display());

    let manifest_mode = fs::metadata(&manifest_path)
        .expect("stat manifest")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        manifest_mode,
        0o600,
        "expected 0600 on {}",
        manifest_path.display()
    );
}

#[cfg(unix)]
#[test]
fn unix_atomic_write_preserves_existing_0600_and_tightens_user_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let native_user_json = tmp.path().join(".claude.json");
    let claude_rule_path = tmp.path().join(".claude").join("rules").join("plain.md");
    let claude_settings_path = tmp.path().join(".claude").join("settings.json");

    fs::write(&native_user_json, "{\"user\":1}\n").expect("seed .claude.json");
    fs::set_permissions(&native_user_json, fs::Permissions::from_mode(0o600))
        .expect("chmod .claude.json 0600");

    fs::create_dir_all(claude_rule_path.parent().expect("rules parent")).expect("mkdir rules");
    fs::write(&claude_rule_path, "# Old\n").expect("seed rule");
    fs::set_permissions(&claude_rule_path, fs::Permissions::from_mode(0o640))
        .expect("chmod rule 0640");

    fs::write(&claude_settings_path, "{\"theme\":\"dark\"}\n").expect("seed settings");
    fs::set_permissions(&claude_settings_path, fs::Permissions::from_mode(0o644))
        .expect("chmod settings 0644");

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/pass.toml",
        b"command = \"npx\"\n[env]\nTOK = \"${R2_PASS}\"\n",
    )
    .expect("write mcp");
    write_file(&store, "rules/plain.md", b"# New plain rule\n").expect("write rule");
    write_file(
        &store,
        "settings.toml",
        b"[claude.env]\nTOK = \"${R2_SUB}\"\n",
    )
    .expect("write settings");

    let gen_out = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("R2_PASS", "pass-fixture-val")
            .env("R2_SUB", "sub-fixture-val")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
    .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_json_mode = fs::metadata(&native_user_json)
        .expect("stat .claude.json")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(claude_json_mode, 0o600);

    let plain_rule_mode = fs::metadata(&claude_rule_path)
        .expect("stat plain.md")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(plain_rule_mode, 0o640);

    let settings_mode = fs::metadata(&claude_settings_path)
        .expect("stat settings.json")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(settings_mode, 0o600);
}

#[cfg(unix)]
#[test]
fn unix_warns_when_dotenv_has_group_or_other_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let env_path = tmp.path().join("config").join(".env");
    fs::write(&env_path, "DOTENV_SECRET=secret-from-perm-test\n").expect("write .env");

    for (mode, expected_octal) in [(0o644, "0644"), (0o640, "0640"), (0o604, "0604")] {
        fs::set_permissions(&env_path, fs::Permissions::from_mode(mode)).expect("chmod .env");
        let out = daemon_cmd(&tmp)
            .arg("generate")
            .output()
            .expect("run generate");
        assert!(out.status.success(), "{}", stderr_text(&out));
        let err = stderr_text(&out);
        assert!(
            err.contains("warning:") && err.contains(expected_octal) && err.contains("0600"),
            "expected permission warning for mode {expected_octal}, got: {err}"
        );
        assert!(
            !err.contains("secret-from-perm-test"),
            "warning must never print secret value: {err}"
        );
    }

    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("chmod .env 0600");
    let clean_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with 0600 .env");
    assert!(clean_out.status.success(), "{}", stderr_text(&clean_out));
    assert!(
        stderr_text(&clean_out).trim().is_empty(),
        "expected no warning for 0600 .env, got: {}",
        stderr_text(&clean_out)
    );
}
