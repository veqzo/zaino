//! GPUI desktop UI for the Phase 1 Zaino Client (`DESIGN.md` §1–§8, §15.1).

use std::path::{Path, PathBuf};

use zaino_protocol::StoreRelativePath;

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
    let relative = StoreRelativePath::parse(relative_file)?;
    if !store_root.is_absolute() {
        return None;
    }
    let mut path = store_root.to_path_buf();
    if is_editor_path_link(&std::fs::symlink_metadata(&path).ok()?) {
        return None;
    }
    for component in relative.as_str().split('/') {
        path.push(component);
        if is_editor_path_link(&std::fs::symlink_metadata(&path).ok()?) {
            return None;
        }
    }
    path.is_file().then_some(path)
}

fn is_editor_path_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::store_file_path;

    #[test]
    fn editor_paths_must_be_store_relative_and_normal() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let root = tmp.path();
        let valid = root.join("skills/alpha/SKILL.md");
        std::fs::create_dir_all(valid.parent().expect("skill parent")).expect("skill directory");
        std::fs::write(&valid, b"# Skill\n").expect("skill file");
        assert_eq!(store_file_path(root, "skills/alpha/SKILL.md"), Some(valid));
        assert!(store_file_path(root, "/etc/passwd").is_none());
        assert!(store_file_path(root, "../escape.md").is_none());
        assert!(store_file_path(root, "skills/../../escape.md").is_none());
        assert!(store_file_path(root, "-rf").is_none());
        assert!(store_file_path(root, "").is_none());
        assert!(store_file_path(Path::new("relative-store"), "skills/alpha/SKILL.md").is_none());
    }

    #[tokio::test]
    async fn store_editor_records_package_and_config_paths_and_refuses_escapes() {
        use crate::editor::launch_store_file;

        let tmp = tempfile::TempDir::new().expect("temp dir");
        let store = tmp.path().join("store");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&store).expect("Store");
        std::fs::create_dir(&outside).expect("outside directory");
        let sentinel = outside.join("keep.md");
        std::fs::write(&sentinel, b"outside").expect("sentinel");
        let link = store.join("linked");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .status()
                .expect("mklink")
                .success()
        );
        #[cfg(not(any(unix, windows)))]
        std::fs::create_dir(&link).expect("linked directory placeholder");

        #[cfg(windows)]
        let template = "powershell.exe -NoProfile -NonInteractive -Command Copy-Item -LiteralPath '{path}' -Destination '{path}.record'";
        #[cfg(not(windows))]
        let template = "/bin/cp {path} {path}.record";

        let fixtures = ["skills/demo package/SKILL.md", "rules/keep.md"];
        for relative in fixtures {
            let path = store.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("Store directory");
            std::fs::write(&path, relative.as_bytes()).expect("regular Store file");
        }

        let absolute = sentinel.to_str().expect("absolute sentinel path");
        for invalid in [
            absolute,
            "../outside/keep.md",
            "-keep.md",
            "linked/keep.md",
            ".GIT/config",
            "skills/./demo package/SKILL.md",
            "rules/keep.md.",
        ] {
            assert!(
                launch_store_file(template, store.clone(), invalid.to_owned())
                    .await
                    .is_err(),
                "editor must refuse {invalid}"
            );
        }

        assert!(!outside.join("keep.md.record").exists());
        for relative in fixtures {
            let path = store.join(relative);
            let record = store.join(format!("{relative}.record"));
            assert!(!record.exists());
            launch_store_file(template, store.clone(), relative.to_owned())
                .await
                .expect("launch editor");
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    if std::fs::read(&record).is_ok_and(|contents| contents == relative.as_bytes())
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("editor must record the exact Store path");
            assert_eq!(
                std::fs::read(path).expect("read Store file"),
                relative.as_bytes()
            );
        }
        assert_eq!(std::fs::read(&sentinel).expect("sentinel"), b"outside");
    }
}
