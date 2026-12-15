use super::{parse_frontmatter, split_document};

#[test]
fn preferred_keys_render_first_and_remaining_keys_keep_file_order() {
    let content = "---\nroles: [reviewer]\nname: tdd\nmachines: workstation\n\
                       harnesses:\n  - claude\n  - agy\ndescription: Test-driven loop\n\
                       extra: true\nzeta: 42\n---\n# Body\n";
    let parsed = parse_frontmatter(content);

    assert!(parsed.view.present);
    assert!(parsed.view.error.is_none());
    let keys: Vec<_> = parsed
        .view
        .rows
        .iter()
        .map(|row| row.key.as_str())
        .collect();
    assert_eq!(
        keys,
        [
            "name",
            "description",
            "harnesses",
            "roles",
            "machines",
            "extra",
            "zeta"
        ]
    );
    assert_eq!(parsed.view.rows[2].value, "claude, agy");
    assert_eq!(parsed.view.rows[3].value, "reviewer");
    assert!(parsed.view.rows[1].is_description);
    assert!(!parsed.view.rows[0].is_description);
    assert_eq!(parsed.body, "# Body\n");
}

#[test]
fn invalid_yaml_keeps_raw_block_for_the_error_box() {
    let content = "---\nname: [unterminated\n---\nbody\n";
    let parsed = parse_frontmatter(content);

    assert!(parsed.view.present);
    assert_eq!(parsed.view.rows, Vec::new());
    let error = parsed.view.error.expect("error expected");
    assert!(error.message.contains("Frontmatter could not be read"));
    assert_eq!(error.raw, "name: [unterminated");
    assert_eq!(parsed.body, "body\n");
}

#[test]
fn file_without_frontmatter_has_no_rows_and_keeps_body() {
    let parsed = parse_frontmatter("# Title\n\ntext\n");
    assert!(!parsed.view.present);
    assert_eq!(parsed.view.rows, Vec::new());
    assert!(parsed.view.error.is_none());
    assert_eq!(parsed.body, "# Title\n\ntext\n");
}

#[test]
fn non_mapping_frontmatter_reports_a_clear_error() {
    let parsed = parse_frontmatter("---\n- just\n- a list\n---\nbody\n");
    let error = parsed.view.error.expect("error expected");
    assert!(error.message.contains("expected a YAML mapping"));
}

#[test]
fn split_document_accepts_bom_crlf_and_three_dot_delimiters() {
    let (raw, body) = split_document("\u{feff}---\r\nname: x\r\n...\r\nbody\r\n");
    assert_eq!(raw, Some("name: x"));
    assert_eq!(body, "body\r\n");
}
