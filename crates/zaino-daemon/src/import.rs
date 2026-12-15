//! Native Claude Code and `agy` configuration import into the plain-text Store.

mod markdown;
mod structured;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    ConditionContext, ConditionalError, Frontmatter, FrontmatterError, MarkdownDocument,
    StoreError, StoreLoadError, StoreRoot, init_store, is_valid_var_name, load_markdown_routing,
    merge_conditional_body, parse_markdown_document, read_bounded, splice_markdown_body,
};
use zaino_harness::{
    FilePermissions, Harness, MarkdownImportOptions, NativeTargetKind, classify_native_path,
    convert_markdown_for_store, rule_native_frontmatter,
};

use crate::drift::{DriftError, record_adopted_path, tracked_manifest_entry};
use crate::generate::atomic_write::write_bytes_atomic;
use crate::generate::load_manifest;
use crate::paths::DaemonPaths;

mod into_source;
pub(crate) use into_source::{
    adopt_into_source, adopt_native_root, can_adopt_into_source, check_native_target,
};
use markdown::{import_all_markdown, import_single_skill_file, sanitize_markdown_secrets};
use structured::{
    import_agy_hooks_file, import_agy_mcp_file, import_agy_settings_file, import_all_structured,
    import_claude_mcp_file, import_claude_settings_file,
};

pub(crate) const MAX_STORE_FILE_BYTES: u64 = zaino_protocol::MAX_FRAME_SIZE_BYTES as u64;

pub(crate) fn read_bounded_bytes(path: &Path, max_bytes: u64) -> std::io::Result<Option<Vec<u8>>> {
    read_bounded(fs::File::open(path)?, max_bytes)
}

fn read_existing_markdown(path: &Path) -> Result<Option<String>, ImportError> {
    match markdown::read_utf8(path) {
        Ok(Some(text)) => Ok(Some(text)),
        Ok(None) => Err(ImportError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_STORE_FILE_BYTES,
        }),
        Err(ImportError::ReadFile { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Candidate secret value detected in a native structured config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretCandidate {
    /// Native source file path where the secret candidate was found.
    pub source_path: PathBuf,
    /// Structured field path (for example `mcpServers.github.env.GITHUB_TOKEN`).
    pub field_path: String,
    /// Suggested POSIX environment variable name.
    pub suggested_var: String,
    /// Redacted preview for terminal display without revealing the full credential.
    pub redacted_preview: String,
}

/// User or automated decision for a detected secret candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretDecision {
    /// Replace the raw credential with `${VAR_NAME}` in the Store.
    ReplaceWithVar(String),
    /// Omit the secret field/entry so the raw credential is never written to the Store.
    Skip,
}

/// Confirmation boundary for handling secret-like values during `import`.
pub trait SecretPrompter {
    /// Decides whether to replace a detected secret candidate with `${VAR}` or omit it.
    fn confirm_secret(
        &mut self,
        candidate: &SecretCandidate,
    ) -> Result<SecretDecision, ImportError>;
}

/// Non-interactive prompter that never reads stdin and safely omits every secret candidate.
#[derive(Debug, Default, Clone, Copy)]
pub struct NonInteractiveSecretPrompter;

impl SecretPrompter for NonInteractiveSecretPrompter {
    fn confirm_secret(
        &mut self,
        _candidate: &SecretCandidate,
    ) -> Result<SecretDecision, ImportError> {
        Ok(SecretDecision::Skip)
    }
}

/// Interactive terminal prompter backed by explicit `BufRead` and `Write` streams.
pub struct TerminalSecretPrompter<'a, R: ?Sized, W: ?Sized> {
    reader: &'a mut R,
    writer: &'a mut W,
    eof_reached: bool,
    eof_skipped_count: usize,
}

impl<'a, R, W> TerminalSecretPrompter<'a, R, W>
where
    R: BufRead + ?Sized,
    W: Write + ?Sized,
{
    /// Creates a prompter reading answers from `reader` and writing prompts to `writer`.
    pub fn new(reader: &'a mut R, writer: &'a mut W) -> Self {
        Self {
            reader,
            writer,
            eof_reached: false,
            eof_skipped_count: 0,
        }
    }

    /// Returns the number of secret prompts skipped because `reader` reached EOF.
    pub fn eof_skipped_count(&self) -> usize {
        self.eof_skipped_count
    }
}

impl<R, W> SecretPrompter for TerminalSecretPrompter<'_, R, W>
where
    R: BufRead + ?Sized,
    W: Write + ?Sized,
{
    fn confirm_secret(
        &mut self,
        candidate: &SecretCandidate,
    ) -> Result<SecretDecision, ImportError> {
        if self.eof_reached {
            self.eof_skipped_count += 1;
            return Ok(SecretDecision::Skip);
        }

        writeln!(
            self.writer,
            "Secret-like value detected in {} ({}): {}",
            candidate.source_path.display(),
            candidate.field_path,
            candidate.redacted_preview
        )
        .map_err(ImportError::PromptIo)?;
        write!(
            self.writer,
            "Replace with ${{{}}}? [y/N/VAR_NAME]: ",
            candidate.suggested_var
        )
        .map_err(ImportError::PromptIo)?;
        self.writer.flush().map_err(ImportError::PromptIo)?;

        let mut line = String::new();
        let bytes_read = self
            .reader
            .read_line(&mut line)
            .map_err(ImportError::PromptIo)?;
        if bytes_read == 0 {
            writeln!(self.writer).map_err(ImportError::PromptIo)?;
            self.eof_reached = true;
            self.eof_skipped_count += 1;
            return Ok(SecretDecision::Skip);
        }
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes") {
            Ok(SecretDecision::ReplaceWithVar(
                candidate.suggested_var.clone(),
            ))
        } else if !trimmed.eq_ignore_ascii_case("n")
            && !trimmed.eq_ignore_ascii_case("no")
            && !trimmed.is_empty()
            && is_valid_var_name(trimmed)
        {
            Ok(SecretDecision::ReplaceWithVar(trimmed.to_owned()))
        } else {
            Ok(SecretDecision::Skip)
        }
    }
}

/// Record of a secret replaced with `${VAR}` during `import`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacedSecret {
    /// Structured field path where replacement occurred.
    pub field_path: String,
    /// Environment variable name referenced as `${VAR}`.
    pub var_name: String,
}

/// Record of a secret omitted during `import` so raw credentials never enter the Store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedSecret {
    /// Native source file path.
    pub source_path: PathBuf,
    /// Structured field path that was omitted.
    pub field_path: String,
}

/// Summary report returned by [`run_import`] and [`import_path`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Store files written or updated during this import run.
    pub imported_files: Vec<PathBuf>,
    /// Permission policy used for each file in [`Self::imported_files`].
    pub imported_permissions: BTreeMap<PathBuf, FilePermissions>,
    /// Store destinations this import considered, including files that were already identical.
    pub destinations: Vec<PathBuf>,
    /// Store files removed during this import run (for example a renamed MCP file).
    pub removed_files: Vec<PathBuf>,
    /// Legacy git-sync hook commands (`sync.sh`, `push.sh`) skipped during import.
    pub skipped_legacy_hooks: Vec<String>,
    /// Secrets confirmed and replaced with `${VAR}` references.
    pub replaced_secrets: Vec<ReplacedSecret>,
    /// Secrets declined or skipped in non-interactive mode (never written to the Store).
    pub skipped_secrets: Vec<SkippedSecret>,
    /// Native source files skipped whole because they contain skipped secrets.
    pub skipped_files: Vec<PathBuf>,
    /// Existing Store files with differing content that were skipped during non-forced import.
    pub conflicts: Vec<PathBuf>,
    /// Non-fatal warnings encountered while importing native files.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OverwriteMode {
    SkipConflicts,
    Overwrite,
}

/// Errors returned by `zaino-daemon import` and [`import_path`].
#[derive(Debug, Error)]
pub enum ImportError {
    /// Initializing the Store directories failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Normalizing or rendering Markdown frontmatter failed.
    #[error("failed to parse Markdown in `{path}`: {source}")]
    Markdown {
        /// Native source file path.
        path: PathBuf,
        /// Underlying frontmatter error.
        #[source]
        source: FrontmatterError,
    },
    /// Reading a native directory failed.
    #[error("failed to read directory `{path}`: {source}")]
    ReadDir {
        /// Directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Reading a native source file failed.
    #[error("failed to read file `{path}`: {source}")]
    ReadFile {
        /// File path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Source file exceeds the maximum allowed Store file size.
    #[error("file `{path}` exceeds maximum size of {max_bytes} bytes")]
    FileTooLarge {
        /// File path.
        path: PathBuf,
        /// Maximum allowed size in bytes.
        max_bytes: u64,
    },
    /// Writing a Store target file failed.
    #[error("failed to write Store file `{path}`: {source}")]
    WriteFile {
        /// Target Store path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Creating a Store parent directory failed.
    #[error("failed to create directory `{path}`: {source}")]
    CreateDir {
        /// Directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing a native JSON config file failed.
    #[error("failed to parse JSON in `{path}`: {source}")]
    ParseJson {
        /// JSON file path.
        path: PathBuf,
        /// Underlying `serde_json` error.
        #[source]
        source: serde_json::Error,
    },
    /// Parsing an existing Store TOML file failed.
    #[error("failed to parse TOML in `{path}`: {source}")]
    ParseToml {
        /// Existing TOML file path.
        path: PathBuf,
        /// Underlying `toml` error.
        #[source]
        source: toml::de::Error,
    },
    /// Serializing a Store TOML file failed.
    #[error("failed to serialize TOML for `{path}`: {source}")]
    SerializeToml {
        /// Target TOML file path.
        path: PathBuf,
        /// Underlying toml error.
        #[source]
        source: toml::ser::Error,
    },
    /// Interactive prompt I/O failed.
    #[error("failed to read or write secret confirmation prompt: {0}")]
    PromptIo(#[source] std::io::Error),
    /// A prompter supplied an invalid POSIX variable name for `${VAR}` replacement.
    #[error("invalid environment variable name `{name}` for ${{VAR}} replacement")]
    InvalidVarName {
        /// Invalid variable name.
        name: String,
    },
    /// Single-file import path does not exist or is not a file.
    #[error("import path `{path}` does not exist or is not a file")]
    MissingSourceFile {
        /// Requested path.
        path: PathBuf,
    },
    /// Single-file import path is outside known native locations and is not a Markdown rule.
    #[error("unsupported single-file import path `{path}`")]
    UnsupportedSingleFile {
        /// Requested path.
        path: PathBuf,
    },
    /// Unclassified `CLAUDE.md` or `AGENTS.md` cannot overwrite the global root rule.
    #[error(
        "refusing to import unclassified `{path}` over the global root rule; pass a Harness root file instead"
    )]
    UnclassifiedRootRule {
        /// Requested path.
        path: PathBuf,
    },
    /// Refused to write into or through a symlink inside the Store.
    #[error("refusing to write Store file through symlink `{path}`")]
    SymlinkTarget {
        /// Symlink path encountered inside the Store.
        path: PathBuf,
    },
    /// Native Markdown edit could not be safely merged back into the Store file.
    #[error(
        "cannot safely adopt `{native_path}` into Store `{store_path}`: {reason}. Run `zaino-daemon generate --overwrite {native_path}` to restore the Store version"
    )]
    UnmappableAdopt {
        /// Native file path that was edited.
        native_path: PathBuf,
        /// Target Store file path.
        store_path: PathBuf,
        /// Why the edit could not be mapped.
        reason: String,
    },
    /// Evaluating Store conditional blocks failed while preparing an Adopt merge.
    #[error(transparent)]
    Conditional(#[from] ConditionalError),
    /// Reading the state manifest failed while resolving Adopt identity.
    #[error(transparent)]
    Manifest(#[from] crate::generate::GenerateError),
    /// Resolving the active Machine identity failed while preparing an Adopt merge.
    #[error(transparent)]
    Machine(#[from] crate::identity::MachineIdentityError),
    /// Refused to overwrite an unrelated Store variant with a new import.
    #[error(
        "refusing to import `{native_path}`: Store target `{target}` is not a variant for native name `{native_name}`"
    )]
    VariantTargetConflict {
        /// Native source path.
        native_path: PathBuf,
        /// Existing Store path that occupies the disambiguated variant name.
        target: PathBuf,
        /// Native name the new variant would use.
        native_name: String,
    },
    /// Updating the local state manifest after Adopt failed.
    #[error(transparent)]
    Drift(#[from] DriftError),
    /// Loading the Markdown Store while resolving an import target failed.
    #[error("cannot resolve the import target: the Store failed to load: {0}")]
    StoreLoad(#[from] StoreLoadError),
    /// The native edit could not be written back to its recorded source.
    #[error("cannot adopt into existing source: {0}")]
    IntoSource(String),
    /// The Store write succeeded, but the Drift baseline could not be updated.
    #[error(
        "Store source `{store_path}` contains the adopted edit, but Drift was not cleared: {source}. Retry Adopt into existing source"
    )]
    IntoSourceManifest {
        /// Store-relative path containing the adopted edit.
        store_path: String,
        /// Error writing the manifest.
        source: Box<crate::generate::GenerateError>,
    },
}

/// Imports all existing native Claude Code and `agy` Agent config into the Store.
pub fn run_import(
    paths: &DaemonPaths,
    prompter: &mut dyn SecretPrompter,
) -> Result<ImportReport, ImportError> {
    run_import_with_options(paths, false, prompter)
}

/// Imports all existing native Claude Code and `agy` Agent config into the Store, optionally overwriting conflicts.
pub fn run_import_with_options(
    paths: &DaemonPaths,
    force: bool,
    prompter: &mut dyn SecretPrompter,
) -> Result<ImportReport, ImportError> {
    init_store(paths.store_root())?;
    let store_root = paths.store_root().as_path();
    let home_dir = paths.home_dir();
    let mut report = ImportReport::default();
    let overwrite = if force {
        OverwriteMode::Overwrite
    } else {
        OverwriteMode::SkipConflicts
    };

    let claude_paths = paths.claude_paths();
    import_all_markdown(
        home_dir,
        &claude_paths,
        store_root,
        overwrite,
        prompter,
        &mut report,
    )?;
    import_all_structured(
        home_dir,
        &claude_paths,
        store_root,
        overwrite,
        prompter,
        &mut report,
    )?;

    Ok(report)
}

/// Pre-read bytes for a single native import source.
#[derive(Clone, Copy)]
pub(super) struct ImportSource<'a> {
    /// Native source path used for classification and reports.
    pub path: &'a Path,
    /// Source bytes read once by the caller.
    pub bytes: &'a [u8],
}

impl<'a> ImportSource<'a> {
    pub(super) fn text(&self) -> Result<&'a str, ImportError> {
        source_str(self.path, self.bytes)
    }
}

/// Options controlling how a Markdown import merges into an existing Store file.
#[derive(Clone, Copy)]
pub(super) struct AdoptContext<'a> {
    /// Active Machine name for conditional evaluation.
    pub machine: Option<&'a str>,
    /// Store-relative sources tracked for this native target; `None` for a plain import.
    pub tracked_sources: Option<&'a [String]>,
}

/// Imports a single native file into the Store (`zaino-daemon import <path>` and Drift Adopt).
pub fn import_path(
    paths: &DaemonPaths,
    file_path: &Path,
    prompter: &mut dyn SecretPrompter,
) -> Result<ImportReport, ImportError> {
    let abs_path = resolve_input_path(file_path)?;
    if !abs_path.is_file() {
        return Err(ImportError::MissingSourceFile { path: abs_path });
    }
    let Some(source_bytes) =
        read_bounded_bytes(&abs_path, MAX_STORE_FILE_BYTES).map_err(|source| {
            ImportError::ReadFile {
                path: abs_path.clone(),
                source,
            }
        })?
    else {
        init_store(paths.store_root())?;
        let canonical_home =
            fs::canonicalize(paths.home_dir()).unwrap_or_else(|_| paths.home_dir().to_path_buf());
        let canonical_claude = paths.claude_paths();
        if matches!(
            classify_native_path(&canonical_home, &canonical_claude, &abs_path),
            Some(NativeTargetKind::ClaudeSkill { .. } | NativeTargetKind::AgySkill { .. })
        ) {
            return Ok(ImportReport {
                warnings: vec![format!(
                    "skipped oversized skill file: {}",
                    abs_path.display()
                )],
                ..Default::default()
            });
        }
        return Err(ImportError::FileTooLarge {
            path: abs_path,
            max_bytes: MAX_STORE_FILE_BYTES,
        });
    };
    let tracked = tracked_manifest_target(paths, &abs_path)?;
    let (machine, sources) = match tracked {
        Some((machine, sources)) => (Some(machine), Some(sources)),
        None => (None, None),
    };
    import_path_with_source_and_machine(
        paths,
        ImportSource {
            path: &abs_path,
            bytes: &source_bytes,
        },
        machine.as_deref(),
        sources.as_deref(),
        prompter,
    )
}

/// Returns the manifest Machine and Store-relative sources when `source` is a tracked target.
///
/// `source` matches by its lexical native path, never by file identity, so symlinked sibling
/// Harness paths keep their own entries.
pub(crate) fn tracked_manifest_target(
    paths: &DaemonPaths,
    source: &Path,
) -> Result<Option<(String, Vec<String>)>, ImportError> {
    let Some(manifest) = load_manifest(&paths.state_manifest_path())? else {
        return Ok(None);
    };
    let entry = tracked_manifest_entry(paths, &manifest, source)?;
    Ok(entry.map(|entry| (manifest.machine.as_str().to_owned(), entry.sources.clone())))
}

pub(crate) fn resolve_adopt_machine(paths: &DaemonPaths) -> Result<Option<String>, ImportError> {
    Ok(load_manifest(&paths.state_manifest_path())?
        .map(|manifest| manifest.machine.as_str().to_owned()))
}

pub(crate) fn import_path_with_source_and_machine(
    paths: &DaemonPaths,
    source: ImportSource<'_>,
    machine: Option<&str>,
    tracked_sources: Option<&[String]>,
    prompter: &mut dyn SecretPrompter,
) -> Result<ImportReport, ImportError> {
    init_store(paths.store_root())?;
    let store_root = paths.store_root().as_path();
    let canonical_home =
        fs::canonicalize(paths.home_dir()).unwrap_or_else(|_| paths.home_dir().to_path_buf());
    let canonical_claude = paths.claude_paths();
    let mut report = ImportReport::default();
    let adopt = AdoptContext {
        machine,
        tracked_sources,
    };

    match classify_native_path(&canonical_home, &canonical_claude, source.path).as_ref() {
        Some(kind @ NativeTargetKind::ClaudeRootRule) => {
            import_single_markdown(
                store_root,
                source,
                &store_root.join("rules").join("claude.md"),
                &MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: Some(Harness::Claude),
                    native_name: None,
                },
                Some(kind),
                false,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(kind @ NativeTargetKind::AgyRootRule) => {
            import_single_markdown(
                store_root,
                source,
                &store_root.join("rules").join("agents.md"),
                &MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: Some(Harness::Agy),
                    native_name: None,
                },
                Some(kind),
                false,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(kind @ NativeTargetKind::ClaudeTopicRule { file_name }) => {
            import_topic_rule(
                paths,
                store_root,
                source,
                Harness::Claude,
                file_name.as_str(),
                kind,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(kind @ NativeTargetKind::AgyTopicRule { file_name }) => {
            import_topic_rule(
                paths,
                store_root,
                source,
                Harness::Agy,
                file_name.as_str(),
                kind,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(
            kind @ NativeTargetKind::ClaudeSkill {
                skill_name,
                rel_path,
            },
        ) => {
            import_skill_file(
                paths,
                source,
                Harness::Claude,
                skill_name.as_str(),
                rel_path.as_path(),
                kind,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(
            kind @ NativeTargetKind::AgySkill {
                skill_name,
                rel_path,
            },
        ) => {
            import_skill_file(
                paths,
                source,
                Harness::Agy,
                skill_name.as_str(),
                rel_path.as_path(),
                kind,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(kind @ NativeTargetKind::ClaudeCommand { file_name }) => {
            import_single_markdown(
                store_root,
                source,
                &store_root.join("commands").join(file_name.as_str()),
                &MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: false,
                    tag_claude_only: true,
                    force_harness_tag: None,
                    native_name: None,
                },
                Some(kind),
                false,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(kind @ NativeTargetKind::ClaudeAgent { file_name }) => {
            import_single_markdown(
                store_root,
                source,
                &store_root.join("agents").join(file_name.as_str()),
                &MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: false,
                    tag_claude_only: true,
                    force_harness_tag: None,
                    native_name: None,
                },
                Some(kind),
                false,
                adopt,
                prompter,
                &mut report,
            )?;
        }
        Some(NativeTargetKind::ClaudeMcpConfig) => {
            import_claude_mcp_file(source, store_root, prompter, &mut report)?;
        }
        Some(NativeTargetKind::AgyMcpConfig) => {
            import_agy_mcp_file(source, store_root, prompter, &mut report)?;
        }
        Some(NativeTargetKind::ClaudeSettings) => {
            import_claude_settings_file(source, store_root, prompter, &mut report)?;
        }
        Some(NativeTargetKind::AgyHooks) => {
            import_agy_hooks_file(source, store_root, prompter, &mut report)?;
        }
        Some(NativeTargetKind::AgySettings) => {
            import_agy_settings_file(source, store_root, prompter, &mut report)?;
        }
        None => {
            import_unclassified_markdown(source, store_root, prompter, &mut report)?;
        }
    }

    let manifest_sources = if report.imported_files.is_empty() {
        // An idempotent retry writes no bytes. Keep the manifest update so ownership records
        // the Store files that a previous call wrote before its manifest save failed.
        report.destinations.clone()
    } else {
        report.imported_files.clone()
    };
    if !manifest_sources.is_empty() {
        let manifest_report = ImportReport {
            imported_files: manifest_sources,
            ..ImportReport::default()
        };
        record_adopted_path(paths, source.path, &manifest_report, source.bytes)?;
    }
    Ok(report)
}

#[expect(
    clippy::too_many_arguments,
    reason = "single-file rule import needs the resolved target, Adopt state, and report state"
)]
fn import_topic_rule(
    paths: &DaemonPaths,
    store_root: &Path,
    source: ImportSource<'_>,
    harness: Harness,
    file_name: &str,
    kind: &NativeTargetKind,
    adopt: AdoptContext<'_>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let default_target = store_root.join("rules").join(file_name);
    let native_stem = Path::new(file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(file_name);
    let (target, variant) =
        match resolve_store_rule_target(paths, store_root, source.path, harness, file_name)? {
            Some(target) => {
                let variant = target != default_target;
                (target, variant)
            }
            None if default_target.is_file() => {
                let variant_target =
                    store_root
                        .join("rules")
                        .join(markdown::disambiguate_store_name(
                            file_name,
                            harness.as_str(),
                        ));
                ensure_variant_target_allowed(&variant_target, native_stem, source.path)?;
                (variant_target, true)
            }
            None => (default_target, false),
        };
    let opts = if variant {
        markdown::variant_markdown_options(native_stem, harness)
    } else {
        MarkdownImportOptions {
            harness,
            is_root: false,
            tag_claude_only: false,
            force_harness_tag: None,
            native_name: None,
        }
    };
    // The loaded Store target is authoritative for a single-file import. A stale manifest
    // source must not turn a normal import into an unmappable Adopt.
    let reconciled;
    let adopt = match (
        adopt.tracked_sources,
        store_relative_string(store_root, &target),
    ) {
        (Some(sources), Some(rel)) if sources.len() == 1 && sources[0] != rel => {
            reconciled = vec![rel];
            AdoptContext {
                machine: adopt.machine,
                tracked_sources: Some(&reconciled),
            }
        }
        _ => adopt,
    };
    import_single_markdown(
        store_root,
        source,
        &target,
        &opts,
        Some(kind),
        true,
        adopt,
        prompter,
        report,
    )
}

/// Rejects a disambiguated rule variant target that belongs to a different native name.
fn ensure_variant_target_allowed(
    target: &Path,
    native_name: &str,
    source: &Path,
) -> Result<(), ImportError> {
    let Some(existing_raw) = read_existing_markdown(target)? else {
        return Ok(());
    };
    let doc = parse_markdown_document(&existing_raw).map_err(|source| ImportError::Markdown {
        path: target.to_path_buf(),
        source,
    })?;
    let existing_name = doc
        .frontmatter
        .get_native_name()
        .map_err(|source| ImportError::Markdown {
            path: target.to_path_buf(),
            source,
        })?
        .or_else(|| {
            target
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
        });
    if existing_name.as_deref() != Some(native_name) {
        return Err(ImportError::VariantTargetConflict {
            native_path: source.to_path_buf(),
            target: target.to_path_buf(),
            native_name: native_name.to_owned(),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "single-file skill import needs the resolved target, Adopt state, and report state"
)]
fn import_skill_file(
    paths: &DaemonPaths,
    source: ImportSource<'_>,
    harness: Harness,
    skill_name: &str,
    rel_path: &Path,
    kind: &NativeTargetKind,
    adopt: AdoptContext<'_>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let store_root = paths.store_root().as_path();
    let target_dir = resolve_store_skill_dir(paths, store_root, source.path, harness, skill_name)?;
    let target = target_dir.join(rel_path);
    let reconciled;
    let adopt = match (
        adopt.tracked_sources,
        store_relative_string(store_root, &target),
    ) {
        (Some(sources), Some(rel)) if sources.len() == 1 && sources[0] != rel => {
            reconciled = vec![rel];
            AdoptContext {
                machine: adopt.machine,
                tracked_sources: Some(&reconciled),
            }
        }
        _ => adopt,
    };
    import_single_skill_file(
        source,
        skill_name,
        rel_path,
        harness,
        &target_dir,
        store_root,
        Some(kind),
        adopt,
        prompter,
        report,
    )
}

/// Returns `path` relative to `store_root` with POSIX separators.
fn store_relative_string(store_root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(store_root)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

/// Builds a Store path from a Store-relative POSIX path with native separators.
fn store_relative_path(store_root: &Path, store_path: &str) -> PathBuf {
    let mut path = store_root.to_path_buf();
    path.extend(
        store_path
            .split(['/', '\\'])
            .filter(|component| !component.is_empty()),
    );
    path
}

/// Returns the single Store source recorded in the state manifest for `native_path`.
fn manifest_source(paths: &DaemonPaths, native_path: &Path) -> Result<Option<String>, ImportError> {
    let Some(manifest) = load_manifest(&paths.state_manifest_path())? else {
        return Ok(None);
    };
    let Some(entry) = tracked_manifest_entry(paths, &manifest, native_path)? else {
        return Ok(None);
    };
    Ok((entry.sources.len() == 1).then(|| entry.sources[0].clone()))
}

fn resolve_store_rule_target(
    paths: &DaemonPaths,
    store_root: &Path,
    native_path: &Path,
    harness: Harness,
    file_name: &str,
) -> Result<Option<PathBuf>, ImportError> {
    let manifest_source = manifest_source(paths, native_path)?;
    let (rules, _) = load_markdown_routing(
        &StoreRoot::new(store_root.to_path_buf()),
        MAX_STORE_FILE_BYTES,
    )?;
    let matches: Vec<_> = rules
        .iter()
        .filter(|rule| {
            !rule.is_root
                && rule.doc.routing.matches_harness(harness.as_str())
                && rule.native_file_name() == file_name
        })
        .collect();
    if let Some(source) = manifest_source
        .as_deref()
        .filter(|source| source.starts_with("rules/"))
        && let Some(rule) = matches
            .iter()
            .find(|rule| rule.store_path.as_str() == source)
    {
        return Ok(Some(store_relative_path(store_root, &rule.store_path)));
    }
    if let Some(rule) = matches.first() {
        return Ok(Some(store_relative_path(store_root, &rule.store_path)));
    }
    if let Some(source) = manifest_source
        .as_deref()
        .filter(|source| source.starts_with("rules/"))
        && let Some(rule) = rules.iter().find(|rule| rule.store_path.as_str() == source)
        && !rule.is_root
        && rule.doc.routing.matches_harness(harness.as_str())
    {
        return Ok(Some(store_relative_path(store_root, &rule.store_path)));
    }
    Ok(None)
}

fn store_skill_dir_from_source(store_root: &Path, source: &str) -> Option<PathBuf> {
    let mut components = Path::new(source).components();
    if components.next()?.as_os_str() != "skills" {
        return None;
    }
    let std::path::Component::Normal(name) = components.next()? else {
        return None;
    };
    Some(store_root.join("skills").join(name))
}

pub(crate) fn resolve_store_skill_dir(
    paths: &DaemonPaths,
    store_root: &Path,
    native_path: &Path,
    harness: Harness,
    skill_name: &str,
) -> Result<PathBuf, ImportError> {
    let default_dir = store_root.join("skills").join(skill_name);
    let manifest_source = manifest_source(paths, native_path)?;
    let (_, skills) = load_markdown_routing(
        &StoreRoot::new(store_root.to_path_buf()),
        MAX_STORE_FILE_BYTES,
    )?;
    let matches: Vec<_> = skills
        .iter()
        .filter(|skill| {
            skill.native_name() == skill_name
                && skill.doc.routing.matches_harness(harness.as_str())
                && (harness != Harness::Agy || skill.agy_generate_included())
        })
        .collect();
    let manifest_dir = manifest_source
        .as_deref()
        .filter(|source| source.starts_with("skills/"))
        .and_then(|source| store_skill_dir_from_source(store_root, source));
    if let Some(dir) = &manifest_dir
        && matches
            .iter()
            .any(|skill| store_root.join("skills").join(&skill.name) == *dir)
    {
        return Ok(dir.clone());
    }
    if let Some(skill) = matches.first() {
        return Ok(store_root.join("skills").join(&skill.name));
    }
    if let Some(dir) = manifest_dir
        && let Some(name) = dir.file_name().and_then(|name| name.to_str())
        && let Some(skill) = skills.iter().find(|skill| skill.name == name)
        && skill.doc.routing.matches_harness(harness.as_str())
        && (harness != Harness::Agy || skill.agy_generate_included())
    {
        return Ok(dir);
    }
    if default_dir.is_dir() {
        let variant_dir = store_root
            .join("skills")
            .join(markdown::disambiguate_store_name(
                skill_name,
                harness.as_str(),
            ));
        if variant_dir.is_dir() {
            let variant_name = variant_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let same_native = skills
                .iter()
                .find(|skill| skill.name == variant_name)
                .is_some_and(|skill| skill.native_name() == skill_name);
            if !same_native {
                return Err(ImportError::VariantTargetConflict {
                    native_path: native_path.to_path_buf(),
                    target: variant_dir,
                    native_name: skill_name.to_owned(),
                });
            }
        }
        Ok(variant_dir)
    } else {
        Ok(default_dir)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "import pipeline passes the classified destination, options, and Adopt state explicitly"
)]
fn import_single_markdown(
    store_root: &Path,
    source: ImportSource<'_>,
    dest_path: &Path,
    opts: &MarkdownImportOptions,
    target: Option<&NativeTargetKind>,
    preserve_routing: bool,
    adopt: AdoptContext<'_>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = sanitize_markdown_secrets(source.path, source.text()?, prompter, report)?
    else {
        return Ok(());
    };
    let converted = merge_or_convert_markdown_for_store(
        source.path,
        store_root,
        dest_path,
        &raw,
        opts,
        target,
        adopt,
    )?;
    let converted = if preserve_routing && adopt.tracked_sources.is_none() {
        markdown::preserve_existing_routing(&converted, dest_path)?
    } else {
        converted
    };
    let converted = if let Some(name) = opts.native_name.as_deref() {
        markdown::ensure_native_name(&converted, name, dest_path)?
    } else {
        converted
    };
    write_store_file(
        store_root,
        dest_path,
        converted.as_bytes(),
        FilePermissions::Default,
        OverwriteMode::Overwrite,
        report,
    )
}

pub(super) fn merge_or_convert_markdown_for_store(
    native_path: &Path,
    store_root: &Path,
    dest_path: &Path,
    raw: &str,
    opts: &MarkdownImportOptions,
    target: Option<&NativeTargetKind>,
    adopt: AdoptContext<'_>,
) -> Result<String, ImportError> {
    let Some(tracked_sources) = adopt.tracked_sources else {
        return convert_markdown(native_path, raw, opts);
    };
    let dest_rel = dest_path
        .strip_prefix(store_root)
        .map_err(|_| ImportError::UnmappableAdopt {
            native_path: native_path.to_path_buf(),
            store_path: dest_path.to_path_buf(),
            reason: "destination is outside the Store root".to_owned(),
        })?
        .to_string_lossy()
        .replace('\\', "/");
    if tracked_sources.len() != 1 {
        return Err(ImportError::UnmappableAdopt {
            native_path: native_path.to_path_buf(),
            store_path: dest_path.to_path_buf(),
            reason: format!(
                "native target is generated from {} Store files; Adopt needs exactly one",
                tracked_sources.len()
            ),
        });
    }
    if tracked_sources[0] != dest_rel {
        return Err(ImportError::UnmappableAdopt {
            native_path: native_path.to_path_buf(),
            store_path: dest_path.to_path_buf(),
            reason: format!(
                "native target is generated from Store file `{}`, not `{dest_rel}`",
                tracked_sources[0]
            ),
        });
    }
    match read_existing_markdown(dest_path)? {
        Some(existing_store_raw) => {
            let existing_doc = parse_markdown_document(&existing_store_raw).map_err(|source| {
                ImportError::Markdown {
                    path: dest_path.to_path_buf(),
                    source,
                }
            })?;
            let edited_doc =
                parse_markdown_document(raw).map_err(|source| ImportError::Markdown {
                    path: native_path.to_path_buf(),
                    source,
                })?;
            let cond_ctx = ConditionContext {
                harness: Some(opts.harness.as_str()),
                role: None,
                machine: adopt.machine,
            };
            let expected =
                expected_store_frontmatter(&existing_doc, dest_path, opts, target, &cond_ctx)?;
            if edited_doc.frontmatter != expected {
                return Err(ImportError::UnmappableAdopt {
                    native_path: native_path.to_path_buf(),
                    store_path: dest_path.to_path_buf(),
                    reason: "native frontmatter differs from the Store-generated frontmatter"
                        .to_owned(),
                });
            }
            let merged_body =
                merge_conditional_body(&existing_doc.body, &edited_doc.body, &cond_ctx).map_err(
                    |err| ImportError::UnmappableAdopt {
                        native_path: native_path.to_path_buf(),
                        store_path: dest_path.to_path_buf(),
                        reason: err.to_string(),
                    },
                )?;
            splice_markdown_body(&existing_store_raw, &merged_body).map_err(|source| {
                ImportError::Markdown {
                    path: dest_path.to_path_buf(),
                    source,
                }
            })
        }
        None => convert_markdown(native_path, raw, opts),
    }
}

/// Frontmatter `generate` writes for `dest_path` from the existing Store document.
fn expected_store_frontmatter(
    existing: &MarkdownDocument,
    dest_path: &Path,
    opts: &MarkdownImportOptions,
    target: Option<&NativeTargetKind>,
    ctx: &ConditionContext<'_>,
) -> Result<Frontmatter, ImportError> {
    if opts.is_root {
        return Ok(Frontmatter::default());
    }
    if !target.is_some_and(NativeTargetKind::is_rule) {
        return Ok(existing.frontmatter.without_routing_keys());
    }
    let markdown_error = |source| ImportError::Markdown {
        path: dest_path.to_path_buf(),
        source,
    };
    let paths = existing
        .frontmatter
        .get_string_or_list("paths")
        .map_err(markdown_error)?;
    let description = existing
        .frontmatter
        .get_string("description")
        .map_err(markdown_error)?;
    let rule_name = dest_path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let body = zaino_config::evaluate_conditionals(&existing.body, ctx)?;
    Ok(rule_native_frontmatter(
        opts.harness,
        &existing.frontmatter,
        paths.as_deref(),
        description.as_deref(),
        rule_name,
        &body,
    ))
}

/// Converts native Markdown into Store Markdown and names the source file on parse errors.
pub(super) fn convert_markdown(
    path: &Path,
    raw: &str,
    opts: &MarkdownImportOptions,
) -> Result<String, ImportError> {
    convert_markdown_for_store(raw, opts).map_err(|source| ImportError::Markdown {
        path: path.to_path_buf(),
        source,
    })
}

fn import_unclassified_markdown(
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(file_name) = source.path.file_name().and_then(|s| s.to_str()) else {
        return Err(ImportError::UnsupportedSingleFile {
            path: source.path.to_path_buf(),
        });
    };
    if !Path::new(file_name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err(ImportError::UnsupportedSingleFile {
            path: source.path.to_path_buf(),
        });
    }
    if file_name.eq_ignore_ascii_case("CLAUDE.md") || file_name.eq_ignore_ascii_case("AGENTS.md") {
        return Err(ImportError::UnclassifiedRootRule {
            path: source.path.to_path_buf(),
        });
    }
    import_single_markdown(
        store_root,
        source,
        &store_root.join("rules").join(file_name),
        &MarkdownImportOptions {
            harness: Harness::Claude,
            is_root: false,
            tag_claude_only: false,
            force_harness_tag: None,
            native_name: None,
        },
        None,
        false,
        AdoptContext {
            machine: None,
            tracked_sources: None,
        },
        prompter,
        report,
    )
}

pub(super) fn source_str<'a>(path: &Path, bytes: &'a [u8]) -> Result<&'a str, ImportError> {
    std::str::from_utf8(bytes).map_err(|source| ImportError::ReadFile {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, source),
    })
}

fn resolve_input_path(path: &Path) -> Result<PathBuf, ImportError> {
    if path
        .components()
        .any(|comp| matches!(comp, std::path::Component::ParentDir))
    {
        return Err(ImportError::UnsupportedSingleFile {
            path: path.to_path_buf(),
        });
    }

    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        if path
            .components()
            .any(|comp| !matches!(comp, std::path::Component::Normal(_)))
        {
            return Err(ImportError::UnsupportedSingleFile {
                path: path.to_path_buf(),
            });
        }
        let cwd = std::env::current_dir().map_err(|source| ImportError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
        cwd.join(path)
    };

    fs::canonicalize(&joined).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            ImportError::MissingSourceFile { path: joined }
        } else {
            ImportError::ReadFile {
                path: joined,
                source,
            }
        }
    })
}

pub(super) fn write_store_file(
    store_root: &Path,
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
    overwrite: OverwriteMode,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    refuse_store_symlinks(store_root, path)?;
    if contents.len() as u64 > MAX_STORE_FILE_BYTES {
        return Err(ImportError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_STORE_FILE_BYTES,
        });
    }
    report.destinations.push(path.to_path_buf());
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_file()
    {
        let existing = read_bounded_bytes(path, MAX_STORE_FILE_BYTES).map_err(|source| {
            ImportError::ReadFile {
                path: path.to_path_buf(),
                source,
            }
        })?;
        if existing.as_deref() == Some(contents) {
            return Ok(());
        }
        if overwrite == OverwriteMode::SkipConflicts {
            report.conflicts.push(path.to_path_buf());
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ImportError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    write_bytes_atomic(path, contents, permissions).map_err(|source| ImportError::WriteFile {
        path: path.to_path_buf(),
        source,
    })?;
    report.imported_files.push(path.to_path_buf());
    report
        .imported_permissions
        .insert(path.to_path_buf(), permissions);
    Ok(())
}

pub(super) fn remove_store_file(
    store_root: &Path,
    path: &Path,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    refuse_store_symlinks(store_root, path)?;
    match fs::remove_file(path) {
        Ok(()) => {
            report.removed_files.push(path.to_path_buf());
            Ok(())
        }
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ImportError::WriteFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(super) fn refuse_store_symlinks(store_root: &Path, target: &Path) -> Result<(), ImportError> {
    check_store_component(store_root)?;
    if let Ok(rel) = target.strip_prefix(store_root) {
        let mut cur = store_root.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            check_store_component(&cur)?;
        }
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        check_store_component(parent)?;
    }
    check_store_component(target)
}

fn check_store_component(path: &Path) -> Result<(), ImportError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_store_link(&meta) => Err(ImportError::SymlinkTarget {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ImportError::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(crate) fn is_store_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}
