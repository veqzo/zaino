//! GitHub remote URL parsing and Workspace remote lookup.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::WORKSPACE_GIT_TIMEOUT;
use crate::git::read_workspace_remote_urls;
use crate::programs::ProgramTable;

/// GitHub host and repository recorded for a Workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitHubRemote {
    /// Host used for `gh` and API requests, such as `github.com` or a GitHub Enterprise host.
    pub(crate) host: String,
    /// Repository in `owner/repo` form.
    pub(crate) repository: String,
}

/// Reads the GitHub remote of a Workspace checkout.
///
/// The `origin` remote wins when present; otherwise the first GitHub remote is
/// used. A missing remote, a non-GitHub remote, or a Git failure yields `None`
/// so registration never fails on remote inspection.
pub(crate) fn read_github_remote(programs: &ProgramTable, repo_dir: &Path) -> Option<GitHubRemote> {
    let urls = match read_workspace_remote_urls(programs, repo_dir, WORKSPACE_GIT_TIMEOUT) {
        Ok(urls) => urls,
        Err(error) => {
            tracing::debug!(?error, "could not read Git remote for Workspace");
            return None;
        }
    };
    if let Some((_, url)) = urls.iter().find(|(name, _)| name == "origin") {
        return parse_github_remote(url);
    }
    urls.iter().find_map(|(_, url)| parse_github_remote(url))
}

/// Parses HTTPS, SSH URL and SCP-like Git remotes that point at GitHub.
pub(crate) fn parse_github_remote(url: &str) -> Option<GitHubRemote> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(
            scheme.to_ascii_lowercase().as_str(),
            "https" | "http" | "ssh" | "git"
        ) {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        (strip_port(authority)?, path)
    } else {
        // SCP-like syntax: `[user@]host:path`. Local paths and Windows drive
        // prefixes do not produce a GitHub host.
        let (authority, path) = url.split_once(':')?;
        if authority.is_empty() || authority.contains(['/', '\\']) {
            return None;
        }
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        (host, path)
    };
    let host = host.trim().to_ascii_lowercase();
    if !is_github_host(&host) {
        return None;
    }
    let repository = parse_repository_path(path)?;
    Some(GitHubRemote { host, repository })
}

fn strip_port(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        if suffix.is_empty() || suffix.starts_with(':') {
            return Some(&authority[..host.len() + 2]);
        }
        return None;
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        return (!host.is_empty()).then_some(host);
    }
    (!authority.is_empty()).then_some(authority)
}

pub(crate) fn is_github_host(host: &str) -> bool {
    if host == "ghe.com"
        || host
            .split('.')
            .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return false;
    }
    host == "github.com"
        || host.ends_with(".github.com")
        || host.ends_with(".ghe.com")
        || host.split('.').any(|label| {
            label == "github"
                || label.starts_with("github-")
                || label == "ghe"
                || label.starts_with("ghe-")
        })
}

fn parse_repository_path(path: &str) -> Option<String> {
    let path = path.trim_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repository = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    if !is_valid_component(owner) || !is_valid_component(repository) {
        return None;
    }
    Some(format!("{owner}/{repository}"))
}

pub(crate) fn is_valid_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && component
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_hosts_require_valid_labels() {
        for host in [
            "ghe.com",
            ".github.com",
            "a..ghe.com",
            "-a.github.com",
            "github.a-.org",
        ] {
            assert!(!is_github_host(host), "{host}");
        }
        assert!(is_github_host("octo.ghe.com"));
    }

    fn remote(host: &str, repository: &str) -> GitHubRemote {
        GitHubRemote {
            host: host.to_owned(),
            repository: repository.to_owned(),
        }
    }

    #[test]
    fn parses_https_and_ssh_urls_for_github_com() {
        for url in [
            "https://github.com/acme/widget.git",
            "https://github.com/acme/widget",
            "https://user:fixture@github.com/acme/widget.git",
            "https://github.com/acme/widget/",
            "git@github.com:acme/widget.git",
            "ssh://git@github.com/acme/widget",
            "ssh://git@github.com:2222/acme/widget.git",
            "git://github.com/acme/widget.git",
        ] {
            assert_eq!(
                parse_github_remote(url),
                Some(remote("github.com", "acme/widget")),
                "{url}"
            );
        }
    }

    #[test]
    fn reports_github_enterprise_hosts() {
        for (url, host) in [
            (
                "https://github.example.com/acme/widget.git",
                "github.example.com",
            ),
            (
                "git@github.example.com:acme/widget.git",
                "github.example.com",
            ),
            ("https://ghe.example.com/acme/widget", "ghe.example.com"),
            ("https://acme.ghe.com/acme/widget.git", "acme.ghe.com"),
            (
                "https://github-enterprise.example.com/acme/widget.git",
                "github-enterprise.example.com",
            ),
        ] {
            assert_eq!(
                parse_github_remote(url),
                Some(remote(host, "acme/widget")),
                "{url}"
            );
        }
    }

    #[test]
    fn rejects_non_github_and_malformed_remotes() {
        for url in [
            "",
            "/tmp/acme/widget",
            "file:///tmp/acme/widget",
            "C:/acme/widget",
            "C:\\acme\\widget",
            "https://gitlab.com/acme/widget.git",
            "git@gitlab.com:acme/widget.git",
            "https://example.com/acme/widget",
            "https://github.com/acme",
            "https://github.com/acme/widget/extra",
            "https://github.com/acme/.git",
            "https://github.com/acme/widget?token=1",
            "https://github.com/../widget",
            "ext::sh -c evil",
        ] {
            assert_eq!(parse_github_remote(url), None, "{url}");
        }
    }
}
