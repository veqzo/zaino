//! GPUI desktop UI for the Phase 1 Zaino Client (`DESIGN.md` §1–§8, §15.1).

use std::path::{Component, Path, PathBuf};

pub(crate) mod segmented;
pub mod shell;
pub mod sidebar;
pub(crate) mod sync_row;
pub(crate) mod text_input;
pub(crate) mod views;

pub mod agent_config;
pub mod pixel_bar;

pub use shell::ZainoShell;

pub(crate) fn with_omitted_secrets(message: String, count: usize) -> String {
    if count == 0 {
        return message;
    }
    let label = if count == 1 { "secret" } else { "secrets" };
    format!("{message} ({count} {label} omitted)")
}

pub(crate) fn store_file_path(store_root: &Path, relative_file: &str) -> Option<PathBuf> {
    // Defence in depth: the joined path is absolute, but never pass a leading flag as a file.
    if relative_file.starts_with('-') {
        return None;
    }
    let relative = Path::new(relative_file);
    if relative.components().next().is_none()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let path = store_root.join(relative);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::store_file_path;

    #[test]
    fn editor_paths_must_be_store_relative_and_normal() {
        let root = std::env::temp_dir();
        assert_eq!(
            store_file_path(&root, "skills/alpha/SKILL.md"),
            Some(root.join("skills/alpha/SKILL.md"))
        );
        assert!(store_file_path(&root, "/etc/passwd").is_none());
        assert!(store_file_path(&root, "../escape.md").is_none());
        assert!(store_file_path(&root, "skills/../../escape.md").is_none());
        assert!(store_file_path(&root, "-rf").is_none());
        assert!(store_file_path(&root, "").is_none());
        assert!(store_file_path(Path::new("relative-store"), "skills/alpha/SKILL.md").is_none());
    }
}
