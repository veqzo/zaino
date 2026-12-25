//! Read-only GitHub REST client. Credentials are scoped to one API host.
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, process::Stdio, time::Duration};

use reqwest::{
    Client, StatusCode, Url,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::Deserialize;
use tokio::{io::AsyncReadExt as _, process::Command};
use zaino_protocol::{SpecCounts, TicketData, TicketError as Error, TicketState};

use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) host: String,
    pub(super) repo: String,
    pub(super) number: u64,
}

#[derive(Clone, Default)]
pub(crate) struct ReaderConfig {
    // Only the test startup path can set these.
    pub(crate) bin: Option<PathBuf>,
    pub(crate) api: Option<SocketAddr>,
    #[cfg(feature = "test-support")]
    pub(crate) merge_ms: Option<u64>,
    #[cfg(feature = "test-support")]
    pub(crate) timer_ms: Option<u64>,
}

pub(super) struct Reader {
    shutdown: CancellationToken,
    config: ReaderConfig,
    client: Client,
    tokens: HashMap<String, HeaderValue>,
    pub(super) limits: HashMap<String, Limits>,
}

#[derive(Default)]
pub(super) struct Limits {
    pub(super) retry_ms: u64,
    pub(super) budget_ms: u64,
}

pub(super) struct Resource {
    pub(super) data: TicketData,
    pub(super) parent: Option<Key>,
    pub(super) etag: Option<HeaderValue>,
}

#[derive(Default)]
pub(super) struct Conditional {
    pub(super) tag: Option<HeaderValue>,
    pub(super) poll_ms: u64,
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
            limits: HashMap::new(),
        })
    }

    pub(super) async fn refresh(
        &mut self,
        key: &Key,
        conditional: &mut Conditional,
    ) -> Result<Option<Resource>, Error> {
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
        let Some(issue) = self
            .issue(&key.host, &url, &mut retried, conditional)
            .await?
        else {
            return Ok(None);
        };
        let parent = if let Some(parent) = issue.parent_issue_url {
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
            let number = parent_number(n).ok_or(Error::Network)?;
            Some(Key {
                host: key.host.clone(),
                repo: format!("{owner}/{repo}").to_ascii_lowercase(),
                number,
            })
        } else {
            None
        };
        Ok(Some(Resource {
            parent,
            etag: conditional.tag.clone(),
            data: TicketData {
                title: zaino_protocol::progress_text(&issue.title),
                state: issue.state,
                spec: None,
                counts: issue
                    .sub_issues_summary
                    .filter(|s| s.total > 0)
                    .map(Into::into),
            },
        }))
    }

    async fn issue(
        &mut self,
        host: &str,
        url: &Url,
        retried: &mut bool,
        conditional: &mut Conditional,
    ) -> Result<Option<Issue>, Error> {
        loop {
            if !self.tokens.contains_key(host) {
                self.tokens.insert(
                    host.to_owned(),
                    self.config.token(host, &self.shutdown).await?,
                );
            }
            let header = self.tokens.get(host).ok_or(Error::GhNotSignedIn)?.clone();
            let stop = self.shutdown.clone();
            let result = tokio::select! {
                biased;
                () = stop.cancelled() => return Err(Error::Network),
                result = self.request(host,url, &header, conditional) => result,
            };
            if !matches!(result, Err(Error::CredentialRejected)) {
                return result;
            }
            self.tokens.remove(host);
            if *retried {
                return result;
            }
            if self
                .limits
                .get(host)
                .is_some_and(|l| l.retry_ms > super::now_epoch_ms())
            {
                return Err(Error::RateLimited);
            }
            *retried = true;
        }
    }

    async fn request(
        &mut self,
        host: &str,
        url: &Url,
        credential: &HeaderValue,
        conditional: &mut Conditional,
    ) -> Result<Option<Issue>, Error> {
        let mut request = self
            .client
            .get(url.clone())
            .header(AUTHORIZATION, credential.clone());
        if let Some(tag) = &conditional.tag {
            request = request.header(reqwest::header::IF_NONE_MATCH, tag);
        }
        let mut response = request.send().await.map_err(|_| Error::Network)?;
        let seconds = |name| {
            response
                .headers()
                .get(name)?
                .to_str()
                .ok()?
                .parse::<u64>()
                .ok()
        };
        let now = super::now_epoch_ms();
        let until = |seconds: u64| now.saturating_add(seconds.saturating_mul(1000));
        let limits = self.limits.entry(host.to_owned()).or_default();
        if let Some(value) = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
        {
            let retry_ms = value.parse::<u64>().ok().map(until).or_else(|| {
                let date = httpdate::parse_http_date(value).ok()?;
                u64::try_from(date.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis()).ok()
            });
            if let Some(deadline) = retry_ms {
                limits.retry_ms = limits.retry_ms.max(deadline);
            }
        }
        if let Some(delay) = seconds("x-poll-interval") {
            conditional.poll_ms = until(delay);
        }
        if let Some(remaining) = seconds("x-ratelimit-remaining") {
            if remaining >= 500 {
                limits.budget_ms = 0;
            } else if let Some(reset) = seconds("x-ratelimit-reset") {
                limits.budget_ms = reset.saturating_mul(1000);
            }
        }
        match response.status() {
            StatusCode::OK => {
                conditional.tag = response.headers().get(reqwest::header::ETAG).cloned();
                if let Some(tag) = &mut conditional.tag {
                    tag.set_sensitive(true);
                }
            }
            StatusCode::NOT_MODIFIED if conditional.tag.is_some() => return Ok(None),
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
        Ok(Some(issue))
    }
}

impl ReaderConfig {
    async fn token(&self, host: &str, shutdown: &CancellationToken) -> Result<HeaderValue, Error> {
        let mut command = Command::new("gh");
        if let Some(bin) = &self.bin {
            command.env("PATH", bin);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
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

fn parent_number(value: &str) -> Option<u64> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn parent_numbers_are_positive_ascii_decimals() {
        for value in ["", "0", "00", "+1", " 1", "1 ", "١", "-1"] {
            assert_eq!(super::parent_number(value), None);
        }
        assert_eq!(super::parent_number("42"), Some(42));
    }
}
