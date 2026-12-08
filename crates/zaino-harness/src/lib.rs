//! Synchronous Harness adapters and dispatch types for Zaino.

mod agy;
mod claude;

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zaino_config::{
    ConditionContext, ConditionalError, Frontmatter, FrontmatterError, MachineName, MarkdownStore,
    RuleEntry, SkillEntry, estimate_tokens, evaluate_conditionals,
};

pub use agy::{AGY_ALWAYS_ON_TOKEN_BUDGET, AGY_ALWAYS_ON_WARN_THRESHOLD, AGY_RULE_MAX_BYTES};

/// Supported coding-agent Harnesses in Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    /// Claude Code CLI.
    Claude,
    /// Antigravity (`agy`) CLI.
    Agy,
}

impl Harness {
    /// All Phase 1 Harnesses in canonical display order.
    pub const ALL: [Self; 2] = [Self::Claude, Self::Agy];

    /// Returns the lowercase config identifier used in Store routing keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }

    /// Returns the human-facing Harness name.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Agy => "agy",
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One native output file produced by pure Harness planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    /// Destination path on the local filesystem.
    pub target_path: PathBuf,
    /// Target Harness that owns this file.
    pub harness: Harness,
    /// Store-relative source paths contributing to this file.
    pub sources: Vec<String>,
    /// Exact native file bytes to write.
    pub contents: Vec<u8>,
    /// Estimated `≈` tokens for Markdown rule/skill outputs (`None` for supporting files).
    pub approx_tokens: Option<usize>,
}

/// Non-fatal generation warnings surfaced on `stderr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerationWarning {
    /// `agy` always-on rules (`AGENTS.md` + `trigger: always_on`) approach or exceed 20,000 tokens.
    AgyAlwaysOnBudget {
        /// Estimated total always-on tokens (`chars / 4`).
        tokens: usize,
        /// Warning threshold (`16_000`).
        warn_threshold: usize,
        /// Configured `agy` always-on budget (`20_000`).
        budget: usize,
    },
}

impl fmt::Display for GenerationWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AgyAlwaysOnBudget {
                tokens,
                warn_threshold,
                budget,
            } => {
                if *tokens > *budget {
                    write!(
                        f,
                        "agy always-on rules use ≈{tokens} tokens, exceeding the {budget}-token always-on budget"
                    )
                } else {
                    write!(
                        f,
                        "agy always-on rules use ≈{tokens} tokens, approaching the {budget}-token always-on budget (warning threshold: {warn_threshold})"
                    )
                }
            }
        }
    }
}

/// Pure generation plan across one or more Harnesses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenerationPlan {
    /// Native files to write.
    pub files: Vec<PlannedFile>,
    /// Non-fatal budget or policy warnings.
    pub warnings: Vec<GenerationWarning>,
}

/// Errors returned while planning native Harness generation.
#[derive(Debug, Error)]
pub enum HarnessGenerationError {
    /// Evaluating conditional comment blocks in a Markdown entry failed.
    #[error("invalid conditional block in `{store_path}`: {source}")]
    Conditional {
        /// Store-relative path of the offending file.
        store_path: String,
        /// Underlying conditional error.
        #[source]
        source: ConditionalError,
    },
    /// Rendering native YAML frontmatter failed.
    #[error("failed to render native frontmatter for `{store_path}`: {source}")]
    Frontmatter {
        /// Store-relative path of the offending file.
        store_path: String,
        /// Underlying frontmatter error.
        #[source]
        source: FrontmatterError,
    },
    /// Rendered `agy` rule exceeded the 24 KB per-file limit.
    #[error(
        "agy rule `{store_path}` ({bytes} bytes -> `{target_path}`) exceeds the {max_bytes}-byte (24 KB) per-file limit"
    )]
    AgyRuleTooLarge {
        /// Store-relative source path(s).
        store_path: String,
        /// Target native path (`AGENTS.md` or `rules/<name>.md`).
        target_path: PathBuf,
        /// Actual UTF-8 byte length.
        bytes: usize,
        /// Maximum allowed byte length (`24_576`).
        max_bytes: usize,
    },
}

/// Plans native generation for a single [`Harness`] without touching the filesystem.
pub fn plan_harness_generation(
    harness: Harness,
    store: &MarkdownStore,
    machine: &MachineName,
    home_dir: &Path,
) -> Result<GenerationPlan, HarnessGenerationError> {
    match harness {
        Harness::Claude => claude::plan(store, machine, home_dir),
        Harness::Agy => agy::plan(store, machine, home_dir),
    }
}

/// Plans native generation across all Phase 1 Harnesses in canonical order.
pub fn plan_generation(
    store: &MarkdownStore,
    machine: &MachineName,
    home_dir: &Path,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let mut combined = GenerationPlan::default();
    for harness in Harness::ALL {
        let mut part = plan_harness_generation(harness, store, machine, home_dir)?;
        combined.files.append(&mut part.files);
        combined.warnings.append(&mut part.warnings);
    }
    Ok(combined)
}

/// Returns native target directories above which stale empty-directory pruning must stop.
pub fn native_cleanup_boundaries(home_dir: &Path) -> Vec<PathBuf> {
    let mut boundaries = Vec::new();
    for harness in Harness::ALL {
        let mut dirs = match harness {
            Harness::Claude => claude::cleanup_boundaries(home_dir),
            Harness::Agy => agy::cleanup_boundaries(home_dir),
        };
        boundaries.append(&mut dirs);
    }
    boundaries
}

pub(crate) fn evaluate_body(
    store_path: &str,
    body: &str,
    ctx: &ConditionContext<'_>,
) -> Result<String, HarnessGenerationError> {
    evaluate_conditionals(body, ctx).map_err(|source| HarnessGenerationError::Conditional {
        store_path: store_path.to_owned(),
        source,
    })
}

pub(crate) fn render_with_frontmatter(
    harness: Harness,
    store_path: &str,
    target_path: PathBuf,
    sources: Vec<String>,
    frontmatter: &Frontmatter,
    body: &str,
) -> Result<PlannedFile, HarnessGenerationError> {
    let rendered = frontmatter.render_markdown(body).map_err(|source| {
        HarnessGenerationError::Frontmatter {
            store_path: store_path.to_owned(),
            source,
        }
    })?;
    let approx_tokens = Some(estimate_tokens(&rendered));
    Ok(PlannedFile {
        target_path,
        harness,
        sources,
        contents: rendered.into_bytes(),
        approx_tokens,
    })
}

pub(crate) fn plan_root_rules(
    harness: Harness,
    rules: &[RuleEntry],
    machine: &MachineName,
    ctx: &ConditionContext<'_>,
    target_path: PathBuf,
) -> Result<Option<PlannedFile>, HarnessGenerationError> {
    let mut chunks = Vec::new();
    let mut sources = Vec::new();

    for rule in rules {
        if !rule.is_root
            || !rule
                .doc
                .routing
                .matches_default_generate(harness.as_str(), machine)
        {
            continue;
        }
        let evaluated = evaluate_body(&rule.store_path, &rule.doc.body, ctx)?;
        let trimmed = evaluated.trim_matches('\n');
        if trimmed.is_empty() {
            continue;
        }
        chunks.push(trimmed.to_owned());
        sources.push(rule.store_path.clone());
    }

    if chunks.is_empty() {
        return Ok(None);
    }

    let mut rendered = chunks.join("\n\n");
    rendered.push('\n');
    let approx_tokens = Some(estimate_tokens(&rendered));

    Ok(Some(PlannedFile {
        target_path,
        harness,
        sources,
        contents: rendered.into_bytes(),
        approx_tokens,
    }))
}

pub(crate) fn plan_skills<F>(
    harness: Harness,
    skills: &[SkillEntry],
    ctx: &ConditionContext<'_>,
    skills_dir: &Path,
    include: F,
) -> Result<Vec<PlannedFile>, HarnessGenerationError>
where
    F: Fn(&SkillEntry) -> bool,
{
    let mut planned = Vec::new();
    for skill in skills {
        if !include(skill) {
            continue;
        }
        let skill_root = skills_dir.join(&skill.name);
        let body = evaluate_body(&skill.store_path, &skill.doc.body, ctx)?;
        let frontmatter = skill.doc.frontmatter.without_routing_keys();
        planned.push(render_with_frontmatter(
            harness,
            &skill.store_path,
            skill_root.join("SKILL.md"),
            vec![skill.store_path.clone()],
            &frontmatter,
            &body,
        )?);

        for sf in &skill.supporting_files {
            planned.push(PlannedFile {
                target_path: skill_root.join(&sf.relative_path),
                harness,
                sources: vec![sf.store_path.clone()],
                contents: sf.bytes.clone(),
                approx_tokens: None,
            });
        }
    }
    Ok(planned)
}
