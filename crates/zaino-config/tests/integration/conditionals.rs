use zaino_config::{
    ConditionContext, ConditionKind, ConditionalError, evaluate_conditionals,
    has_conditional_directives, merge_conditional_body,
};

#[test]
fn evaluates_harness_role_and_machine_blocks_and_cleans_blank_lines() {
    let body = "\
Shared intro.

<!-- harness: claude -->
Use `Bash` here.
<!-- /harness -->

<!-- harness: agy, codex -->
Use `run_command` here.
<!-- /harness -->

<!-- role: orchestrator -->
Delegate implementation.
<!-- /role -->

<!-- machine: vps -->
Linux VPS only.
<!-- /machine -->

<!-- regular html comment kept -->

Shared outro.
";

    let claude_default = evaluate_conditionals(
        body,
        &ConditionContext {
            harness: Some("claude"),
            role: None,
            machine: Some("workstation"),
        },
    )
    .expect("evaluate claude default");
    assert_eq!(
        claude_default,
        "\
Shared intro.

Use `Bash` here.

<!-- regular html comment kept -->

Shared outro.
"
    );

    let agy_vps_orch = evaluate_conditionals(
        body,
        &ConditionContext {
            harness: Some("agy"),
            role: Some("orchestrator"),
            machine: Some("vps"),
        },
    )
    .expect("evaluate agy orchestrator vps");
    assert_eq!(
        agy_vps_orch,
        "\
Shared intro.

Use `run_command` here.

Delegate implementation.

Linux VPS only.

<!-- regular html comment kept -->

Shared outro.
"
    );
}

#[test]
fn handles_nested_inline_and_code_fenced_directives() {
    let body = "\
<!-- harness: claude -->
Outer claude.
<!-- machine: workstation -->
Inner workstation.
<!-- /machine -->
<!-- /harness -->

Use <!-- harness: claude -->`Bash`<!-- /harness --><!-- harness: agy -->`run_command`<!-- /harness --> now.

```markdown
<!-- harness: claude -->
Example directive inside fence must stay literal.
<!-- /harness -->
```

Inline doc `<!-- machine: fake -->` must stay literal.
";

    let agy_ws = evaluate_conditionals(
        body,
        &ConditionContext {
            harness: Some("agy"),
            role: None,
            machine: Some("workstation"),
        },
    )
    .expect("evaluate nested and fenced");
    assert_eq!(
        agy_ws,
        "\
Use `run_command` now.

```markdown
<!-- harness: claude -->
Example directive inside fence must stay literal.
<!-- /harness -->
```

Inline doc `<!-- machine: fake -->` must stay literal.
"
    );
}

#[test]
fn strips_trailing_blank_lines_when_trailing_block_unmatched() {
    let body = "\
Keep this.

<!-- machine: vps -->
Drop this at EOF.
<!-- /machine -->
";
    let rendered = evaluate_conditionals(
        body,
        &ConditionContext {
            harness: Some("claude"),
            role: None,
            machine: Some("laptop"),
        },
    )
    .expect("evaluate EOF unmatched block");
    assert_eq!(rendered, "Keep this.\n");
}

#[test]
fn reports_malformed_or_unbalanced_conditional_blocks() {
    let ctx = ConditionContext::default();

    assert_eq!(
        evaluate_conditionals("<!-- harness:  -->\nx\n<!-- /harness -->\n", &ctx),
        Err(ConditionalError::EmptyValues {
            kind: ConditionKind::Harness,
            line: 1
        })
    );
    assert_eq!(
        evaluate_conditionals("<!-- /role -->\n", &ctx),
        Err(ConditionalError::UnexpectedClosing {
            kind: ConditionKind::Role,
            line: 1
        })
    );
    assert_eq!(
        evaluate_conditionals("<!-- harness: claude -->\nhi\n<!-- /machine -->\n", &ctx),
        Err(ConditionalError::MismatchedClosing {
            expected: ConditionKind::Harness,
            found: ConditionKind::Machine,
            line: 3
        })
    );
    assert_eq!(
        evaluate_conditionals("<!-- machine: vps -->\nforgot close\n", &ctx),
        Err(ConditionalError::UnclosedBlock {
            kind: ConditionKind::Machine,
            line: 1
        })
    );
}

#[test]
fn converts_legacy_claude_only_and_orchestrator_comments_outside_code() {
    let input = "\
<!-- claude-only -->
Claude instruction.
<!-- /claude-only -->

<!-- orchestrator -->
Orchestrator step.
<!-- /orchestrator -->

```markdown
<!-- claude-only -->
Inside fence.
<!-- /claude-only -->
```

Inline `<!-- orchestrator -->` stays literal.
";

    let converted = zaino_config::convert_legacy_conditionals(input);
    assert!(converted.contains("<!-- harness: claude -->\nClaude instruction.\n<!-- /harness -->"));
    assert!(converted.contains("<!-- role: orchestrator -->\nOrchestrator step.\n<!-- /role -->"));
    assert!(
        converted.contains(
            "```markdown\n<!-- claude-only -->\nInside fence.\n<!-- /claude-only -->\n```"
        )
    );
    assert!(converted.contains("Inline `<!-- orchestrator -->` stays literal."));
}

#[test]
fn detects_mid_line_and_compact_conditional_directives() {
    assert!(has_conditional_directives(
        "Intro text <!-- harness: claude -->\nbody\n"
    ));
    assert!(has_conditional_directives("<!--harness:claude-->\nbody\n"));
    assert!(has_conditional_directives("text <!-- /machine -->\n"));
}

#[test]
fn detects_directives_after_single_line_and_indented_fences() {
    assert!(has_conditional_directives(
        "```js```\n<!-- harness: claude -->\nbody\n"
    ));
    assert!(has_conditional_directives(
        "    ```js\n    code\n    ```\n<!-- role: reviewer -->\n"
    ));
}

#[test]
fn ignores_directives_inside_fenced_code_and_plain_comments() {
    assert!(!has_conditional_directives(
        "```markdown\n<!-- harness: claude -->\n<!-- /harness -->\n```\n"
    ));
    assert!(!has_conditional_directives(
        "<!-- ordinary comment -->\nno directives\n"
    ));
}

#[test]
fn merge_conditional_body_preserves_matching_and_unmatched_blocks() {
    let store_body = "\
# Rule

Shared intro.

<!-- harness: claude -->
Claude instruction.
<!-- /harness -->

<!-- harness: agy -->
Agy instruction.
<!-- /harness -->
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let edited_native = "\
# Rule

Shared intro updated.

Claude instruction.

Appended line.
";
    let merged = zaino_config::merge_conditional_body(store_body, edited_native, &ctx)
        .expect("merge should succeed");
    assert!(merged.contains("Shared intro updated."));
    assert!(merged.contains("<!-- harness: claude -->\nClaude instruction.\n<!-- /harness -->"));
    assert!(merged.contains("<!-- harness: agy -->\nAgy instruction.\n<!-- /harness -->"));
    assert!(merged.contains("Appended line."));

    let re_evaluated = evaluate_conditionals(&merged, &ctx).expect("re-evaluate");
    assert_eq!(re_evaluated, edited_native);
}

#[test]
fn merge_conditional_body_round_trips_append_after_unknown_machine_block() {
    let store_body = "\
# Rule

Shared intro.

<!-- machine: other -->
Machine-only text.
<!-- /machine -->
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = format!("{native}Appended line.\n");

    let merged = merge_conditional_body(store_body, &edited, &ctx).expect("merge should succeed");

    assert_eq!(
        evaluate_conditionals(&merged, &ctx).expect("re-evaluate"),
        edited,
        "merge must reproduce the edited native body:\n{merged}"
    );
    assert_eq!(
        merged.matches("Machine-only text.").count(),
        1,
        "hidden machine text must not be duplicated:\n{merged}"
    );
}

#[test]
fn merge_conditional_body_rejects_deleted_blank_line_next_to_hidden_block() {
    let store_body = "\
# Top

<!-- harness: agy -->
Hidden line.
<!-- /harness -->

# Bottom
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = native.replacen("\n\n", "\n", 1);

    let err = merge_conditional_body(store_body, &edited, &ctx)
        .expect_err("deleting the blank next to a hidden block cannot round-trip");

    assert_eq!(err, zaino_config::MergeConditionalError::Unmappable);
}

#[test]
fn merge_conditional_body_places_appended_text_after_a_trailing_matched_block() {
    let store_body = "\
# Rule

<!-- harness: claude -->
Claude body.
<!-- /harness -->
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = format!("{native}Appended line.\n");

    let merged = merge_conditional_body(store_body, &edited, &ctx).expect("merge should succeed");

    let closing = merged
        .find("<!-- /harness -->")
        .expect("closing directive must stay");
    let appended = merged
        .find("Appended line.")
        .expect("appended line must stay");
    assert!(
        appended > closing,
        "appended text must land after the trailing matched block:\n{merged}"
    );
    assert_eq!(
        evaluate_conditionals(&merged, &ctx).expect("re-evaluate"),
        edited
    );
}

#[test]
fn merge_conditional_body_appends_before_a_following_hidden_block() {
    let store_body = "\
# Rule
<!-- harness: claude -->
C
<!-- /harness -->
<!-- harness: agy -->
A
<!-- /harness -->
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = format!("{native}New\n");

    let merged = merge_conditional_body(store_body, &edited, &ctx).expect("merge should succeed");

    let appended = merged.find("New").expect("appended line must stay");
    let claude_close = merged
        .find("<!-- /harness -->")
        .expect("closing directive must stay");
    let agy_open = merged
        .find("<!-- harness: agy -->")
        .expect("agy opening directive must stay");
    assert!(
        claude_close < appended && appended < agy_open,
        "appended text must land outside the following agy block:\n{merged}"
    );
    assert_eq!(
        evaluate_conditionals(&merged, &ctx).expect("re-evaluate"),
        edited
    );
}

#[test]
fn merge_conditional_body_places_inserted_text_after_a_trailing_matched_block() {
    let store_body = "\
<!-- harness: claude -->
X
<!-- /harness -->
Common
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = native.replace("X\n", "X\nNew\n");

    let merged = merge_conditional_body(store_body, &edited, &ctx).expect("merge should succeed");

    let inserted = merged.find("New").expect("inserted line must stay");
    let closing = merged
        .find("<!-- /harness -->")
        .expect("closing directive must stay");
    assert!(
        inserted > closing,
        "inserted text must land after the matched block:\n{merged}"
    );
    assert_eq!(
        evaluate_conditionals(&merged, &ctx).expect("re-evaluate"),
        edited
    );
}

#[test]
fn merge_conditional_body_appends_after_nested_hidden_block_inside_matched_frame() {
    let store_body = "\
# Rule
<!-- harness: claude -->
Visible claude text.
<!-- machine: other -->
Hidden machine text.
<!-- /machine -->
<!-- /harness -->
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = format!("{native}Appended line.\n");

    let merged = merge_conditional_body(store_body, &edited, &ctx).expect("merge should succeed");

    let appended = merged
        .find("Appended line.")
        .expect("appended line must stay");
    let harness_close = merged
        .rfind("<!-- /harness -->")
        .expect("closing directive must stay");
    assert!(
        appended > harness_close,
        "appended text must land after the matched harness block:\n{merged}"
    );
    assert_eq!(
        merged.matches("Hidden machine text.").count(),
        1,
        "hidden machine text must not be duplicated:\n{merged}"
    );
    assert_eq!(
        evaluate_conditionals(&merged, &ctx).expect("re-evaluate"),
        edited
    );
}

#[test]
fn merge_conditional_body_appends_after_combined_close_and_open_directive() {
    let store_body = "\
# Rule
<!-- harness: claude -->
C
<!-- /harness --><!-- harness: agy -->
A
<!-- /harness -->
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let native = evaluate_conditionals(store_body, &ctx).expect("render native");
    let edited = format!("{native}Appended line.\n");

    let merged = merge_conditional_body(store_body, &edited, &ctx).expect("merge should succeed");

    let appended = merged
        .find("Appended line.")
        .expect("appended line must stay");
    let final_close = merged
        .rfind("<!-- /harness -->")
        .expect("closing directive must stay");
    assert!(
        appended > final_close,
        "appended text must land after the agy block:\n{merged}"
    );
    assert_eq!(
        evaluate_conditionals(&merged, &ctx).expect("re-evaluate"),
        edited
    );
}

#[test]
fn merge_conditional_body_rejects_unmappable_edit_across_hidden_block() {
    let store_body = "\
# Top

<!-- harness: agy -->
Agy only.
<!-- /harness -->

# Bottom
";
    let ctx = ConditionContext {
        harness: Some("claude"),
        role: None,
        machine: Some("workstation"),
    };
    let err = zaino_config::merge_conditional_body(store_body, "# Rewritten\n", &ctx)
        .expect_err("rewriting across hidden block must fail");
    assert_eq!(err, zaino_config::MergeConditionalError::Unmappable);
}
