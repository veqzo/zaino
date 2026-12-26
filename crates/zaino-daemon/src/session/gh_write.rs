//! Detects completed, successful `gh` writes from ACP tool-call updates.

use std::collections::{HashMap, VecDeque};

use serde_json::Value;
use zaino_protocol::BindingSource;

/// A successful write to an issue or its sub-issue endpoint.
///
/// Every returned write is a refresh trigger for the addressed Ticket, including
/// writes whose `source` is `None` because they do not count as a binding change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GhWrite {
    /// Repository in `owner/name` form, when the command or API path names one.
    pub(crate) repo: Option<String>,
    /// Issue number addressed by the write.
    pub(crate) number: u64,
    /// Binding source when this write is a counted write, or `None` when it only triggers a refresh.
    pub(crate) source: Option<BindingSource>,
}

const MAX_PENDING: usize = 256;

/// Tracks execute-kind tool calls until they complete.
#[derive(Default)]
pub(crate) struct Tracker {
    calls: VecDeque<(String, PendingCall)>,
}

#[derive(Default)]
struct PendingCall {
    command: Option<String>,
    kind: Option<String>,
}

impl Tracker {
    /// Observes one ACP tool-call update and returns any successful issue writes it completes.
    ///
    /// Each returned write reports a refresh trigger for its Ticket. A counted write
    /// also carries the binding source it supplies.
    pub(crate) fn observe(&mut self, update: &Value, workspace_repo: Option<&str>) -> Vec<GhWrite> {
        let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
            return Vec::new();
        };
        let index = self.calls.iter().position(|(key, _)| key == id);
        let status = update.get("status").and_then(Value::as_str);
        let mut completed = PendingCall::default();
        let pending = match status {
            Some("failed" | "cancelled") => {
                if let Some(i) = index {
                    self.calls.remove(i);
                }
                return Vec::new();
            }
            Some("completed") => {
                if let Some((_, call)) = index.and_then(|i| self.calls.remove(i)) {
                    completed = call;
                }
                &mut completed
            }
            _ => {
                let i = index.unwrap_or_else(|| {
                    if self.calls.len() == MAX_PENDING {
                        self.calls.pop_front();
                    }
                    self.calls
                        .push_back((id.to_owned(), PendingCall::default()));
                    self.calls.len() - 1
                });
                &mut self.calls[i].1
            }
        };
        if let Some(kind) = update.get("kind").and_then(Value::as_str) {
            pending.kind = Some(kind.to_ascii_lowercase());
        }
        if let Some(command) = command_from_update(update) {
            pending.command = Some(command.to_owned());
        }
        if completed.kind.as_deref() == Some("execute")
            && let Some(command) = completed.command
        {
            return parse_command(&command, workspace_repo);
        }
        Vec::new()
    }
}

fn command_from_update(update: &Value) -> Option<&str> {
    let raw = update.get("rawInput")?;
    raw.get("command")
        .and_then(Value::as_str)
        .or_else(|| raw.as_str())
}

fn parse_command(command: &str, workspace_repo: Option<&str>) -> Vec<GhWrite> {
    shell_commands(command)
        .iter()
        .filter_map(|tokens| gh_args(tokens))
        .flat_map(|args| parse_gh(args, workspace_repo))
        .collect()
}

fn shell_commands(command: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut has_token = false;
    let mut quote = None;
    let mut chars = command.chars().peekable();

    let flush_token = |tokens: &mut Vec<String>, token: &mut String, has_token: &mut bool| {
        if *has_token {
            tokens.push(std::mem::take(token));
            *has_token = false;
        }
    };
    let flush_command = |commands: &mut Vec<Vec<String>>, tokens: &mut Vec<String>| {
        if !tokens.is_empty() {
            commands.push(std::mem::take(tokens));
        }
    };

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            match (q, c) {
                ('\'', '\'') | ('"', '"') => quote = None,
                ('"', '\\') => match chars.next() {
                    Some(next @ ('"' | '\\' | '$' | '`')) => token.push(next),
                    Some('\n') | None => {}
                    Some(other) => {
                        token.push('\\');
                        token.push(other);
                    }
                },
                _ => token.push(c),
            }
            continue;
        }
        match c {
            ' ' | '\t' | '\r' => flush_token(&mut tokens, &mut token, &mut has_token),
            '\n' | ';' | '(' | ')' => {
                flush_token(&mut tokens, &mut token, &mut has_token);
                flush_command(&mut commands, &mut tokens);
            }
            '&' | '|' => {
                flush_token(&mut tokens, &mut token, &mut has_token);
                flush_command(&mut commands, &mut tokens);
                if chars.peek() == Some(&c) {
                    chars.next();
                }
            }
            '\'' | '"' => {
                quote = Some(c);
                has_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next()
                    && next != '\n'
                {
                    token.push(next);
                    has_token = true;
                }
            }
            other => {
                token.push(other);
                has_token = true;
            }
        }
    }
    flush_token(&mut tokens, &mut token, &mut has_token);
    flush_command(&mut commands, &mut tokens);
    commands
}

fn gh_args(tokens: &[String]) -> Option<&[String]> {
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if is_env_assignment(token) {
            index += 1;
            continue;
        }
        if token == "env" {
            index += 1;
            while index < tokens.len()
                && (is_env_assignment(&tokens[index]) || tokens[index] == "-i")
            {
                index += 1;
            }
            continue;
        }
        let name = token.rsplit(['/', '\\']).next().unwrap_or(token);
        if name == "gh" || name == "gh.exe" {
            return Some(&tokens[index + 1..]);
        }
        return None;
    }
    None
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_gh(args: &[String], workspace_repo: Option<&str>) -> Vec<GhWrite> {
    let mut index = 0;
    let mut global_repo = None;
    let mut command = None;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some((value, consumed)) = repo_flag(arg, args.get(index + 1).map(String::as_str)) {
            global_repo = value;
            index += consumed;
        } else if arg == "--hostname" {
            index += 2;
        } else if arg.starts_with('-') {
            index += 1;
        } else {
            command = Some(arg);
            index += 1;
            break;
        }
    }
    let Some(command) = command else {
        return Vec::new();
    };
    match command {
        "api" => parse_api(&args[index..], workspace_repo)
            .into_iter()
            .collect(),
        "issue" => parse_issue(&args[index..], global_repo, workspace_repo),
        _ => Vec::new(),
    }
}

fn parse_issue(
    args: &[String],
    explicit_repo: Option<String>,
    workspace_repo: Option<&str>,
) -> Vec<GhWrite> {
    let mut index = 0;
    let mut repo = explicit_repo;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some((value, consumed)) = repo_flag(arg, args.get(index + 1).map(String::as_str)) {
            repo = value;
            index += consumed;
            continue;
        }
        if arg == "--hostname" {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        break;
    }
    let Some(subcommand) = args.get(index).map(String::as_str) else {
        return Vec::new();
    };
    index += 1;
    if !is_issue_write(subcommand) {
        return Vec::new();
    }

    let mut target = None;
    let mut add_assignee = false;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some((value, consumed)) = repo_flag(arg, args.get(index + 1).map(String::as_str)) {
            repo = value;
            index += consumed;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--add-assignee=") {
            if !value.trim().is_empty() {
                add_assignee = true;
            }
            index += 1;
            continue;
        }
        if arg == "--add-assignee" {
            let value = args.get(index + 1).map(String::as_str);
            if value.is_some_and(|value| !value.trim().is_empty()) {
                add_assignee = true;
            }
            index += if value.is_some() { 2 } else { 1 };
            continue;
        }
        if option_takes_value(arg) {
            index += if arg.contains('=') { 1 } else { 2 };
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        if target.is_none() {
            target = Some(arg);
        }
        index += 1;
    }

    let Some(target) = target else {
        return Vec::new();
    };
    let Some((target_repo, number)) = super::progress::issue_target(target) else {
        return Vec::new();
    };
    let repo = repo
        .or_else(|| target_repo.map(str::to_owned))
        .or_else(|| workspace_repo.map(str::to_owned));
    let source = match subcommand {
        "comment" => Some(BindingSource::GhComment),
        "close" => Some(BindingSource::GhClose),
        "edit" if add_assignee => Some(BindingSource::GhClaim),
        _ => None,
    };
    vec![GhWrite {
        repo,
        number,
        source,
    }]
}

fn is_issue_write(subcommand: &str) -> bool {
    matches!(
        subcommand,
        "comment"
            | "close"
            | "edit"
            | "reopen"
            | "delete"
            | "transfer"
            | "pin"
            | "unpin"
            | "lock"
            | "unlock"
            | "develop"
    )
}

fn option_takes_value(arg: &str) -> bool {
    matches!(
        arg,
        "--body"
            | "--body-file"
            | "--title"
            | "--comment"
            | "--reason"
            | "--remove-assignee"
            | "--add-label"
            | "--remove-label"
            | "--assignee"
            | "--label"
            | "--milestone"
            | "--add-project"
            | "--remove-project"
            | "--add-sub-issue"
            | "--remove-sub-issue"
            | "--add-parent"
            | "--remove-parent"
            | "--hostname"
            | "-b"
            | "-F"
            | "-t"
            | "-c"
            | "-r"
            | "-a"
            | "-l"
            | "-m"
            | "-p"
    )
}

fn parse_api(args: &[String], workspace_repo: Option<&str>) -> Option<GhWrite> {
    let mut endpoint = None;
    let mut method = None;
    let mut fields = HashMap::new();
    let mut has_body = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some(value) = arg.strip_prefix("--method=") {
            method = Some(value.to_ascii_uppercase());
            index += 1;
        } else if arg == "--method" {
            method = args.get(index + 1).map(|value| value.to_ascii_uppercase());
            index += 2;
        } else if arg == "-X" {
            method = args.get(index + 1).map(|value| value.to_ascii_uppercase());
            index += 2;
        } else if let Some(value) = arg.strip_prefix("-X").filter(|value| !value.is_empty()) {
            method = Some(value.to_ascii_uppercase());
            index += 1;
        } else if arg == "-f" || arg == "-F" || arg == "--field" || arg == "--raw-field" {
            if let Some(value) = args.get(index + 1) {
                insert_field(&mut fields, value);
                has_body = true;
            }
            index += 2;
        } else if let Some(value) = arg
            .strip_prefix("--field=")
            .or_else(|| arg.strip_prefix("--raw-field="))
        {
            insert_field(&mut fields, value);
            has_body = true;
            index += 1;
        } else if let Some(value) = arg
            .strip_prefix("-f")
            .or_else(|| arg.strip_prefix("-F"))
            .filter(|value| !value.is_empty())
        {
            insert_field(&mut fields, value);
            has_body = true;
            index += 1;
        } else if arg == "--input" {
            has_body = true;
            index += 2;
        } else if arg.starts_with("--input=") {
            has_body = true;
            index += 1;
        } else if matches!(
            arg,
            "-H" | "--header"
                | "-q"
                | "--jq"
                | "-t"
                | "--template"
                | "--hostname"
                | "--cache"
                | "-p"
                | "--preview"
        ) {
            index += 2;
        } else if arg.starts_with('-') {
            index += 1;
        } else {
            if endpoint.is_none() {
                endpoint = Some(arg);
            }
            index += 1;
        }
    }
    classify_api_write(
        endpoint,
        workspace_repo,
        &method.unwrap_or_else(|| {
            if has_body {
                "POST".to_owned()
            } else {
                "GET".to_owned()
            }
        }),
        &fields,
    )
}

fn classify_api_write(
    endpoint: Option<&str>,
    workspace_repo: Option<&str>,
    method: &str,
    fields: &HashMap<String, String>,
) -> Option<GhWrite> {
    if !matches!(method, "POST" | "PATCH" | "PUT" | "DELETE") {
        return None;
    }
    let (repo, number, rest) = parse_api_endpoint(endpoint?, workspace_repo)?;
    let source = if rest.is_empty() {
        match method {
            "PATCH" | "PUT" if state_closed(fields) => Some(BindingSource::GhClose),
            "PATCH" | "PUT" if adds_assignee(fields) => Some(BindingSource::GhClaim),
            _ => None,
        }
    } else if rest.len() == 1 && rest[0] == "comments" {
        (method == "POST").then_some(BindingSource::GhComment)
    } else if rest.len() == 1 && rest[0] == "assignees" {
        (method == "POST").then_some(BindingSource::GhClaim)
    } else {
        None
    };
    Some(GhWrite {
        repo: Some(repo),
        number,
        source,
    })
}

fn insert_field(fields: &mut HashMap<String, String>, field: &str) {
    let (key, value) = field.split_once('=').unwrap_or((field, ""));
    fields.insert(key.trim().to_owned(), value.to_owned());
}

fn state_closed(fields: &HashMap<String, String>) -> bool {
    fields
        .iter()
        .any(|(key, value)| key == "state" && value.eq_ignore_ascii_case("closed"))
}

fn adds_assignee(fields: &HashMap<String, String>) -> bool {
    fields.iter().any(|(key, value)| {
        let value = value.trim();
        (key == "assignees" || key == "assignees[]")
            && !value.is_empty()
            && value != "[]"
            && !value.eq_ignore_ascii_case("null")
    })
}

fn parse_api_endpoint(
    endpoint: &str,
    workspace_repo: Option<&str>,
) -> Option<(String, u64, Vec<String>)> {
    let endpoint = endpoint.trim();
    let endpoint = if let Some((_, rest)) = endpoint.split_once("://") {
        rest.split_once('/').map_or("", |(_, path)| path)
    } else {
        endpoint
    };
    let path = endpoint.split(['?', '#']).next().unwrap_or(endpoint);
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let repos = segments.iter().position(|segment| *segment == "repos")?;
    let owner = *segments.get(repos + 1)?;
    let name = *segments.get(repos + 2)?;
    if segments.get(repos + 3).copied() != Some("issues") {
        return None;
    }
    let number = segments.get(repos + 4)?;
    let (_, number) = super::progress::issue_target(number)?;
    let repo = if owner == "{owner}" && name == "{repo}" {
        workspace_repo?.to_owned()
    } else {
        format!("{owner}/{name}")
    };
    if !valid_repo(&repo) {
        return None;
    }
    let rest = segments[repos + 5..]
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect();
    Some((repo, number, rest))
}

fn valid_repo(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        crate::workspace::is_github_component(owner) && crate::workspace::is_github_component(name)
    })
}

fn repo_flag(arg: &str, next: Option<&str>) -> Option<(Option<String>, usize)> {
    if let Some(value) = arg.strip_prefix("--repo=") {
        return Some((repository(value), 1));
    }
    if let Some(value) = arg.strip_prefix("-R=") {
        return Some((repository(value), 1));
    }
    if arg == "--repo" || arg == "-R" {
        return Some((
            next.and_then(repository),
            if next.is_some() { 2 } else { 1 },
        ));
    }
    None
}

fn repository(value: &str) -> Option<String> {
    let value = value.trim();
    let segments: Vec<&str> = value.split('/').collect();
    let (owner, name) = match segments.as_slice() {
        [owner, name] => (*owner, *name),
        [host, owner, name] if crate::workspace::is_github_host(&host.to_ascii_lowercase()) => {
            (*owner, *name)
        }
        _ => return None,
    };
    if crate::workspace::is_github_component(owner) && crate::workspace::is_github_component(name) {
        Some(format!("{owner}/{name}"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zaino_protocol::BindingSource::{GhClaim, GhClose, GhComment};

    fn one(command: &str, workspace_repo: Option<&str>) -> GhWrite {
        let mut writes = parse_command(command, workspace_repo);
        assert_eq!(writes.len(), 1, "{command}");
        writes.remove(0)
    }

    fn no_write(command: &str, workspace_repo: Option<&str>) {
        assert_eq!(
            parse_command(command, workspace_repo),
            Vec::new(),
            "{command}"
        );
    }

    fn bound(repo: &str, number: u64, source: Option<BindingSource>) -> GhWrite {
        GhWrite {
            repo: Some(repo.to_owned()),
            number,
            source,
        }
    }

    fn tool_call(id: &str, kind: &str, command: &str, status: &str) -> Value {
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "kind": kind,
            "status": status,
            "rawInput": {"command": command}
        })
    }

    fn tool_update(id: &str, status: &str) -> Value {
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": status
        })
    }

    #[test]
    fn counted_cli_forms_and_repository_selection() {
        assert_eq!(
            one("gh issue comment 42 --body hi", Some("acme/project")),
            bound("acme/project", 42, Some(GhComment))
        );
        assert_eq!(
            one("gh issue close 42 --comment done", Some("acme/project")),
            bound("acme/project", 42, Some(GhClose))
        );
        assert_eq!(
            one(
                "gh issue edit 42 --add-assignee octocat",
                Some("acme/project")
            ),
            bound("acme/project", 42, Some(GhClaim))
        );
        assert_eq!(
            one(
                "gh issue comment 42 --repo other/repo --body hi",
                Some("acme/project")
            ),
            bound("other/repo", 42, Some(GhComment))
        );
        assert_eq!(
            one("gh issue close --repo=other/repo 42", Some("acme/project")),
            bound("other/repo", 42, Some(GhClose))
        );
        assert_eq!(
            one(
                "gh --repo other/repo issue edit 42 --add-assignee @me",
                Some("acme/project")
            ),
            bound("other/repo", 42, Some(GhClaim))
        );
        assert_eq!(
            one(
                "cd /tmp && gh issue comment https://github.com/x/y/issues/9",
                Some("acme/project")
            ),
            bound("x/y", 9, Some(GhComment))
        );
        assert_eq!(
            one(
                "env FOO=bar gh issue comment \\\n  42 --body \"hi\"",
                Some("acme/project")
            ),
            bound("acme/project", 42, Some(GhComment))
        );
    }

    #[test]
    fn cli_reads_created_issues_and_other_edits_do_not_count() {
        no_write("gh issue create --title x --body y", Some("acme/project"));
        no_write("gh issue view 42 --json title", Some("acme/project"));
        no_write(
            "echo \"gh issue comment 42 --body hi\"",
            Some("acme/project"),
        );
        no_write("gh issue comment", Some("acme/project"));
        assert_eq!(
            one("gh issue edit 42 --add-label bug", Some("acme/project")),
            GhWrite {
                repo: Some("acme/project".to_owned()),
                number: 42,
                source: None
            }
        );
        assert_eq!(
            one(
                "gh issue edit 42 --remove-assignee octocat",
                Some("acme/project")
            ),
            GhWrite {
                repo: Some("acme/project".to_owned()),
                number: 42,
                source: None
            }
        );
        assert_eq!(
            one("gh issue reopen 42", Some("acme/project")),
            GhWrite {
                repo: Some("acme/project".to_owned()),
                number: 42,
                source: None
            }
        );
    }

    #[test]
    fn counted_gh_api_forms_and_implicit_post() {
        assert_eq!(
            one(
                "gh api -X POST repos/o/r/issues/42/comments -f body=hi",
                Some("acme/project")
            ),
            bound("o/r", 42, Some(GhComment))
        );
        assert_eq!(
            one(
                "gh api repos/o/r/issues/42/comments -f body=hi",
                Some("acme/project")
            ),
            bound("o/r", 42, Some(GhComment))
        );
        assert_eq!(
            one(
                "gh api --method PATCH repos/o/r/issues/42 -F state=closed",
                Some("acme/project")
            ),
            bound("o/r", 42, Some(GhClose))
        );
        assert_eq!(
            one(
                "gh api -X PATCH repos/o/r/issues/42 -f 'assignees[]=octocat'",
                Some("acme/project")
            ),
            bound("o/r", 42, Some(GhClaim))
        );
        assert_eq!(
            one(
                "gh api -X POST repos/o/r/issues/42/assignees -f 'assignees[]=octocat'",
                Some("acme/project")
            ),
            bound("o/r", 42, Some(GhClaim))
        );
        assert_eq!(
            one(
                "gh api --method=POST -f body=hi /repos/o/r/issues/42/comments?per_page=1",
                Some("acme/project")
            ),
            bound("o/r", 42, Some(GhComment))
        );
    }

    #[test]
    fn api_reads_and_writes_report_triggers_only_when_appropriate() {
        no_write("gh api -X GET repos/o/r/issues/42", Some("acme/project"));
        no_write("gh api repos/o/r/issues/42/comments", Some("acme/project"));
        no_write(
            "gh api -X POST repos/o/r/issues -f title=x",
            Some("acme/project"),
        );
        let sub_issue = GhWrite {
            repo: Some("o/r".to_owned()),
            number: 42,
            source: None,
        };
        assert_eq!(
            one(
                "gh api -X POST repos/o/r/issues/42/sub_issues -F sub_issue_id=9",
                Some("acme/project")
            ),
            sub_issue
        );
        assert_eq!(
            one(
                "gh api -X DELETE repos/o/r/issues/42/sub_issue -f sub_issue_id=9",
                Some("acme/project")
            ),
            sub_issue
        );
        assert_eq!(
            one(
                "gh api -X POST repos/o/r/issues/42/labels -f 'labels[]=bug'",
                Some("acme/project")
            ),
            sub_issue
        );
        assert_eq!(
            one(
                "gh api -X PATCH repos/o/r/issues/42 -f title=new",
                Some("acme/project")
            ),
            sub_issue
        );
    }

    #[test]
    fn tracker_evicts_oldest_pending_call() {
        let mut tracker = Tracker::default();
        for i in 0..=MAX_PENDING {
            tracker.observe(
                &tool_call(&i.to_string(), "execute", "gh issue close 1", "in_progress"),
                None,
            );
        }
        assert_eq!(tracker.calls.len(), MAX_PENDING);
        assert_eq!(tracker.calls.front().map(|(id, _)| id.as_str()), Some("1"));
    }

    #[test]
    fn tracker_uses_completed_execute_calls_only() {
        let mut tracker = Tracker::default();
        assert_eq!(
            tracker.observe(
                &tool_call(
                    "c1",
                    "execute",
                    "gh issue comment 42 --body hi",
                    "in_progress"
                ),
                Some("acme/project")
            ),
            Vec::new()
        );
        assert_eq!(
            tracker.observe(&tool_update("c1", "completed"), Some("acme/project")),
            vec![bound("acme/project", 42, Some(GhComment))]
        );
        assert_eq!(
            tracker.observe(
                &tool_call("c2", "execute", "gh issue close 43", "in_progress"),
                Some("acme/project")
            ),
            Vec::new()
        );
        assert_eq!(
            tracker.observe(&tool_update("c2", "failed"), Some("acme/project")),
            Vec::new()
        );
        assert_eq!(
            tracker.observe(
                &tool_call("c3", "read", "gh issue close 44", "in_progress"),
                Some("acme/project")
            ),
            Vec::new()
        );
        assert_eq!(
            tracker.observe(&tool_update("c3", "completed"), Some("acme/project")),
            Vec::new()
        );
        let mut combined = tool_call(
            "c4",
            "execute",
            "gh issue edit 45 --add-assignee @me",
            "completed",
        );
        combined["_meta"] = json!({"parentToolUseId": "agent-1"});
        assert_eq!(
            tracker.observe(&combined, Some("acme/project")),
            vec![bound("acme/project", 45, Some(GhClaim))]
        );
        assert_eq!(
            tracker.observe(&tool_update("unknown", "completed"), Some("acme/project")),
            Vec::new()
        );
    }
}
