//! Store loading for Markdown entries (`rules/`, `skills/`, `commands/`, `agents/`).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::StoreRoot;
use crate::frontmatter::{FrontmatterError, MarkdownDocument, parse_markdown_document};
use crate::structured_store::StructuredStoreError;

/// Parsed rule Markdown entry from `~/.zaino/rules/*.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleEntry {
    /// File name including `.md` extension (for example `"01-core.md"`).
    pub file_name: String,
    /// Rule name without `.md` extension.
    pub name: String,
    /// Store-relative POSIX path (for example `"rules/01-core.md"`).
    pub store_path: String,
    /// Whether frontmatter specifies `root: true`.
    pub is_root: bool,
    /// Optional `paths:` glob patterns from frontmatter.
    pub paths: Option<Vec<String>>,
    /// Optional explicit `description:` from frontmatter.
    pub description: Option<String>,
    /// Optional `native_name:` file stem override from frontmatter.
    pub native_name: Option<String>,
    /// Parsed Markdown document.
    pub doc: MarkdownDocument,
}

impl RuleEntry {
    /// Returns the native file name (e.g. `"coding-style.md"`), using `native_name` when set.
    pub fn native_file_name(&self) -> String {
        match &self.native_name {
            Some(name) => format!("{name}.md"),
            None => self.file_name.clone(),
        }
    }

    /// Returns the native file stem (without `.md`), using `native_name` when set.
    pub fn native_stem(&self) -> &str {
        self.native_name.as_deref().unwrap_or(&self.name)
    }
}

/// Non-`SKILL.md` file inside `~/.zaino/skills/<name>/` copied unchanged to native targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportingFile {
    /// Path relative to `skills/<name>/`.
    pub relative_path: PathBuf,
    /// Store-relative POSIX path (for example `"skills/my-skill/references/guide.md"`).
    pub store_path: String,
    /// Raw file bytes.
    pub bytes: Vec<u8>,
}

/// Parsed Skill directory entry from `~/.zaino/skills/<name>/`.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillEntry {
    /// Skill directory name.
    pub name: String,
    /// Store-relative POSIX path to `SKILL.md`.
    pub store_path: String,
    /// Whether `disable-model-invocation: true` is set in `SKILL.md`.
    pub disable_model_invocation: bool,
    /// Optional `native_name:` directory name override from frontmatter.
    pub native_name: Option<String>,
    /// Parsed `SKILL.md` document.
    pub doc: MarkdownDocument,
    /// Supporting files inside the skill directory, sorted by `relative_path`.
    pub supporting_files: Vec<SupportingFile>,
}

impl SkillEntry {
    /// Returns the native skill directory name, using `native_name` when set.
    pub fn native_name(&self) -> &str {
        self.native_name.as_deref().unwrap_or(&self.name)
    }

    /// Returns whether a skill allows implicit invocation or explicitly routes to this Harness.
    pub fn allows_implicit_invocation(&self, harness: &str) -> bool {
        !self.disable_model_invocation || self.doc.routing.explicitly_includes_harness(harness)
    }
}

/// Parsed custom command entry from `~/.zaino/commands/*.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandEntry {
    /// File name including `.md` extension.
    pub file_name: String,
    /// Command stem without `.md` extension.
    pub name: String,
    /// Store-relative POSIX path.
    pub store_path: String,
    /// Parsed Markdown document.
    pub doc: MarkdownDocument,
}

/// Parsed custom subagent entry from `~/.zaino/agents/*.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentEntry {
    /// File name including `.md` extension.
    pub file_name: String,
    /// Subagent stem without `.md` extension.
    pub name: String,
    /// Store-relative POSIX path.
    pub store_path: String,
    /// Parsed Markdown document.
    pub doc: MarkdownDocument,
}

/// Complete sorted snapshot of Markdown entries in `~/.zaino`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkdownStore {
    /// All rules in sorted filename order.
    pub rules: Vec<RuleEntry>,
    /// All skills in sorted directory-name order.
    pub skills: Vec<SkillEntry>,
    /// All custom commands in sorted filename order.
    pub commands: Vec<CommandEntry>,
    /// All custom subagents in sorted filename order.
    pub agents: Vec<AgentEntry>,
}

/// Errors produced when loading Markdown entries from the Store.
#[derive(Debug, Error)]
pub enum StoreLoadError {
    /// Store root directory does not exist.
    #[error("store directory `{path}` does not exist; run `zaino-daemon init` first")]
    MissingStore {
        /// Missing Store root path.
        path: PathBuf,
    },
    /// Expected a directory inside the Store, found a regular file or non-directory.
    #[error("expected directory at `{path}`, found non-directory")]
    NotADirectory {
        /// Conflicting filesystem path.
        path: PathBuf,
    },
    /// A symbolic link was encountered inside the Store.
    #[error("symlink `{path}` is not allowed inside the store")]
    SymlinkNotAllowed {
        /// Offending symbolic link path.
        path: PathBuf,
    },
    /// Reading directory entries failed.
    #[error("failed to read directory `{path}`: {source}")]
    ReadDir {
        /// Directory path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Reading a Store file failed.
    #[error("failed to read store file `{path}`: {source}")]
    ReadFile {
        /// File path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A Store routing document exceeds the import limit.
    #[error("store file `{path}` exceeds maximum size of {max_bytes} bytes")]
    FileTooLarge {
        /// File path that failed.
        path: PathBuf,
        /// Maximum accepted number of bytes.
        max_bytes: u64,
    },
    /// A file or directory name inside the Store is not valid UTF-8.
    #[error("store entry path `{path}` contains non-UTF-8 characters")]
    InvalidUtf8FileName {
        /// Offending filesystem path.
        path: PathBuf,
    },
    /// A skill directory inside `skills/` is missing its `SKILL.md`.
    #[error("skill directory is missing required `{store_path}`")]
    MissingSkillFile {
        /// Expected Store-relative path to `SKILL.md`.
        store_path: String,
    },
    /// Parsing YAML frontmatter inside a Store Markdown file failed.
    #[error("failed to parse `{store_path}`: {source}")]
    ParseFrontmatter {
        /// Store-relative path of the invalid file.
        store_path: String,
        /// Underlying frontmatter error.
        #[source]
        source: FrontmatterError,
    },
    /// Parsing or validating a structured TOML Store entry failed.
    #[error("failed to parse `{store_path}`: {source}")]
    Structured {
        /// Store-relative path of the invalid TOML file.
        store_path: String,
        /// Underlying structured Store error.
        #[source]
        source: StructuredStoreError,
    },
    /// Two Store entries map to the same native target path for one Harness.
    #[error("store entries `{first}` and `{second}` both map to `{native_path}` for {harness}")]
    NativePathCollision {
        /// Target Harness name.
        harness: String,
        /// Colliding native relative path.
        native_path: String,
        /// First Store-relative path.
        first: String,
        /// Second Store-relative path.
        second: String,
    },
}

/// Loads and validates all Markdown rules, skills, commands, and agents from `root`.
pub fn load_markdown_store(root: &StoreRoot) -> Result<MarkdownStore, StoreLoadError> {
    let root_path = root.as_path();
    ensure_store_root_exists(root_path)?;

    let rules = load_rules(&root_path.join("rules"), None)?;
    let skills = load_skills(&root_path.join("skills"), None)?;
    check_native_collisions(&rules, &skills)?;
    let commands = load_markdown_dir(root_path, "commands", None)?
        .into_iter()
        .map(|entry| CommandEntry {
            file_name: entry.file_name,
            name: entry.name,
            store_path: entry.store_path,
            doc: entry.doc,
        })
        .collect();
    let agents = load_markdown_dir(root_path, "agents", None)?
        .into_iter()
        .map(|entry| AgentEntry {
            file_name: entry.file_name,
            name: entry.name,
            store_path: entry.store_path,
            doc: entry.doc,
        })
        .collect();

    Ok(MarkdownStore {
        rules,
        skills,
        commands,
        agents,
    })
}

/// Loads bounded rule and Skill routing documents for import without reading Skill support files.
pub fn load_markdown_routing(
    root: &StoreRoot,
    max_bytes: u64,
) -> Result<(Vec<RuleEntry>, Vec<SkillEntry>), StoreLoadError> {
    let root = root.as_path();
    ensure_store_root_exists(root)?;
    let rules = load_rules(&root.join("rules"), Some(max_bytes))?;
    let skills = load_skills(&root.join("skills"), Some(max_bytes))?;
    check_native_collisions(&rules, &skills)?;
    Ok((rules, skills))
}

fn read_markdown(path: &Path, max_bytes: Option<u64>) -> Result<String, StoreLoadError> {
    let read_error = |source| StoreLoadError::ReadFile {
        path: path.to_path_buf(),
        source,
    };
    let Some(max_bytes) = max_bytes else {
        return std::fs::read_to_string(path).map_err(read_error);
    };
    let file = std::fs::File::open(path).map_err(read_error)?;
    let bytes = crate::read_bounded(file, max_bytes)
        .map_err(read_error)?
        .ok_or_else(|| StoreLoadError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes,
        })?;
    String::from_utf8(bytes)
        .map_err(|err| read_error(std::io::Error::new(ErrorKind::InvalidData, err)))
}

struct RawMarkdownEntry {
    file_name: String,
    name: String,
    store_path: String,
    doc: MarkdownDocument,
}

fn load_rules(dir: &Path, max_bytes: Option<u64>) -> Result<Vec<RuleEntry>, StoreLoadError> {
    let parent = dir.parent().unwrap_or(dir);
    let entries = load_markdown_dir(parent, "rules", max_bytes)?;
    let mut rules = Vec::with_capacity(entries.len());

    for entry in entries {
        let map_err = |source: FrontmatterError| StoreLoadError::ParseFrontmatter {
            store_path: entry.store_path.clone(),
            source,
        };
        let is_root = entry
            .doc
            .frontmatter
            .get_bool("root")
            .map_err(map_err)?
            .unwrap_or(false);
        let paths = entry
            .doc
            .frontmatter
            .get_string_or_list("paths")
            .map_err(map_err)?;
        let description = entry
            .doc
            .frontmatter
            .get_string("description")
            .map_err(map_err)?;
        let native_name = entry.doc.frontmatter.get_native_name().map_err(map_err)?;

        rules.push(RuleEntry {
            file_name: entry.file_name,
            name: entry.name,
            store_path: entry.store_path,
            is_root,
            paths,
            description,
            native_name,
            doc: entry.doc,
        });
    }

    Ok(rules)
}

fn load_markdown_dir(
    root: &Path,
    subdir: &str,
    max_bytes: Option<u64>,
) -> Result<Vec<RawMarkdownEntry>, StoreLoadError> {
    let dir = root.join(subdir);
    if !dir_exists_or_missing(&dir)? {
        return Ok(Vec::new());
    }

    let read_dir = std::fs::read_dir(&dir).map_err(|source| StoreLoadError::ReadDir {
        path: dir.clone(),
        source,
    })?;

    let mut entries = Vec::new();
    for item in read_dir {
        let item = item.map_err(|source| StoreLoadError::ReadDir {
            path: dir.clone(),
            source,
        })?;
        let path = item.path();
        let meta = metadata_no_symlink(&path)?;
        if !meta.is_file() || path.extension().and_then(OsStr::to_str) != Some("md") {
            continue;
        }

        let file_name = os_name_to_utf8(&path, item.file_name())?;
        let name = file_name
            .strip_suffix(".md")
            .unwrap_or(&file_name)
            .to_owned();
        let store_path = format!("{subdir}/{file_name}");
        let raw = read_markdown(&path, max_bytes)?;
        let doc =
            parse_markdown_document(&raw).map_err(|source| StoreLoadError::ParseFrontmatter {
                store_path: store_path.clone(),
                source,
            })?;

        entries.push(RawMarkdownEntry {
            file_name,
            name,
            store_path,
            doc,
        });
    }

    entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(entries)
}

fn load_skills(dir: &Path, max_bytes: Option<u64>) -> Result<Vec<SkillEntry>, StoreLoadError> {
    if !dir_exists_or_missing(dir)? {
        return Ok(Vec::new());
    }

    let read_dir = std::fs::read_dir(dir).map_err(|source| StoreLoadError::ReadDir {
        path: dir.to_path_buf(),
        source,
    })?;

    let mut skills = Vec::new();
    for item in read_dir {
        let item = item.map_err(|source| StoreLoadError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let skill_dir = item.path();
        let meta = metadata_no_symlink(&skill_dir)?;
        if !meta.is_dir() {
            continue;
        }

        let name = os_name_to_utf8(&skill_dir, item.file_name())?;
        if name.starts_with('.') {
            continue;
        }

        let store_path = format!("skills/{name}/SKILL.md");
        let skill_file = skill_dir.join("SKILL.md");
        match optional_metadata_no_symlink(&skill_file)? {
            Some(meta) if !meta.is_file() => {
                return Err(StoreLoadError::ReadFile {
                    path: skill_file,
                    source: std::io::Error::new(
                        ErrorKind::InvalidInput,
                        "SKILL.md is not a regular file",
                    ),
                });
            }
            Some(_) => {}
            None => return Err(StoreLoadError::MissingSkillFile { store_path }),
        }
        let raw = read_markdown(&skill_file, max_bytes)?;

        let doc =
            parse_markdown_document(&raw).map_err(|source| StoreLoadError::ParseFrontmatter {
                store_path: store_path.clone(),
                source,
            })?;
        let disable_model_invocation = doc
            .frontmatter
            .get_bool("disable-model-invocation")
            .map_err(|source| StoreLoadError::ParseFrontmatter {
                store_path: store_path.clone(),
                source,
            })?
            .unwrap_or(false);
        let native_name = doc.frontmatter.get_native_name().map_err(|source| {
            StoreLoadError::ParseFrontmatter {
                store_path: store_path.clone(),
                source,
            }
        })?;

        let mut supporting_files = Vec::new();
        collect_supporting_files(
            &skill_dir,
            &skill_dir,
            &name,
            max_bytes.is_none(),
            &mut supporting_files,
        )?;
        supporting_files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

        skills.push(SkillEntry {
            name,
            store_path,
            disable_model_invocation,
            native_name,
            doc,
            supporting_files,
        });
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

fn collect_supporting_files(
    skill_root: &Path,
    current_dir: &Path,
    skill_name: &str,
    include_contents: bool,
    out: &mut Vec<SupportingFile>,
) -> Result<(), StoreLoadError> {
    let read_dir = std::fs::read_dir(current_dir).map_err(|source| StoreLoadError::ReadDir {
        path: current_dir.to_path_buf(),
        source,
    })?;

    for item in read_dir {
        let item = item.map_err(|source| StoreLoadError::ReadDir {
            path: current_dir.to_path_buf(),
            source,
        })?;
        let path = item.path();
        let meta = metadata_no_symlink(&path)?;
        if meta.is_dir() {
            collect_supporting_files(skill_root, &path, skill_name, include_contents, out)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }

        let relative_path = path.strip_prefix(skill_root).unwrap_or(&path).to_path_buf();
        if relative_path == Path::new("SKILL.md") {
            continue;
        }

        let rel_posix = path_to_posix(&relative_path)?;
        if !include_contents {
            continue;
        }
        let store_path = format!("skills/{skill_name}/{rel_posix}");
        let bytes = std::fs::read(&path).map_err(|source| StoreLoadError::ReadFile {
            path: path.clone(),
            source,
        })?;

        out.push(SupportingFile {
            relative_path,
            store_path,
            bytes,
        });
    }

    Ok(())
}

pub(crate) fn ensure_store_root_exists(root_path: &Path) -> Result<(), StoreLoadError> {
    match std::fs::metadata(root_path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(StoreLoadError::NotADirectory {
            path: root_path.to_path_buf(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => Err(StoreLoadError::MissingStore {
            path: root_path.to_path_buf(),
        }),
        Err(err) => Err(StoreLoadError::ReadDir {
            path: root_path.to_path_buf(),
            source: err,
        }),
    }
}

pub(crate) fn optional_metadata_no_symlink(
    path: &Path,
) -> Result<Option<std::fs::Metadata>, StoreLoadError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(StoreLoadError::SymlinkNotAllowed {
            path: path.to_path_buf(),
        }),
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(StoreLoadError::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(crate) fn metadata_no_symlink(path: &Path) -> Result<std::fs::Metadata, StoreLoadError> {
    let meta = std::fs::symlink_metadata(path).map_err(|source| StoreLoadError::ReadFile {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Err(StoreLoadError::SymlinkNotAllowed {
            path: path.to_path_buf(),
        });
    }
    Ok(meta)
}

pub(crate) fn dir_exists_or_missing(dir: &Path) -> Result<bool, StoreLoadError> {
    match optional_metadata_no_symlink(dir) {
        Ok(Some(meta)) if meta.is_dir() => Ok(true),
        Ok(Some(_)) => Err(StoreLoadError::NotADirectory {
            path: dir.to_path_buf(),
        }),
        Ok(None) => Ok(false),
        Err(StoreLoadError::ReadFile { path, source }) => {
            Err(StoreLoadError::ReadDir { path, source })
        }
        Err(other) => Err(other),
    }
}

pub(crate) fn os_name_to_utf8(
    path: &Path,
    name: std::ffi::OsString,
) -> Result<String, StoreLoadError> {
    name.into_string()
        .map_err(|_| StoreLoadError::InvalidUtf8FileName {
            path: path.to_path_buf(),
        })
}

pub(crate) fn path_to_posix(rel: &Path) -> Result<String, StoreLoadError> {
    let mut parts = Vec::new();
    for component in rel.components() {
        let part =
            component
                .as_os_str()
                .to_str()
                .ok_or_else(|| StoreLoadError::InvalidUtf8FileName {
                    path: rel.to_path_buf(),
                })?;
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn check_native_collisions(
    rules: &[RuleEntry],
    skills: &[SkillEntry],
) -> Result<(), StoreLoadError> {
    // Match the native collision rules for the two settings formats this Store version supports.
    for (harness, needs_implicit_invocation) in [("claude", false), ("agy", true)] {
        check_group_collisions(
            harness,
            rules
                .iter()
                .filter(|rule| !rule.is_root && rule.doc.routing.matches_harness(harness))
                .map(|rule| {
                    (
                        format!("rules/{}", rule.native_file_name()),
                        rule.store_path.as_str(),
                        rule.doc.routing.machines.as_deref(),
                    )
                }),
        )?;
        check_group_collisions(
            harness,
            skills
                .iter()
                .filter(|skill| {
                    skill.doc.routing.matches_harness(harness)
                        && (!needs_implicit_invocation || skill.allows_implicit_invocation(harness))
                })
                .map(|skill| {
                    (
                        format!("skills/{}/SKILL.md", skill.native_name()),
                        skill.store_path.as_str(),
                        skill.doc.routing.machines.as_deref(),
                    )
                }),
        )?;
    }
    Ok(())
}

type CollisionEntry<'a> = (&'a str, Option<&'a [String]>);

fn check_group_collisions<'a>(
    harness: &str,
    items: impl Iterator<Item = (String, &'a str, Option<&'a [String]>)>,
) -> Result<(), StoreLoadError> {
    let mut seen: BTreeMap<String, Vec<CollisionEntry<'a>>> = BTreeMap::new();
    for (native_path, store_path, machines) in items {
        let bucket = seen.entry(native_path.to_ascii_lowercase()).or_default();
        for &(prev_path, prev_machines) in bucket.iter() {
            if machines_overlap(prev_machines, machines) {
                return Err(StoreLoadError::NativePathCollision {
                    harness: harness.to_owned(),
                    native_path,
                    first: prev_path.to_owned(),
                    second: store_path.to_owned(),
                });
            }
        }
        bucket.push((store_path, machines));
    }
    Ok(())
}

fn machines_overlap(a: Option<&[String]>, b: Option<&[String]>) -> bool {
    match (a, b) {
        (None, _) | (_, None) => true,
        (Some(list_a), Some(list_b)) => list_a.iter().any(|m| list_b.contains(m)),
    }
}
