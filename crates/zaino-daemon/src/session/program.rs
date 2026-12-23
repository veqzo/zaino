//! Harness program resolution on `PATH`, including Windows command scripts.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Resolves `program` against the effective `PATH` and `PATHEXT` values.
///
/// A value in `env` overrides the process environment. On Windows a missing
/// `PATHEXT` falls back to the standard command-script extensions.
pub(crate) fn resolve_program_in_env(
    program: &Path,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let path_entries: Vec<PathBuf> = env_value(env, "PATH")
        .as_deref()
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .collect();
    resolve_program(
        program,
        &path_entries,
        &path_extensions(env),
        is_executable_file,
    )
}

fn env_value(env: &BTreeMap<String, String>, key: &str) -> Option<OsString> {
    #[cfg(windows)]
    let configured = env
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| OsString::from(value.as_str()));
    #[cfg(not(windows))]
    let configured = env.get(key).map(|value| OsString::from(value.as_str()));
    configured.or_else(|| std::env::var_os(key))
}

fn path_extensions(env: &BTreeMap<String, String>) -> Vec<OsString> {
    let raw = env_value(env, "PATHEXT");
    #[cfg(windows)]
    let raw = raw.or_else(|| Some(OsString::from(".COM;.EXE;.BAT;.CMD")));
    raw.map_or_default(|raw| {
        raw.to_string_lossy()
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(OsString::from)
            .collect()
    })
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// Resolves `program` to a concrete path using `path_entries` and `pathext`.
///
/// A program that contains a path component is not searched on `PATH`. A name
/// without an extension tries each `pathext` entry in order, like Windows
/// command lookup. On Unix `pathext` is empty, so only the exact name is tried.
pub(crate) fn resolve_program(
    program: &Path,
    path_entries: &[PathBuf],
    pathext: &[OsString],
    available: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let names = if program.extension().is_some() || pathext.is_empty() {
        vec![program.to_path_buf()]
    } else {
        let mut names = Vec::new();
        for extension in pathext {
            if extension.is_empty() {
                continue;
            }
            let mut name = program.as_os_str().to_os_string();
            name.push(extension);
            names.push(PathBuf::from(name));
        }
        if names.is_empty() {
            names.push(program.to_path_buf());
        }
        names
    };
    if program.is_absolute() || program.components().count() > 1 {
        return names.into_iter().find(|candidate| available(candidate));
    }
    for dir in path_entries {
        for name in &names {
            let candidate = dir.join(name);
            if available(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::*;

    fn extensions(raw: &str) -> Vec<OsString> {
        raw.split(';')
            .filter(|ext| !ext.is_empty())
            .map(OsString::from)
            .collect()
    }

    fn resolve_with(
        program: &str,
        path_entries: &[&str],
        pathext: &str,
        available: &[&str],
    ) -> Option<PathBuf> {
        let path_entries: Vec<PathBuf> = path_entries.iter().map(PathBuf::from).collect();
        let available: BTreeSet<PathBuf> = available.iter().map(PathBuf::from).collect();
        resolve_program(
            Path::new(program),
            &path_entries,
            &extensions(pathext),
            |candidate| available.contains(candidate),
        )
    }

    #[test]
    fn resolves_npm_command_shim_from_path_with_pathext() {
        let shim = "/npm bin/agent-acp.cmd";
        let resolved = resolve_with(
            "agent-acp",
            &["/WindowsApps", "/npm bin"],
            ".com;.exe;.bat;.cmd",
            &[shim],
        );
        assert_eq!(resolved, Some(PathBuf::from(shim)));
    }

    #[test]
    fn searches_path_entries_then_pathext_in_order() {
        let by_extension = resolve_with(
            "tool",
            &["/bin"],
            ".exe;.cmd",
            &["/bin/tool.cmd", "/bin/tool.exe"],
        );
        assert_eq!(by_extension, Some(PathBuf::from("/bin/tool.exe")));

        let by_path = resolve_with(
            "tool",
            &["/first", "/second"],
            ".exe;.cmd",
            &["/first/tool.cmd", "/second/tool.exe"],
        );
        assert_eq!(by_path, Some(PathBuf::from("/first/tool.cmd")));
    }

    #[test]
    fn explicit_path_does_not_search_path_entries() {
        let via_path = resolve_with(
            "tools/agent",
            &["/bin"],
            ".exe;.cmd",
            &["/bin/tools/agent.cmd"],
        );
        assert_eq!(via_path, None);

        let explicit = resolve_with("tools/agent", &["/bin"], ".exe;.cmd", &["tools/agent.cmd"]);
        assert_eq!(explicit, Some(PathBuf::from("tools/agent.cmd")));
    }

    #[test]
    fn explicit_extension_is_not_extended() {
        let extended = resolve_with("tool.cmd", &["/bin"], ".exe;.cmd", &["/bin/tool.cmd.exe"]);
        assert_eq!(extended, None);

        let exact = resolve_with("tool.cmd", &["/bin"], ".exe;.cmd", &["/bin/tool.cmd"]);
        assert_eq!(exact, Some(PathBuf::from("/bin/tool.cmd")));
    }

    #[test]
    fn missing_program_returns_none() {
        assert_eq!(resolve_with("missing", &["/bin"], ".exe;.cmd", &[]), None);
    }

    #[test]
    fn empty_pathext_searches_the_exact_name() {
        let found = resolve_with("tool", &["/usr/bin"], "", &["/usr/bin/tool"]);
        assert_eq!(found, Some(PathBuf::from("/usr/bin/tool")));
    }
}
