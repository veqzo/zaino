use crate::daemon_client::{DaemonClient, MockDaemonClient};
use zaino_protocol::{
    ConfigCategoryKind, ConfigListResult, DiffFile, DiffStatus, DiscoveredSkillDto,
    EffectiveComputeResult, EffectiveConfigRowDto, FileDiff, HarnessKind, ItemSourceDto,
    LineupAssignmentDto, LineupDto, LineupListResult, LoadTimingKind, PackageListItemDto,
    PackageSkillPatchDto, PackagesDiscoverResult, PackagesListResult, PermissionOptionDto,
    SessionCreateParams, SessionEventEnvelope, SessionEventKind, SessionSelection,
    SessionSelectionOption, SessionStateKind, StoreEntrySummary, TokenEstimateDto,
    UpstreamStatusDto, UsageGetResult, UsageSnapshot, UsageStatus, UsageWindowDto,
    WorkspaceAddParams,
};

pub(super) const FILE: &str = "crates/zaino-ui/src/tab_bar.rs";
pub(super) const FIRST_LINEUP: &str = "claude";

pub(super) async fn populate(client: &MockDaemonClient) -> anyhow::Result<(String, String)> {
    use HarnessKind::{Agy, Claude};
    use SessionStateKind::{Error, NeedsYou, Running, WaitingForReply};
    let mut active = None;
    let mut subagents = None;
    for (path, sessions) in [
        (
            "zaino",
            vec![
                ("Fix GPUI focus ring", Claude, NeedsYou),
                ("Trace SSH reconnect loop", Agy, Running),
            ],
        ),
        (
            "zaino-wt-login",
            vec![
                ("PKCE token refresh flow", Claude, Running),
                ("Audit session cookie flags", Agy, WaitingForReply),
            ],
        ),
        ("dotfiles", vec![("Sync Neovim LSP keymaps", Agy, Error)]),
    ] {
        let workspace = client
            .workspace_add(WorkspaceAddParams {
                path: format!("/demo/{path}"),
                confirmed_common_dir: None,
            })
            .await?
            .workspace;
        for (title, harness, state) in sessions {
            let session = client
                .session_create(SessionCreateParams {
                    workspace_id: workspace.id.clone(),
                    title: Some(title.into()),
                    harness: harness.as_str().into(),
                    role: Some("implementer".into()),
                    model: None,
                })
                .await?
                .session;
            client.set_session_state(&session.id, state);
            if path == "zaino-wt-login" && subagents.is_none() {
                subagents = Some(session.id.clone());
            }
            active.get_or_insert(session.id);
        }
    }
    let id = active.ok_or_else(|| anyhow::anyhow!("missing demo Session"))?;
    let subagents = subagents.ok_or_else(|| anyhow::anyhow!("missing sub-agent Session"))?;
    for (seq, timestamp_ms, event) in [
        (
            1,
            0,
            SessionEventKind::PromptSubmitted {
                text: PROMPT.into(),
            },
        ),
        (
            2,
            100,
            SessionEventKind::AgentMessageChunk { text: REPLY.into() },
        ),
        (
            3,
            200,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "plan_update",
                    "plan": {"type": "items", "planId": "plan", "entries": [
                        {"content": "Inspect close_tab and focus wiring", "status": "completed"},
                        {"content": "Restore focus to the adjacent tab", "status": "completed"},
                        {"content": "Add a GPUI test", "status": "in_progress"},
                        {"content": "Run UI tests and verify", "status": "pending"}
                    ]},
                }),
            },
        ),
        (
            4,
            300,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "rg",
                    "title": "rg 'fn close_tab' crates/zaino-ui/src",
                    "kind": "execute", "status": "in_progress",
                    "rawInput": {"command": "rg 'fn close_tab' crates/zaino-ui/src"},
                }),
            },
        ),
        (
            5,
            342,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": "rg",
                    "status": "completed",
                    "content": [
                        {"type": "content", "content": {
                            "type": "text",
                            "text": "tab_bar.rs:142: pub fn close_tab(&mut self, ix: usize)",
                        }},
                    ],
                }),
            },
        ),
        (
            6,
            350,
            SessionEventKind::PermissionRequested {
                request_id: "test".into(),
                tool_call_id: None,
                title: "cargo test -p zaino-ui tab_bar_test".into(),
                policy_files: vec!["standard-dev.toml".into()],
                options: [("allow_once", "Allow once"), ("reject_once", "Deny")]
                    .map(|(kind, name)| PermissionOptionDto {
                        option_id: kind.into(),
                        kind: kind.into(),
                        name: name.into(),
                    })
                    .into(),
            },
        ),
    ] {
        client.record_session_event(SessionEventEnvelope {
            session_id: id.clone(),
            seq,
            timestamp_ms,
            event,
        });
    }
    client.record_session_event(SessionEventEnvelope {
        session_id: id.clone(),
        seq: 7,
        timestamp_ms: 0,
        event: model_mode_event(),
    });
    for (seq, event) in (1..).zip([
        SessionEventKind::PromptSubmitted {
            text: "Prevent duplicate OAuth refreshes when the token expires.".into(),
        },
        SessionEventKind::AgentMessageChunk {
            text: "I added a single-flight mutex and started sub-agents to check the callers."
                .into(),
        },
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "sub-1",
                "title": "Trace AuthClient callers", "kind": "other",
                "_meta": {"subagent": true}, "status": "in_progress",
                "rawInput": {"command": "4 crates · 7 call sites"},
            }),
        },
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "sub-2",
                "title": "Check zaino-sync retries", "kind": "other",
                "_meta": {"subagent": true}, "status": "pending",
                "rawInput": {"command": "retry.rs"},
            }),
        },
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "sub-3",
                "title": "Review refresh mutex", "kind": "other",
                "_meta": {"subagent": true}, "status": "completed",
                "rawInput": {"command": "pkce.rs"},
            }),
        },
    ]) {
        client.record_session_event(SessionEventEnvelope {
            session_id: subagents.clone(),
            seq,
            timestamp_ms: 0,
            event,
        });
    }
    client.record_session_event(SessionEventEnvelope {
        session_id: subagents.clone(),
        seq: 5,
        timestamp_ms: 0,
        event: model_mode_event(),
    });
    client.set_diff(FileDiff {
        file: DiffFile {
            path: FILE.into(),
            old_path: None,
            status: DiffStatus::Modified,
            added: Some(4),
            removed: Some(1),
            revision: None,
            unavailable: None,
        },
        patch: PATCH.into(),
        sizes: None,
    });
    let mut settings = client
        .settings()
        .ok_or_else(|| anyhow::anyhow!("missing mock settings"))?;
    settings.recent_directories = vec!["/demo/zaino".into()];
    client.set_settings(settings);
    config(client, &id);
    lineups(client);
    Ok((id, subagents))
}

fn config(client: &MockDaemonClient, session: &str) {
    let mut entries = Vec::new();
    let mut rows = Vec::new();
    for (name, category, tokens) in [
        ("auth-oauth-pkce", ConfigCategoryKind::Skills, 340),
        ("rust-gpui-notes", ConfigCategoryKind::Rules, 720),
        ("CLAUDE", ConfigCategoryKind::Rules, 480),
    ] {
        let skill = category == ConfigCategoryKind::Skills;
        let path = if skill {
            format!("skills/{name}/SKILL.md")
        } else {
            format!("rules/{name}.md")
        };
        client.set_file_content(
            &path,
            if skill {
                SKILL
            } else {
                "# Project rules\nKeep focus on the active tab."
            },
        );
        entries.push(StoreEntrySummary {
            path: path.clone(),
            category,
            name: name.into(),
            approx_tokens: Some(tokens),
            drifted: skill,
            native_path: Some(format!("/demo/.claude/{path}")),
            one_to_one: true,
            adopt_into_source: false,
        });
        rows.push(EffectiveConfigRowDto {
            name: name.into(),
            path: path.clone(),
            category,
            timing: if skill {
                LoadTimingKind::OnDemand
            } else {
                LoadTimingKind::AtStart
            },
            source: ItemSourceDto::Zaino {
                store_path: path,
                drifted: skill,
                overridden_by_project: false,
            },
            tokens: TokenEstimateDto::Exact { tokens },
        });
    }
    for (name, content, tokens) in [
        ("rust-gpui-views", RUST_GPUI_VIEWS_SKILL, 740),
        ("cargo-nextest", CARGO_NEXTEST_SKILL, 410),
    ] {
        let path = format!("skills/{name}/SKILL.md");
        client.set_file_content(&path, content);
        entries.push(StoreEntrySummary {
            path,
            category: ConfigCategoryKind::Skills,
            name: name.into(),
            approx_tokens: Some(tokens),
            drifted: false,
            native_path: None,
            one_to_one: true,
            adopt_into_source: false,
        });
    }
    client.set_config_entries(ConfigListResult { entries });
    client.record_session_config(
        session.into(),
        zaino_protocol::SessionEffectiveConfig {
            rows: rows.clone(),
            total_at_start_tokens: 1200,
        },
    );
    if let Some(row) = rows
        .iter_mut()
        .find(|row| row.path == "rules/rust-gpui-notes.md")
        && let ItemSourceDto::Zaino {
            overridden_by_project,
            ..
        } = &mut row.source
    {
        *overridden_by_project = true;
    }
    rows.push(EffectiveConfigRowDto {
        name: "claude-root".into(),
        path: "/home/user/.claude/CLAUDE.md".into(),
        category: ConfigCategoryKind::Rules,
        timing: LoadTimingKind::AtStart,
        source: ItemSourceDto::Leak {
            reason: "~/.claude is a parent directory.".into(),
            hint: "Move the file into the project.".into(),
        },
        tokens: TokenEstimateDto::Exact { tokens: 0 },
    });
    client.set_effective_result(EffectiveComputeResult {
        dir: "/demo/zaino".into(),
        harness: HarnessKind::Claude,
        machine: "local".into(),
        role_id: None,
        role_name: None,
        harness_installed: true,
        directory_issue: None,
        rows,
        total_at_start_tokens: 1200,
        warnings: vec![],
    });
    client.set_packages(PackagesListResult {
        packages: vec![PackageListItemDto {
            name: "developer-tools".into(),
            repo: "https://github.com/acme/developer-tools.git".into(),
            git_ref: None,
            commit: "1234567890".repeat(4),
            license: Some("MIT".into()),
            skills: vec!["auth-oauth-pkce".into()],
            patches: vec![PackageSkillPatchDto {
                skill: "auth-oauth-pkce".into(),
                added: 2,
                removed: 1,
                patch_path: Some("packages/developer-tools/patches/auth-oauth-pkce.patch".into()),
            }],
            upstream: UpstreamStatusDto::UpToDate,
        }],
    });
    client.set_discover_result(Ok(PackagesDiscoverResult {
        repo: "https://github.com/acme/plugins.git".into(),
        commit: "abcdef1234567890abcdef1234567890abcdef12".into(),
        skills: vec![
            DiscoveredSkillDto {
                name: "code-review".into(),
                rel_path: "skills/code-review".into(),
                license: Some("MIT".into()),
            },
            DiscoveredSkillDto {
                name: "release-notes".into(),
                rel_path: "skills/release-notes".into(),
                license: Some("Apache-2.0".into()),
            },
        ],
    }));
}

fn lineups(client: &MockDaemonClient) {
    let lineups = [
        (
            "claude",
            "Claude orchestrates",
            "Claude plans and implements, agy explores and reviews.",
            &["planner", "implementer", "explorer", "reviewer"][..],
        ),
        (
            "agy",
            "agy only",
            "Every Role runs on agy while Claude is near its limit.",
            &["planner", "implementer", "explorer", "reviewer"][..],
        ),
        (
            "extended",
            "Extended roles",
            "Six Roles show how the card grows with a longer Lineup.",
            &[
                "planner",
                "implementer",
                "explorer",
                "reviewer",
                "tester",
                "writer",
            ][..],
        ),
    ]
    .map(|(id, name, description, roles)| LineupDto {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        thresholds: std::collections::BTreeMap::new(),
        fallback: (id == "claude").then(|| "agy".into()),
        roles: roles
            .iter()
            .map(|role| {
                let claude_role = (id == "claude" && matches!(*role, "planner" | "implementer"))
                    || (id == "extended" && matches!(*role, "planner" | "reviewer"));
                let harness = if claude_role {
                    HarnessKind::Claude
                } else {
                    HarnessKind::Agy
                };
                let model = if *role == "planner" && id != "agy" {
                    "Opus 4.1"
                } else if (*role == "implementer" && id == "claude")
                    || (*role == "reviewer" && id == "extended")
                {
                    "Sonnet 4.5"
                } else if *role == "reviewer" || (id == "agy" && *role == "planner") {
                    "agy-pro-2"
                } else {
                    "agy-fast-2"
                };
                (
                    (*role).into(),
                    LineupAssignmentDto {
                        harness: harness.as_str().into(),
                        model: Some(model.into()),
                    },
                )
            })
            .collect(),
    })
    .into();
    client.set_lineups(
        LineupListResult {
            machine: Some("local".into()),
            active_id: Some("claude".into()),
            lineups,
        },
        None,
    );
    client.set_usage(UsageGetResult {
        harnesses: [
            (
                HarnessKind::Claude.as_str().into(),
                UsageSnapshot {
                    status: UsageStatus::Available,
                    default_thresholds: [("5h".into(), 80)].into(),
                    account: Some("personal-pro".into()),
                    windows: [
                        ("5h", "5-hour", 18_000, 86.),
                        ("7d", "Weekly", 604_800, 41.),
                    ]
                    .map(|(id, label, seconds, used)| UsageWindowDto {
                        id: id.into(),
                        label: label.into(),
                        duration_seconds: Some(seconds),
                        used_percent: Some(used),
                        resets_at_epoch_seconds: None,
                    })
                    .into(),
                    ..Default::default()
                },
            ),
            (
                HarnessKind::Agy.as_str().into(),
                UsageSnapshot {
                    account: Some("team-key".into()),
                    ..Default::default()
                },
            ),
        ]
        .into(),
    });
}

fn model_mode_event() -> SessionEventKind {
    let selection = |current: &str, options: &[&str]| SessionSelection {
        current_id: current.into(),
        available: options
            .iter()
            .map(|name| SessionSelectionOption {
                id: (*name).into(),
                name: (*name).into(),
                description: None,
            })
            .collect(),
    };
    SessionEventKind::ModelModeChanged {
        model: Some(selection(
            "Sonnet 4.5",
            &["Opus 4.1", "Sonnet 4.5", "Codex 5.2", "agy-pro-2"],
        )),
        mode: Some(selection("Default", &["Default", "Plan", "Accept edits"])),
    }
}

const PROMPT: &str =
    "Closing the active tab with Ctrl+W drops focus to the root window. Fix it and add a test.";

const REPLY: &str = "Found it. close_tab changes active_ix without moving focus. I patched it and added a regression test.";

const PATCH: &str = "@@ -138,4 +138,7 @@ impl TabBar
     pub fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
+        let was_active = ix == self.active_ix;
         self.tabs.remove(ix);
-        self.active_ix = ix.saturating_sub(1);
+        if was_active {
+            self.focus_tab(ix.saturating_sub(1), window, cx);
+        }
     }
";

const SKILL: &str = "---
name: auth-oauth-pkce
description: Use when changing OAuth, token refresh or the local callback server.
allowed-tools: Read, Grep, Edit
globs: crates/zaino-auth/**
version: 3
---
# OAuth with PKCE

Rules for every change to the sign-in flow. Background: [RFC 7636](https://www.rfc-editor.org/rfc/rfc7636).

## Always

- Generate a 64-byte `code_verifier` with the `S256` method
- Store refresh tokens in the OS keychain only
- Guard refresh with a single-flight lock

## Never

- Log authorization codes or tokens

```rust
let verifier = PkceVerifier::random(64);
let challenge = verifier.s256_challenge();
```";

const RUST_GPUI_VIEWS_SKILL: &str = "---
name: rust-gpui-views
description: Use when writing or reviewing GPUI views.
allowed-tools: Read, Edit
model: sonnet
---
# GPUI views

How views are written in this repo. See the [GPUI examples](https://github.com/zed-industries/zed/tree/main/crates/gpui/examples).

## Layout

1. Prefer flat surfaces with `1px` borders
2. Keep transitions short

## State

Never call `cx.new()` inside `render()`.

```rust
if self.drawer.active() {
    window.request_animation_frame();
}
```

### Checks

- `cargo clippy -- -D warnings`";

const CARGO_NEXTEST_SKILL: &str = "# Running tests

Use `cargo nextest` instead of `cargo test`. Docs: [nexte.st](https://nexte.st).

## Commands

```sh
cargo nextest run -p zaino-ui
cargo nextest run --no-capture tab_bar
```

## Notes

- Doc tests still need `cargo test --doc`
- Flaky tests go into the `ci` profile with retries";

#[gpui::test]
async fn demo_usage_in_sidebar_and_lineups(app: &mut gpui::TestAppContext) {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime"),
    );
    let client = Arc::new(MockDaemonClient::new());
    populate(&client).await.expect("demo data");
    let mut init = client.initialize().await.expect("mock initialize");
    init.capabilities.usage = true;
    let (_, view) = app.add_window_view(|_, cx| {
        let fonts = crate::assets::FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        crate::ui::ZainoShell::new_with_client(runtime.clone(), fonts, client, init, cx)
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        view.run_until_parked();
        if let Some(row) = view.debug_bounds("usage-sidebar-claude-86%") {
            let trigger = view.debug_bounds("usage-pins").unwrap().center();
            for escape in [true, false] {
                view.simulate_click(trigger, gpui::Modifiers::default());
                view.run_until_parked();
                assert!(view.debug_bounds("claude").is_some());
                if escape {
                    view.simulate_keystrokes("escape");
                } else {
                    view.simulate_click(
                        gpui::point(gpui::px(4.), gpui::px(4.)),
                        gpui::Modifiers::default(),
                    );
                }
                view.run_until_parked();
                assert!(view.debug_bounds("claude").is_none());
            }
            view.simulate_click(row.center(), gpui::Modifiers::default());
            break;
        }
        assert!(Instant::now() < deadline, "missing 86% in the sidebar");
        runtime.block_on(tokio::task::yield_now());
    }
    for selector in [
        "usage-table-claude-account-personal-pro",
        "usage-table-claude-5h-86%",
        "usage-table-claude-week-41%",
        "usage-table-agy-account-team-key",
        "usage-table-agy-5h-unknown",
        "usage-table-agy-week-unknown",
    ] {
        assert!(view.debug_bounds(selector).is_some(), "{selector}");
    }
}
