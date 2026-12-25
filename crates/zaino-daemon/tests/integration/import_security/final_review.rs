use super::*;

fn write_audit_skill(home: &Path) -> Result<(), Box<dyn Error>> {
    write_fixture(
        &home.join(".claude/skills/audit/SKILL.md"),
        "---\nname: audit\n---\n\nAudit.\n",
    )
}

fn synthetic_jwt() -> String {
    [
        "eyJ",
        "hbGciOiJIUzI1NiJ9",
        ".",
        "eyJ",
        "zdWIiOiIxMjM0NTY3ODkw",
        ".",
        "c2lnbmF0dXJlZmFrZQ",
    ]
    .concat()
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
fn auth_repeated_unclosed_placeholders_finish_in_linear_time() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    write_audit_skill(home.path())?;
    let source_path = home.path().join(".claude/skills/audit/notes.txt");
    let source = "Bearer \u{24}{".repeat(20_000);
    write_fixture(&source_path, &source)?;
    let paths = test_paths(home.path())?;

    let start = Instant::now();
    let report = run_import(&paths, &mut AcceptAllPrompter)?;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "unclosed Auth placeholders took {:?}",
        start.elapsed()
    );
    assert_eq!(report.replaced_secrets, Vec::new());
    assert_eq!(report.skipped_secrets, Vec::new());
    assert_eq!(
        fs::read_to_string(paths.store_root().as_path().join("skills/audit/notes.txt"))?,
        source
    );
    Ok(())
}

#[test]
fn jwt_detection_preserves_sentence_punctuation() -> Result<(), Box<dyn Error>> {
    for punctuation in ['.', '!', '?', ',', ';', ':'] {
        let home = TempDir::new()?;
        let jwt = synthetic_jwt();
        let source = format!("A credential appears as {jwt}{punctuation} trailing prose.\n");
        let source_path = home.path().join(".claude/rules/jwt.md");
        write_fixture(&source_path, &source)?;
        let paths = test_paths(home.path())?;

        let report = run_import(&paths, &mut AcceptAllPrompter)?;
        assert_eq!(report.replaced_secrets.len(), 1, "{punctuation}");
        let var_name = &report.replaced_secrets[0].var_name;
        let expected =
            format!("A credential appears as ${{{var_name}}}{punctuation} trailing prose.\n");
        assert_eq!(
            fs::read_to_string(paths.store_root().as_path().join("rules/jwt.md"))?,
            expected,
            "{punctuation}"
        );
        assert_eq!(fs::read_to_string(source_path)?, source);
    }
    Ok(())
}

#[test]
fn shell_assignment_value_includes_commas() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    write_audit_skill(home.path())?;
    let value = ["alpha", "6", ",", "beta", "1234"].concat();
    let source = format!("export SESSION_SECRET={value} npm start\n");
    let source_path = home.path().join(".claude/skills/audit/scripts/run.sh");
    write_fixture(&source_path, &source)?;
    let paths = test_paths(home.path())?;

    let report = run_import(&paths, &mut AcceptAllPrompter)?;
    assert_eq!(report.replaced_secrets.len(), 1);
    let var_name = &report.replaced_secrets[0].var_name;
    assert_eq!(
        fs::read_to_string(
            paths
                .store_root()
                .as_path()
                .join("skills/audit/scripts/run.sh")
        )?,
        format!("export SESSION_SECRET=${{{var_name}}} npm start\n")
    );
    assert_eq!(fs::read_to_string(source_path)?, source);
    Ok(())
}

#[test]
fn config_placeholder_with_literal_suffix_is_not_exempt() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    write_audit_skill(home.path())?;
    let suffix = ["abcdef", "123456"].concat();
    let source = ["token: ", "\u{24}{TOKEN}", &suffix, "\n"].concat();
    let source_path = home.path().join(".claude/skills/audit/config.yaml");
    write_fixture(&source_path, &source)?;
    let paths = test_paths(home.path())?;

    let report = run_import(&paths, &mut AcceptAllPrompter)?;
    assert_eq!(report.replaced_secrets.len(), 1);
    let var_name = &report.replaced_secrets[0].var_name;
    assert_eq!(
        fs::read_to_string(
            paths
                .store_root()
                .as_path()
                .join("skills/audit/config.yaml")
        )?,
        format!("token: ${{{var_name}}}\n")
    );
    assert_eq!(fs::read_to_string(source_path)?, source);
    Ok(())
}

#[test]
fn unterminated_pem_keeps_adjacent_ordinary_prose() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    let body = synthetic_pem_body();
    let source = format!("Before.\n{begin}\n{body}\nThisIsOrdinaryProse\nAfter.\n");
    let source_path = home.path().join(".claude/rules/unterminated.md");
    write_fixture(&source_path, &source)?;
    let paths = test_paths(home.path())?;

    let report = run_import(&paths, &mut AcceptAllPrompter)?;
    assert_eq!(report.skipped_secrets.len(), 1);
    assert_eq!(
        fs::read_to_string(paths.store_root().as_path().join("rules/unterminated.md"))?,
        "Before.\nThisIsOrdinaryProse\nAfter.\n"
    );
    assert_eq!(fs::read_to_string(source_path)?, source);
    Ok(())
}

#[test]
fn escaped_pem_body_before_closing_quote_is_skipped_without_end() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    write_audit_skill(home.path())?;
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    let body = synthetic_pem_body();
    let source = ["const material = \"", &begin, "\\n", &body, "\"\n"].concat();
    let source_path = home.path().join(".claude/skills/audit/scripts/key.js");
    write_fixture(&source_path, &source)?;
    let paths = test_paths(home.path())?;

    let report = run_import(&paths, &mut AcceptAllPrompter)?;
    assert_pem_support_skip(&report, &source_path);
    assert!(
        !paths
            .store_root()
            .as_path()
            .join("skills/audit/scripts/key.js")
            .exists()
    );
    assert_eq!(fs::read_to_string(source_path)?, source);
    Ok(())
}
