//! Read-only GitHub REST client. Credentials are scoped to one API host.
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, process::Stdio, time::Duration};

use reqwest::{
    Client, StatusCode, Url,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::Deserialize;
use tokio::{io::AsyncReadExt as _, process::Command};
use zaino_protocol::{ParentSpec, SpecCounts, TicketData, TicketError as Error, TicketState};

use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) host: String,
    pub(super) repo: String,
    pub(super) number: u64,
}

#[derive(Default)]
pub(crate) struct ReaderConfig {
    // Only the test startup path can set these.
    pub(crate) bin: Option<PathBuf>,
    pub(crate) api: Option<SocketAddr>,
}

pub(super) struct Reader {
    shutdown: CancellationToken,
    config: ReaderConfig,
    client: Client,
    tokens: HashMap<String, HeaderValue>,
}

#[derive(Deserialize)]
struct Issue {
    title: String,
    state: TicketState,
    parent_issue_url: Option<String>,
    sub_issues_summary: Option<Summary>,
}

#[derive(Deserialize)]
struct Summary {
    completed: u64,
    total: u64,
}

impl From<Summary> for SpecCounts {
    fn from(summary: Summary) -> Self {
        Self {
            closed: summary.completed,
            total: summary.total,
        }
    }
}

impl Reader {
    pub(super) fn new(
        config: ReaderConfig,
        shutdown: CancellationToken,
    ) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .user_agent("zaino-daemon")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self {
            shutdown,
            config,
            client,
            tokens: HashMap::new(),
        })
    }

    pub(super) async fn refresh(&mut self, key: &Key) -> Result<TicketData, Error> {
        if !crate::workspace::is_github_host(&key.host)
            || !key.repo.split_once('/').is_some_and(|(o, r)| {
                crate::workspace::is_github_component(o) && crate::workspace::is_github_component(r)
            })
        {
            return Err(Error::Network);
        }
        let base = match self.config.api {
            Some(addr) => format!("http://{addr}"),
            None if key.host == "github.com" => "https://api.github.com".to_owned(),
            None if key.host.ends_with(".ghe.com") => format!("https://api.{}", key.host),
            None => format!("https://{}/api/v3", key.host),
        };
        let url = Url::parse(&format!("{base}/repos/{}/issues/{}", key.repo, key.number))
            .map_err(|_| Error::Network)?;
        let mut retried = false;
        let issue = self.issue(&key.host, &url, &mut retried).await?;
        let spec = if let Some(parent) = issue.parent_issue_url {
            // Accept only issue resources on this API base. Never follow a server-supplied
            // redirect or pass an Authorization header to a different authority.
            let path = parent
                .strip_prefix(&format!("{base}/repos/"))
                .ok_or(Error::Network)?;
            let parts: Vec<_> = path.split('/').collect();
            let [owner, repo, "issues", n] = parts.as_slice() else {
                return Err(Error::Network);
            };
            if ![owner, repo]
                .into_iter()
                .all(|s| crate::workspace::is_github_component(s))
            {
                return Err(Error::Network);
            }
            let number = n.parse::<u64>().map_err(|_| Error::Network)?;
            let url = Url::parse(&parent).map_err(|_| Error::Network)?;
            let data = self.issue(&key.host, &url, &mut retried).await?;
            Some(ParentSpec {
                number,
                title: data.title,
                counts: data.sub_issues_summary.map_or_default(Into::into),
            })
        } else {
            None
        };
        Ok(TicketData {
            title: issue.title,
            state: issue.state,
            spec,
            counts: issue
                .sub_issues_summary
                .filter(|s| s.total > 0)
                .map(Into::into),
        })
    }

    async fn issue(&mut self, host: &str, url: &Url, retried: &mut bool) -> Result<Issue, Error> {
        loop {
            if !self.tokens.contains_key(host) {
                self.tokens.insert(
                    host.to_owned(),
                    self.config.token(host, &self.shutdown).await?,
                );
            }
            let header = self.tokens.get(host).ok_or(Error::GhNotSignedIn)?;
            let result = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return Err(Error::Network),
                result = self.request(url, header) => result,
            };
            if !matches!(result, Err(Error::CredentialRejected)) {
                return result;
            }
            self.tokens.remove(host);
            if *retried {
                return result;
            }
            *retried = true;
        }
    }

    async fn request(&self, url: &Url, credential: &HeaderValue) -> Result<Issue, Error> {
        let mut response = self
            .client
            .get(url.clone())
            .header(AUTHORIZATION, credential.clone())
            .send()
            .await
            .map_err(|_| Error::Network)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err(Error::CredentialRejected),
            StatusCode::NOT_FOUND => return Err(Error::NotFound),
            StatusCode::TOO_MANY_REQUESTS => return Err(Error::RateLimited),
            StatusCode::FORBIDDEN
                if response.headers().contains_key("retry-after")
                    || response
                        .headers()
                        .get("x-ratelimit-remaining")
                        .is_some_and(|v| v == "0") =>
            {
                return Err(Error::RateLimited);
            }
            _ => return Err(Error::Network),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
            if body.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(Error::Network);
            }
            body.extend_from_slice(&chunk);
        }
        let issue: Issue = serde_json::from_slice(&body).map_err(|_| Error::Network)?;
        // An Enterprise endpoint can echo the Authorization value in a successful
        // response too. Check decoded fields before using them in progress or URLs.
        let token = credential
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(Error::GhNotSignedIn)?;
        if issue.title.contains(token)
            || issue
                .parent_issue_url
                .as_ref()
                .is_some_and(|p| p.contains(token))
        {
            return Err(Error::Network);
        }
        Ok(issue)
    }
}

impl ReaderConfig {
    async fn token(&self, host: &str, shutdown: &CancellationToken) -> Result<HeaderValue, Error> {
        let mut command = Command::new("gh");
        if let Some(bin) = &self.bin {
            command.env("PATH", bin);
        }
        let mut child = command
            .args(["auth", "token", "--hostname", host])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Error::GhMissing
                } else {
                    Error::Network
                }
            })?;
        let read = tokio::time::timeout(TIMEOUT, async {
            let mut bytes = Vec::new();
            child
                .stdout
                .take()
                .ok_or(Error::Network)?
                .take(8193)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| Error::Network)?;
            if bytes.len() > 8192 || !child.wait().await.map_err(|_| Error::Network)?.success() {
                return Err(Error::GhNotSignedIn);
            }
            let token = bytes.trim_ascii();
            if token.is_empty() || !token.iter().all(u8::is_ascii_graphic) {
                return Err(Error::GhNotSignedIn);
            }
            let mut header = b"Bearer ".to_vec();
            header.extend_from_slice(token);
            let mut value = HeaderValue::from_bytes(&header).map_err(|_| Error::GhNotSignedIn)?;
            value.set_sensitive(true);
            Ok(value)
        });
        let result = tokio::select! {
            biased;
            () = shutdown.cancelled() => Err(Error::Network),
            result = read => result.unwrap_or(Err(Error::Network)),
        };
        if result.is_err() {
            drop(child.kill().await);
        }
        result
    }
}
