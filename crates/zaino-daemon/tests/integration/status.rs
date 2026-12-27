use std::collections::BTreeMap;
use std::fs;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, StateManifest, estimate_tokens, init_store};
use zaino_daemon::{
    ConfigCategory, DaemonPaths, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE,
    ENV_NATIVE_CONFIG_DIR, ENV_ROLE, ENV_STORE_DIR, EffectiveConfigRequest, GenerateOptions,
    ItemSource, LoadTiming, McpProbeTarget, McpProber, PathOverrides, StatusError, TokenEstimate,
    evaluate_effective_config, format_effective_config, run_generate_with_options,
};
use zaino_harness::Harness;

// Exercise the Daemon's real Windows spawn path with a failing assignment
// without adding a test option to the Daemon's runtime configuration.
#[cfg(windows)]
#[path = "../../src/windows_job.rs"]
mod windows_job;

struct FakeMcpProber {
    calls: AtomicUsize,
    responses: BTreeMap<String, Result<usize, String>>,
}

// Invoked as an MCP executable by the WebSocket lifecycle test. The parent
// keeps its child's stdin open and waits for it. The child blocks on that pipe.
#[test]
#[ignore = "#122 subprocess fixture for probe lifecycle"]
fn pipe_wait_fixture() -> anyhow::Result<()> {
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;

    let address = std::env::var("ZAINO_TEST_PIPE_MONITOR")?;
    let mut monitor = std::net::TcpStream::connect(&address)?;
    if std::env::var_os("ZAINO_TEST_PIPE_CHILD").is_some() {
        writeln!(monitor, "child {}", std::process::id())?;
        if let Err(err) = std::io::stdin().read_exact(&mut [0]) {
            if err.kind() != std::io::ErrorKind::UnexpectedEof {
                return Err(err.into());
            }
            // A leader-only kill closes stdin. Keep waiting for the test so
            // that EOF cannot hide a descendant that escaped containment.
            drop(monitor.read_exact(&mut [0]));
        }
    } else {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--ignored", "--exact", "status::pipe_wait_fixture"])
            .env("ZAINO_TEST_PIPE_CHILD", "1")
            .stdin(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
        writeln!(monitor, "parent {}", std::process::id())?;
        if std::env::var("ZAINO_TEST_PIPE_STOP").as_deref() == Ok("StartupFailure") {
            monitor.read_exact(&mut [0])?;
            let mut stdout = std::io::stdout().lock();
            writeln!(
                stdout,
                r#"{{"jsonrpc":"2.0","id":2,"error":{{"code":-32000,"message":"fixture startup failed"}}}}"#
            )?;
            stdout.flush()?;
        }
        let status = child.wait()?;
        drop(input);
        anyhow::ensure!(status.success(), "fixture child: {status}");
    }
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn project_probe_fails_when_windows_job_assignment_is_denied() -> anyhow::Result<()> {
    let monitor = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--ignored", "--exact", "status::pipe_wait_fixture"])
        .env("ZAINO_TEST_PIPE_MONITOR", monitor.local_addr()?.to_string());
    let job = windows_job::create_kill_on_close()?;

    let mut pid = None;
    let result = windows_job::spawn(&mut cmd, job, |job, child| {
        pid = Some(child.id());
        // Ask Windows to assign an invalid process handle. The real child
        // remains suspended and outside the job.
        job.assign_process(0)
    });
    let err = result.expect_err("failed assignment must fail the spawn");
    // win32job can return ERROR_INVALID_HANDLE in its HRESULT form.
    let cause = std::io::Error::from_raw_os_error(6).to_string();
    let (message, _) = cause.rsplit_once(" (os error ").expect("Win32 error text");
    assert!(err.to_string().contains("failed to assign child"), "{err}");
    assert!(err.to_string().contains(message), "{err}");

    let pid = pid.expect("a suspended probe was created");
    monitor.set_nonblocking(true)?;
    assert_eq!(
        monitor
            .accept()
            .expect_err("suspended probe must never announce readiness")
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    let script = format!("if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 1 }}");
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            // PowerShell 7 module paths break module autoload in Windows PowerShell.
            .env_remove("PSModulePath")
            .kill_on_drop(true)
            .status(),
    )
    .await??;
    assert!(
        status.success(),
        "suspended probe {pid} survived failed assignment"
    );
    Ok(())
}

impl FakeMcpProber {
    fn new(responses: BTreeMap<String, Result<usize, String>>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            responses,
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl McpProber for FakeMcpProber {
    fn probe_tools_list(&self, name: &str, _target: &McpProbeTarget) -> Result<usize, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.responses
            .get(name)
            .cloned()
            .unwrap_or_else(|| Err(format!("server `{name}` is unreachable")))
    }
}

#[expect(clippy::expect_used, reason = "test helper")]
fn test_paths(tmp: &TempDir) -> DaemonPaths {
    DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join(".zaino")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve test paths")
}

fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
        .env(ENV_HOME, tmp.path())
        .env(ENV_CONFIG_DIR, tmp.path().join("config"))
        .env(ENV_DATA_DIR, tmp.path().join("data"));
    cmd
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn status_default_vs_role_preview_and_at_start_only_summary() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    // Role definition
    fs::write(
        store_root.as_path().join("roles").join("reviewer.toml"),
        r#"
name = "Reviewer"
policy = "readonly-audit"
instructions = "Review diffs carefully and cite exact file paths."
skills_mode = "explicit"
include_rules = ["02-review-only"]
exclude_rules = ["03-skip"]
include_skills = ["code-review"]
exclude_mcp = ["blocked-mcp"]
"#,
    )
    .expect("write reviewer role");

    // Rules: root (at start), role-only (at start), excluded (at start), path-scoped (on demand)
    fs::write(
        store_root.as_path().join("rules").join("01-core.md"),
        "---\nroot: true\n---\nAlways verify.\n<!-- role: reviewer -->\nCheck edge cases.\n<!-- /role -->\n",
    )
    .expect("write 01-core");
    fs::write(
        store_root.as_path().join("rules").join("02-review-only.md"),
        "---\nroles: [planner]\n---\nExtra review checklist.\n",
    )
    .expect("write 02-review-only");
    fs::write(
        store_root.as_path().join("rules").join("03-skip.md"),
        "Skip this in reviewer.\n",
    )
    .expect("write 03-skip");
    fs::write(
        store_root.as_path().join("rules").join("04-rust.md"),
        "---\npaths: [\"**/*.rs\"]\n---\nRust-specific guidance loaded on demand.\n",
    )
    .expect("write 04-rust");

    // Skills
    for (name, content) in [
        (
            "code-review",
            "---\ndescription: Perform a thorough code review.\n---\nDetailed review steps body.\n",
        ),
        (
            "implement",
            "---\ndescription: Write code.\n---\nImplementation body.\n",
        ),
    ] {
        let dir = store_root.as_path().join("skills").join(name);
        fs::create_dir_all(&dir).expect("create skill dir");
        fs::write(dir.join("SKILL.md"), content).expect("write SKILL.md");
    }

    // MCP
    fs::write(
        store_root.as_path().join("mcp").join("github.toml"),
        "command = \"gh-mcp\"\n",
    )
    .expect("write github mcp");
    fs::write(
        store_root.as_path().join("mcp").join("blocked-mcp.toml"),
        "command = \"blocked\"\n",
    )
    .expect("write blocked mcp");

    let work_dir = tmp.path().join("outside-home-work");
    fs::create_dir_all(&work_dir).expect("create work dir");

    let prober = FakeMcpProber::new(BTreeMap::from([
        ("github".to_owned(), Ok(120)),
        ("blocked-mcp".to_owned(), Ok(80)),
    ]));

    // Default mode
    let default_report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate default");

    assert_eq!(default_report.role_id, None);
    assert_eq!(default_report.role_notice, None);
    assert!(
        default_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "policy:standard-dev")
    );
    assert!(
        default_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "blocked-mcp")
    );
    assert!(
        default_report
            .on_demand_rows
            .iter()
            .any(|r| r.name == "04-rust.md" && r.timing == LoadTiming::OnDemand)
    );
    let expected_default_sum: usize = default_report
        .at_start_rows
        .iter()
        .map(|r| r.tokens.numeric_or_zero())
        .sum();
    assert_eq!(default_report.at_start_tokens, expected_default_sum);

    // Role preview mode
    let role_report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: Some("reviewer"),
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate reviewer");

    assert_eq!(role_report.role_id.as_deref(), Some("reviewer"));
    assert!(role_report.role_notice.is_some());
    assert!(
        role_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "policy:readonly-audit")
    );
    assert!(
        role_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "role:reviewer instructions")
    );
    assert!(
        role_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "02-review-only.md")
    );
    assert!(
        !role_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "03-skip.md")
    );
    assert!(
        !role_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "implement" && matches!(r.source, ItemSource::Zaino { .. }))
    );
    assert!(
        !role_report
            .at_start_rows
            .iter()
            .any(|r| r.name == "blocked-mcp")
    );
    let expected_role_sum: usize = role_report
        .at_start_rows
        .iter()
        .map(|r| r.tokens.numeric_or_zero())
        .sum();
    for report in [&default_report, &role_report] {
        assert!(
            report
                .at_start_rows
                .iter()
                .any(|row| row.name == "display" && row.tokens.numeric_or_zero() > 0)
        );
    }
    assert_eq!(role_report.at_start_tokens, expected_role_sum);
}

#[test]
fn mcp_probing_caches_outside_store_and_handles_unreachable_servers() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    fs::write(
        store_root.as_path().join("mcp").join("ok-mcp.toml"),
        "command = \"ok-server\"\n",
    )
    .expect("write ok-mcp");
    fs::write(
        store_root.as_path().join("mcp").join("down-mcp.toml"),
        "url = \"https://offline.invalid/mcp\"\n",
    )
    .expect("write down-mcp");
    generate_mcp_fixture(&tmp, &machine);

    let work_dir = tmp.path().join("repo");
    fs::create_dir_all(&work_dir).expect("create repo");

    let prober = FakeMcpProber::new(BTreeMap::from([
        ("ok-mcp".to_owned(), Ok(250)),
        (
            "down-mcp".to_owned(),
            Err("connection refused (offline)".to_owned()),
        ),
    ]));

    let first = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("first evaluation");

    assert_eq!(prober.call_count(), 2);
    assert!(first.has_unknown_tokens);
    let ok_row = first
        .at_start_rows
        .iter()
        .find(|r| r.name == "ok-mcp")
        .expect("ok-mcp row");
    assert_eq!(ok_row.tokens, TokenEstimate::Exact(250));

    let down_row = first
        .at_start_rows
        .iter()
        .find(|r| r.name == "down-mcp")
        .expect("down-mcp row");
    assert!(matches!(down_row.tokens, TokenEstimate::Unknown { .. }));

    // Cache file must live outside ~/.zaino
    let cache_path = paths.data_dir().join("mcp-schema-cache.json");
    assert!(cache_path.is_file());
    assert!(!store_root.as_path().join("mcp-schema-cache.json").exists());

    // Second run uses cached ok-mcp and only probes uncached down-mcp
    let second = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("second evaluation");
    assert_eq!(prober.call_count(), 3);
    assert_eq!(
        second
            .at_start_rows
            .iter()
            .find(|r| r.name == "ok-mcp")
            .expect("ok-mcp")
            .tokens,
        TokenEstimate::Exact(250)
    );
}

#[test]
fn claude_project_discovery_resolves_at_imports_and_flags_home_leak() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    init_store(paths.store_root()).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    // ~/.claude/CLAUDE.md under $HOME -> Leak
    let home_claude = paths.home_dir().join(".claude");
    fs::create_dir_all(&home_claude).expect("create ~/.claude");
    fs::write(home_claude.join("CLAUDE.md"), "Home leak rule.\n")
        .expect("write ~/.claude/CLAUDE.md");
    let leak_skill = home_claude.join("skills").join("leaky-skill");
    fs::create_dir_all(&leak_skill).expect("create ~/.claude/skills/leaky-skill");
    fs::write(
        leak_skill.join("SKILL.md"),
        "---\nname: leaky-skill\ndescription: Leaked home skill.\n---\nLeaked skill body.\n",
    )
    .expect("write leak skill");

    // Project under $HOME/work/sub
    let repo_dir = paths.home_dir().join("work");
    let sub_dir = repo_dir.join("sub");
    fs::create_dir_all(sub_dir.join("docs")).expect("create sub/docs");
    fs::create_dir_all(repo_dir.join(".claude").join("rules")).expect("create .claude/rules");

    fs::write(
        sub_dir.join("CLAUDE.md"),
        "Project instructions.\n@docs/imported.md\n",
    )
    .expect("write sub/CLAUDE.md");
    fs::write(
        sub_dir.join("docs").join("imported.md"),
        "Imported guide content.\n",
    )
    .expect("write imported.md");
    fs::write(
        repo_dir.join(".claude").join("rules").join("scoped.md"),
        "---\npaths: [\"src/**\"]\n---\nScoped project rule.\n",
    )
    .expect("write scoped.md");
    fs::write(
        repo_dir.join(".claude").join("settings.local.json"),
        r#"{"permissions": {"allow": ["Bash(cargo test*)"]}}"#,
    )
    .expect("write settings.local.json");

    let prober = FakeMcpProber::new(BTreeMap::new());
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &sub_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate claude project");

    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| r.name == "CLAUDE.md" && matches!(r.source, ItemSource::Project))
    );
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| r.name == "@docs/imported.md" && matches!(r.source, ItemSource::Project))
    );
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| r.name == ".claude/settings.local.json"
                && r.category == ConfigCategory::Policy
                && matches!(r.source, ItemSource::Project))
    );
    assert!(
        report
            .on_demand_rows
            .iter()
            .any(|r| r.name == "scoped.md" && matches!(r.source, ItemSource::Project))
    );
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| r.name == "~/.claude/CLAUDE.md"
                && matches!(r.source, ItemSource::Leak { .. }))
    );
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| r.name == "~/.claude/skills/leaky-skill"
                && matches!(r.source, ItemSource::Leak { .. })
                && r.tokens
                    == TokenEstimate::Exact(estimate_tokens("leaky-skill\nLeaked home skill.")))
    );
    assert!(report.on_demand_rows.iter().any(|r| {
        r.name == "~/.claude/skills/leaky-skill"
            && matches!(r.source, ItemSource::Leak { .. })
            && r.tokens == TokenEstimate::Exact(estimate_tokens("Leaked skill body.\n"))
    }));
}

#[test]
fn effective_project_paths_have_no_windows_verbatim_prefix() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    init_store(paths.store_root()).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    let project = tmp.path().join("project");
    let skill_dir = project.join(".claude").join("skills").join("demo");
    fs::create_dir_all(&skill_dir).expect("create project skill");
    fs::write(project.join("CLAUDE.md"), "Project rules.\n").expect("write CLAUDE.md");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo\ndescription: Demo skill.\n---\nSkill body.\n",
    )
    .expect("write skill");

    let prober = FakeMcpProber::new(BTreeMap::new());
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &project,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate project");

    let rows: Vec<_> = report
        .at_start_rows
        .iter()
        .chain(report.on_demand_rows.iter())
        .collect();
    assert!(
        rows.iter()
            .any(|row| row.name == "CLAUDE.md" && matches!(row.source, ItemSource::Project)),
        "missing project rules row: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.name == "demo" && matches!(row.source, ItemSource::Project)),
        "missing project skill row: {rows:?}"
    );
    for row in rows {
        assert!(
            !row.path.starts_with(r"\\?\"),
            "row path kept the Windows verbatim prefix: {}",
            row.path
        );
    }

    let mut out = Vec::new();
    format_effective_config(&report, &mut out).expect("format report");
    let text = String::from_utf8(out).expect("utf8");
    assert!(
        !text.contains(r"\\?\"),
        "CLI output kept the Windows verbatim prefix: {text}"
    );
}

#[test]
fn claude_home_leak_excludes_manifest_managed_files() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    fs::write(
        store_root.as_path().join("rules").join("managed.md"),
        "Managed rule.\n",
    )
    .expect("write managed rule");
    let skill_dir = store_root.as_path().join("skills").join("home-skill");
    fs::create_dir_all(&skill_dir).expect("create store skill dir");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\ndescription: Managed home skill.\n---\nManaged skill body.\n",
    )
    .expect("write store skill");

    run_generate_with_options(&paths, &machine, &GenerateOptions::default())
        .expect("generate native files");

    let manifest_raw =
        fs::read_to_string(paths.state_manifest_path()).expect("read state manifest");
    let manifest = StateManifest::from_json_str(&manifest_raw).expect("parse state manifest");

    let prober = FakeMcpProber::new(BTreeMap::new());
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: paths.home_dir(),
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate under home");

    let all_rows = report
        .at_start_rows
        .iter()
        .chain(report.on_demand_rows.iter());
    for path in manifest.entries.keys() {
        let leak_rows = all_rows
            .clone()
            .filter(|row| {
                let row_path = std::fs::canonicalize(&row.path)
                    .unwrap_or_else(|_| std::path::PathBuf::from(&row.path));
                row_path == *path && matches!(row.source, ItemSource::Leak { .. })
            })
            .count();
        assert_eq!(
            leak_rows,
            0,
            "managed file {} was reported as a Leak",
            path.display()
        );
    }

    let managed_rule = std::fs::canonicalize(
        paths
            .home_dir()
            .join(".claude")
            .join("rules")
            .join("managed.md"),
    )
    .expect("canonical managed rule");
    let rule_rows = all_rows
        .filter(|row| {
            std::fs::canonicalize(&row.path).unwrap_or_else(|_| std::path::PathBuf::from(&row.path))
                == managed_rule
        })
        .count();
    assert_eq!(rule_rows, 1, "managed rule should appear exactly once");
}

#[test]
fn unknown_policy_reports_error_naming_policy() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    fs::write(
        store_root.as_path().join("roles").join("broken.toml"),
        "name = \"Broken\"\npolicy = \"missing-policy\"\n",
    )
    .expect("write broken role");

    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).expect("create work dir");
    let prober = FakeMcpProber::new(BTreeMap::new());

    let err = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: Some("broken"),
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect_err("unknown policy must fail");

    assert!(
        matches!(err, StatusError::UnknownPolicy { ref policy } if policy == "missing-policy"),
        "unexpected error: {err}"
    );
}

#[test]
fn effective_policy_id_matches_role_and_default_for_each_harness() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    fs::write(
        store_root.as_path().join("roles").join("asker.toml"),
        "name = \"Asker\"\npolicy = \"ask-writes\"\n",
    )
    .expect("write asker role");
    fs::write(
        store_root
            .as_path()
            .join("policies")
            .join("ask-writes.toml"),
        "mode = \"plan\"\n",
    )
    .expect("write ask-writes policy");
    fs::write(
        store_root
            .as_path()
            .join("policies")
            .join("default-writes.toml"),
        "mode = \"accept_edits\"\n",
    )
    .expect("write default-writes policy");
    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"default-writes\"\n",
    )
    .expect("write settings");

    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).expect("create work dir");
    let prober = FakeMcpProber::new(BTreeMap::new());
    for harness in [Harness::Claude, Harness::Agy] {
        for (role, expected) in [
            (Some("asker"), "ask-writes"),
            (None, "default-writes"),
            (Some("Default"), "default-writes"),
        ] {
            let report = evaluate_effective_config(
                &paths,
                &machine,
                &EffectiveConfigRequest {
                    dir: &work_dir,
                    harness,
                    role,
                    machine_role: None,
                    probe_project_mcp: false,
                },
                &prober,
            )
            .expect("evaluate effective config");
            assert_eq!(
                report.policy_id, expected,
                "{harness:?} role {role:?} policy"
            );
            assert_eq!(
                report
                    .at_start_rows
                    .iter()
                    .any(|row| row.name == format!("policy:{expected}")),
                harness == Harness::Claude,
                "{harness:?} policy row"
            );
        }
    }
}

#[test]
fn agy_project_discovery_stops_at_git_root_and_ignores_mcp_json() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    init_store(paths.store_root()).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    // Outside git root (must NOT be loaded)
    let outer = tmp.path().join("outer");
    let repo = outer.join("repo");
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).expect("create nested dir");
    fs::create_dir_all(repo.join(".git")).expect("create .git dir");
    fs::create_dir_all(repo.join(".gemini").join("rules")).expect("create .gemini/rules");
    fs::create_dir_all(repo.join(".agents").join("skills").join("proj-skill"))
        .expect("create .agents/skills");

    fs::write(outer.join("AGENTS.md"), "Outer agents should not load.\n").expect("write outer");
    fs::write(repo.join("AGENTS.md"), "Repo agents.\n").expect("write repo AGENTS.md");
    fs::write(sub.join("CLAUDE.md"), "Subdir CLAUDE.md for agy.\n").expect("write sub CLAUDE.md");
    fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"ignored-mcp":{"command":"echo"}}}"#,
    )
    .expect("write .mcp.json");
    fs::write(
        repo.join(".gemini").join("rules").join("model-dec.md"),
        "---\ntrigger: model_decision\ndescription: When editing TS\n---\nTS guidance.\n",
    )
    .expect("write model-dec.md");
    fs::write(
        repo.join(".agents")
            .join("skills")
            .join("proj-skill")
            .join("SKILL.md"),
        "---\ndescription: Project agy skill.\n---\nSkill body.\n",
    )
    .expect("write proj-skill");

    let prober = FakeMcpProber::new(BTreeMap::new());
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &sub,
            harness: Harness::Agy,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate agy project");

    let outer_agents = outer.join("AGENTS.md");
    assert!(
        !report
            .at_start_rows
            .iter()
            .any(|r| std::path::Path::new(&r.path) == outer_agents)
    );
    assert!(!report.at_start_rows.iter().any(|r| r.name == "ignored-mcp"));
    assert!(report.at_start_rows.iter().any(|r| r.name == "AGENTS.md"));
    assert!(report.at_start_rows.iter().any(|r| r.name == "CLAUDE.md"));
    assert!(
        report
            .on_demand_rows
            .iter()
            .any(|r| r.name == "model-dec.md")
    );
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| r.name == "proj-skill" && matches!(r.source, ItemSource::Project))
    );
}

#[test]
fn agy_status_skips_policy_row_and_tokens_keeps_hooks() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    init_store(paths.store_root()).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    fs::write(
        paths
            .store_root()
            .as_path()
            .join("hooks")
            .join("guard.toml"),
        "event = \"PreToolUse\"\ncommand = \"echo guard\"\n",
    )
    .expect("write hook");

    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).expect("create work dir");

    let prober = FakeMcpProber::new(BTreeMap::new());
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Agy,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate agy");

    assert!(
        !report
            .at_start_rows
            .iter()
            .any(|r| r.name.starts_with("policy:")),
        "agy must not list a permission policy: {:?}",
        report
            .at_start_rows
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
    );
    assert!(report.at_start_rows.iter().any(|r| r.name == "hook:guard"));

    // at_start_tokens must equal the visible rows, so no hidden policy tokens.
    let expected: usize = report
        .at_start_rows
        .iter()
        .map(|r| r.tokens.numeric_or_zero())
        .sum();
    assert_eq!(report.at_start_tokens, expected);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear status fixture covering overrides, drift, and missing directories (152/150 lines)"
)]
fn overrides_unmanaged_drift_and_missing_dir_states_reported_clearly() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    fs::write(
        store_root.as_path().join("rules").join("managed.md"),
        "Managed rule.\n",
    )
    .expect("write managed.md");
    let store_skill_dir = store_root.as_path().join("skills").join("shared-skill");
    fs::create_dir_all(&store_skill_dir).expect("create store skill dir");
    fs::write(
        store_skill_dir.join("SKILL.md"),
        "---\ndescription: Store version.\n---\nStore body.\n",
    )
    .expect("write store skill");
    fs::write(
        store_root.as_path().join("mcp").join("shared-mcp.toml"),
        "command = \"store-mcp\"\n",
    )
    .expect("write store mcp");

    // Generate native files + manifest, then hand-edit managed.md to create Drift and add an Unmanaged rule
    run_generate_with_options(&paths, &machine, &GenerateOptions::default())
        .expect("generate native files");
    let native_managed = paths
        .home_dir()
        .join(".claude")
        .join("rules")
        .join("managed.md");
    fs::write(&native_managed, "Hand-edited drifted rule.\n").expect("edit managed.md");
    fs::write(
        paths
            .home_dir()
            .join(".claude")
            .join("rules")
            .join("handwritten.md"),
        "Unmanaged rule.\n",
    )
    .expect("write unmanaged rule");

    // Project directory with same-name skill and MCP
    let proj_dir = tmp.path().join("proj");
    fs::create_dir_all(proj_dir.join(".claude").join("skills").join("shared-skill"))
        .expect("create project skill dir");
    fs::write(
        proj_dir
            .join(".claude")
            .join("skills")
            .join("shared-skill")
            .join("SKILL.md"),
        "---\ndescription: Project override.\n---\nProject body.\n",
    )
    .expect("write project skill");
    fs::write(
        proj_dir.join(".mcp.json"),
        r#"{"mcpServers":{"shared-mcp":{"command":"proj-mcp"}}}"#,
    )
    .expect("write project .mcp.json");

    let prober = FakeMcpProber::new(BTreeMap::from([("shared-mcp".to_owned(), Ok(64))]));
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &proj_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: true,
        },
        &prober,
    )
    .expect("evaluate overrides and drift");

    assert!(report.at_start_rows.iter().any(|r| {
        r.name == "managed.md" && matches!(r.source, ItemSource::Zaino { drifted: true, .. })
    }));
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| { r.name == "handwritten.md" && matches!(r.source, ItemSource::Unmanaged) })
    );
    assert!(report.at_start_rows.iter().any(|r| {
        r.name == "shared-skill"
            && matches!(
                r.source,
                ItemSource::Zaino {
                    overridden_by_project: true,
                    ..
                }
            )
    }));
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| { r.name == "shared-skill" && matches!(r.source, ItemSource::Project) })
    );
    assert!(report.at_start_rows.iter().any(|r| {
        r.name == "shared-mcp"
            && matches!(
                r.source,
                ItemSource::Zaino {
                    overridden_by_project: true,
                    ..
                }
            )
    }));
    assert!(
        report
            .at_start_rows
            .iter()
            .any(|r| { r.name == "shared-mcp" && matches!(r.source, ItemSource::Project) })
    );

    // Missing directory + harness not installed formatting
    let missing_dir = tmp.path().join("does-not-exist");
    let missing_report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &missing_dir,
            harness: Harness::Agy,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("missing dir should still return report");
    assert!(missing_report.directory_issue.is_some());

    // Restricted PATH in the child process makes the missing-Harness notice deterministic.
    let empty_path = tmp.path().join("empty-path");
    fs::create_dir_all(&empty_path).expect("create empty PATH dir");
    let missing_out = daemon_cmd(&tmp)
        .env("PATH", &empty_path)
        .env(ENV_MACHINE, "workstation")
        .args(["status"])
        .arg(&missing_dir)
        .args(["--harness", "agy"])
        .output()
        .expect("run status with restricted PATH");
    assert!(
        missing_out.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&missing_out.stderr)
    );
    let missing_text = stdout_text(&missing_out);
    assert!(
        missing_text.contains("is not installed on this Machine"),
        "expected missing-Harness notice in:\n{missing_text}"
    );

    let mut formatted = Vec::new();
    format_effective_config(&missing_report, &mut formatted).expect("format report");
    let text = String::from_utf8_lossy(&formatted);
    assert!(text.contains("Directory unavailable:"));
    assert!(text.contains("AT START"));
    assert!(text.contains("ON DEMAND"));
}

#[test]
fn project_skill_override_uses_the_native_directory_name() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = test_paths(&tmp);
    let store_root = paths.store_root();
    init_store(store_root).expect("init store");
    let machine = MachineName::new("workstation").expect("machine");

    // Store directory name differs from the native name recorded in frontmatter.
    let store_skill_dir = store_root.as_path().join("skills").join("shared-skill-agy");
    fs::create_dir_all(&store_skill_dir).expect("create store skill dir");
    fs::write(
        store_skill_dir.join("SKILL.md"),
        "---\nname: shared-skill\nharnesses: [claude]\nnative_name: shared-skill\n---\n\n# Variant\n",
    )
    .expect("write store skill");

    let proj_dir = tmp.path().join("proj");
    let project_skill_dir = proj_dir.join(".claude").join("skills").join("shared-skill");
    fs::create_dir_all(&project_skill_dir).expect("create project skill dir");
    fs::write(
        project_skill_dir.join("SKILL.md"),
        "---\ndescription: Project override.\n---\n\nProject body.\n",
    )
    .expect("write project skill");

    let prober = FakeMcpProber::new(BTreeMap::new());
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &proj_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate effective config");

    assert!(
        report.at_start_rows.iter().any(|row| {
            row.name == "shared-skill"
                && matches!(
                    row.source,
                    ItemSource::Zaino {
                        overridden_by_project: true,
                        ..
                    }
                )
        }),
        "Store skill must be marked overridden by the project skill with its native name: {:?}",
        report.at_start_rows
    );
}

#[test]
fn cli_status_boundary_covers_default_role_project_leak_overrides_and_unreachable_mcp() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store_root = tmp.path().join(".zaino");
    fs::write(
        store_root.join("roles").join("explorer.toml"),
        "name = \"Explorer\"\npolicy = \"readonly-audit\"\ninstructions = \"Read only.\"\n",
    )
    .expect("write role");
    fs::write(
        store_root.join("mcp").join("unreachable-remote.toml"),
        "url = \"https://offline.invalid/mcp\"\n",
    )
    .expect("write unreachable mcp");
    fs::create_dir_all(tmp.path().join(".claude")).expect("create ~/.claude");
    fs::write(tmp.path().join(".claude").join("CLAUDE.md"), "Leak.\n").expect("write leak");

    let proj = tmp.path().join("workspace");
    fs::create_dir_all(&proj).expect("create workspace");
    fs::write(proj.join("CLAUDE.md"), "Workspace rule.\n").expect("write workspace CLAUDE.md");

    let default_out = daemon_cmd(&tmp)
        .args(["status"])
        .arg(&proj)
        .args(["--harness", "claude"])
        .output()
        .expect("run status default");
    assert!(default_out.status.success());
    let default_stdout = stdout_text(&default_out);
    assert!(default_stdout.contains("Summary: ≈"));
    assert!(default_stdout.contains("AT START"));
    assert!(default_stdout.contains("ON DEMAND"));
    assert!(default_stdout.contains("[Leak]"));
    assert!(default_stdout.contains("≈? (0)"));
    assert!(default_stdout.contains("hint:"));

    let role_out = daemon_cmd(&tmp)
        .args(["status"])
        .arg(&proj)
        .args(["--harness", "claude", "--role", "explorer"])
        .output()
        .expect("run status role");
    assert!(role_out.status.success());
    let role_stdout = stdout_text(&role_out);
    assert!(role_stdout.contains("role: explorer"));
    assert!(role_stdout.contains("Preview."));
    assert!(role_stdout.contains("policy:readonly-audit"));
    assert!(role_stdout.contains("role:explorer instructions"));
}

#[tokio::test]
async fn project_mcp_servers_are_not_spawned_without_probe_flag() -> anyhow::Result<()> {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let proj = tmp.path().join("workspace");
    fs::create_dir_all(&proj).expect("create workspace");
    let marker = tmp.path().join("project-mcp-ran");
    let (command, args) = probe_fixture_command(
        r#"printf 'ran\n' >> "$ZAINO_TEST_MCP_OUTPUT""#,
        "echo ran>>%ZAINO_TEST_MCP_OUTPUT%",
    );
    let mcp = serde_json::json!({
        "mcpServers": {
            "untrusted-mcp": {
                "command": command,
                "args": args,
                "env": { "ZAINO_TEST_MCP_OUTPUT": marker },
            }
        }
    });
    fs::write(proj.join(".mcp.json"), mcp.to_string()).expect("write project .mcp.json");

    let without_flag = daemon_cmd(&tmp)
        .args(["status"])
        .arg(&proj)
        .args(["--harness", "claude"])
        .output()
        .expect("run status without flag");
    assert!(without_flag.status.success());
    assert!(
        !marker.exists(),
        "Project MCP command ran without --probe-project-mcp"
    );
    let without_stdout = stdout_text(&without_flag);
    assert!(
        without_stdout.contains("Project MCP server not probed (untrusted)"),
        "missing untrusted hint in:\n{without_stdout}"
    );

    let with_flag = daemon_cmd(&tmp)
        .args(["status"])
        .arg(&proj)
        .args(["--harness", "claude", "--probe-project-mcp"])
        .output()
        .expect("run status with flag");
    assert!(with_flag.status.success());
    assert_eq!(
        fs::read_to_string(&marker)?.replace("\r\n", "\n"),
        "ran\n",
        "CLI launch count"
    );
    fs::remove_file(&marker)?;

    let store = tmp.path().join(".zaino");
    fs::write(store.join(".mcp.json"), mcp.to_string())?;
    let from_store = daemon_cmd(&tmp)
        .arg("status")
        .arg(&store)
        .args(["--harness", "claude", "--probe-project-mcp"])
        .output()?;
    assert!(from_store.status.success());
    assert!(stdout_text(&from_store).contains("configured and approved through the Store"));
    assert!(!marker.exists(), "Project opt-in ran a Store file");

    super::websocket::assert_project_probe_opt_in(&proj, &marker).await?;
    Ok(())
}

fn status_with_broken_claude_hook(harness: &str) -> anyhow::Result<String> {
    let tmp = TempDir::new()?;
    let (paths, machine) = mcp_status_paths(&tmp);
    let hooks = paths.store_root().as_path().join("hooks");
    fs::write(
        hooks.join("broken.toml"),
        "harnesses=['claude']\nevent='PreToolUse'\ntool='shell'\n[command]\nruntime='node'\nscript='missing.js'",
    )?;
    fs::write(
        hooks.join("guard.toml"),
        "harnesses=['agy']\nevent='PreToolUse'\ntool='shell'\ncommand='echo guard'",
    )?;
    let work = tmp.path().join("work");
    fs::create_dir(&work)?;
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, machine.as_str())
        .arg("status")
        .arg(&work)
        .args(["--harness", harness])
        .output()?;
    assert!(out.status.success(), "{out:?}");
    Ok(stdout_text(&out))
}

#[test]
fn broken_claude_hook_does_not_hide_pending_agy_hook() -> anyhow::Result<()> {
    let report = status_with_broken_claude_hook("agy")?;
    assert!(
        report.contains("hook:guard") && report.contains("Store hook pending approval"),
        "{report}"
    );
    Ok(())
}

#[test]
fn broken_claude_hook_reports_unchecked_approval() -> anyhow::Result<()> {
    let report = status_with_broken_claude_hook("claude")?;
    assert!(
        report.contains("hook:broken")
            && report.contains("Store hook approval not checked: Zaino could not plan this hook"),
        "{report}"
    );
    Ok(())
}

#[test]
fn approval_limits_script_status() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let (paths, machine) = mcp_status_paths(&tmp);
    let hooks = paths.store_root().as_path().join("hooks");
    fs::create_dir_all(hooks.join("scripts"))?;
    fs::write(hooks.join("scripts/guard.js"), "throw Error()")?;
    fs::write(
        hooks.join("guard.toml"),
        "event='PreToolUse'\ntool='shell'\n[command]\nruntime='node'\nscript='guard.js'",
    )?;
    let work = tmp.path().join("work");
    fs::create_dir(&work)?;
    for pending in [true, false] {
        for name in ["claude", "agy"] {
            let out = daemon_cmd(&tmp)
                .env(ENV_MACHINE, machine.as_str())
                .arg("status")
                .arg(&work)
                .args(["--harness", name])
                .output()?;
            let report = stdout_text(&out);
            assert!(
                out.status.success() && report.contains("hook:guard"),
                "{out:?}"
            );
            assert_eq!(
                report.contains("Store hook pending approval"),
                pending,
                "{name}: {report}"
            );
        }
        if pending {
            assert!(!paths.data_dir().join("command-approvals.json").exists());
            generate_mcp_fixture(&tmp, &machine);
        }
    }
    Ok(())
}

#[test]
fn effective_store_mcp_requires_machine_approval_before_spawn() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let (paths, machine) = mcp_status_paths(&tmp);
    let work = tmp.path().join("work");
    fs::create_dir(&work)?;
    let marker = tmp.path().join("store-mcp-ran");
    let (command, args) = probe_fixture_command(
        r#"printf ran > "$ZAINO_TEST_MCP_OUTPUT""#,
        "echo ran>%ZAINO_TEST_MCP_OUTPUT%",
    );
    fs::write(
        paths.store_root().as_path().join("mcp/marker.toml"),
        format!(
            "command = {command:?}\nargs = {}\n[env]\nZAINO_TEST_MCP_OUTPUT = {}\n",
            json!(args),
            json!(marker)
        ),
    )?;
    let effective = |harness: &str| {
        daemon_cmd(&tmp)
            .env(ENV_MACHINE, machine.as_str())
            .arg("status")
            .arg(&work)
            .args(["--harness", harness, "--probe-project-mcp"])
            .output()
    };
    for harness in ["claude", "agy"] {
        let pending = effective(harness)?;
        assert!(pending.status.success());
        assert!(stdout_text(&pending).contains("pending approval"));
        assert!(!marker.exists(), "{harness} Store MCP ran without approval");
    }
    assert!(!paths.data_dir().join("command-approvals.json").exists());
    generate_mcp_fixture(&tmp, &machine);
    for harness in ["claude", "agy"] {
        let approved = effective(harness)?;
        assert!(approved.status.success());
        assert!(!stdout_text(&approved).contains("pending approval"));
        assert_eq!(fs::read_to_string(&marker)?.trim(), "ran");
        fs::remove_file(&marker)?;
    }
    let mcp_path = paths.store_root().as_path().join("mcp/marker.toml");
    let moved_marker = tmp.path().join("changed-marker");
    let updated = fs::read_to_string(&mcp_path)?
        .replace(&json!(marker).to_string(), &json!(moved_marker).to_string());
    fs::write(mcp_path, updated)?;
    let pending = effective("claude")?;
    assert!(pending.status.success());
    assert!(stdout_text(&pending).contains("pending approval"));
    assert!(!moved_marker.exists());
    Ok(())
}

#[test]
fn mcp_probe_child_does_not_inherit_unrelated_parent_env() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store_root = tmp.path().join(".zaino");
    let dump = tmp.path().join("child-env.txt");
    let (command, args) = probe_fixture_command(
        r#"if [ -n "${PATH:-}" ] && [ -z "${ZAINO_TEST_UNRELATED_SECRET+x}" ]; then printf isolated; else printf unexpected; fi > "$ZAINO_TEST_MCP_OUTPUT""#,
        "if defined PATH (if not defined ZAINO_TEST_UNRELATED_SECRET (echo isolated>%ZAINO_TEST_MCP_OUTPUT%) else (echo unexpected>%ZAINO_TEST_MCP_OUTPUT%)) else (echo unexpected>%ZAINO_TEST_MCP_OUTPUT%)",
    );
    let args = serde_json::json!(args);
    let dump_path = serde_json::json!(dump);
    fs::write(
        store_root.join("mcp").join("env-dump.toml"),
        format!(
            "command = \"{command}\"\nargs = {args}\n[env]\nZAINO_TEST_MCP_OUTPUT = {dump_path}\n"
        ),
    )
    .expect("write env-dump mcp");
    generate_mcp_fixture(&tmp, &MachineName::new("workstation").expect("machine"));

    let work = tmp.path().join("work");
    fs::create_dir_all(&work).expect("create work");

    let out = daemon_cmd(&tmp)
        .env("ZAINO_TEST_UNRELATED_SECRET", "super-secret-value")
        .args(["status"])
        .arg(&work)
        .args(["--harness", "claude"])
        .output()
        .expect("run status");
    assert!(
        out.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let dumped = fs::read_to_string(&dump).expect("read child env dump");
    assert_eq!(
        dumped.trim(),
        "isolated",
        "child must inherit PATH only from the test variables allowed by the probe"
    );
}

fn probe_fixture_command<'a>(unix: &'a str, windows: &'a str) -> (&'static str, Vec<&'a str>) {
    if cfg!(windows) {
        ("cmd.exe", vec!["/D", "/C", windows])
    } else {
        ("sh", vec!["-c", unix])
    }
}

// On Windows the `directories` crate ignores `HOME` (Known Folder API), so `ZAINO_HOME`-free
// sandboxing via `HOME` is only isolated on Unix.
#[cfg(unix)]
#[test]
fn status_and_drift_honor_claude_config_dir_without_zaino_home() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let proj = tmp.path().join("proj");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&proj).expect("create proj");

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .env_remove(ENV_HOME)
            .env_remove(ENV_STORE_DIR)
            .env_remove(ENV_CONFIG_DIR)
            .env_remove(ENV_DATA_DIR)
            .env_remove(ENV_MACHINE)
            .env_remove(ENV_ROLE)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", &home)
            .env(ENV_NATIVE_CONFIG_DIR, &cc)
            .args(args)
            .output()
            .expect("run zaino-daemon")
    };

    let init_out = run(&["init", "--machine", "workstation"]);
    assert!(
        init_out.status.success(),
        "{}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let store = home.join(".zaino");
    fs::write(
        store.join("rules/root.md"),
        "---\nroot: true\n---\n\nRoot.\n",
    )
    .expect("write root rule");
    fs::write(
        store.join("mcp/context7.toml"),
        "command = \"npx\"\nargs = [\"-y\", \"@upstash/context7-mcp\"]\n",
    )
    .expect("write mcp");

    let pending = run(&["generate"]);
    assert!(pending.status.success());
    assert!(String::from_utf8_lossy(&pending.stderr).contains("Pending approval"));
    assert!(run(&["approve", "--all", "--yes"]).status.success());
    let gen_out = run(&["generate"]);
    assert!(
        gen_out.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_out.stderr)
    );

    let proj_str = proj.display().to_string();
    let status_out = run(&["status", &proj_str, "--harness", "claude"]);
    assert!(
        status_out.status.success(),
        "{}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let stdout = stdout_text(&status_out);
    assert!(
        stdout.contains(&cc.join("CLAUDE.md").display().to_string()),
        "missing cc/CLAUDE.md in status:\n{stdout}"
    );
    assert!(
        stdout.contains(&cc.join(".claude.json").display().to_string()),
        "missing cc/.claude.json in status:\n{stdout}"
    );

    // Modify <cc>/.claude.json mcpServers and confirm Drift detection works on <cc>/.claude.json.
    let drifted_json = r#"{"mcpServers":{"context7":{"command":"drifted-bin"}}}"#;
    fs::write(cc.join(".claude.json"), drifted_json).expect("drift cc/.claude.json");

    let drifted_gen = run(&["generate"]);
    assert!(
        drifted_gen.status.success(),
        "{}",
        String::from_utf8_lossy(&drifted_gen.stderr)
    );
    let drifted_gen_stdout = stdout_text(&drifted_gen);
    assert!(
        drifted_gen_stdout.contains("drifted")
            && drifted_gen_stdout.contains(&cc.join(".claude.json").display().to_string()),
        "expected cc/.claude.json drift in generate output:\n{drifted_gen_stdout}"
    );
    assert_eq!(
        fs::read_to_string(cc.join(".claude.json")).expect("read drifted cc/.claude.json"),
        drifted_json
    );
}

// On Windows the `directories` crate ignores `HOME` (Known Folder API), so `ZAINO_HOME`-free
// sandboxing via `HOME` is only isolated on Unix.
#[cfg(unix)]
#[test]
fn claude_home_leak_still_reported_when_separate_claude_config_dir_manages_same_file() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let proj = home.join("work");
    fs::create_dir_all(home.join(".claude")).expect("create home/.claude");
    fs::create_dir_all(&proj).expect("create proj");
    fs::write(home.join(".claude/CLAUDE.md"), "Home leak rule.\n")
        .expect("write unmanaged home/.claude/CLAUDE.md");

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .env_remove(ENV_HOME)
            .env_remove(ENV_STORE_DIR)
            .env_remove(ENV_CONFIG_DIR)
            .env_remove(ENV_DATA_DIR)
            .env_remove(ENV_MACHINE)
            .env_remove(ENV_ROLE)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", &home)
            .env(ENV_NATIVE_CONFIG_DIR, &cc)
            .args(args)
            .output()
            .expect("run zaino-daemon")
    };

    let init_out = run(&["init", "--machine", "workstation"]);
    assert!(
        init_out.status.success(),
        "{}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    fs::write(
        home.join(".zaino/rules/root.md"),
        "---\nroot: true\n---\n\nManaged.\n",
    )
    .expect("write root rule");

    let gen_out = run(&["generate"]);
    assert!(
        gen_out.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_out.stderr)
    );
    assert!(cc.join("CLAUDE.md").is_file());

    let proj_str = proj.display().to_string();
    let status_out = run(&["status", &proj_str, "--harness", "claude"]);
    assert!(
        status_out.status.success(),
        "{}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let stdout = stdout_text(&status_out);
    assert!(
        stdout.contains("~/.claude/CLAUDE.md") && stdout.contains("[Leak]"),
        "expected [Leak] row for unmanaged ~/.claude/CLAUDE.md:\n{stdout}"
    );
}

#[expect(clippy::expect_used, reason = "test helper")]
fn mcp_status_paths(tmp: &TempDir) -> (DaemonPaths, MachineName) {
    let paths = test_paths(tmp);
    init_store(paths.store_root()).expect("init store");
    (paths, MachineName::new("workstation").expect("machine"))
}

#[expect(clippy::expect_used, reason = "test helper")]
fn write_store_mcp(paths: &DaemonPaths, name: &str) {
    fs::write(
        paths
            .store_root()
            .as_path()
            .join("mcp")
            .join(format!("{name}.toml")),
        format!("command = \"{name}-command\"\n"),
    )
    .expect("write store mcp");
}

#[expect(clippy::expect_used, reason = "test helper")]
fn generate_mcp_fixture(tmp: &TempDir, machine: &MachineName) {
    let output = super::with_fixture_approval(
        daemon_cmd(tmp)
            .env(ENV_MACHINE, machine.as_str())
            .arg("generate"),
        daemon_cmd(tmp),
    )
    .expect("generate native MCP fixtures");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn claude_mcp_rows<'a>(
    report: &'a zaino_daemon::EffectiveConfigReport,
    name: &str,
) -> Vec<&'a zaino_daemon::EffectiveConfigRow> {
    report
        .at_start_rows
        .iter()
        .chain(report.on_demand_rows.iter())
        .filter(|row| row.name == name)
        .collect()
}

#[test]
fn generated_claude_mcp_server_listed_once_as_zaino() {
    let tmp = TempDir::new().expect("temp dir");
    let (paths, machine) = mcp_status_paths(&tmp);
    write_store_mcp(&paths, "echo");
    generate_mcp_fixture(&tmp, &machine);

    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).expect("create work dir");
    let prober = FakeMcpProber::new(BTreeMap::from([("echo".to_owned(), Ok(42))]));
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate status");

    let rows = claude_mcp_rows(&report, "echo");
    assert_eq!(rows.len(), 1, "generated MCP server rows: {rows:?}");
    assert!(
        matches!(rows[0].source, ItemSource::Zaino { .. }),
        "generated MCP server must be Zaino, got {:?}",
        rows[0].source
    );
}

#[test]
fn hand_added_claude_mcp_server_stays_unmanaged() {
    let tmp = TempDir::new().expect("temp dir");
    let (paths, machine) = mcp_status_paths(&tmp);
    write_store_mcp(&paths, "echo");
    generate_mcp_fixture(&tmp, &machine);

    let claude_json = paths.native_override_paths().mcp_config_path;
    let mut cfg: Value = serde_json::from_str(
        &fs::read_to_string(&claude_json).expect("read generated .claude.json"),
    )
    .expect("parse .claude.json");
    cfg["mcpServers"]["hand-added"] = json!({ "command": "manual-command" });
    fs::write(
        &claude_json,
        serde_json::to_string_pretty(&cfg).expect("serialize .claude.json"),
    )
    .expect("write hand-added server");

    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).expect("create work dir");
    let prober = FakeMcpProber::new(BTreeMap::from([
        ("echo".to_owned(), Ok(42)),
        ("hand-added".to_owned(), Ok(7)),
    ]));
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate status");

    assert_eq!(
        claude_mcp_rows(&report, "echo").len(),
        1,
        "generated MCP server must not be duplicated"
    );
    let hand_added = claude_mcp_rows(&report, "hand-added");
    assert_eq!(hand_added.len(), 1, "hand-added rows: {hand_added:?}");
    assert_eq!(hand_added[0].source, ItemSource::Unmanaged);
}

#[test]
fn role_preview_exclude_mcp_hides_generated_claude_mcp_server() {
    let tmp = TempDir::new().expect("temp dir");
    let (paths, machine) = mcp_status_paths(&tmp);
    write_store_mcp(&paths, "excluded-mcp");
    write_store_mcp(&paths, "kept-mcp");
    fs::write(
        paths
            .store_root()
            .as_path()
            .join("roles")
            .join("reviewer.toml"),
        "name = \"Reviewer\"\nexclude_mcp = [\"excluded-mcp\"]\n",
    )
    .expect("write reviewer role");
    generate_mcp_fixture(&tmp, &machine);

    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).expect("create work dir");
    let prober = FakeMcpProber::new(BTreeMap::from([
        ("excluded-mcp".to_owned(), Ok(11)),
        ("kept-mcp".to_owned(), Ok(12)),
    ]));
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: &work_dir,
            harness: Harness::Claude,
            role: Some("reviewer"),
            machine_role: None,
            probe_project_mcp: false,
        },
        &prober,
    )
    .expect("evaluate role preview");

    assert!(
        claude_mcp_rows(&report, "excluded-mcp").is_empty(),
        "excluded MCP server must have no row"
    );
    let kept = claude_mcp_rows(&report, "kept-mcp");
    assert_eq!(kept.len(), 1, "kept MCP server rows: {kept:?}");
    assert!(matches!(kept[0].source, ItemSource::Zaino { .. }));
}

#[test]
fn native_mcp_pipeline_for_each_harness() -> anyhow::Result<()> {
    for harness in Harness::ALL {
        let tmp = TempDir::new()?;
        let (paths, machine) = mcp_status_paths(&tmp);
        let native = harness
            .import_layout(tmp.path(), &paths.native_override_paths())
            .mcp_config;
        fs::create_dir_all(
            native
                .parent()
                .ok_or_else(|| anyhow::anyhow!("missing native directory"))?,
        )?;
        let fixture = match harness {
            Harness::Claude => {
                r#"{"mcpServers":{"fixture":{"command":"fixture-runner"}},"foreign":true}"#
            }
            Harness::Agy => r#"{"mcpServers":{"fixture":{"command":"fixture-runner"}}}"#,
            Harness::Codex => {
                "foreign = true\n[mcp_servers.fixture]\ncommand = \"fixture-runner\"\n"
            }
            Harness::OpenCode => {
                r#"{"mcp":{"servers":{"fixture":{"type":"local","command":["fixture-runner"]}}},"foreign":true}"#
            }
        };
        fs::write(&native, fixture)?;
        let report = evaluate_effective_config(
            &paths,
            &machine,
            &EffectiveConfigRequest {
                dir: tmp.path(),
                harness,
                role: None,
                machine_role: None,
                probe_project_mcp: false,
            },
            &FakeMcpProber::new(BTreeMap::from([("fixture".to_owned(), Ok(7))])),
        )?;
        assert!(
            report
                .at_start_rows
                .iter()
                .any(|row| row.name == "fixture" && row.source == ItemSource::Unmanaged),
            "{harness}"
        );
        let run = |args: &[&str]| -> anyhow::Result<_> {
            let output = daemon_cmd(&tmp)
                .env(ENV_MACHINE, machine.as_str())
                .args(args)
                .output()?;
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{harness} {diagnostic}");
            assert!(!diagnostic.contains("Pending approval"), "{diagnostic}");
            Ok(())
        };
        run(&["import", "--non-interactive"])?;
        assert!(
            fs::read_to_string(tmp.path().join(".zaino/mcp/fixture.toml"))?
                .contains("fixture-runner")
        );
        run(&["generate", "--overwrite", &native.to_string_lossy()])?;
        assert!(
            zaino_daemon::detect_drift(&paths)?
                .in_sync
                .iter()
                .any(|entry| entry.path == native)
        );
        fs::write(&native, fixture.replace("fixture-runner", "edited-runner"))?;
        assert!(
            zaino_daemon::detect_drift(&paths)?
                .drifted
                .iter()
                .any(|entry| entry.path == native)
        );
    }
    Ok(())
}
