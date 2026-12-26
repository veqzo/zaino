use super::{
    BTreeSet, FilePermissions, PackageError, PathBuf, StoreRoot, ThirdPartyNoticeEntry,
    ensure_not_symlink, load_package_manifests, render_third_party_notices, write_bytes_atomic,
};
pub(super) fn sync_third_party_notices(store_root: &StoreRoot) -> Result<PathBuf, PackageError> {
    let notices_path = store_root.as_path().join("THIRD_PARTY_NOTICES.md");
    let manifests = load_package_manifests(store_root)?;
    if manifests.is_empty() {
        if notices_path.exists() {
            std::fs::remove_file(&notices_path).map_err(|source| PackageError::Io {
                path: notices_path.clone(),
                source,
            })?;
        }
        return Ok(notices_path);
    }

    let mut entries = Vec::with_capacity(manifests.len());
    for manifest in manifests {
        let mut seen_texts = BTreeSet::new();
        let mut license_texts = Vec::new();
        for skill in &manifest.skills {
            let Some(license_file) = &skill.license_file else {
                continue;
            };
            let skill_dir = store_root.as_path().join("skills").join(&skill.name);
            if !ensure_not_symlink(&skill_dir)? {
                continue;
            }
            let path = skill_dir.join(license_file);
            if !ensure_not_symlink(&path)? {
                continue;
            }
            let canon_skill_dir =
                std::fs::canonicalize(&skill_dir).map_err(|source| PackageError::Io {
                    path: skill_dir.clone(),
                    source,
                })?;
            let canon_path = std::fs::canonicalize(&path).map_err(|source| PackageError::Io {
                path: path.clone(),
                source,
            })?;
            if !canon_path.starts_with(&canon_skill_dir) {
                return Err(PackageError::UnsafeTreePath {
                    path: path.display().to_string(),
                });
            }
            if !canon_path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&canon_path).map_err(|source| PackageError::Io {
                path: path.clone(),
                source,
            })?;
            if !seen_texts.insert(text.clone()) {
                continue;
            }
            let label = if skill.license_from_root {
                license_file.clone()
            } else {
                format!("{} ({})", skill.name, license_file)
            };
            license_texts.push((label, text));
        }
        entries.push(ThirdPartyNoticeEntry {
            manifest,
            license_texts,
        });
    }

    let rendered = render_third_party_notices(&entries);
    write_bytes_atomic(&notices_path, rendered.as_bytes(), FilePermissions::Default).map_err(
        |source| PackageError::Io {
            path: notices_path.clone(),
            source,
        },
    )?;
    Ok(notices_path)
}
