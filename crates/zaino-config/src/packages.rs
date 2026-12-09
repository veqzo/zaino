//! Skill package manifest (`packages/<name>.toml`) and license notice rendering.

use std::collections::BTreeSet;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::StoreRoot;

/// Validated Skill package identifier (ASCII letters, digits, `-`, `_`, `.`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackageName(String);

impl PackageName {
    /// Validates and constructs a trimmed [`PackageName`].
    pub fn new(raw: &str) -> Result<Self, PackageNameError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(PackageNameError::Empty);
        }
        if trimmed == "." || trimmed == ".." {
            return Err(PackageNameError::Invalid {
                value: trimmed.to_owned(),
            });
        }
        if !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(PackageNameError::Invalid {
                value: trimmed.to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Derives a validated [`PackageName`] from a git repository URL or path.
    pub fn from_repo(repo: &str) -> Result<Self, PackageNameError> {
        let trimmed = repo.trim().trim_end_matches(['/', '\\']);
        let tail = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or(trimmed);
        let without_git = tail.strip_suffix(".git").unwrap_or(tail);
        Self::new(without_git)
    }

    /// Returns the validated package name slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for PackageName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for PackageName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<&str> for PackageName {
    type Error = PackageNameError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for PackageName {
    type Error = PackageNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<PackageName> for String {
    fn from(value: PackageName) -> Self {
        value.0
    }
}

/// Errors produced when validating or deriving a [`PackageName`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PackageNameError {
    /// The input was empty or derived an empty name.
    #[error("package name cannot be empty")]
    Empty,
    /// The input contained disallowed characters or path segments.
    #[error(
        "invalid package name `{value}`: use ASCII letters, digits, `-`, `_`, or `.` (not `.` or `..`)"
    )]
    Invalid {
        /// The rejected package name after trimming.
        value: String,
    },
}

/// One vendored skill recorded in `packages/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSkill {
    /// Local skill directory name under `~/.zaino/skills/<name>/`.
    pub name: String,
    /// POSIX path inside the upstream repository (`"."` for repository root).
    pub upstream_path: String,
    /// License file name copied into the vendored skill directory, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_file: Option<String>,
    /// Whether `license_file` was copied from the repository root rather than `upstream_path`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub license_from_root: bool,
    /// SHA-256 of the vendored skill tree recorded when the package was added or updated.
    ///
    /// Older manifests omit this field; such skills are treated as unverified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes &bool"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// Manifest persisted at `~/.zaino/packages/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    /// Package identifier matching the manifest file stem.
    pub name: PackageName,
    /// Upstream git repository URL or path.
    pub repo: String,
    /// Tracked ref (branch or tag), if known or explicitly requested.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// Pinned upstream commit SHA.
    pub commit: String,
    /// Detected license label or file name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Vendored skills belonging to this package.
    #[serde(default)]
    pub skills: Vec<PackageSkill>,
}

impl PackageManifest {
    /// Parses and validates a [`PackageManifest`] from TOML text.
    pub fn from_toml_str(raw: &str) -> Result<Self, PackageManifestError> {
        let mut manifest: Self = toml::from_str(raw)?;
        manifest.validate()?;
        for skill in &mut manifest.skills {
            if let Some(license_file) = &mut skill.license_file
                && let Some(normalized) = normalize_relative_path(license_file)
            {
                *license_file = normalized;
            }
        }
        Ok(manifest)
    }

    /// Serializes this manifest to pretty TOML text.
    pub fn to_toml_string(&self) -> Result<String, PackageManifestError> {
        self.validate()?;
        Ok(toml::to_string_pretty(self)?)
    }

    /// Validates manifest invariants.
    pub fn validate(&self) -> Result<(), PackageManifestError> {
        if self.repo.trim().is_empty() {
            return Err(PackageManifestError::InvalidField {
                field: "repo",
                reason: "cannot be empty",
            });
        }
        if has_embedded_repo_credentials(&self.repo) {
            return Err(PackageManifestError::InvalidField {
                field: "repo",
                reason: "must not contain embedded credentials (user:pass@); configure a git credential helper instead",
            });
        }
        if !is_valid_commit_sha(&self.commit) {
            return Err(PackageManifestError::InvalidField {
                field: "commit",
                reason: "must be a 40- or 64-character lowercase hex SHA",
            });
        }
        if self.skills.is_empty() {
            return Err(PackageManifestError::InvalidField {
                field: "skills",
                reason: "must contain at least one skill",
            });
        }
        let mut seen = BTreeSet::new();
        for skill in &self.skills {
            if !is_safe_single_segment(&skill.name) {
                return Err(PackageManifestError::InvalidField {
                    field: "skills.name",
                    reason: "must be a safe directory name",
                });
            }
            if !seen.insert(skill.name.as_str()) {
                return Err(PackageManifestError::DuplicateSkill {
                    name: skill.name.clone(),
                });
            }
            if skill.upstream_path.trim().is_empty() {
                return Err(PackageManifestError::InvalidField {
                    field: "skills.upstream_path",
                    reason: "cannot be empty",
                });
            }
            if has_unsafe_inline_text(&skill.upstream_path) {
                return Err(PackageManifestError::InvalidField {
                    field: "skills.upstream_path",
                    reason: "must not contain control characters or backticks",
                });
            }
            if let Some(license_file) = &skill.license_file
                && !is_relative_normal_path(license_file)
            {
                return Err(PackageManifestError::InvalidField {
                    field: "skills.license_file",
                    reason: "must be a relative path without `..`, root, or prefix components",
                });
            }
        }
        Ok(())
    }
}

/// Returns `true` when `value` contains characters that break rendered inline code.
fn has_unsafe_inline_text(value: &str) -> bool {
    value.chars().any(|c| c.is_control() || c == '`')
}

/// Accepts only paths made of normal components, checked for `/` and `\` separators on every OS.
fn is_relative_normal_path(path: &str) -> bool {
    normalize_relative_path(path).is_some()
}

/// Normalizes a safe relative path by stripping `.` components and unifying separators to `/`.
fn normalize_relative_path(path: &str) -> Option<String> {
    use std::path::Component;

    let unified = path.replace('\\', "/");
    let bytes = unified.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if unified.contains('\0') || has_drive_prefix {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(&unified).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Returns whether `repo` embeds a password or token in URL userinfo (`user:pass@`).
///
/// HTTP(S) URLs must carry no userinfo at all, because a bare token would
/// otherwise be stored in the manifest. Other schemes allow `user@` but reject
/// passwords.
pub fn has_embedded_repo_credentials(repo: &str) -> bool {
    let trimmed = repo.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if userinfo.contains(':') {
                return true;
            }
            return scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
        }
        return false;
    }
    let is_windows_drive = trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':';
    if !is_windows_drive
        && !trimmed.starts_with('/')
        && !trimmed.starts_with("./")
        && !trimmed.starts_with("../")
    {
        let head = trimmed.split('/').next().unwrap_or("");
        if let Some((userinfo, _)) = head.rsplit_once('@') {
            return userinfo.contains(':');
        }
    }
    false
}

fn is_valid_commit_sha(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns whether `name` is a single safe directory name (no separators, no `..`).
pub fn is_safe_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Errors produced when loading, parsing, or serializing package manifests.
#[derive(Debug, Error)]
pub enum PackageManifestError {
    /// Invalid TOML syntax or schema.
    #[error("invalid package manifest TOML: {0}")]
    TomlDecode(#[from] toml::de::Error),
    /// Serializing TOML failed.
    #[error("failed to serialize package manifest TOML: {0}")]
    TomlEncode(#[from] toml::ser::Error),
    /// A manifest field failed validation.
    #[error("invalid package manifest field `{field}`: {reason}")]
    InvalidField {
        /// Manifest field name.
        field: &'static str,
        /// Validation failure reason.
        reason: &'static str,
    },
    /// Manifest listed the same local skill name twice.
    #[error("duplicate skill `{name}` in package manifest")]
    DuplicateSkill {
        /// Duplicated skill name.
        name: String,
    },
    /// Reading `packages/` or a manifest file failed.
    #[error("failed to read package manifest `{path}`: {source}")]
    Read {
        /// Manifest or directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Manifest file name did not match `manifest.name`.
    #[error("package manifest `{path}` declares name `{declared}`, expected `{expected}`")]
    NameMismatch {
        /// Manifest path.
        path: PathBuf,
        /// Name declared inside TOML.
        declared: String,
        /// Expected stem from filename.
        expected: String,
    },
}

/// Loads all `packages/*.toml` manifests from the Store in sorted package-name order.
pub fn load_package_manifests(
    store_root: &StoreRoot,
) -> Result<Vec<PackageManifest>, PackageManifestError> {
    let packages_dir = store_root.as_path().join("packages");
    let entries = match std::fs::read_dir(&packages_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(PackageManifestError::Read {
                path: packages_dir,
                source,
            });
        }
    };

    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| PackageManifestError::Read {
            path: packages_dir.clone(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|source| PackageManifestError::Read {
                path: path.clone(),
                source,
            })?;
        if file_type.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
            files.push(path);
        }
    }
    files.sort();

    let mut manifests = Vec::with_capacity(files.len());
    for path in files {
        manifests.push(load_package_manifest_file(&path)?);
    }
    manifests.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(manifests)
}

/// Loads a single `packages/<name>.toml` manifest file.
pub fn load_package_manifest_file(path: &Path) -> Result<PackageManifest, PackageManifestError> {
    let raw = std::fs::read_to_string(path).map_err(|source| PackageManifestError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let manifest = PackageManifest::from_toml_str(&raw)?;
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        && stem != manifest.name.as_str()
    {
        return Err(PackageManifestError::NameMismatch {
            path: path.to_path_buf(),
            declared: manifest.name.as_str().to_owned(),
            expected: stem.to_owned(),
        });
    }
    Ok(manifest)
}

/// Input data for rendering one package section in `THIRD_PARTY_NOTICES.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThirdPartyNoticeEntry {
    /// Package manifest.
    pub manifest: PackageManifest,
    /// Deduplicated `(label, license_text)` blocks collected from the package's skills.
    pub license_texts: Vec<(String, String)>,
}

/// Returns the length of the longest backtick run inside `text`.
fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut current = 0;
    for byte in text.bytes() {
        if byte == b'`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    longest
}

/// Returns a backtick code fence longer than any backtick run inside `text`.
///
/// This keeps license text that contains its own fences from closing the outer block.
fn code_fence(text: &str) -> String {
    "`".repeat(longest_backtick_run(text).max(2) + 1)
}

/// Renders `value` as inline code on a single line.
///
/// Control characters are escaped, and the fence grows past any backtick run in the value.
fn inline_code(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_control() {
            escaped.extend(character.escape_debug());
        } else {
            escaped.push(character);
        }
    }
    let fence = "`".repeat(longest_backtick_run(&escaped) + 1);
    format!("{fence}{escaped}{fence}")
}

/// Renders `~/.zaino/THIRD_PARTY_NOTICES.md` deterministically from installed packages.
pub fn render_third_party_notices(entries: &[ThirdPartyNoticeEntry]) -> String {
    let mut out = String::from(
        "# Third-Party Notices\n\nThis file is generated by `zaino-daemon package` from installed Skill packages.\n",
    );

    for entry in entries {
        let m = &entry.manifest;
        out.push_str("\n## ");
        out.push_str(m.name.as_str());
        out.push('\n');
        out.push_str("- Repository: ");
        out.push_str(&inline_code(&m.repo));
        out.push('\n');
        if let Some(git_ref) = &m.git_ref {
            out.push_str("- Ref: ");
            out.push_str(&inline_code(git_ref));
            out.push('\n');
        }
        out.push_str("- Commit: ");
        out.push_str(&inline_code(&m.commit));
        out.push('\n');
        if let Some(license) = &m.license {
            out.push_str("- License: ");
            out.push_str(&inline_code(license));
            out.push('\n');
        } else {
            out.push_str("- License: none found\n");
        }
        out.push_str("- Skills: ");
        for (idx, skill) in m.skills.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            out.push_str(&inline_code(&skill.name));
            out.push_str(" (");
            out.push_str(&inline_code(&skill.upstream_path));
            out.push(')');
        }
        out.push('\n');

        for (label, text) in &entry.license_texts {
            out.push_str("\n### ");
            out.push_str(label);
            out.push_str("\n\n");
            let fence = code_fence(text);
            out.push_str(&fence);
            out.push_str("text\n");
            out.push_str(text.trim_end());
            out.push('\n');
            out.push_str(&fence);
            out.push('\n');
        }
    }

    out
}

/// Infers a short license identifier from license text, falling back to `file_name`.
pub fn detect_license_name(text: &str, file_name: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.contains("apache license") && lower.contains("version 2.0") {
        return "Apache-2.0".to_owned();
    }
    if lower.contains("permission is hereby granted, free of charge")
        && lower.contains("without restriction")
    {
        return "MIT".to_owned();
    }
    if lower.contains("redistribution and use in source and binary forms") {
        if lower.contains("neither the name of") {
            return "BSD-3-Clause".to_owned();
        }
        return "BSD-2-Clause".to_owned();
    }
    if lower.contains("mozilla public license") && lower.contains("2.0") {
        return "MPL-2.0".to_owned();
    }
    if lower.contains("gnu general public license") && lower.contains("version 3") {
        return "GPL-3.0".to_owned();
    }
    if lower.contains("isc license")
        || lower.contains("permission to use, copy, modify, and/or distribute")
    {
        return "ISC".to_owned();
    }
    file_name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn manifest_with_license(license_file: &str) -> PackageManifest {
        PackageManifest {
            name: PackageName::new("demo").expect("valid package name"),
            repo: "https://example.test/demo.git".to_owned(),
            git_ref: None,
            commit: TEST_COMMIT.to_owned(),
            license: None,
            skills: vec![PackageSkill {
                name: "demo".to_owned(),
                upstream_path: ".".to_owned(),
                license_file: Some(license_file.to_owned()),
                license_from_root: false,
                content_hash: None,
            }],
        }
    }

    #[test]
    fn validate_rejects_control_characters_and_backticks_in_upstream_path() {
        for bad in ["skills/a`b", "skills/a\nb", "skills/a\u{1b}b"] {
            let mut manifest = manifest_with_license("LICENSE");
            manifest.skills[0].upstream_path = bad.to_owned();
            assert!(
                matches!(
                    manifest.validate(),
                    Err(PackageManifestError::InvalidField {
                        field: "skills.upstream_path",
                        ..
                    })
                ),
                "`{bad}` must be rejected"
            );
        }
        for good in [".", "skills/alpha", "skills/a.b-c_d"] {
            let mut manifest = manifest_with_license("LICENSE");
            manifest.skills[0].upstream_path = good.to_owned();
            assert!(manifest.validate().is_ok(), "`{good}` must be accepted");
        }
    }

    #[test]
    fn notices_render_refs_and_paths_as_single_line_inline_code() {
        let mut manifest = manifest_with_license("LICENSE");
        manifest.git_ref = Some("v``1\n### injected".to_owned());
        manifest.skills[0].upstream_path = "```\n## injected".to_owned();
        let entry = ThirdPartyNoticeEntry {
            manifest,
            license_texts: Vec::new(),
        };

        let rendered = render_third_party_notices(&[entry]);

        assert!(
            !rendered.contains("\n### injected"),
            "newline escaped: {rendered}"
        );
        assert!(
            !rendered.contains("\n## injected"),
            "newline escaped: {rendered}"
        );
        assert!(
            rendered.contains("```v``1\\n### injected```"),
            "ref fence must outgrow its backticks: {rendered}"
        );
        let path_fence = "`".repeat(4);
        assert!(
            rendered.contains(&format!("({path_fence}```\\n## injected{path_fence})")),
            "path fence must outgrow its backticks: {rendered}"
        );
    }

    #[test]
    fn notices_use_a_fence_longer_than_any_backtick_run_in_the_license_text() {
        let mut manifest = manifest_with_license("LICENSE");
        manifest.license = Some("MIT".to_owned());
        let entry = ThirdPartyNoticeEntry {
            manifest,
            license_texts: vec![(
                "demo".to_owned(),
                "before\n```\nfenced\n```\nafter\n````\nstill inside\n".to_owned(),
            )],
        };
        let rendered = render_third_party_notices(&[entry]);
        assert!(
            rendered
                .contains("`````text\nbefore\n```\nfenced\n```\nafter\n````\nstill inside\n`````"),
            "rendered:\n{rendered}"
        );
        assert!(
            !rendered.contains("\n````\nstill inside\n````\n"),
            "shorter fence closed the block:\n{rendered}"
        );
    }

    #[test]
    fn validate_rejects_license_file_that_escapes_the_skill_directory() {
        for bad in ["../../.env", "/etc/passwd", "..\\..\\.env", "C:\\secret"] {
            assert!(
                matches!(
                    manifest_with_license(bad).validate(),
                    Err(PackageManifestError::InvalidField {
                        field: "skills.license_file",
                        ..
                    })
                ),
                "`{bad}` must be rejected"
            );
        }
    }

    #[test]
    fn validate_accepts_relative_license_file() {
        for good in [
            "LICENSE",
            "LICENSE.md",
            "legal/COPYING",
            "./LICENSE",
            "LICENSE:v2",
        ] {
            let result = manifest_with_license(good).validate();
            assert!(result.is_ok(), "`{good}` must be accepted: {result:?}");
        }
    }

    #[test]
    fn from_toml_str_normalizes_license_file_dot_segments() {
        for (raw_license, expected) in [
            ("./LICENSE", "LICENSE"),
            (".\\LICENSE", "LICENSE"),
            ("./legal/./COPYING", "legal/COPYING"),
        ] {
            let toml = format!(
                r#"
name = "demo"
repo = "https://example.test/demo.git"
commit = "0123456789abcdef0123456789abcdef01234567"

[[skills]]
name = "demo"
upstream_path = "."
license_file = '{raw_license}'
license_from_root = true
"#
            );
            let manifest = PackageManifest::from_toml_str(&toml).expect("parse manifest");
            assert_eq!(manifest.skills[0].license_file.as_deref(), Some(expected));
        }
    }

    #[test]
    fn validate_requires_40_or_64_lowercase_hex_commit_sha() {
        let mut manifest = manifest_with_license("LICENSE");
        manifest.commit = "0".repeat(64);
        assert!(manifest.validate().is_ok());

        for bad in [
            "",
            "abc123",
            &"A".repeat(40),
            &"g".repeat(40),
            &"0".repeat(39),
            &"0".repeat(41),
            "--option",
        ] {
            manifest.commit = bad.to_owned();
            assert!(
                matches!(
                    manifest.validate(),
                    Err(PackageManifestError::InvalidField {
                        field: "commit",
                        ..
                    })
                ),
                "`{bad}` must be rejected"
            );
        }
    }

    #[test]
    fn validate_rejects_embedded_repo_credentials_with_password() {
        let mut manifest = manifest_with_license("LICENSE");
        for bad in [
            "https://user:secret@example.test/demo.git",
            "https://:token@example.test/demo.git",
            "ssh://user:pass@example.test/demo.git",
            "user:pass@example.test:org/demo.git",
        ] {
            manifest.repo = bad.to_owned();
            assert!(
                matches!(
                    manifest.validate(),
                    Err(PackageManifestError::InvalidField { field: "repo", .. })
                ),
                "`{bad}` must be rejected"
            );
        }

        for ok in [
            "ssh://git@example.test:2222/demo.git",
            "git@example.test:org/demo.git",
            "/tmp/local/demo.git",
        ] {
            manifest.repo = ok.to_owned();
            assert!(manifest.validate().is_ok(), "`{ok}` must be accepted");
        }
    }

    #[test]
    fn validate_rejects_http_userinfo_even_without_a_password() {
        let mut manifest = manifest_with_license("LICENSE");
        for bad in [
            "https://ghp_xxx@github.com/org/repo.git",
            "HTTPS://ghp_xxx@github.com/org/repo.git",
            "ssh://user:pw@example.test/demo.git",
        ] {
            manifest.repo = bad.to_owned();
            assert!(
                matches!(
                    manifest.validate(),
                    Err(PackageManifestError::InvalidField { field: "repo", .. })
                ),
                "`{bad}` must be rejected"
            );
        }

        for ok in [
            "ssh://git@example.test/demo.git",
            "git@example.test:org/repo.git",
        ] {
            manifest.repo = ok.to_owned();
            assert!(manifest.validate().is_ok(), "`{ok}` must be accepted");
        }
    }
}
