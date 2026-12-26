//! Store and Machine-local OS directory resolution for Zaino Daemon.

use std::path::{Component, Path, PathBuf};

use directories::{BaseDirs, ProjectDirs};
use thiserror::Error;
use zaino_config::StoreRoot;

use crate::programs::{ProgramFileError, ProgramTable};

/// Environment variable overriding the user home directory for tests.
pub const ENV_HOME: &str = "ZAINO_HOME";
/// Environment variable overriding the plain-text Store directory.
pub const ENV_STORE_DIR: &str = "ZAINO_STORE_DIR";
/// Environment variable overriding the Daemon OS config directory.
pub const ENV_CONFIG_DIR: &str = "ZAINO_CONFIG_DIR";
/// Environment variable overriding the Daemon OS data directory.
pub const ENV_DATA_DIR: &str = "ZAINO_DATA_DIR";
/// Environment variable overriding the managed Workspace root.
pub const ENV_WORKSPACE_ROOT: &str = "ZAINO_WORKSPACE_ROOT";
/// Environment variable overriding the persisted Machine name.
pub const ENV_MACHINE: &str = "ZAINO_MACHINE";
/// Environment variable overriding the persisted Machine Role (empty means unset).
pub const ENV_ROLE: &str = "ZAINO_ROLE";
pub use zaino_harness::ENV_NATIVE_CONFIG_DIR;
pub use zaino_protocol::{DEFAULT_DAEMON_PORT, ENV_BIND};

/// Optional directory overrides used for tests and containerized runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathOverrides {
    /// Override for the user home directory (`ZAINO_HOME`).
    pub home_dir: Option<PathBuf>,
    /// Override for the plain-text Store directory (`ZAINO_STORE_DIR`).
    pub store_dir: Option<PathBuf>,
    /// Override for the Daemon OS config directory (`ZAINO_CONFIG_DIR`).
    pub config_dir: Option<PathBuf>,
    /// Override for the Daemon OS data directory (`ZAINO_DATA_DIR`).
    pub data_dir: Option<PathBuf>,
    /// Override for the managed Workspace root.
    pub workspace_root: Option<PathBuf>,
    /// Override for the native config directory.
    pub native_config_dir: Option<PathBuf>,
}

impl PathOverrides {
    /// Reads directory overrides from `ZAINO_*` and native Harness environment variables environment variables..
    pub fn from_env() -> Result<Self, DaemonPathError> {
        let home_dir = read_optional_path_env(ENV_HOME)?;
        // Ignore the native override when running with an isolated home.
        let native_config_dir = if home_dir.is_some() {
            None
        } else {
            std::env::var_os(ENV_NATIVE_CONFIG_DIR)
                .filter(|val| !val.is_empty())
                .map(PathBuf::from)
        };
        Ok(Self {
            home_dir,
            store_dir: read_optional_path_env(ENV_STORE_DIR)?,
            config_dir: read_optional_path_env(ENV_CONFIG_DIR)?,
            data_dir: read_optional_path_env(ENV_DATA_DIR)?,
            workspace_root: read_optional_path_env(ENV_WORKSPACE_ROOT)?,
            native_config_dir,
        })
    }
}

/// Errors produced when resolving Store and Machine-local directories.
#[derive(Debug, Error)]
pub enum DaemonPathError {
    /// A `ZAINO_*` path override environment variable was set to an empty string.
    #[error("environment variable `{name}` is set but empty")]
    EmptyEnvVar {
        /// Name of the empty environment variable.
        name: &'static str,
    },
    /// A path override environment variable was set to a relative path.
    #[error("environment variable `{name}` must be an absolute path, got `{path}`")]
    RelativeEnvVar {
        /// Name of the relative environment variable.
        name: &'static str,
        /// Relative path value.
        path: PathBuf,
    },
    /// A native override pointed to a filesystem root, `home_dir`, or an ancestor of `home_dir`.
    #[error(
        "environment variable `{name}` (`{path}`) must not be a filesystem root, home directory, or ancestor of `{home_dir}`"
    )]
    UnsafeNativeConfigDir {
        /// Name of the environment variable.
        name: &'static str,
        /// Rejected override path.
        path: PathBuf,
        /// Resolved home directory.
        home_dir: PathBuf,
    },
    /// The OS did not report a user home directory.
    #[error("could not determine user home directory from OS")]
    MissingHomeDir,
    /// The OS did not report standard config/data directories for Zaino.
    #[error("could not determine OS config/data directories for Zaino")]
    MissingOsDirs,
    /// A Machine-local config or data directory overlapped the synced Store directory.
    #[error("Daemon {kind} directory `{local_dir}` must live outside Store `{store_root}`")]
    LocalStateInsideStore {
        /// Which directory violated the boundary (`config` or `data`).
        kind: &'static str,
        /// The Machine-local path that overlapped the Store.
        local_dir: PathBuf,
        /// The Store root path.
        store_root: PathBuf,
    },
    /// Canonicalizing a Store or Machine-local path failed with an unexpected I/O error.
    #[error("failed to canonicalize path `{path}`: {source}")]
    CanonicalizePath {
        /// Path that failed canonicalization.
        path: PathBuf,
        /// Underlying filesystem I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Reading Daemon settings while loading the external-program table failed.
    #[error("failed to read Daemon settings `{path}`: {source}")]
    ReadProgramSettings {
        /// Path to `daemon.toml`.
        path: PathBuf,
        /// Underlying filesystem I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The `[programs]` table in Daemon settings is invalid.
    #[error("invalid external-program settings in `{path}`: {reason}")]
    InvalidProgramSettings {
        /// Path to `daemon.toml`.
        path: PathBuf,
        /// Validation or parse failure detail.
        reason: String,
    },
}

/// Resolved paths for the Store and Machine-local Daemon state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonPaths {
    home_dir: PathBuf,
    store_root: StoreRoot,
    config_dir: PathBuf,
    data_dir: PathBuf,
    workspace_root: PathBuf,
    native_config_dir_override: Option<PathBuf>,
    native_config_root: PathBuf,
    native_user_json: PathBuf,
    programs: ProgramTable,
}

impl DaemonPaths {
    /// Resolves Store and Machine-local paths using environment overrides.
    pub fn resolve_from_env() -> Result<Self, DaemonPathError> {
        let overrides = PathOverrides::from_env()?;
        Self::resolve(&overrides)
    }

    /// Resolves Store and Machine-local paths from explicit [`PathOverrides`].
    pub fn resolve(overrides: &PathOverrides) -> Result<Self, DaemonPathError> {
        let home_dir = match &overrides.home_dir {
            Some(home) => home.clone(),
            None => BaseDirs::new()
                .ok_or(DaemonPathError::MissingHomeDir)?
                .home_dir()
                .to_path_buf(),
        };

        let store_root = match &overrides.store_dir {
            Some(store) => zaino_harness::Harness::store_root(store.clone()),
            None => zaino_harness::Harness::store_root(home_dir.join(".zaino")),
        };

        let (default_config, default_data) = if overrides.home_dir.is_some() {
            os_dirs_under_home(&home_dir)
        } else if overrides.config_dir.is_some() && overrides.data_dir.is_some() {
            (PathBuf::new(), PathBuf::new())
        } else {
            let project_dirs =
                ProjectDirs::from("", "", "zaino").ok_or(DaemonPathError::MissingOsDirs)?;
            (
                project_dirs.config_dir().to_path_buf(),
                project_dirs.data_local_dir().to_path_buf(),
            )
        };

        let config_dir = overrides.config_dir.clone().unwrap_or(default_config);
        let data_dir = overrides.data_dir.clone().unwrap_or(default_data);

        let native_config_dir_override = overrides
            .native_config_dir
            .as_deref()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let native_paths = match &native_config_dir_override {
            Some(dir) => {
                if !dir.is_absolute() {
                    return Err(DaemonPathError::RelativeEnvVar {
                        name: ENV_NATIVE_CONFIG_DIR,
                        path: dir.clone(),
                    });
                }
                ensure_safe_native_config_dir(dir, &home_dir)?;
                zaino_harness::NativeOverridePaths::from_override(dir)
            }
            None => zaino_harness::NativeOverridePaths::from_home(&home_dir),
        };

        ensure_outside_store("config", &config_dir, store_root.as_path())?;
        ensure_outside_store("data", &data_dir, store_root.as_path())?;
        let workspace_root = overrides
            .workspace_root
            .clone()
            .unwrap_or_else(|| data_dir.join("workspaces"));
        let settings_path = config_dir.join("daemon.toml");
        let programs = match ProgramTable::from_settings_file(&settings_path) {
            Ok(programs) => programs,
            Err(ProgramFileError::Read { path, source }) => {
                return Err(DaemonPathError::ReadProgramSettings { path, source });
            }
            Err(err) => {
                return Err(DaemonPathError::InvalidProgramSettings {
                    path: settings_path,
                    reason: err.to_string(),
                });
            }
        };

        Ok(Self {
            home_dir,
            store_root,
            config_dir,
            data_dir,
            workspace_root,
            native_config_dir_override,
            native_config_root: native_paths.root_dir,
            native_user_json: native_paths.mcp_config_path,
            programs,
        })
    }

    /// Returns the resolved home directory.
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Returns the explicit native config directory override when set..
    pub(crate) fn native_config_dir_override(&self) -> Option<&Path> {
        self.native_config_dir_override.as_deref()
    }

    /// Returns the resolved native config directory.
    pub fn native_config_root(&self) -> &Path {
        &self.native_config_root
    }

    /// Returns the resolved native user JSON path.
    pub fn native_user_json(&self) -> &Path {
        &self.native_user_json
    }

    /// Returns the native path overrides used by the Harness adapters.
    pub fn native_override_paths(&self) -> zaino_harness::NativeOverridePaths {
        zaino_harness::NativeOverridePaths::new(
            self.native_config_root.clone(),
            self.native_user_json.clone(),
        )
    }

    /// Returns the plain-text Store root (`~/.zaino`).
    pub fn store_root(&self) -> &StoreRoot {
        &self.store_root
    }

    /// Returns the Machine-local OS config directory outside `~/.zaino`.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// Returns the Machine-local OS data directory outside `~/.zaino`.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns the path to Machine-local Daemon settings (`daemon.toml`).
    pub fn local_settings_path(&self) -> PathBuf {
        self.config_dir.join("daemon.toml")
    }

    /// Returns the path to Machine-local workspace directory preferences (`preferences.json`).
    pub fn preferences_path(&self) -> PathBuf {
        self.config_dir.join("preferences.json")
    }

    /// Returns the path to the Machine-local Daemon WebSocket authentication token.
    pub fn auth_token_path(&self) -> PathBuf {
        self.data_dir.join("auth-token")
    }

    /// Returns the path to the Machine-local `.env` secret file.
    pub fn env_file_path(&self) -> PathBuf {
        self.config_dir.join(".env")
    }

    /// Returns the path to the Machine-local generated-file state manifest.
    pub fn state_manifest_path(&self) -> PathBuf {
        self.data_dir.join("state-manifest.json")
    }

    /// Returns the directory for the Machine-local MCP `tools/list` schema cache.
    pub fn mcp_schema_cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache").join("mcp-schemas")
    }

    /// Returns the directory for the Machine-local pristine Skill package cache.
    pub fn skill_package_cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache").join("packages")
    }

    /// Returns the root for Daemon-managed worktrees.
    pub(crate) fn workspace_root(&self) -> Result<&Path, DaemonPathError> {
        ensure_outside_store("workspace", &self.workspace_root, self.store_root.as_path())?;
        Ok(&self.workspace_root)
    }

    /// Returns the external-program table loaded from Daemon settings.
    pub(crate) fn programs(&self) -> &ProgramTable {
        &self.programs
    }
}

fn read_optional_path_env(name: &'static str) -> Result<Option<PathBuf>, DaemonPathError> {
    let Some(val) = std::env::var_os(name) else {
        return Ok(None);
    };
    if val.is_empty() {
        return Err(DaemonPathError::EmptyEnvVar { name });
    }
    Ok(Some(PathBuf::from(val)))
}

fn os_dirs_under_home(home: &Path) -> (PathBuf, PathBuf) {
    #[cfg(target_os = "windows")]
    {
        (
            home.join("AppData")
                .join("Roaming")
                .join("zaino")
                .join("config"),
            home.join("AppData")
                .join("Local")
                .join("zaino")
                .join("data"),
        )
    }
    #[cfg(target_os = "macos")]
    {
        let app_support = home
            .join("Library")
            .join("Application Support")
            .join("zaino");
        (app_support.clone(), app_support)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        (
            home.join(".config").join("zaino"),
            home.join(".local").join("share").join("zaino"),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NormalizedComponent {
    Prefix(String),
    RootDir,
    ParentDir,
    Normal(String),
}

fn normalize_component_text(raw: &std::ffi::OsStr) -> String {
    let lossy = raw.to_string_lossy();
    #[cfg(windows)]
    {
        lossy.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        lossy.into_owned()
    }
}

fn normalize_lexical(path: &Path) -> Vec<NormalizedComponent> {
    let mut out = Vec::new();
    for component in dunce::simplified(path).components() {
        match component {
            Component::Prefix(prefix) => {
                out.push(NormalizedComponent::Prefix(normalize_component_text(
                    prefix.as_os_str(),
                )));
            }
            Component::RootDir => out.push(NormalizedComponent::RootDir),
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(NormalizedComponent::Normal(_)) => {
                    out.pop();
                }
                Some(NormalizedComponent::RootDir) => {}
                _ => out.push(NormalizedComponent::ParentDir),
            },
            Component::Normal(part) => {
                out.push(NormalizedComponent::Normal(normalize_component_text(part)));
            }
        }
    }
    out
}

fn ensure_safe_native_config_dir(dir: &Path, home_dir: &Path) -> Result<(), DaemonPathError> {
    let norm_dir = normalize_lexical(dir);
    let norm_home = normalize_lexical(home_dir);
    let is_root = !norm_dir
        .iter()
        .any(|component| matches!(component, NormalizedComponent::Normal(_)));
    let is_home_or_ancestor = !norm_dir.is_empty() && norm_home.starts_with(&norm_dir);
    if is_root || is_home_or_ancestor {
        return Err(DaemonPathError::UnsafeNativeConfigDir {
            name: ENV_NATIVE_CONFIG_DIR,
            path: dir.to_path_buf(),
            home_dir: home_dir.to_path_buf(),
        });
    }
    Ok(())
}

pub(crate) fn ensure_outside_store(
    kind: &'static str,
    local_dir: &Path,
    store_root: &Path,
) -> Result<(), DaemonPathError> {
    check_not_within(kind, local_dir, store_root, local_dir, store_root)?;

    if let (Some(canon_local), Some(canon_store)) = (
        canonicalize_existing_or_ancestor(local_dir)?,
        canonicalize_existing_or_ancestor(store_root)?,
    ) {
        check_not_within(kind, local_dir, store_root, &canon_local, &canon_store)?;
    }

    Ok(())
}

fn check_not_within(
    kind: &'static str,
    local_dir: &Path,
    store_root: &Path,
    local_candidate: &Path,
    store_candidate: &Path,
) -> Result<(), DaemonPathError> {
    let norm_local = normalize_lexical(local_candidate);
    let norm_store = normalize_lexical(store_candidate);
    if !norm_store.is_empty() && norm_local.starts_with(&norm_store) {
        return Err(DaemonPathError::LocalStateInsideStore {
            kind,
            local_dir: local_dir.to_path_buf(),
            store_root: store_root.to_path_buf(),
        });
    }
    Ok(())
}

fn canonicalize_existing_or_ancestor(path: &Path) -> Result<Option<PathBuf>, DaemonPathError> {
    let mut remainder = Vec::new();
    let mut current = Some(path);
    while let Some(candidate) = current {
        match std::fs::canonicalize(candidate) {
            Ok(canonical) => {
                let mut resolved = canonical;
                for component in remainder.iter().rev() {
                    resolved.push(component);
                }
                return Ok(Some(resolved));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = candidate.file_name() else {
                    return Ok(None);
                };
                remainder.push(name.to_os_string());
                current = candidate.parent();
            }
            Err(source) => {
                return Err(DaemonPathError::CanonicalizePath {
                    path: candidate.to_path_buf(),
                    source,
                });
            }
        }
    }
    Ok(None)
}

/// Formats `path` for display, removing a Windows verbatim `\\?\` prefix only when the
/// shortened form is valid for legacy Windows path APIs.
///
/// Stored and compared paths are not changed. Long paths, network paths, device paths,
/// and paths with components that need the verbatim form keep it.
pub(crate) fn display_path(path: &Path) -> String {
    match path.to_str() {
        Some(text) => shorten_verbatim_display(text).to_owned(),
        None => path.display().to_string(),
    }
}

/// Returns the display form of a Windows path string, without the `\\?\` prefix when the
/// legacy disk form is unambiguous and valid.
///
/// This function is pure and applies the same Windows rules on every host so Linux tests
/// cover normal, very long, and network paths. A path without the prefix is returned as is.
pub(crate) fn shorten_verbatim_display(text: &str) -> &str {
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return text;
    };
    let bytes = rest.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return text;
    }
    // Match the Windows legacy path limit used by `dunce`: keep the verbatim form when the
    // simplified path would be too long for APIs without long-path support.
    if text.len() > 260 && windows_char_len(text) > 260 {
        return text;
    }
    let tail = &rest[3..];
    if !tail.is_empty() {
        let components = match tail.strip_suffix('\\') {
            Some("") => return text,
            Some(trimmed) => trimmed,
            None => tail,
        };
        if components
            .split('\\')
            .any(|component| !is_safe_windows_component(component))
        {
            return text;
        }
    }
    rest
}

fn windows_char_len(text: &str) -> usize {
    text.chars()
        .map(|c| if u32::from(c) <= 0xFFFF { 1 } else { 2 })
        .sum()
}

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "AUX", "NUL", "PRN", "CON", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_safe_windows_component(component: &str) -> bool {
    if component.is_empty() || component == "." || component == ".." {
        return false;
    }
    if component.len() > 255 && windows_char_len(component) > 255 {
        return false;
    }
    if component.chars().any(|c| {
        u32::from(c) <= 31 || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return false;
    }
    if component.ends_with([' ', '.']) {
        return false;
    }
    let stem = component.split('.').next().unwrap_or(component);
    let trimmed = stem.trim_end_matches([' ', '.']);
    !(trimmed.len() <= 4
        && WINDOWS_RESERVED_NAMES
            .iter()
            .any(|name| trimmed.eq_ignore_ascii_case(name)))
}

/// Returns `true` when `path` is strictly nested inside `dir` after lexical normalization.
pub(crate) fn is_strictly_within(path: &Path, dir: &Path) -> bool {
    let norm_path = normalize_lexical(path);
    let norm_dir = normalize_lexical(dir);
    !norm_dir.is_empty() && norm_path.len() > norm_dir.len() && norm_path.starts_with(&norm_dir)
}

/// Strips `root` from `path`, trying the lexical root first and then its canonical form.
///
/// Some OS layers hand out canonical paths while configured roots stay lexical. On macOS a
/// temp dir under `/var` is reported as `/private/var`. Matching is per path component, so
/// a sibling such as `store-backup` never matches `store`.
pub(crate) fn strip_root_prefix<'a>(
    path: &'a Path,
    lexical_root: &Path,
    canonical_root: Option<&Path>,
) -> Option<&'a Path> {
    path.strip_prefix(lexical_root)
        .ok()
        .or_else(|| canonical_root.and_then(|root| path.strip_prefix(root).ok()))
}

/// Returns `true` when `a` and `b` resolve to the same lexical path.
pub(crate) fn paths_lexically_equal(a: &Path, b: &Path) -> bool {
    normalize_lexical(a) == normalize_lexical(b)
}

/// Creates `dir` and any missing parents, restricting `dir` itself to `0700` on Unix.
pub(crate) fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{display_path, strip_root_prefix};

    #[test]
    fn shortens_a_normal_verbatim_disk_path_for_display() {
        assert_eq!(
            display_path(Path::new(r"\\?\C:\Users\ana\repo\SKILL.md")),
            r"C:\Users\ana\repo\SKILL.md"
        );
        assert_eq!(
            display_path(Path::new(r"C:\Users\ana\repo")),
            r"C:\Users\ana\repo"
        );
    }

    #[test]
    fn keeps_a_very_long_verbatim_path_for_display() {
        let long = format!(r"\\?\C:\{}", "segment\\".repeat(50));
        assert_eq!(display_path(Path::new(&long)), long);
    }

    #[test]
    fn keeps_a_network_verbatim_path_for_display() {
        let network = r"\\?\UNC\server\share\repo\SKILL.md";
        assert_eq!(display_path(Path::new(network)), network);
    }

    #[test]
    fn keeps_a_verbatim_path_with_an_unsafe_short_component() {
        for unsafe_path in [
            r"\\?\C:\Users\CON\repo",
            r"\\?\C:\Users\ana.\repo",
            r"\\?\C:\Users\ana\repo\file?.md",
            r"\\?\C:\Users\ana\..\repo",
        ] {
            assert_eq!(display_path(Path::new(unsafe_path)), unsafe_path);
        }
    }

    #[test]
    fn strips_the_lexical_root_first() {
        let path = Path::new("/var/t/store/rules/a.md");
        let rel = strip_root_prefix(
            path,
            Path::new("/var/t/store"),
            Some(Path::new("/private/var/t/store")),
        );
        assert_eq!(rel, Some(Path::new("rules/a.md")));
    }

    #[test]
    fn falls_back_to_the_canonical_root() {
        let path = Path::new("/private/var/t/store/rules/a.md");
        let rel = strip_root_prefix(
            path,
            Path::new("/var/t/store"),
            Some(Path::new("/private/var/t/store")),
        );
        assert_eq!(rel, Some(Path::new("rules/a.md")));
    }

    #[test]
    fn rejects_a_sibling_with_a_shared_name_prefix() {
        let path = Path::new("/private/var/t/store-backup/a.md");
        let rel = strip_root_prefix(
            path,
            Path::new("/var/t/store"),
            Some(Path::new("/private/var/t/store")),
        );
        assert_eq!(rel, None);
    }

    #[test]
    fn returns_none_without_a_canonical_root_when_lexical_misses() {
        let path = Path::new("/private/var/t/store/a.md");
        assert_eq!(
            strip_root_prefix(path, Path::new("/var/t/store"), None),
            None
        );
    }
}
