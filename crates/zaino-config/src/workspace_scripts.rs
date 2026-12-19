use serde::Deserialize;

/// Shell commands from a repository's root `zaino.toml`.
#[derive(Debug, Default, Deserialize)]
pub struct WorkspaceScripts {
    /// Optional command run in a newly created worktree.
    pub setup: Option<String>,
    /// Optional command run when the caller requests a check.
    pub check: Option<String>,
}

impl WorkspaceScripts {
    /// Parses the `[scripts]` table, ignoring unrelated repository settings.
    pub fn parse(document: &str) -> Result<Self, toml::de::Error> {
        #[derive(Deserialize)]
        struct WorkspaceFile {
            #[serde(default)]
            scripts: WorkspaceScripts,
        }

        Ok(toml::from_str::<WorkspaceFile>(document)?.scripts)
    }
}
