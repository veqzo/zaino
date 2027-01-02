//! Shell integration and GPUI tests for the Triggers page (`#519`).

pub(crate) use crate::ui::views::triggers::{
    TriggerNotice, TriggerNoticeTarget, TriggersEvent, TriggersPage,
};

use super::ZainoShell;

impl ZainoShell {
    pub(super) fn reload_triggers(&mut self, cx: &mut gpui::Context<Self>) {
        let session_modes = self.workspace_shell.model.session_modes();
        let harness_modes = self.workspace_shell.model.harness_modes();
        let mut session_titles = std::collections::BTreeMap::new();
        let mut session_workspaces = std::collections::BTreeMap::new();
        let mut session_repos = std::collections::BTreeMap::new();
        for w in self.workspace_shell.model.workspaces() {
            for s in self.workspace_shell.model.sessions_in(&w.id) {
                let title = s
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| "Untitled session".to_owned());
                session_titles.insert(s.id.clone(), title);
                session_workspaces.insert(s.id.clone(), w.name.clone());
                if let Some(repo) = s
                    .progress
                    .as_ref()
                    .and_then(|p| p.binding.as_ref())
                    .map(|b| b.repo.as_str())
                    .filter(|r| r.contains('/'))
                {
                    session_repos.insert(s.id.clone(), repo.to_owned());
                }
            }
        }
        let workspace_names = self
            .workspace_shell
            .model
            .workspaces()
            .iter()
            .map(|w| (w.id.clone(), w.name.clone()))
            .collect();
        let daemon_tag = (self.daemon_count > 1)
            .then(|| self.daemon_label.clone())
            .flatten();
        let disconnected_daemon = (!self.connection.is_connected()).then(|| {
            self.daemon_label
                .clone()
                .unwrap_or_else(|| "Daemon".to_owned())
        });
        self.triggers.update(cx, |page, cx| {
            page.model.session_modes = session_modes;
            page.harness_modes = harness_modes;
            page.model.session_titles = session_titles;
            page.model.session_workspaces = session_workspaces;
            page.model.session_repos = session_repos;
            page.model.workspace_names = workspace_names;
            page.model.daemon_tag = daemon_tag;
            page.model.disconnected_daemon = disconnected_daemon;
            page.reload(cx);
        });
    }

    pub(super) fn open_trigger_dialog_for_session(
        &mut self,
        kind: crate::daemon_client::TriggerKind,
        session_id: String,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        self.activate_sidebar(crate::model::SidebarItem::Triggers, window, cx);
        self.triggers.update(cx, |page, cx| {
            page.open_create_for_session(kind, session_id, window, cx);
        });
    }

    pub(super) fn trigger_pill_element(
        &self,
        session_id: &str,
        icon_only: bool,
        cx: &mut gpui::Context<Self>,
    ) -> Option<gpui::Div> {
        use gpui::{ParentElement as _, StatefulInteractiveElement as _, Styled as _};
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let summary = crate::ui::trigger_pill::summarize_session_triggers(
            &self.triggers.read(cx).model,
            session_id,
            now_secs,
        )?;
        let mut wrapper = gpui::div().relative().child(
            crate::ui::trigger_pill::render_trigger_pill_compact(&summary, icon_only).on_click(
                cx.listener(|shell, _, _, cx| {
                    shell.trigger_pill_open = !shell.trigger_pill_open;
                    cx.notify();
                }),
            ),
        );
        if self.trigger_pill_open {
            let rows = crate::ui::trigger_pill::session_trigger_rows(
                &self.triggers.read(cx).model,
                session_id,
                now_secs,
            );
            let popover = crate::ui::trigger_pill::render_trigger_popover(
                &rows,
                cx,
                |shell, kind, id, action, cx| {
                    shell
                        .triggers
                        .update(cx, |page, cx| page.run_action(kind, id, action, cx));
                },
                |shell, window, cx| {
                    shell.trigger_pill_open = false;
                    shell.activate_sidebar(crate::model::SidebarItem::Triggers, window, cx);
                },
            );
            wrapper = wrapper.child(
                crate::ui::layers::Layer::Popover.raise(
                    gpui::div()
                        .absolute()
                        .bottom(crate::theme::unit(36.0))
                        .left(crate::theme::unit(0.0))
                        .child(popover),
                ),
            );
        }
        Some(wrapper)
    }

    pub(super) fn handle_trigger_notification(
        &mut self,
        was_connected: bool,
        notification: &crate::daemon_client::DaemonNotification,
        cx: &mut gpui::Context<Self>,
    ) {
        if was_connected
            && matches!(
                notification,
                crate::daemon_client::DaemonNotification::TriggerCreated(_)
                    | crate::daemon_client::DaemonNotification::TriggerChanged(_)
                    | crate::daemon_client::DaemonNotification::LineupChanged
            )
        {
            self.reload_triggers(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::FontFamilies;
    use crate::daemon_client::{DaemonClient, MockDaemonClient, TriggerAction, TriggerKind};
    use crate::model::triggers::{TriggerKey, TriggersViewModel};
    use crate::model::{NavRoute, SidebarItem};
    use crate::ui::shell::ZainoShell;
    use gpui::{TestAppContext, TestBackgroundExecutorExt as _, VisualTestContext};
    use std::sync::Arc;
    use tokio::runtime::Runtime;
    use zaino_protocol::{
        DenialReason, Heartbeat, HeartbeatCreate, HeartbeatRun, PrWatch, PrWatchCreate, RunOutcome,
        Schedule, ScheduleCreate, TimeTrigger,
    };

    fn sample_triggers(mock: &MockDaemonClient) {
        mock.set_heartbeats(vec![Heartbeat {
            id: "1".into(),
            config: HeartbeatCreate {
                timezone: None,
                mode: None,
                session_id: "sess-1".into(),
                prompt: "Check CI".into(),
                trigger: TimeTrigger::Cron("*/15 * * * *".into()),
                max_runs: 10,
            },
            next_run: Some(1_800_000_000),
            runs: 1,
            pause_reason: None,
            usage_wait: None,
            created_by: Some("zaino-cli".into()),
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        mock.set_schedules(vec![Schedule {
            id: "2".into(),
            config: ScheduleCreate {
                timezone: None,
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Nightly audit".into(),
                trigger: TimeTrigger::OnUsageLimitReset,
                auto_archive: true,
                max_runs: None,
            },
            next_run: None,
            runs: 0,
            pause_reason: Some("manual".into()),
            usage_wait: None,
            created_by: Some("zaino-client".into()),
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        mock.set_pr_watches(vec![PrWatch {
            id: "3".into(),
            config: PrWatchCreate {
                mode: None,
                session_id: "sess-2".into(),
                repo: "veqzo/zaino".into(),
                number: 519,
                max_runs: 10,
            },
            next_run: Some(1_800_000_060),
            runs: 2,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        mock.set_trigger_history(
            TriggerKind::Heartbeat,
            "1",
            vec![HeartbeatRun {
                scheduled_at: 1_799_999_100,
                outcome: RunOutcome::Refused,
                schedule: None,
                reason: Some(DenialReason::ModeUnavailable),
                cancelled_reason: None,
                failure_reason: None,
            }],
        );
    }

    async fn open_shell(
        app: &mut TestAppContext,
        mock: Arc<MockDaemonClient>,
    ) -> (gpui::WindowHandle<ZainoShell>, Arc<Runtime>) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let init = mock.initialize().await.expect("init");
        let shell_rt = rt.clone();
        let window = app.add_window(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            ZainoShell::new_with_client(shell_rt, fonts, mock, init, cx)
        });
        (window, rt)
    }

    async fn open_triggers_shell(
        app: &mut TestAppContext,
        mock: Arc<MockDaemonClient>,
    ) -> (gpui::WindowHandle<ZainoShell>, Arc<Runtime>) {
        let (window, rt) = open_shell(app, mock).await;
        app.update(|cx| {
            window.update(cx, |shell, window, cx| {
                shell.activate_sidebar(SidebarItem::Triggers, window, cx);
                assert_eq!(shell.state.route, NavRoute::Triggers);
            })
        })
        .expect("open triggers");
        (window, rt)
    }

    fn wait_for(
        app: &mut TestAppContext,
        window: gpui::WindowHandle<ZainoShell>,
        rt: &Runtime,
        mut pred: impl FnMut(&TriggersViewModel) -> bool,
    ) {
        let mut done = false;
        for _ in 0..200 {
            rt.block_on(async {
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
            });
            app.run_until_parked_with_frame();
            if window
                .update(app, |shell, _, cx| pred(&shell.triggers.read(cx).model))
                .expect("check triggers model")
            {
                done = true;
                break;
            }
        }
        assert!(done, "timed out waiting for trigger state");
    }

    #[gpui::test]
    async fn lists_all_three_kinds_shows_history_and_permission_notice(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| {
            m.snapshot.heartbeats.len() == 1
                && m.snapshot.schedules.len() == 1
                && m.snapshot.pr_watches.len() == 1
        });

        let mut view = VisualTestContext::from_window(window.into(), app);
        // §18.7: no red warning box on the page; it lives in the dialog.
        assert!(view.debug_bounds("triggers-unattended-notice").is_none());
        assert!(view.debug_bounds("trigger-card-1").is_some());
        assert!(view.debug_bounds("trigger-card-2").is_some());
        assert!(view.debug_bounds("trigger-card-3").is_some());
        drop(view);

        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.toggle_history(TriggerKind::Heartbeat, "1".into(), cx);
                });
            })
        })
        .expect("expand history");
        wait_for(app, window, &rt, |m| {
            m.histories
                .get(&TriggerKey::new(TriggerKind::Heartbeat, "1"))
                .is_some_and(|runs| {
                    runs.len() == 1 && runs[0].reason == Some(DenialReason::ModeUnavailable)
                })
        });
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("trigger-history-box-1").is_some());
    }

    #[gpui::test]
    async fn delete_requires_confirmation_and_pause_resume_update_state(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);

        // Pause heartbeat #1
        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.run_action(TriggerKind::Heartbeat, "1".into(), TriggerAction::Pause, cx);
                });
            })
        })
        .expect("pause");
        wait_for(app, window, &rt, |m| {
            m.snapshot.heartbeats[0].pause_reason.as_deref() == Some("manual")
        });

        // Resume heartbeat #1
        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.run_action(
                        TriggerKind::Heartbeat,
                        "1".into(),
                        TriggerAction::Resume,
                        cx,
                    );
                });
            })
        })
        .expect("resume");
        wait_for(app, window, &rt, |m| {
            m.snapshot.heartbeats[0].pause_reason.is_none()
        });

        // Request delete -> shows confirmation without deleting
        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.request_delete(
                        TriggerKind::Heartbeat,
                        "1".into(),
                        "Session sess-1".into(),
                        false,
                        cx,
                    );
                });
            })
        })
        .expect("request delete");
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("trigger-delete-confirm-1").is_some());
        drop(view);
        assert_eq!(
            window
                .update(app, |shell, _, cx| shell
                    .triggers
                    .read(cx)
                    .model
                    .snapshot
                    .heartbeats
                    .len())
                .expect("still present"),
            1
        );

        // Cancel keeps item
        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.triggers.update(cx, TriggersPage::cancel_delete);
            })
        })
        .expect("cancel delete");
        app.run_until_parked_with_frame();
        assert_eq!(
            window
                .update(app, |shell, _, cx| shell
                    .triggers
                    .read(cx)
                    .model
                    .snapshot
                    .heartbeats
                    .len())
                .expect("still present after cancel"),
            1
        );

        // Confirm deletes item
        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.run_action(
                        TriggerKind::Heartbeat,
                        "1".into(),
                        TriggerAction::Delete,
                        cx,
                    );
                });
            })
        })
        .expect("confirm delete");
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.is_empty());
    }

    #[gpui::test]
    async fn reconnect_discards_pending_history_and_resets_the_page(app: &mut TestAppContext) {
        let old = Arc::new(MockDaemonClient::new());
        sample_triggers(&old);
        let gate = old.delay_trigger_history();
        let (window, rt) = open_triggers_shell(app, old).await;
        wait_for(app, window, &rt, |m| !m.is_empty());
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.toggle_history(TriggerKind::Heartbeat, "1".into(), cx);
                    page.open_create(TriggerKind::Heartbeat, window, cx);
                });
            })
            .expect("start history request");
        rt.block_on(tokio::task::yield_now());
        window
            .update(app, |shell, _, cx| {
                shell.set_client(Some(Arc::new(MockDaemonClient::new())), cx);
                let model = &shell.triggers.read(cx).model;
                assert!(model.is_empty());
                assert!(model.expanded.is_none());
                assert!(model.create_form.is_none());
                assert!(model.history_loading.is_none());
                shell.reload_triggers(cx);
            })
            .expect("reconnect");
        gate.notify_one();
        wait_for(app, window, &rt, |m| !m.loading);
        window
            .update(app, |shell, _, cx| {
                assert!(shell.triggers.read(cx).model.histories.is_empty());
            })
            .expect("check late reply");
    }

    #[gpui::test]
    async fn reload_refreshes_expanded_history(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| !m.is_empty());
        let key = TriggerKey::new(TriggerKind::Heartbeat, "1");
        window
            .update(app, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.toggle_history(key.kind, key.id.clone(), cx);
                });
            })
            .expect("expand history");
        wait_for(app, window, &rt, |m| {
            m.histories.get(&key).is_some_and(|runs| runs.len() == 1)
        });
        mock.set_trigger_history(key.kind, &key.id, vec![]);
        window
            .update(app, |shell, _, cx| shell.reload_triggers(cx))
            .expect("reload");
        wait_for(app, window, &rt, |m| {
            m.histories.get(&key).is_some_and(Vec::is_empty)
        });
    }

    #[gpui::test]
    async fn trigger_created_notification_refreshes_view(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, TriggersViewModel::is_empty);

        mock.set_heartbeats(vec![Heartbeat {
            id: "9".into(),
            config: HeartbeatCreate {
                timezone: None,
                mode: None,
                session_id: "sess-9".into(),
                prompt: "Ping".into(),
                trigger: TimeTrigger::OnUsageLimitReset,
                max_runs: 3,
            },
            next_run: None,
            runs: 0,
            pause_reason: None,
            usage_wait: None,
            created_by: Some("other-client".into()),
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        app.update(|cx| {
            window.update(cx, |shell, _, cx| {
                shell.apply_daemon_notification(
                    &crate::daemon_client::DaemonNotification::TriggerCreated(
                        zaino_protocol::TriggerCreatedNotification {
                            kind: "heartbeat".into(),
                            id: "9".into(),
                            created_by: Some("other-client".into()),
                        },
                    ),
                    cx,
                );
            })
        })
        .expect("deliver trigger.created");
        wait_for(app, window, &rt, |m| {
            m.snapshot.heartbeats.len() == 1
                && m.snapshot.heartbeats[0].created_by.as_deref() == Some("other-client")
        });
    }

    #[gpui::test]
    async fn time_trigger_uses_the_zone_in_the_dialog(app: &mut TestAppContext) {
        let (window, rt) = open_triggers_shell(app, Arc::new(MockDaemonClient::new())).await;
        wait_for(app, window, &rt, |m| !m.loading);
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_create(TriggerKind::Heartbeat, window, cx);
                    let form = page.model.create_form.as_mut().expect("dialog");
                    form.target_id = "sess-1".into();
                    form.prompt = "Check CI".into();
                });
            })
            .expect("open dialog");
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("trigger-zone").is_some());
        drop(view);
        window
            .update(app, |shell, _, cx| {
                shell
                    .triggers
                    .update(cx, crate::ui::views::triggers::TriggersPage::submit_create);
            })
            .expect("create");
        wait_for(app, window, &rt, |m| !m.snapshot.heartbeats.is_empty());
        window
            .update(app, |shell, _, cx| {
                let config = &shell.triggers.read(cx).model.snapshot.heartbeats[0].config;
                assert!(
                    config
                        .timezone
                        .as_ref()
                        .is_some_and(|zone| !zone.is_empty())
                );
            })
            .expect("saved zone");
    }

    #[gpui::test]
    async fn create_offers_the_target_session_modes(app: &mut TestAppContext) {
        let (window, rt) = open_triggers_shell(app, Arc::new(MockDaemonClient::new())).await;
        wait_for(app, window, &rt, |model| !model.loading);
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.model.session_modes.insert(
                        "sess-1".into(),
                        vec![zaino_protocol::SessionSelectionOption {
                            id: "plan".into(),
                            name: "Plan".into(),
                            description: None,
                        }],
                    );
                    page.open_create(TriggerKind::PrWatch, window, cx);
                    if let Some(form) = &mut page.model.create_form {
                        form.target_id = "sess-1".into();
                        form.more_options_open = true;
                    }
                });
            })
            .expect("open form");
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        let picker = view
            .debug_bounds("trigger-picker-mode")
            .expect("mode picker");
        view.simulate_click(picker.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        // Option 0 is the default mode; option 1 is "Plan".
        let option = view
            .debug_bounds("trigger-picker-mode-menu-opt-1")
            .expect("mode choice");
        view.simulate_click(option.center(), gpui::Modifiers::default());
        drop(view);
        wait_for(app, window, &rt, |model| {
            model
                .create_form
                .as_ref()
                .is_some_and(|form| form.mode == "plan")
        });
    }

    #[gpui::test]
    async fn edit_updates_existing_trigger(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_edit(&TriggerKey::new(TriggerKind::Heartbeat, "1"), window, cx);
                    let form = page.model.create_form.as_mut().expect("edit dialog");
                    assert_eq!(form.editing_id.as_deref(), Some("1"));
                    form.prompt = "Check updated CI".into();
                    page.submit_create(cx);
                });
            })
            .expect("submit edit");
        wait_for(app, window, &rt, |m| {
            m.snapshot.heartbeats.len() == 1
                && m.snapshot.heartbeats[0].config.prompt == "Check updated CI"
        });
    }

    #[gpui::test]
    async fn trigger_changed_notification_refreshes_off_page(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);
        window
            .update(app, |shell, window, cx| {
                shell.activate_sidebar(SidebarItem::Lineups, window, cx);
                assert_ne!(shell.state.route, NavRoute::Triggers);
            })
            .expect("leave triggers page");
        mock.set_heartbeats(vec![]);
        window
            .update(app, |shell, _, cx| {
                shell.apply_daemon_notification(
                    &crate::daemon_client::DaemonNotification::TriggerChanged(
                        zaino_protocol::TriggerCreatedNotification {
                            kind: "heartbeat".into(),
                            id: "1".into(),
                            created_by: Some("zaino-cli".into()),
                        },
                    ),
                    cx,
                );
            })
            .expect("deliver trigger.changed");
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.is_empty());
    }

    #[gpui::test]
    async fn schedule_request_shows_card_and_blocks_stale_approve(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        mock.set_schedule_requests(vec![zaino_protocol::ScheduleRequest {
            id: "req-1".into(),
            config: ScheduleCreate {
                timezone: Some("Europe/Berlin".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Nightly audit".into(),
                trigger: TimeTrigger::Cron("0 2 * * *".into()),
                auto_archive: true,
                max_runs: None,
            },
            repo: "/tmp/repo".into(),
            requested_by: "sess-1".into(),
            requested_at: 1_800_000_000,
            content_hash: "hash-v1".into(),
            state: zaino_protocol::SCHEDULE_REQUEST_WAITING.into(),
            cap_reached: None,
        }]);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
        });
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("triggers-waiting-section").is_some());
        assert!(view.debug_bounds("schedule-request-card-req-1").is_some());
        drop(view);
        // Immediate approve is blocked by the 500 ms guard.
        window
            .update(app, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.approve_request("req-1".into(), "hash-v1".into(), cx);
                });
            })
            .expect("guarded approve");
        assert_eq!(
            window
                .update(app, |shell, _, cx| shell
                    .triggers
                    .read(cx)
                    .model
                    .snapshot
                    .schedule_requests
                    .len())
                .expect("still waiting"),
            1
        );
    }

    #[gpui::test]
    async fn create_surfaces_daemon_refusal_error(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        mock.set_trigger_create_error(Some("Invalid mode ID".into()));
        let (window, rt) = open_triggers_shell(app, mock).await;
        app.update(|cx| {
            window.update(cx, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_create(TriggerKind::Heartbeat, window, cx);
                    if let Some(form) = &mut page.model.create_form {
                        form.target_id = "sess-1".into();
                        form.prompt = "Check CI".into();
                    }
                    page.submit_create(cx);
                });
            })
        })
        .expect("submit create");
        wait_for(app, window, &rt, |m| {
            m.create_form.as_ref().is_some_and(|f| {
                !f.submitting
                    && f.error
                        .as_deref()
                        .is_some_and(|e| e.contains("Invalid mode ID"))
            })
        });
    }

    #[gpui::test]
    async fn schedule_usage_limit_pause_and_request_emit_notifications(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        let received = Arc::new(std::sync::Mutex::new(Vec::<TriggerNotice>::new()));
        let sink_buf = received.clone();
        window
            .update(app, |shell, _, _| {
                shell.notices.trigger_sink = Box::new(move |notice| {
                    sink_buf.lock().expect("lock").push(notice);
                });
            })
            .expect("install notice sink");
        wait_for(app, window, &rt, |m| m.snapshot.schedules.len() == 1);

        // Transition Schedule #2 to a Usage limit pause and add a waiting request.
        mock.set_schedules(vec![Schedule {
            id: "2".into(),
            config: ScheduleCreate {
                timezone: Some("UTC".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Nightly audit".into(),
                trigger: TimeTrigger::OnUsageLimitReset,
                auto_archive: true,
                max_runs: None,
            },
            next_run: None,
            runs: 0,
            pause_reason: Some("usage limit reached".into()),
            usage_wait: Some(zaino_protocol::UsageWait::Reset {
                harness: zaino_protocol::HarnessKind::ALL[0].as_str().into(),
                resets_at_epoch_seconds: Some(1_800_023_400),
            }),
            created_by: None,
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        mock.set_schedule_requests(vec![zaino_protocol::ScheduleRequest {
            id: "req-n1".into(),
            config: ScheduleCreate {
                timezone: Some("UTC".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Audit nightly".into(),
                trigger: TimeTrigger::Cron("0 2 * * *".into()),
                auto_archive: true,
                max_runs: None,
            },
            repo: "/tmp/repo".into(),
            requested_by: "sess-1".into(),
            requested_at: 1_800_000_000,
            content_hash: "h1".into(),
            state: zaino_protocol::SCHEDULE_REQUEST_WAITING.into(),
            cap_reached: None,
        }]);
        window
            .update(app, |shell, _, cx| {
                shell.apply_daemon_notification(
                    &crate::daemon_client::DaemonNotification::TriggerChanged(
                        zaino_protocol::TriggerCreatedNotification {
                            kind: "schedule".into(),
                            id: "2".into(),
                            created_by: None,
                        },
                    ),
                    cx,
                );
            })
            .expect("deliver trigger.changed");
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
        });
        let notices = received.lock().expect("lock").clone();
        assert!(
            notices.iter().any(|n| {
                n.message.contains("Schedule needs approval")
                    && n.target == TriggerNoticeTarget::ScheduleRequest("req-n1".into())
            }),
            "expected Schedule request notification, got {notices:?}"
        );
        let pause_target =
            TriggerNoticeTarget::Trigger(TriggerKey::new(TriggerKind::Schedule, "2"));
        assert!(
            notices.iter().any(|n| {
                n.message.contains("Schedule paused")
                    && n.message.contains("Usage limit")
                    && n.target == pause_target
            }),
            "expected Schedule Usage limit pause notification, got {notices:?}"
        );
        // Simulate clicking the pause notification from another route.
        window
            .update(app, |shell, window, cx| {
                shell.activate_sidebar(SidebarItem::Lineups, window, cx);
                assert_eq!(shell.state.route, NavRoute::Lineups);
                shell.handle_trigger_notice_click(pause_target, window, cx);
                assert_eq!(shell.state.route, NavRoute::Triggers);
                assert_eq!(
                    shell.triggers.read(cx).model.expanded,
                    Some(TriggerKey::new(TriggerKind::Schedule, "2"))
                );
            })
            .expect("route notification click");
    }

    #[gpui::test]
    async fn edit_updates_schedule_and_pr_watch(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedules.len() == 1 && m.snapshot.pr_watches.len() == 1
        });
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_edit(&TriggerKey::new(TriggerKind::Schedule, "2"), window, cx);
                    let form = page.model.create_form.as_mut().expect("schedule edit");
                    assert_eq!(form.editing_id.as_deref(), Some("2"));
                    form.prompt = "Updated nightly audit".into();
                    page.submit_create(cx);
                });
            })
            .expect("edit schedule");
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedules[0].config.prompt == "Updated nightly audit"
        });
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_edit(&TriggerKey::new(TriggerKind::PrWatch, "3"), window, cx);
                    let form = page.model.create_form.as_mut().expect("pr watch edit");
                    assert_eq!(form.editing_id.as_deref(), Some("3"));
                    form.max_runs = "5".into();
                    page.submit_create(cx);
                });
            })
            .expect("edit pr watch");
        wait_for(app, window, &rt, |m| {
            m.snapshot.pr_watches[0].config.max_runs == 5
        });
    }

    #[gpui::test]
    async fn schedule_request_rejects_stale_hash_and_denies(app: &mut TestAppContext) {
        use gpui::TestBackgroundExecutorExt as _;
        let mock = Arc::new(MockDaemonClient::new());
        mock.set_schedule_requests(vec![zaino_protocol::ScheduleRequest {
            id: "req-stale".into(),
            config: ScheduleCreate {
                timezone: Some("Europe/Berlin".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Original prompt".into(),
                trigger: TimeTrigger::Cron("0 2 * * *".into()),
                auto_archive: true,
                max_runs: None,
            },
            repo: "/tmp/repo".into(),
            requested_by: "sess-1".into(),
            requested_at: 1_800_000_000,
            content_hash: "hash-v1".into(),
            state: zaino_protocol::SCHEDULE_REQUEST_WAITING.into(),
            cap_reached: None,
        }]);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
        });
        // Wait past the 500 ms guard so the stale hash check runs against the Daemon.
        app.background_executor()
            .advance_clock(std::time::Duration::from_millis(600));
        // Mutate the request on the Daemon side without refreshing the Client yet.
        mock.set_schedule_requests(vec![zaino_protocol::ScheduleRequest {
            id: "req-stale".into(),
            config: ScheduleCreate {
                timezone: Some("Europe/Berlin".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Changed prompt".into(),
                trigger: TimeTrigger::Cron("0 2 * * *".into()),
                auto_archive: true,
                max_runs: None,
            },
            repo: "/tmp/repo".into(),
            requested_by: "sess-1".into(),
            requested_at: 1_800_000_000,
            content_hash: "hash-v2".into(),
            state: zaino_protocol::SCHEDULE_REQUEST_WAITING.into(),
            cap_reached: None,
        }]);
        window
            .update(app, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.approve_request("req-stale".into(), "hash-v1".into(), cx);
                });
            })
            .expect("stale approve");
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
                && m.snapshot.schedule_requests[0].content_hash == "hash-v2"
                && m.snapshot.schedules.is_empty()
        });
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("schedule-request-changed").is_some());
        drop(view);
        window
            .update(app, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.deny_request("req-stale".into(), cx);
                });
            })
            .expect("deny request");
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.is_empty()
        });
    }

    #[gpui::test]
    async fn run_row_opens_existing_session(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);
        window
            .update(app, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.model
                        .session_titles
                        .insert("sess-1".into(), "Fix CI".into());
                    page.toggle_history(TriggerKind::Heartbeat, "1".into(), cx);
                });
            })
            .expect("expand history");
        wait_for(app, window, &rt, |m| {
            m.histories
                .get(&TriggerKey::new(TriggerKind::Heartbeat, "1"))
                .is_some_and(|runs| !runs.is_empty())
        });
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(
            view.debug_bounds("trigger-run-open-1-0").is_some(),
            "run row for existing Session should be clickable"
        );
        let row_bounds = view.debug_bounds("trigger-run-open-1-0").expect("run row");
        view.simulate_click(row_bounds.center(), gpui::Modifiers::default());
        drop(view);
        app.run_until_parked_with_frame();
    }

    async fn seed_workspace_and_session(mock: &MockDaemonClient) -> String {
        let ws = mock
            .workspace_add(zaino_protocol::WorkspaceAddParams {
                path: "/tmp/zaino".into(),
                confirmed_common_dir: None,
            })
            .await
            .expect("add workspace");
        let created = mock
            .session_create(zaino_protocol::SessionCreateParams {
                workspace_id: ws.workspace.id,
                harness: zaino_protocol::HarnessKind::ALL[0].as_str().into(),
                role: None,
                title: Some("Fix CI".into()),
                model: None,
            })
            .await
            .expect("create session");
        created.session.id
    }

    #[gpui::test]
    async fn composer_trigger_pill_opens_popover_and_toggles_pause(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        let session_id = seed_workspace_and_session(&mock).await;
        sample_triggers(&mock);
        mock.set_heartbeats(vec![Heartbeat {
            id: "1".into(),
            config: HeartbeatCreate {
                timezone: Some("UTC".into()),
                mode: None,
                session_id: session_id.clone(),
                prompt: "Check CI".into(),
                trigger: TimeTrigger::Cron("*/15 * * * *".into()),
                max_runs: 10,
            },
            next_run: Some(1_800_000_000),
            runs: 1,
            pause_reason: None,
            usage_wait: None,
            created_by: Some("zaino-cli".into()),
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);
        let mut loaded = false;
        for _ in 0..200 {
            rt.block_on(async {
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
            });
            app.run_until_parked_with_frame();
            if window
                .update(app, |shell, _, _| {
                    shell
                        .workspace_shell
                        .model
                        .session_record(&session_id)
                        .is_some()
                })
                .expect("check session loaded")
            {
                loaded = true;
                break;
            }
        }
        assert!(loaded, "timed out waiting for session to load");
        window
            .update(app, |shell, _, cx| {
                shell.change_workspace_tabs(cx, |model| model.open_session(&session_id, false));
                shell.state.route = NavRoute::Workspace;
                cx.notify();
            })
            .expect("open session");
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        let pill = view
            .debug_bounds("composer-trigger-pill")
            .expect("composer trigger pill");
        view.simulate_click(pill.center(), gpui::Modifiers::default());
        drop(view);
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(
            view.debug_bounds("trigger-pill-popover").is_some(),
            "clicking the composer trigger pill must open the 320px popover above it"
        );
        let toggle = view
            .debug_bounds("trigger-pill-toggle-0")
            .expect("pause toggle inside popover");
        let open_btn = view
            .debug_bounds("trigger-pill-open-triggers")
            .expect("Open in Triggers action inside popover");
        assert!(open_btn.top() > pill.top() - gpui::px(260.0));
        view.simulate_click(toggle.center(), gpui::Modifiers::default());
        drop(view);
        wait_for(app, window, &rt, |m| {
            m.snapshot
                .heartbeats
                .first()
                .is_some_and(|hb| hb.pause_reason.is_some())
        });
        let mut view = VisualTestContext::from_window(window.into(), app);
        let open_btn = view
            .debug_bounds("trigger-pill-open-triggers")
            .expect("Open in Triggers action");
        view.simulate_click(open_btn.center(), gpui::Modifiers::default());
        drop(view);
        app.run_until_parked_with_frame();
        window
            .update(app, |shell, _, _| {
                assert_eq!(shell.state.route, NavRoute::Triggers);
                assert!(!shell.trigger_pill_open);
            })
            .expect("navigated to Triggers");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[expect(clippy::disallowed_methods, reason = "Live screenshot capture timeout")]
    fn settle_capture(
        app: &mut TestAppContext,
        window: gpui::WindowHandle<ZainoShell>,
        runtime: &Runtime,
        ms: u64,
    ) -> anyhow::Result<()> {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            app.run_until_parked_with_frame();
            runtime
                .block_on(async { tokio::time::sleep(std::time::Duration::from_millis(5)).await });
        }
        window.update(app, |_, window, cx| {
            crate::ui::full_redraw(window);
            cx.notify();
        })?;
        app.run_until_parked_with_frame();
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn save_capture_png(
        app: &mut TestAppContext,
        window: gpui::WindowHandle<ZainoShell>,
        path: &std::path::Path,
    ) -> anyhow::Result<()> {
        use anyhow::Context as _;
        let image = app
            .capture_screenshot(window.into())
            .context("cannot render Triggers view")?;
        let img_size = image.size();
        let mut pixels = image.into_bytes();
        pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|pixel| pixel.swap(0, 2));
        let rgba = image::RgbaImage::from_raw(
            img_size.width.0.try_into()?,
            img_size.height.0.try_into()?,
            pixels,
        )
        .context("screenshot buffer size mismatch")?;
        rgba.save(path)?;
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[ignore = "#519 requires a headless renderer"]
    fn capture_triggers_view() -> anyhow::Result<()> {
        use crate::assets::{BundledFonts, ZainoAssets, register_bundled_fonts};
        use crate::ui::title_bar::TitleBarOs;
        use anyhow::Context as _;
        use gpui::{AppContext as _, TestBackgroundExecutorExt as _, px, size};
        use std::path::Path;

        let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots");
        std::fs::create_dir_all(&output)?;
        let runtime = Arc::new(tokio::runtime::Runtime::new()?);
        let client = Arc::new(MockDaemonClient::new());
        let session_id = runtime.block_on(seed_workspace_and_session(&client));
        sample_triggers(&client);
        client.set_heartbeats(vec![Heartbeat {
            id: "1".into(),
            config: HeartbeatCreate {
                timezone: Some("UTC".into()),
                mode: None,
                session_id: session_id.clone(),
                prompt: "Check CI and report failures".into(),
                trigger: TimeTrigger::Cron("*/15 * * * *".into()),
                max_runs: 10,
            },
            next_run: Some(1_800_000_000),
            runs: 1,
            pause_reason: None,
            usage_wait: None,
            created_by: Some("zaino-cli".into()),
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }]);
        let mut init = runtime.block_on(client.initialize())?;
        init.capabilities.usage = true;
        init.capabilities.supported_harnesses = zaino_protocol::HarnessKind::ALL.into();
        init.machine = Some("local".into());
        let mut app = TestAppContext::builder()
            .with_text_system(Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new(
                "Figtree",
            )))
            .with_assets(Arc::new(ZainoAssets))
            .with_renderer_factory(|| {
                gpui_platform::current_headless_renderer()
                    .context("Headless capture requires a Vulkan driver or Metal")
            })
            .build();
        app.background_executor().allow_parking();
        app.update(|cx| cx.set_global(TitleBarOs::Windows));
        let fonts = register_bundled_fonts(app.text_system(), BundledFonts::embedded())?;
        let window = app.open_headless_window(size(px(1280.), px(800.)), |_, cx| {
            cx.new(|cx| {
                ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
            })
        })?;
        app.platform()
            .window(window.into())
            .context("the screenshot window is closed")?
            .simulate_scale_factor_change(1.);

        // 1. Page (all three groups)
        window.update(&mut app, |shell, window, cx| {
            shell.activate_sidebar(SidebarItem::Triggers, window, cx);
            cx.notify();
        })?;
        settle_capture(&mut app, window, &runtime, 400)?;
        save_capture_png(&mut app, window, &output.join("529-triggers-page.png"))?;

        // 2. Details (expanded run history)
        window.update(&mut app, |shell, _, cx| {
            shell.triggers.update(cx, |page, cx| {
                page.toggle_history(TriggerKind::Heartbeat, "1".into(), cx);
            });
            cx.notify();
        })?;
        settle_capture(&mut app, window, &runtime, 300)?;
        save_capture_png(&mut app, window, &output.join("529-triggers-details.png"))?;

        // 3. Schedule request card
        client.set_schedule_requests(vec![zaino_protocol::ScheduleRequest {
            id: "req-1".into(),
            config: ScheduleCreate {
                timezone: Some("Europe/Berlin".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Run nightly security and dependency audit across all crates.".into(),
                trigger: TimeTrigger::Cron("0 2 * * *".into()),
                auto_archive: true,
                max_runs: None,
            },
            repo: "/tmp/zaino".into(),
            requested_by: session_id.clone(),
            requested_at: 1_800_000_000,
            content_hash: "hash-v1".into(),
            state: zaino_protocol::SCHEDULE_REQUEST_WAITING.into(),
            cap_reached: None,
        }]);
        window.update(&mut app, |shell, _, cx| {
            shell.reload_triggers(cx);
            cx.notify();
        })?;
        settle_capture(&mut app, window, &runtime, 300)?;
        save_capture_png(&mut app, window, &output.join("529-triggers-request.png"))?;

        // 4. Create dialog
        window.update(&mut app, |shell, window, cx| {
            shell.triggers.update(cx, |page, cx| {
                page.open_create(TriggerKind::Heartbeat, window, cx);
            });
            cx.notify();
        })?;
        settle_capture(&mut app, window, &runtime, 250)?;
        save_capture_png(&mut app, window, &output.join("529-triggers-dialog.png"))?;

        // 5. Composer trigger pill popover (on Session view)
        window.update(&mut app, |shell, _, cx| {
            shell.triggers.update(cx, |page, cx| {
                page.close_create(cx);
            });
            shell.change_workspace_tabs(cx, |model| model.open_session(&session_id, false));
            shell.state.route = NavRoute::Workspace;
            shell.trigger_pill_open = true;
            cx.notify();
        })?;
        settle_capture(&mut app, window, &runtime, 300)?;
        save_capture_png(&mut app, window, &output.join("529-triggers-popover.png"))?;

        // 6. Empty state
        client.set_heartbeats(vec![]);
        client.set_schedules(vec![]);
        client.set_pr_watches(vec![]);
        client.set_schedule_requests(vec![]);
        window.update(&mut app, |shell, window, cx| {
            shell.trigger_pill_open = false;
            shell.activate_sidebar(SidebarItem::Triggers, window, cx);
            shell.reload_triggers(cx);
            cx.notify();
        })?;
        settle_capture(&mut app, window, &runtime, 300)?;
        save_capture_png(&mut app, window, &output.join("529-triggers-empty.png"))?;
        Ok(())
    }

    #[gpui::test]
    async fn a_trigger_that_finishes_sends_no_stopped_notification(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        let received = capture_notices(app, window);
        wait_for(app, window, &rt, |m| m.snapshot.pr_watches.len() == 1);

        let mut watch = mock.pr_watch_list().await.expect("list").remove(0);
        watch.next_run = None;
        watch.pr_state = Some(zaino_protocol::PrState::Merged);
        watch.pause_reason = Some("PR merged".into());
        mock.set_pr_watches(vec![watch]);
        announce_trigger_change(app, window);
        wait_for(app, window, &rt, |m| {
            m.snapshot.pr_watches[0].pause_reason.is_some()
        });

        assert_eq!(*received.lock().expect("lock"), Vec::<TriggerNotice>::new());
    }

    fn capture_notices(
        app: &mut TestAppContext,
        window: gpui::WindowHandle<ZainoShell>,
    ) -> Arc<std::sync::Mutex<Vec<TriggerNotice>>> {
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink_buf = received.clone();
        window
            .update(app, |shell, _, _| {
                shell.notices.trigger_sink = Box::new(move |notice| {
                    sink_buf.lock().expect("lock").push(notice);
                });
            })
            .expect("install notice sink");
        received
    }

    fn announce_trigger_change(app: &mut TestAppContext, window: gpui::WindowHandle<ZainoShell>) {
        window
            .update(app, |shell, _, cx| {
                shell.apply_daemon_notification(
                    &crate::daemon_client::DaemonNotification::TriggerChanged(
                        zaino_protocol::TriggerCreatedNotification {
                            kind: "pr_watch".into(),
                            id: "3".into(),
                            created_by: None,
                        },
                    ),
                    cx,
                );
            })
            .expect("deliver trigger change");
    }

    #[gpui::test]
    async fn first_load_and_reconnect_repeat_no_notification(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let mut watch = mock.pr_watch_list().await.expect("list").remove(0);
        watch.pause_reason = Some("GitHub login required".into());
        mock.set_pr_watches(vec![watch]);
        mock.set_schedule_requests(vec![sample_request("req-1")]);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        let received = capture_notices(app, window);
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
        });

        window
            .update(app, |shell, _, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.set_client(None, None, cx);
                    page.set_client(Some(mock.clone()), None, cx);
                    page.reload(cx);
                });
            })
            .expect("reconnect");
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
        });
        assert_eq!(*received.lock().expect("lock"), Vec::<TriggerNotice>::new());

        mock.set_schedule_requests(vec![sample_request("req-1"), sample_request("req-2")]);
        announce_trigger_change(app, window);
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 2
        });
        let targets: Vec<_> = received
            .lock()
            .expect("lock")
            .iter()
            .map(|notice| notice.target.clone())
            .collect();
        assert_eq!(
            targets,
            [TriggerNoticeTarget::ScheduleRequest("req-2".into())]
        );
    }

    fn sample_request(id: &str) -> zaino_protocol::ScheduleRequest {
        zaino_protocol::ScheduleRequest {
            id: id.into(),
            config: ScheduleCreate {
                timezone: Some("UTC".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Audit nightly".into(),
                trigger: TimeTrigger::Cron("0 2 * * *".into()),
                auto_archive: true,
                max_runs: None,
            },
            repo: "/tmp/repo".into(),
            requested_by: "sess-1".into(),
            requested_at: 1_800_000_000,
            content_hash: "h1".into(),
            state: zaino_protocol::SCHEDULE_REQUEST_WAITING.into(),
            cap_reached: None,
        }
    }

    #[gpui::test]
    async fn triggers_load_on_connect_and_after_lost_notifications(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);

        mock.set_heartbeats(Vec::new());
        for _ in 0..200 {
            mock.emit_notification(crate::daemon_client::DaemonNotification::ListsChanged);
        }
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.is_empty());
    }

    #[gpui::test]
    async fn a_lost_connection_keeps_the_rows_and_names_the_daemon(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);

        mock.set_offline(Some("down".into()));
        mock.emit_notification(crate::daemon_client::DaemonNotification::ConnectionClosed {
            reason: "down".into(),
        });
        wait_for(app, window, &rt, |m| m.disconnected_daemon.is_some());

        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("triggers-disconnected").is_some());
        assert!(view.debug_bounds("trigger-card-1").is_some());
        assert!(view.debug_bounds("trigger-menu-1").is_none());
    }

    #[gpui::test]
    async fn a_request_over_the_schedule_cap_says_so(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        let mut request = sample_request("req-1");
        request.cap_reached = Some(10);
        mock.set_schedule_requests(vec![request]);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedule_requests.len() == 1
        });
        let mut view = VisualTestContext::from_window(window.into(), app);
        assert!(view.debug_bounds("schedule-request-cap").is_some());
    }

    #[gpui::test]
    async fn a_request_card_follows_the_active_lineup(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        mock.set_schedule_requests(vec![sample_request("req-1")]);
        mock.set_lineups(lineup_with_reviewer("alpha", "opus"), None);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| !m.snapshot.assignments.is_empty());
        window
            .update(app, |shell, _, cx| {
                let model = &shell.triggers.read(cx).model;
                assert_eq!(
                    model.request_summary(&model.snapshot.schedule_requests[0]),
                    "Workspace not found · reviewer · alpha opus · no run limit · archives when done"
                );
            })
            .expect("read card summary");

        mock.set_lineups(lineup_with_reviewer("beta", "gpt"), None);
        window
            .update(app, |shell, _, cx| {
                shell.apply_daemon_notification(
                    &crate::daemon_client::DaemonNotification::LineupChanged,
                    cx,
                );
            })
            .expect("announce Lineup change");
        wait_for(app, window, &rt, |m| {
            m.snapshot
                .assignments
                .get("reviewer")
                .is_some_and(|a| a.harness == "beta")
        });
    }

    fn lineup_with_reviewer(harness: &str, model: &str) -> zaino_protocol::LineupListResult {
        zaino_protocol::LineupListResult {
            machine: None,
            active_id: Some("main".into()),
            lineups: vec![zaino_protocol::LineupDto {
                id: "main".into(),
                name: "Main".into(),
                description: String::new(),
                fallback: None,
                thresholds: std::collections::BTreeMap::new(),
                roles: std::collections::BTreeMap::from([(
                    "reviewer".to_owned(),
                    zaino_protocol::LineupAssignmentDto {
                        harness: harness.into(),
                        model: Some(model.into()),
                    },
                )]),
            }],
        }
    }

    #[gpui::test]
    async fn a_closed_row_shows_how_its_latest_run_went(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let mut heartbeat = mock.heartbeat_list().await.expect("list").remove(0);
        heartbeat.last_run = Some(HeartbeatRun {
            scheduled_at: 1_799_999_100,
            outcome: RunOutcome::Pending,
            schedule: None,
            reason: None,
            cancelled_reason: None,
            failure_reason: None,
        });
        mock.set_heartbeats(vec![heartbeat]);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 1);
        window
            .update(app, |shell, _, cx| {
                let model = &shell.triggers.read(cx).model;
                let key = TriggerKey::new(TriggerKind::Heartbeat, "1");
                assert_eq!(
                    model.latest_run(&key).map(|run| run.outcome),
                    Some(RunOutcome::Pending)
                );
            })
            .expect("read row state");
    }

    #[gpui::test]
    async fn a_notification_click_scrolls_its_row_into_view(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let template = mock.heartbeat_list().await.expect("list").remove(0);
        mock.set_heartbeats(
            (101..161)
                .map(|id| {
                    let mut item = template.clone();
                    item.id = id.to_string();
                    item
                })
                .collect(),
        );
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| m.snapshot.heartbeats.len() == 60);
        app.run_until_parked_with_frame();

        window
            .update(app, |shell, window, cx| {
                let target = TriggerKey::new(TriggerKind::Heartbeat, "160");
                shell.handle_trigger_notice_click(TriggerNoticeTarget::Trigger(target), window, cx);
            })
            .expect("click notification");
        for _ in 0..4 {
            rt.block_on(tokio::task::yield_now());
            app.run_until_parked_with_frame();
        }
        let mut view = VisualTestContext::from_window(window.into(), app);
        let height = view.update(|window, _| window.viewport_size().height);
        let row = view.debug_bounds("trigger-card-160").expect("row");
        assert!(
            row.top() >= gpui::px(0.0) && row.bottom() <= height,
            "{row:?}"
        );
    }

    #[gpui::test]
    async fn the_time_of_a_trigger_shows_its_zone_and_cron_text_on_hover(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let mut heartbeats = mock.heartbeat_list().await.expect("heartbeats");
        heartbeats[0].config.timezone = Some("Europe/Berlin".into());
        mock.set_heartbeats(heartbeats);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| !m.is_empty());

        let mut view = VisualTestContext::from_window(window.into(), app);
        let time = view.debug_bounds("trigger-time-1").expect("time");
        view.simulate_mouse_move(time.center(), None, gpui::Modifiers::default());
        view.background_executor()
            .advance_clock(std::time::Duration::from_secs(1));
        view.run_until_parked_with_frame();
        assert!(
            view.debug_bounds("tooltip-*/15 * * * * · Europe/Berlin")
                .is_some()
        );
    }

    #[gpui::test]
    async fn row_menu_opens_with_shift_f10_and_menu_key(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| !m.is_empty());

        let mut view = VisualTestContext::from_window(window.into(), app);
        let row_key = TriggerKey::new(TriggerKind::Heartbeat, "1");
        let focus = window
            .read_with(app, |shell, cx| {
                shell.triggers.read(cx).row_focus.get(&row_key).cloned()
            })
            .expect("read window")
            .expect("row focus handle");
        window
            .update(app, |_, window, cx| focus.focus(window, cx))
            .expect("focus row");
        view.run_until_parked_with_frame();

        view.simulate_keystrokes("shift-f10");
        view.run_until_parked_with_frame();
        assert!(view.debug_bounds("trigger-row-menu").is_some());

        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
        assert!(view.debug_bounds("trigger-row-menu").is_none());

        view.simulate_keystrokes("menu");
        view.run_until_parked_with_frame();
        assert!(view.debug_bounds("trigger-row-menu").is_some());
    }

    #[gpui::test]
    async fn running_trigger_shows_pulse_ring_unless_reduce_motion(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        let mut heartbeats = mock.heartbeat_list().await.expect("heartbeats");
        heartbeats[0].last_run = Some(HeartbeatRun {
            scheduled_at: 1_800_000_000,
            outcome: RunOutcome::Pending,
            schedule: None,
            reason: None,
            cancelled_reason: None,
            failure_reason: None,
        });
        mock.set_heartbeats(heartbeats);
        let (window, rt) = open_triggers_shell(app, mock).await;
        wait_for(app, window, &rt, |m| !m.is_empty());

        let mut view = VisualTestContext::from_window(window.into(), app);
        view.run_until_parked_with_frame();
        assert!(view.debug_bounds("trigger-pulse-1").is_some());

        window
            .update(app, |_, _, cx| {
                cx.set_reduce_motion(true);
            })
            .expect("set reduce motion");
        view.run_until_parked_with_frame();
        assert!(view.debug_bounds("trigger-pulse-1").is_none());
    }

    fn session_with_mode(
        id: &str,
        workspace_id: &str,
        harness: &str,
        archived: bool,
        mode_id: &str,
        mode_name: &str,
    ) -> zaino_protocol::SessionDto {
        zaino_protocol::SessionDto {
            branch: None,
            project: None,
            supports_steer: false,
            progress: None,
            id: id.into(),
            workspace_id: workspace_id.into(),
            harness: harness.into(),
            lineup_id: None,
            role: None,
            title: Some(id.into()),
            model: None,
            mode: Some(zaino_protocol::SessionSelection {
                current_id: mode_id.into(),
                current_name: Some(mode_name.into()),
                available: vec![zaino_protocol::SessionSelectionOption {
                    id: mode_id.into(),
                    name: mode_name.into(),
                    description: None,
                }],
            }),
            state: zaino_protocol::SessionStateKind::Idle,
            error: None,
            read_only: false,
            read_only_reason: None,
            archived,
            created_at_ms: 0,
            updated_at_ms: 0,
            latest_seq: 1,
            policy_rules_unenforced: false,
        }
    }

    #[gpui::test]
    async fn schedule_create_and_edit_offer_role_harness_modes(app: &mut TestAppContext) {
        let mock = Arc::new(MockDaemonClient::new());
        sample_triggers(&mock);
        mock.set_lineups(
            zaino_protocol::LineupListResult {
                machine: None,
                active_id: Some("main".into()),
                lineups: vec![zaino_protocol::LineupDto {
                    id: "main".into(),
                    name: "Main".into(),
                    description: String::new(),
                    fallback: None,
                    thresholds: std::collections::BTreeMap::new(),
                    roles: std::collections::BTreeMap::from([
                        (
                            "implementer".to_owned(),
                            zaino_protocol::LineupAssignmentDto {
                                harness: "alpha".into(),
                                model: None,
                            },
                        ),
                        (
                            "reviewer".to_owned(),
                            zaino_protocol::LineupAssignmentDto {
                                harness: "beta".into(),
                                model: None,
                            },
                        ),
                    ]),
                }],
            },
            None,
        );
        let ws = mock
            .workspace_add(zaino_protocol::WorkspaceAddParams {
                path: "/tmp/ws-1".into(),
                confirmed_common_dir: None,
            })
            .await
            .expect("add workspace")
            .workspace;
        let ws_id = ws.id.clone();
        mock.set_sessions(vec![
            // Live alpha session provides modes for the "implementer" role.
            session_with_mode("sess-alpha", &ws_id, "alpha", false, "plan", "Plan"),
            // Archived beta session still provides modes for the "reviewer" role.
            session_with_mode("sess-beta", &ws_id, "beta", true, "full-auto", "Full auto"),
        ]);
        let (window, rt) = open_triggers_shell(app, mock.clone()).await;
        wait_for(app, window, &rt, |m| {
            m.snapshot.schedules.len() == 1 && m.snapshot.assignments.len() == 2
        });
        let snapshot = rt
            .block_on(crate::model::workspaces::WorkspaceSnapshot::fetch(
                &*mock,
                &crate::model::workspaces::DaemonId::default(),
            ))
            .expect("fetch workspace snapshot");
        window
            .update(app, |shell, _, cx| {
                shell.workspace_shell.model.apply(snapshot);
                shell.reload_triggers(cx);
            })
            .expect("seed sessions");
        wait_for(app, window, &rt, |m| !m.loading);

        // New Schedule defaults to role "implementer" (alpha).
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_create(TriggerKind::Schedule, window, cx);
                    if let Some(form) = &mut page.model.create_form {
                        form.target_id = ws_id.clone();
                        form.more_options_open = true;
                    }
                });
            })
            .expect("open new schedule");
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        let picker = view
            .debug_bounds("trigger-picker-mode")
            .expect("mode picker");
        view.simulate_click(picker.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        let option = view
            .debug_bounds("trigger-picker-mode-menu-opt-1")
            .expect("new schedule mode choice");
        view.simulate_click(option.center(), gpui::Modifiers::default());
        drop(view);
        wait_for(app, window, &rt, |m| {
            m.create_form
                .as_ref()
                .is_some_and(|form| form.mode == "plan")
        });

        // Edit existing Schedule (role "reviewer" -> beta, from archived session).
        window
            .update(app, |shell, window, cx| {
                shell.triggers.update(cx, |page, cx| {
                    page.open_edit(&TriggerKey::new(TriggerKind::Schedule, "2"), window, cx);
                    if let Some(form) = &mut page.model.create_form {
                        form.role = "reviewer".into();
                        form.more_options_open = true;
                    }
                });
            })
            .expect("open edit schedule");
        app.run_until_parked_with_frame();
        let mut view = VisualTestContext::from_window(window.into(), app);
        let picker = view
            .debug_bounds("trigger-picker-mode")
            .expect("edit mode picker");
        view.simulate_click(picker.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        let option = view
            .debug_bounds("trigger-picker-mode-menu-opt-1")
            .expect("edit schedule mode choice");
        view.simulate_click(option.center(), gpui::Modifiers::default());
        drop(view);
        wait_for(app, window, &rt, |m| {
            m.create_form
                .as_ref()
                .is_some_and(|form| form.mode == "full-auto")
        });
    }
}
