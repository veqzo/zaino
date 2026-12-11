use zaino_config::{
    FrontmatterError, MachineName, estimate_tokens, extract_first_h1, parse_markdown_document,
    splice_markdown_body,
};

#[test]
fn parses_plain_markdown_without_frontmatter() {
    let raw = "# Plain Rule\n\nAlways write tests.\n";
    let doc = parse_markdown_document(raw).expect("parse markdown without frontmatter");
    assert!(doc.frontmatter.is_empty());
    assert_eq!(doc.routing.harnesses, None);
    assert_eq!(doc.routing.roles, None);
    assert_eq!(doc.routing.machines, None);
    assert_eq!(doc.body, raw);
    assert_eq!(doc.approx_tokens, estimate_tokens(raw));
}

#[test]
fn handles_bom_crlf_and_empty_yaml_frontmatter() {
    let raw = "\u{feff}---\r\n...\r\n\r\n# Heading\r\nBody line.\r\n";
    let doc = parse_markdown_document(raw).expect("parse BOM + CRLF + empty frontmatter");
    assert!(doc.frontmatter.is_empty());
    assert_eq!(doc.body, "# Heading\nBody line.\n");
    assert_eq!(
        doc.approx_tokens,
        estimate_tokens("---\n...\n\n# Heading\nBody line.\n")
    );
}

#[test]
fn parses_routing_and_preserves_remaining_key_order() {
    let raw = "\
---
name: rust-rules
harnesses: [claude, agy]
roles: [implementer]
machines:
  - workstation
description: Keep Rust code clean
paths:
  - \"**/*.rs\"
  - Cargo.toml
---

# Rust Rules

Use Result.
";
    let doc = parse_markdown_document(raw).expect("parse frontmatter");
    assert_eq!(
        doc.routing.harnesses.as_deref(),
        Some(&["claude".to_owned(), "agy".to_owned()][..])
    );
    assert_eq!(
        doc.routing.roles.as_deref(),
        Some(&["implementer".to_owned()][..])
    );
    assert_eq!(
        doc.routing.machines.as_deref(),
        Some(&["workstation".to_owned()][..])
    );

    let ws = MachineName::new("workstation").expect("valid machine");
    let vps = MachineName::new("vps").expect("valid machine");
    assert!(doc.routing.matches_default_generate("claude", &ws));
    assert!(doc.routing.matches_default_generate("agy", &ws));
    assert!(!doc.routing.matches_default_generate("codex", &ws));
    assert!(!doc.routing.matches_default_generate("claude", &vps));
    assert!(doc.routing.explicitly_includes_harness("agy"));

    let stripped = doc.frontmatter.without_routing_keys();
    assert!(!stripped.contains_key("harnesses"));
    assert!(!stripped.contains_key("roles"));
    assert!(!stripped.contains_key("machines"));
    let rendered = stripped
        .render_markdown(&doc.body)
        .expect("render stripped markdown");
    let name_pos = rendered.find("name:").expect("name key");
    let desc_pos = rendered.find("description:").expect("description key");
    let paths_pos = rendered.find("paths:").expect("paths key");
    assert!(name_pos < desc_pos && desc_pos < paths_pos);

    let prepended = stripped
        .without_keys(&["paths", "description"])
        .with_prepended_strings(&[
            ("trigger", "model_decision"),
            ("description", "Custom override"),
        ]);
    let agy_rendered = prepended
        .render_markdown(&doc.body)
        .expect("render prepended markdown");
    let trig_pos = agy_rendered
        .find("trigger: model_decision")
        .expect("trigger");
    let new_desc_pos = agy_rendered
        .find("description: Custom override")
        .expect("description");
    let preserved_name_pos = agy_rendered.find("name: rust-rules").expect("name");
    assert!(trig_pos < new_desc_pos && new_desc_pos < preserved_name_pos);
}

#[test]
fn empty_routing_list_matches_nothing_and_omits_empty_frontmatter_on_render() {
    let raw = "---\nharnesses: []\n---\n\n# Nobody\n";
    let doc = parse_markdown_document(raw).expect("parse empty harnesses list");
    assert_eq!(doc.routing.harnesses.as_deref(), Some(&[][..]));
    let ws = MachineName::new("ws").expect("valid machine");
    assert!(!doc.routing.matches_default_generate("claude", &ws));

    let stripped = doc.frontmatter.without_routing_keys();
    assert!(stripped.is_empty());
    let rendered = stripped.render_markdown(&doc.body).expect("render body");
    assert_eq!(rendered, "# Nobody\n");
}

#[test]
fn splice_markdown_body_keeps_frontmatter_bytes_and_leading_blank_lines() {
    let raw = "\
---
# keep this comment
harnesses: [claude] # flow style survives
---

# Old
Body.
";
    let spliced = splice_markdown_body(raw, "# New\nBody.\n").expect("splice body");
    assert_eq!(
        spliced,
        "\
---
# keep this comment
harnesses: [claude] # flow style survives
---

# New
Body.
"
    );
}

#[test]
fn splice_markdown_body_keeps_bom_and_frontmatter_bytes() {
    let raw = "\u{feff}---\nharnesses: [claude]\n---\n\n# Old\nBody.\n";
    let spliced = splice_markdown_body(raw, "# New\nBody.\n").expect("splice BOM body");
    assert_eq!(
        spliced,
        "\u{feff}---\nharnesses: [claude]\n---\n\n# New\nBody.\n"
    );
}

#[test]
fn splice_markdown_body_keeps_crlf_and_missing_final_newline() {
    let raw = "---\r\nharnesses: [claude]\r\n---\r\n\r\n# Old\r\nBody.";
    let spliced = splice_markdown_body(raw, "# New\nBody.\n").expect("splice CRLF body");
    assert_eq!(
        spliced,
        "---\r\nharnesses: [claude]\r\n---\r\n\r\n# New\r\nBody."
    );
}

#[test]
fn rejects_invalid_frontmatter_errors() {
    assert!(matches!(
        parse_markdown_document("---\nname: test\n# missing close"),
        Err(FrontmatterError::Unterminated)
    ));
    assert!(matches!(
        parse_markdown_document("---\n- just a list\n---\n"),
        Err(FrontmatterError::ExpectedMapping)
    ));
    assert!(matches!(
        parse_markdown_document("---\nharnesses: [unclosed\n---\n"),
        Err(FrontmatterError::InvalidYaml { .. })
    ));
    assert!(matches!(
        parse_markdown_document("---\nharnesses: claude\n---\n"),
        Err(FrontmatterError::InvalidFieldType {
            key: "harnesses",
            ..
        })
    ));
    assert!(matches!(
        parse_markdown_document("---\nmachines: [\"  \"]\n---\n"),
        Err(FrontmatterError::EmptyListItem { key: "machines" })
    ));
}

#[test]
fn leniently_parses_unquoted_colon_in_simple_value() {
    let raw = "\
---
name: open-source
description: Prepare a repo for public launch: write or update the README.
disable-model-invocation: true
---

# Open Source
";
    let doc = parse_markdown_document(raw).expect("parse lenient frontmatter");
    assert_eq!(
        doc.frontmatter
            .get_string("description")
            .expect("description"),
        Some("Prepare a repo for public launch: write or update the README.".to_owned())
    );
    assert_eq!(
        doc.frontmatter
            .get_bool("disable-model-invocation")
            .expect("bool field"),
        Some(true)
    );

    let rendered = doc
        .frontmatter
        .render_markdown(&doc.body)
        .expect("render frontmatter");
    let reparsed = parse_markdown_document(&rendered).expect("reparse rendered frontmatter");
    assert_eq!(
        reparsed
            .frontmatter
            .get_string("description")
            .expect("description"),
        Some("Prepare a repo for public launch: write or update the README.".to_owned())
    );
}

#[test]
fn extract_first_h1_skips_code_fences_and_h2() {
    let md = "\
## Subheading first

```markdown
# Not a real heading
```

~~~
# Also fenced
~~~

    # Four-space indented code

# Real Title ###

Body.
";
    assert_eq!(extract_first_h1(md).as_deref(), Some("Real Title"));
    assert_eq!(extract_first_h1("## Only H2\n"), None);
    assert_eq!(estimate_tokens("1234567"), 1);
    assert_eq!(estimate_tokens("12345678"), 2);
}
