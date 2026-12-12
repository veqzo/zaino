use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuditDecision {
    Keep,
    OmitBlock,
    ReplaceOrRefuse,
    RefuseFile,
}

pub(crate) struct AuditCase {
    pub(crate) name: &'static str,
    pub(crate) source: &'static str,
    pub(crate) target: &'static str,
    pub(crate) input: String,
    pub(crate) expected: String,
    pub(crate) secret: Option<String>,
    pub(crate) decision: AuditDecision,
}

impl AuditCase {
    pub(crate) fn seed(&self) -> &str {
        if self.name == "only the PEM block changed" {
            &self.expected
        } else {
            "Original text.\n"
        }
    }

    pub(crate) fn prepare(&self, store: &Path) -> Result<(), Box<dyn Error>> {
        if self.target.starts_with("skills/") {
            write_fixture(
                &store.join("skills/audit/SKILL.md"),
                "---\nname: audit\n---\n\nAudit.\n",
            )?;
        }
        write_fixture(&store.join(self.target), self.seed())
    }
}

pub(crate) fn paired_decisions() -> Vec<AuditCase> {
    use AuditDecision::{Keep, OmitBlock, RefuseFile, ReplaceOrRefuse};
    let rule = ".claude/rules/audit.md";
    let rule_target = "rules/audit.md";
    let config = ".claude/skills/audit/config.yaml";
    let config_target = "skills/audit/config.yaml";
    let safe_fences = "# Audit\n\nCafé.\n\n```bash\nexport TOKEN=$TOKEN\n```\n\n```json\n\"token\": \"${TOKEN}\"\n```\n\n終わり。\n";
    let key = ["gh", "p_", "1234567890auditExample9876543210"].concat();
    let marked_rule = |value: &str| format!("{safe_fences}\nLabel: é{value}終\n");
    let pem = synthetic_pem_body();
    let pem_block = format!(
        "{}\n{pem}\n{}\n",
        pem_marker("BEGIN", "PRIVATE KEY"),
        pem_marker("END", "PRIVATE KEY")
    );
    let certificate = format!(
        "{}\n{pem}\n{}\n",
        pem_marker("BEGIN", "CERTIFICATE"),
        pem_marker("END", "CERTIFICATE")
    );
    let config_content = |value: &str| format!("# Café\npassword: \"{value}\"\n# 終わり\n");
    let bare_dollar = ["$", "AuditPassword01"].concat();
    let rule_case = |name, input, expected, secret, decision| AuditCase {
        name,
        source: rule,
        target: rule_target,
        input,
        expected,
        secret,
        decision,
    };
    let config_case = |name, input, expected, secret, decision| AuditCase {
        name,
        source: config,
        target: config_target,
        input,
        expected,
        secret,
        decision,
    };
    vec![
        rule_case(
            "braced reference by UTF-8",
            marked_rule("${TOKEN}"),
            marked_rule("${TOKEN}"),
            None,
            Keep,
        ),
        rule_case(
            "known token by UTF-8",
            marked_rule(&key),
            marked_rule("${AUDIT_SECRET}"),
            Some(key),
            ReplaceOrRefuse,
        ),
        rule_case(
            "public certificate by fences",
            format!("{safe_fences}{certificate}"),
            format!("{safe_fences}{certificate}"),
            None,
            Keep,
        ),
        rule_case(
            "private PEM by fences",
            format!("{safe_fences}{pem_block}"),
            safe_fences.into(),
            Some(pem.clone()),
            OmitBlock,
        ),
        rule_case(
            "only the PEM block changed",
            format!("{safe_fences}{pem_block}"),
            safe_fences.into(),
            Some(pem.clone()),
            OmitBlock,
        ),
        config_case(
            "braced reference in YAML",
            config_content("${AuditPassword01}"),
            config_content("${AuditPassword01}"),
            None,
            Keep,
        ),
        config_case(
            "bare dollar in YAML",
            config_content(&bare_dollar),
            config_content("${AUDIT_SECRET}"),
            Some(bare_dollar),
            ReplaceOrRefuse,
        ),
        config_case(
            "PEM in a support file",
            pem_block,
            String::new(),
            Some(pem),
            RefuseFile,
        ),
    ]
}

#[test]
fn cli_import_reports_paired_secret_decisions() -> Result<(), Box<dyn Error>> {
    use zaino_daemon::TerminalSecretPrompter;

    for case in paired_decisions() {
        for replace in [false, true] {
            let home = TempDir::new()?;
            let paths = test_paths(home.path())?;
            let store = paths.store_root().as_path();
            case.prepare(store)?;
            let source = home.path().join(case.source);
            write_fixture(&source, &case.input)?;

            // A piped stdin is not a TTY, so the CLI always runs non-interactively. Exercise
            // the interactive replacement branch through the library prompter instead.
            if replace && case.decision == AuditDecision::ReplaceOrRefuse {
                let mut input = std::io::Cursor::new(b"AUDIT_SECRET\n".to_vec());
                let mut prompt = Vec::new();
                let mut prompter = TerminalSecretPrompter::new(&mut input, &mut prompt);
                let report = import_path(&paths, &source, &mut prompter)?;
                assert_eq!(report.replaced_secrets.len(), 1, "{}", case.name);
                if let Some(secret) = &case.secret {
                    let prompt = String::from_utf8(prompt)?;
                    assert!(!prompt.contains(secret), "{}", case.name);
                }
                assert_eq!(
                    fs::read(store.join(case.target))?,
                    case.expected.as_bytes(),
                    "{}",
                    case.name
                );
                assert_eq!(fs::read(source)?, case.input.as_bytes(), "{}", case.name);
                continue;
            }

            let output = std::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
                .env(zaino_daemon::ENV_HOME, home.path())
                .env(zaino_daemon::ENV_STORE_DIR, store)
                .env(zaino_daemon::ENV_CONFIG_DIR, paths.config_dir())
                .env(zaino_daemon::ENV_DATA_DIR, paths.data_dir())
                .args(["import"])
                .arg(&source)
                .arg("--non-interactive")
                .env("RUST_LOG", "trace")
                .output()?;
            let stdout = String::from_utf8(output.stdout)?;
            let stderr = String::from_utf8(output.stderr)?;
            if let Some(secret) = &case.secret {
                assert!(
                    !stdout.contains(secret) && !stderr.contains(secret),
                    "{}",
                    case.name
                );
            }
            assert!(output.status.success(), "{}", case.name);
            let refused = case.decision == AuditDecision::RefuseFile
                || case.decision == AuditDecision::ReplaceOrRefuse && !replace;
            let expected = if refused { case.seed() } else { &case.expected };
            assert_eq!(
                fs::read(store.join(case.target))?,
                expected.as_bytes(),
                "{}",
                case.name
            );
            assert_eq!(fs::read(source)?, case.input.as_bytes(), "{}", case.name);
            assert_eq!(
                stderr.matches("warning: ").count(),
                usize::from(case.decision == AuditDecision::OmitBlock),
                "{}",
                case.name
            );
            assert_eq!(
                stderr.matches("skipped file ").count(),
                usize::from(refused),
                "{}",
                case.name
            );
            assert_eq!(
                stdout.matches("replaced 1 secret(s)").count(),
                0,
                "{}",
                case.name
            );
            assert_eq!(
                stdout.matches("omitted 1 secret(s)").count(),
                usize::from(refused || case.decision == AuditDecision::OmitBlock),
                "{}",
                case.name
            );
        }
    }
    Ok(())
}

fn synthetic_structured_json(source: &str) -> String {
    let anthropic = [
        "sk-ant-",
        "api03-",
        "Zx9fake0Qw8fake7Er6fake5Ty4fake3Ui2fake1",
    ]
    .concat();
    let query = ["abc123", "def456ghi"].concat();
    source
        .replace("@ANTHROPIC@", &anthropic)
        .replace("@QUERY@", &query)
}

#[test]
fn audit_structured_cases() -> Result<(), Box<dyn Error>> {
    let mut failures = Vec::new();
    for (id, path, flagged, json) in [
        (
            "B153",
            ".claude/settings.json",
            false,
            r#"{"apiKeyHelper": "~/.claude/bin/get-key.sh"}"#,
        ),
        (
            "B154",
            ".claude/settings.json",
            false,
            r#"{"env":{"CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32000"}}"#,
        ),
        (
            "B155",
            ".claude/settings.json",
            false,
            r#"{"awsAuthRefresh": "aws sso login --profile dev"}"#,
        ),
        (
            "B156",
            ".claude/settings.json",
            true,
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN": "@ANTHROPIC@"}}"#,
        ),
        (
            "B157",
            ".claude.json",
            false,
            r#"{"mcpServers":{"audit":{"command":"node","env":{"GITHUB_TOKEN": "${GITHUB_TOKEN}"}}}}"#,
        ),
        (
            "B158",
            ".claude.json",
            false,
            r#"{"mcpServers":{"audit":{"command":"node","env":{"API_KEY": "your-api-key"}}}}"#,
        ),
        (
            "B159",
            ".claude.json",
            false,
            r#"{"mcpServers":{"audit":{"command":"node","args": ["-p", "3000"]}}}"#,
        ),
        (
            "B160",
            ".claude.json",
            false,
            r#"{"mcpServers":{"audit":{"command":"node","env":{"MAX_TOKENS": "4096"}}}}"#,
        ),
        (
            "B161",
            ".claude.json",
            true,
            r#"{"mcpServers":{"audit":{"type":"http","url": "https://mcp.example.com/sse?api_key=@QUERY@"}}}"#,
        ),
        (
            "B162",
            ".claude.json",
            false,
            r#"{"mcpServers":{"audit":{"type":"http","url":"https://example.com","headers":{"Authorization": "Bearer ${TOKEN}"}}}}"#,
        ),
        (
            "B163",
            ".claude/settings.json",
            false,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command": "echo \"✓: done\""}]}]}}"#,
        ),
        (
            "B164",
            ".claude/settings.json",
            false,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command": "TOKEN=$TOKEN ./notify.sh"}]}]}}"#,
        ),
        (
            "B165",
            ".claude/settings.json",
            false,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command": "grep -rn '-----BEGIN .*PRIVATE KEY-----' ."}]}]}}"#,
        ),
        (
            "B166",
            ".claude.json",
            false,
            r#"{"mcpServers":{"audit":{"command":"node","env":{"NODE_EXTRA_CA_PEM": "-----BEGIN CERTIFICATE-----\nMIIBfakecert0123456789\n-----END CERTIFICATE-----"}}}}"#,
        ),
    ] {
        let home = TempDir::new()?;
        let json = synthetic_structured_json(json);
        write_fixture(&home.path().join(path), &json)?;
        let paths = test_paths(home.path())?;
        let report = run_import(&paths, &mut AcceptAllPrompter)?;
        if report.replaced_secrets.is_empty() == flagged
            || !report.skipped_secrets.is_empty()
            || !report.warnings.is_empty()
        {
            failures.push(id);
        }
    }
    assert!(failures.is_empty(), "failed audit cases: {failures:?}");
    Ok(())
}

#[test]
fn audit_support_pem_skip() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let skill = home.path().join(".claude/skills/audit");
    let source = skill.join("config.yaml");
    write_fixture(&skill.join("SKILL.md"), "---\nname: audit\n---\n\nAudit.\n")?;
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    let end = pem_marker("END", "PRIVATE KEY");
    let body = synthetic_pem_body();
    write_fixture(
        &source,
        &format!("private_key: |\n  {begin}\n  {body}\n  {end}\n"),
    )?;
    let paths = test_paths(home.path())?;
    let report = run_import(&paths, &mut AcceptAllPrompter)?;
    assert_eq!(report.skipped_files, std::slice::from_ref(&source), "P5");
    assert_eq!(report.skipped_secrets.len(), 1, "P5");
    assert_eq!(report.skipped_secrets[0].source_path, source, "P5");
    assert_eq!(
        report.skipped_secrets[0].field_path, "private key block",
        "P5"
    );
    assert!(
        !paths
            .store_root()
            .as_path()
            .join("skills/audit/config.yaml")
            .exists(),
        "P5"
    );
    Ok(())
}
