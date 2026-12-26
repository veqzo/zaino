//! Plain-text Store root path and directory initialization.

use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Canonical subdirectories created inside `~/.zaino` (`docs/store-format.md`).
pub const STORE_SUBDIRS: [&str; 11] = [
    "rules",
    "skills",
    "mcp",
    "roles",
    "lineups",
    "commands",
    "agents",
    "packages",
    "policies",
    "hooks",
    "hooks/scripts",
];

/// Default ignore rules written to a new Store `.gitignore`.
pub const STORE_GITIGNORE: &str = ".env*\n*.key\n*.pem\n*~\n.DS_Store\n";

/// Reads at most one byte past the limit, independent of any advertised size.
/// Returns `None` if the stream exceeds the limit.
pub fn read_bounded(reader: impl Read, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
}

/// Skill files emitted by one native adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeSkills {
    /// Emit every routed Skill.
    All,
    /// Omit Skills that disable implicit invocation.
    ImplicitOnly,
}

impl NativeSkills {
    /// Returns whether a routed Skill has a native file.
    pub fn includes(self, harness: &str, skill: &crate::SkillEntry) -> bool {
        self == Self::All || skill.allows_implicit_invocation(harness)
    }
}

/// Typed path wrapper for the Zaino plain-text Store (`~/.zaino`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StoreRoot {
    path: PathBuf,
    pub(crate) native_targets: Vec<(&'static str, NativeSkills)>,
}

impl StoreRoot {
    /// Creates a Store without native targets. Use [`Self::with_native_targets`] for generation.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            native_targets: Vec::new(),
        }
    }

    /// Enables native path collision checks for the supplied adapters.
    #[must_use]
    pub fn with_native_targets(
        mut self,
        targets: impl IntoIterator<Item = (&'static str, NativeSkills)>,
    ) -> Self {
        self.native_targets = targets.into_iter().collect();
        self
    }

    /// Returns the Store root directory as a [`Path`] slice.
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Unwraps the inner [`PathBuf`].
    pub fn into_path_buf(self) -> PathBuf {
        self.path
    }
}

impl AsRef<Path> for StoreRoot {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl From<PathBuf> for StoreRoot {
    fn from(value: PathBuf) -> Self {
        Self::new(value)
    }
}

/// Summary of directories created during Store initialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreInitReport {
    /// Store root path that was initialized.
    pub root: PathBuf,
    /// Directories that did not exist before and were created.
    pub created_dirs: Vec<PathBuf>,
}

/// Errors produced while initializing the Store folder tree.
#[derive(Debug, Error)]
pub enum StoreError {
    /// A target Store path exists and is not a directory.
    #[error("store path `{path}` exists and is not a directory")]
    InvalidRoot {
        /// Path that blocked Store directory creation.
        path: PathBuf,
    },
    /// Creating or inspecting a Store directory failed.
    #[error("failed to create store directory `{path}`: {source}")]
    CreateDir {
        /// Directory path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Creating the default Store `.gitignore` failed.
    #[error("failed to create store file `{path}`: {source}")]
    CreateFile {
        /// File path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Ensures the Store root and all canonical subdirectories exist.
pub fn init_store(root: &StoreRoot) -> Result<StoreInitReport, StoreError> {
    let mut created_dirs = Vec::new();
    ensure_dir(root.as_path(), &mut created_dirs)?;

    for subdir in STORE_SUBDIRS {
        let dir = root.as_path().join(subdir);
        ensure_dir(&dir, &mut created_dirs)?;
    }

    ensure_gitignore(root.as_path())?;

    Ok(StoreInitReport {
        root: root.as_path().to_path_buf(),
        created_dirs,
    })
}

fn ensure_gitignore(root: &Path) -> Result<(), StoreError> {
    let path = root.join(".gitignore");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => file
            .write_all(STORE_GITIGNORE.as_bytes())
            .map_err(|source| StoreError::CreateFile { path, source }),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(source) => Err(StoreError::CreateFile { path, source }),
    }
}

fn ensure_dir(path: &Path, created_dirs: &mut Vec<PathBuf>) -> Result<(), StoreError> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(StoreError::InvalidRoot {
            path: path.to_path_buf(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            std::fs::create_dir_all(path).map_err(|create_err| StoreError::CreateDir {
                path: path.to_path_buf(),
                source: create_err,
            })?;
            created_dirs.push(path.to_path_buf());
            Ok(())
        }
        Err(err) => Err(StoreError::CreateDir {
            path: path.to_path_buf(),
            source: err,
        }),
    }
}
