use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zaino_config::{
    AgentEntry, CommandEntry, FrontmatterError, MachineName, MachineNameError, MarkdownStore,
    RuleEntry, SecretMap, SkillEntry, StoreRoot, StoreSnapshot, StructuredStore, SupportingFile,
    parse_markdown_document,
};
use zaino_harness::{
    AGY_ALWAYS_ON_TOKEN_BUDGET, AGY_ALWAYS_ON_WARN_THRESHOLD, AGY_RULE_MAX_BYTES,
    GenerationContext, GenerationPlan, GenerationWarning, Harness, HarnessGenerationError,
    PlannedFile, TargetPlatform, native_cleanup_boundaries, plan_generation,
    plan_harness_generation,
};

fn try_machine(name: &str) -> Result<MachineName, MachineNameError> {
    MachineName::new(name)
}

fn try_rule(file_name: &str, raw: &str) -> Result<RuleEntry, FrontmatterError> {
    let doc = parse_markdown_document(raw)?;
    let is_root = doc.frontmatter.get_bool("root")?.unwrap_or(false);
    let paths = doc.frontmatter.get_string_or_list("paths")?;
    let description = doc.frontmatter.get_string("description")?;
    let native_name = doc.frontmatter.get_native_name()?;
    let name = file_name
        .strip_suffix(".md")
        .unwrap_or(file_name)
        .to_owned();
    Ok(RuleEntry {
        file_name: file_name.to_owned(),
        name,
        store_path: format!("rules/{file_name}"),
        is_root,
        paths,
        description,
        native_name,
        doc,
    })
}

fn try_skill(
    name: &str,
    raw: &str,
    supporting: Vec<(&str, Vec<u8>)>,
) -> Result<SkillEntry, FrontmatterError> {
    let doc = parse_markdown_document(raw)?;
    let disable_model_invocation = doc
        .frontmatter
        .get_bool("disable-model-invocation")?
        .unwrap_or(false);
    let native_name = doc.frontmatter.get_native_name()?;
    let supporting_files = supporting
        .into_iter()
        .map(|(rel, bytes)| SupportingFile {
            relative_path: PathBuf::from(rel),
            store_path: format!("skills/{name}/{rel}"),
            bytes,
        })
        .collect();
    Ok(SkillEntry {
        name: name.to_owned(),
        store_path: format!("skills/{name}/SKILL.md"),
        disable_model_invocation,
        native_name,
        doc,
        supporting_files,
    })
}

fn try_command(file_name: &str, raw: &str) -> Result<CommandEntry, FrontmatterError> {
    let doc = parse_markdown_document(raw)?;
    let name = file_name
        .strip_suffix(".md")
        .unwrap_or(file_name)
        .to_owned();
    Ok(CommandEntry {
        file_name: file_name.to_owned(),
        name,
        store_path: format!("commands/{file_name}"),
        doc,
    })
}

fn try_agent(file_name: &str, raw: &str) -> Result<AgentEntry, FrontmatterError> {
    let doc = parse_markdown_document(raw)?;
    let name = file_name
        .strip_suffix(".md")
        .unwrap_or(file_name)
        .to_owned();
    Ok(AgentEntry {
        file_name: file_name.to_owned(),
        name,
        store_path: format!("agents/{file_name}"),
        doc,
    })
}

fn find_file<'a>(files: &'a [PlannedFile], target: &Path) -> Option<&'a PlannedFile> {
    files.iter().find(|file| file.target_path == target)
}

fn file_text(file: &PlannedFile) -> Option<&str> {
    std::str::from_utf8(&file.contents).ok()
}

fn plan_md_all(
    markdown: &MarkdownStore,
    machine: &MachineName,
    home: &Path,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let snapshot = StoreSnapshot {
        markdown: markdown.clone(),
        structured: StructuredStore::default(),
    };
    let store_root = StoreRoot::new(home.join(".zaino"));
    let secrets = SecretMap::new();
    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let ctx = GenerationContext {
        store: &snapshot,
        store_root: &store_root,
        hook_script_dir: None,
        machine,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::current(),
    };
    plan_generation(&ctx)
}

fn plan_md_harness(
    harness: Harness,
    markdown: &MarkdownStore,
    machine: &MachineName,
    home: &Path,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let snapshot = StoreSnapshot {
        markdown: markdown.clone(),
        structured: StructuredStore::default(),
    };
    let store_root = StoreRoot::new(home.join(".zaino"));
    let secrets = SecretMap::new();
    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let ctx = GenerationContext {
        store: &snapshot,
        store_root: &store_root,
        hook_script_dir: None,
        machine,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::current(),
    };
    plan_harness_generation(harness, &ctx)
}

#[test]
fn plans_claude_and_agy_with_root_concatenation_routing_and_conditionals() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let ws = try_machine("workstation").expect("valid machine");

    let store = MarkdownStore {
        rules: vec![
            try_rule(
                "01-core.md",
                "---\nroot: true\nroles: [planner]\n---\n\n# Core\n\n<!-- harness: claude -->Claude core.<!-- /harness --><!-- harness: agy -->Agy core.<!-- /harness -->\n",
            )
            .expect("rule"),
            try_rule(
                "02-only-vps.md",
                "---\nroot: true\nmachines: [vps]\n---\n\nVPS only root.\n",
            )
            .expect("rule"),
            try_rule(
                "03-work.md",
                "---\nroot: true\n---\n\n<!-- role: orchestrator -->Skip in default.<!-- /role -->\nAlways included.\n",
            )
            .expect("rule"),
            try_rule(
                "always.md",
                "---\nroles: [implementer]\n---\n\n# Always Rule\n\n<!-- machine: workstation -->WS detail.<!-- /machine -->\n",
            )
            .expect("rule"),
            try_rule(
                "rust.md",
                "---\npaths:\n  - \"**/*.rs\"\n  - Cargo.toml\n---\n\n<!-- harness: claude --># Claude Rust<!-- /harness -->\n<!-- harness: agy --># Rust Guidelines.<!-- /harness -->\n\nUse `?`.\n",
            )
            .expect("rule"),
            try_rule(
                "explicit-desc.md",
                "---\npaths: \"*.ts\"\ndescription: Explicit TypeScript description\n---\n\n# Ignored H1\n\nUse strict mode.\n",
            )
            .expect("rule"),
            try_rule(
                "no-h1.md",
                "---\npaths: [\"docs/*.md\"]\n---\n\nNo heading here.\n",
            )
            .expect("rule"),
        ],
        skills: vec![
            try_skill(
                "manual-only",
                "---\nname: manual-only\ndisable-model-invocation: true\n---\n\n# Manual\n",
                vec![("LICENSE", b"MIT\n".to_vec())],
            )
            .expect("skill"),
            try_skill(
                "explicit-agy",
                "---\nname: explicit-agy\nharnesses: [claude, agy]\ndisable-model-invocation: true\n---\n\n# Explicit Agy\n",
                vec![("references/bin.dat", vec![0, 1, 255])],
            )
            .expect("skill"),
        ],
        commands: vec![
            try_command(
                "ship.md",
                "---\nargument-hint: \"[pr]\"\n---\n\nShip the branch.\n",
            )
            .expect("command"),
        ],
        agents: vec![
            try_agent(
                "reviewer.md",
                "---\nharnesses: [claude]\nmodel: sonnet\n---\n\nReview code.\n",
            )
            .expect("agent"),
        ],
    };

    let plan = plan_md_all(&store, &ws, home).expect("plan generation");
    assert!(
        plan.warnings.iter().all(|w| matches!(
            w,
            GenerationWarning::SkippedScopedRule {
                harness: Harness::Codex | Harness::OpenCode,
                ..
            }
        )),
        "unexpected warnings: {:?}",
        plan.warnings
    );

    let claude_root = file_text(
        find_file(&plan.files, &home.join(".claude").join("CLAUDE.md")).expect("claude root"),
    )
    .expect("utf-8");
    assert_eq!(claude_root, "# Core\n\nClaude core.\n\nAlways included.\n");

    let agy_root = file_text(
        find_file(
            &plan.files,
            &home.join(".gemini").join("config").join("AGENTS.md"),
        )
        .expect("agy root"),
    )
    .expect("utf-8");
    assert_eq!(agy_root, "# Core\n\nAgy core.\n\nAlways included.\n");

    let claude_rust = file_text(
        find_file(
            &plan.files,
            &home.join(".claude").join("rules").join("rust.md"),
        )
        .expect("claude rust"),
    )
    .expect("utf-8");
    assert!(claude_rust.contains("paths:"));
    assert!(claude_rust.contains("# Claude Rust"));
    assert!(!claude_rust.contains("# Rust Guidelines."));

    let agy_always = file_text(
        find_file(
            &plan.files,
            &home
                .join(".gemini")
                .join("config")
                .join("rules")
                .join("always.md"),
        )
        .expect("agy always"),
    )
    .expect("utf-8");
    assert!(agy_always.contains("trigger: always_on"));
    assert!(!agy_always.contains("roles:"));
    assert!(agy_always.contains("WS detail."));

    let agy_rust = file_text(
        find_file(
            &plan.files,
            &home
                .join(".gemini")
                .join("config")
                .join("rules")
                .join("rust.md"),
        )
        .expect("agy rust"),
    )
    .expect("utf-8");
    assert!(agy_rust.contains("trigger: model_decision"));
    assert!(agy_rust.contains(
        "description: Rust Guidelines. Read this rule before you read or edit files that match **/*.rs, Cargo.toml"
    ));
    assert!(!agy_rust.contains("paths:"));

    let agy_explicit = file_text(
        find_file(
            &plan.files,
            &home
                .join(".gemini")
                .join("config")
                .join("rules")
                .join("explicit-desc.md"),
        )
        .expect("agy explicit"),
    )
    .expect("utf-8");
    assert!(agy_explicit.contains("trigger: model_decision"));
    assert!(agy_explicit.contains("description: Explicit TypeScript description"));
    assert_eq!(agy_explicit.matches("description:").count(), 1);

    let agy_stem = file_text(
        find_file(
            &plan.files,
            &home
                .join(".gemini")
                .join("config")
                .join("rules")
                .join("no-h1.md"),
        )
        .expect("agy no-h1"),
    )
    .expect("utf-8");
    assert!(agy_stem.contains(
        "description: no-h1. Read this rule before you read or edit files that match docs/*.md"
    ));

    assert_skill_and_command_paths(&plan, home).expect("structured fixture");
}

#[test]
fn enforces_agy_24kb_limit_while_exempting_claude_only_rules() {
    let tmp = TempDir::new().expect("temp dir");
    let ws = try_machine("workstation").expect("valid machine");

    let prefix = "---\ntrigger: always_on\n---\n\n";
    let pad_for_exact = AGY_RULE_MAX_BYTES - prefix.len() - 1;
    let exact_body = format!("{}\n", "a".repeat(pad_for_exact));
    let exact_store = MarkdownStore {
        rules: vec![try_rule("exact.md", &exact_body).expect("exact rule")],
        ..MarkdownStore::default()
    };
    let ok_plan = plan_md_harness(Harness::Agy, &exact_store, &ws, tmp.path())
        .expect("exact 24 KB rule should pass");
    assert_eq!(ok_plan.files[0].contents.len(), AGY_RULE_MAX_BYTES);

    let too_big_body = format!("{}\n", "a".repeat(pad_for_exact + 1));
    let too_big_store = MarkdownStore {
        rules: vec![try_rule("too-big.md", &too_big_body).expect("too-big rule")],
        ..MarkdownStore::default()
    };
    let err = plan_md_harness(Harness::Agy, &too_big_store, &ws, tmp.path())
        .expect_err("24 KB + 1 byte rule must fail");
    assert!(matches!(
        err,
        HarnessGenerationError::RuleTooLarge {
            harness: Harness::Agy,
            ref store_path,
            bytes,
            max_bytes,
            ..
        } if store_path == "rules/too-big.md" && bytes == AGY_RULE_MAX_BYTES + 1 && max_bytes == AGY_RULE_MAX_BYTES
    ));

    let claude_only_big = MarkdownStore {
        rules: vec![
            try_rule(
                "claude-big.md",
                &format!("---\nharnesses: [claude]\n---\n\n{}\n", "b".repeat(30_000)),
            )
            .expect("claude big rule"),
        ],
        ..MarkdownStore::default()
    };
    plan_md_all(&claude_only_big, &ws, tmp.path()).expect("claude-only > 24 KB must pass");

    let big_root = MarkdownStore {
        rules: vec![
            try_rule(
                "01-a.md",
                &format!("---\nroot: true\n---\n\n{}\n", "x".repeat(15_000)),
            )
            .expect("01-a"),
            try_rule(
                "02-b.md",
                &format!("---\nroot: true\n---\n\n{}\n", "y".repeat(15_000)),
            )
            .expect("02-b"),
        ],
        ..MarkdownStore::default()
    };
    assert!(matches!(
        plan_md_harness(Harness::Agy, &big_root, &ws, tmp.path()),
        Err(HarnessGenerationError::RuleTooLarge {
            harness: Harness::Agy,
            ..
        })
    ));
}

#[test]
fn warns_near_20k_agy_always_on_budget_and_excludes_model_decision_and_stripped_blocks() {
    let tmp = TempDir::new().expect("temp dir");
    let ws = try_machine("workstation").expect("valid machine");

    // 4 always-on rules of ~18,000 chars each (~4,500 tokens each -> ~18,000 total tokens)
    let make_chunk = |name: &str| {
        let body = "c".repeat(18_000);
        try_rule(name, &format!("{body}\n")).expect("chunk rule")
    };
    let near_budget = MarkdownStore {
        rules: vec![
            make_chunk("01.md"),
            make_chunk("02.md"),
            make_chunk("03.md"),
            make_chunk("04.md"),
        ],
        ..MarkdownStore::default()
    };
    let plan = plan_md_harness(Harness::Agy, &near_budget, &ws, tmp.path())
        .expect("near-budget rules stay under 24 KB each");
    assert_eq!(plan.warnings.len(), 1);
    assert!(
        matches!(
            &plan.warnings[0],
            GenerationWarning::AlwaysOnBudget {
                harness: Harness::Agy,
                tokens,
                warn_threshold,
                budget,
            } if *tokens >= AGY_ALWAYS_ON_WARN_THRESHOLD
                && *tokens <= AGY_ALWAYS_ON_TOKEN_BUDGET
                && *warn_threshold == AGY_ALWAYS_ON_WARN_THRESHOLD
                && *budget == AGY_ALWAYS_ON_TOKEN_BUDGET
        ),
        "unexpected warning: {:?}",
        plan.warnings[0]
    );
    assert!(plan.warnings[0].to_string().contains("approaching"));

    let over_budget = MarkdownStore {
        rules: vec![
            make_chunk("01.md"),
            make_chunk("02.md"),
            make_chunk("03.md"),
            make_chunk("04.md"),
            make_chunk("05.md"),
        ],
        ..MarkdownStore::default()
    };
    let over_plan = plan_md_harness(Harness::Agy, &over_budget, &ws, tmp.path())
        .expect("over-budget still plans with warning");
    assert!(over_plan.warnings[0].to_string().contains("exceeding"));

    // Large model_decision rules + stripped claude-only conditionals must NOT count toward budget.
    let excluded = MarkdownStore {
        rules: vec![
            try_rule(
                "01-md.md",
                &format!("---\npaths: [\"**/*.rs\"]\n---\n\n{}\n", "d".repeat(20_000)),
            )
            .expect("01-md"),
            try_rule(
                "02-md.md",
                &format!("---\npaths: [\"**/*.ts\"]\n---\n\n{}\n", "e".repeat(20_000)),
            )
            .expect("02-md"),
            try_rule(
                "03-md.md",
                &format!("---\npaths: [\"**/*.py\"]\n---\n\n{}\n", "f".repeat(20_000)),
            )
            .expect("03-md"),
            try_rule(
                "04-md.md",
                &format!("---\npaths: [\"**/*.go\"]\n---\n\n{}\n", "g".repeat(20_000)),
            )
            .expect("04-md"),
            try_rule(
                "05-conditional.md",
                &format!(
                    "<!-- harness: claude -->\n{}\n<!-- /harness -->\nShort agy text.\n",
                    "z".repeat(70_000)
                ),
            )
            .expect("05-conditional"),
        ],
        ..MarkdownStore::default()
    };
    let clean_plan = plan_md_harness(Harness::Agy, &excluded, &ws, tmp.path())
        .expect("excluded items must not warn");
    assert_eq!(clean_plan.warnings, Vec::new());
}

#[test]
fn native_name_routes_output_and_is_stripped_from_native_files() {
    let store = MarkdownStore {
        rules: vec![
            try_rule(
                "coding-style.md",
                "---\nharnesses: [claude]\n---\n\n# Claude Style\n",
            )
            .expect("claude rule"),
            try_rule(
                "coding-style-agy.md",
                "---\nharnesses: [agy]\nnative_name: coding-style\n---\n\n# Agy Style\n",
            )
            .expect("agy rule"),
        ],
        skills: vec![
            try_skill(
                "paseo-advisor",
                "---\nname: paseo-advisor\nharnesses: [claude]\n---\n\n# Claude Skill\n",
                vec![],
            )
            .expect("claude skill"),
            try_skill(
                "paseo-advisor-agy",
                "---\nname: paseo-advisor\nharnesses: [agy]\nnative_name: paseo-advisor\n---\n\n# Agy Skill\n",
                vec![("references/guide.md", b"Guide".to_vec())],
            )
            .expect("agy skill"),
        ],
        commands: vec![],
        agents: vec![],
    };

    let machine = try_machine("mac").expect("machine");
    let home = Path::new("/home/user");
    let plan = plan_md_all(&store, &machine, home).expect("plan");
    let agy_rule = find_file(
        &plan.files,
        &home.join(".gemini/config/rules/coding-style.md"),
    )
    .expect("agy rule written to native_name");
    let agy_rule_text = file_text(agy_rule).expect("utf8");
    assert!(!agy_rule_text.contains("native_name"));
    assert!(
        find_file(
            &plan.files,
            &home.join(".gemini/config/rules/coding-style-agy.md")
        )
        .is_none()
    );

    let agy_skill = find_file(
        &plan.files,
        &home.join(".gemini/config/skills/paseo-advisor/SKILL.md"),
    )
    .expect("agy skill written to native_name");
    let agy_skill_text = file_text(agy_skill).expect("utf8");
    assert!(!agy_skill_text.contains("native_name"));
    assert!(
        find_file(
            &plan.files,
            &home.join(".gemini/config/skills/paseo-advisor/references/guide.md")
        )
        .is_some()
    );
    assert!(
        find_file(
            &plan.files,
            &home.join(".gemini/config/skills/paseo-advisor-agy/SKILL.md")
        )
        .is_none()
    );
}

#[test]
fn native_skill_collisions_follow_adapter_support() -> Result<(), Box<dyn std::error::Error>> {
    for harness in Harness::ALL {
        let tmp = TempDir::new()?;
        let root = Harness::store_root(tmp.path().to_path_buf());
        for (dir, routing) in [
            ("manual", "disable-model-invocation: true".to_owned()),
            ("variant", format!("harnesses: [{harness}]")),
        ] {
            let path = tmp.path().join("skills").join(dir);
            std::fs::create_dir_all(&path)?;
            std::fs::write(
                path.join("SKILL.md"),
                format!("---\nnative_name: shared\n{routing}\n---\n# Skill\n"),
            )?;
        }
        let loaded = zaino_config::load_markdown_store(&root);
        match harness {
            Harness::Claude | Harness::Codex | Harness::OpenCode => assert!(matches!(
                loaded,
                Err(zaino_config::StoreLoadError::NativePathCollision { .. })
            )),
            Harness::Agy => assert_eq!(loaded?.skills.len(), 2),
        }
    }
    Ok(())
}

fn assert_skill_and_command_paths(
    plan: &zaino_harness::GenerationPlan,
    home: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let manual_claude = find_file(
        &plan.files,
        &home
            .join(".claude")
            .join("skills")
            .join("manual-only")
            .join("SKILL.md"),
    )
    .ok_or("claude manual skill")?;
    assert!(
        file_text(manual_claude)
            .ok_or("utf-8")?
            .contains("disable-model-invocation: true")
    );
    let agy_manual = home
        .join(".gemini")
        .join("config")
        .join("skills")
        .join("manual-only")
        .join("SKILL.md");
    assert!(!plan.files.iter().any(|f| f.target_path == agy_manual));

    let explicit_agy_bin = find_file(
        &plan.files,
        &home
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("explicit-agy")
            .join("references")
            .join("bin.dat"),
    )
    .ok_or("explicit agy supporting file")?;
    assert_eq!(explicit_agy_bin.contents, vec![0, 1, 255]);
    assert_eq!(explicit_agy_bin.approx_tokens, None);

    let cmd = find_file(
        &plan.files,
        &home.join(".claude").join("commands").join("ship.md"),
    )
    .ok_or("claude command")?;
    assert!(file_text(cmd).ok_or("utf-8")?.contains("argument-hint:"));
    let ag = find_file(
        &plan.files,
        &home.join(".claude").join("agents").join("reviewer.md"),
    )
    .ok_or("claude agent")?;
    assert!(!file_text(ag).ok_or("utf-8")?.contains("harnesses:"));
    assert!(!plan.files.iter().any(|f| {
        f.harness == Harness::Agy
            && (f.target_path.to_string_lossy().contains("commands")
                || f.target_path.to_string_lossy().contains("agents"))
    }));

    let boundaries = native_cleanup_boundaries(home, &zaino_harness::ClaudePaths::from_home(home));
    assert!(boundaries.contains(&home.join(".claude").join("rules")));
    assert!(boundaries.contains(&home.join(".gemini").join("config").join("rules")));
    Ok(())
}
