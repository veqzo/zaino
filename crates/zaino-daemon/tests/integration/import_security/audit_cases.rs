use super::*;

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
