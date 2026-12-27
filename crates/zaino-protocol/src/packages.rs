//! Skill package protocol DTOs shared between the Daemon and Client.

use serde::{Deserialize, Serialize};

/// Upstream status of an installed Skill package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpstreamStatusDto {
    /// Remote ref matches the pinned commit.
    UpToDate,
    /// Remote ref points to a newer/different commit.
    UpdateAvailable {
        /// Upstream commit SHA.
        commit: String,
    },
    /// Pinned to a commit SHA, so there is no upstream ref to compare.
    PinnedToCommit,
    /// Checking the upstream ref failed.
    CheckFailed {
        /// Error reason.
        reason: String,
    },
}

/// Local patch summary for a skill in a Skill package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSkillPatchDto {
    /// Skill name.
    pub skill: String,
    /// Lines added locally.
    pub added: usize,
    /// Lines removed locally.
    pub removed: usize,
    /// Relative path to patch file if patched.
    pub patch_path: Option<String>,
}

/// Installed Skill package entry returned by `packages.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageListItemDto {
    /// Package name.
    pub name: String,
    /// Git repository URL or path.
    pub repo: String,
    /// Pinned git ref, if any.
    pub git_ref: Option<String>,
    /// Installed commit SHA.
    pub commit: String,
    /// Detected SPDX/license name, if any.
    pub license: Option<String>,
    /// Installed skill names.
    pub skills: Vec<String>,
    /// Local patch summaries.
    pub patches: Vec<PackageSkillPatchDto>,
    /// Upstream update check result.
    pub upstream: UpstreamStatusDto,
}

/// Result returned by `packages.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesListResult {
    /// Installed packages.
    pub packages: Vec<PackageListItemDto>,
}
