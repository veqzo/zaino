use super::{AgentConfigMode, NavRoute, SidebarItem, ZainoShell, demo};
use crate::model::settings::UiScale;
use crate::ui::title_bar::TitleBarOs;
use crate::ui::views::SettingsPage;
use crate::ui::views::settings::Section;
use crate::{
    assets::{BundledFonts, ZainoAssets, register_bundled_fonts},
    daemon_client::{DaemonClient, MockDaemonClient},
    model::{
        packages::{ConflictState, UpdateState},
        workspaces::{DaemonId, Tab},
    },
    ui::views::skill_packages::DialogField,
};
use anyhow::Context as _;
use gpui::{AppContext as _, TestAppContext, TestBackgroundExecutorExt as _, px, size};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

type Setup<'a> = dyn Fn(&mut ZainoShell, &mut gpui::Window, &mut gpui::Context<ZainoShell>) + 'a;

#[test]
#[ignore = "#249 requires a headless renderer, run scripts/screenshots.sh"]
#[expect(clippy::disallowed_methods, reason = "Live screenshot capture timeout")]
#[expect(
    clippy::too_many_lines,
    reason = "The screenshot fixture documents the full capture sequence in order"
)]
fn capture_client_views() -> anyhow::Result<()> {
    // A direct --ignored run must never load or save the developer's tab layout.
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots");
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    anyhow::ensure!(
        home.parent()
            .is_some_and(|parent| output.canonicalize().is_ok_and(|dir| dir == parent))
            && home.is_absolute()
            && std::env::var_os("ZAINO_CLIENT_CONFIG_DIR").as_deref()
                == Some(home.join("config").as_os_str()),
        "Run sh scripts/screenshots.sh to isolate Client settings"
    );
    let runtime = Arc::new(tokio::runtime::Runtime::new()?);
    let client = Arc::new(MockDaemonClient::new());
    let diff_client = client.clone();
    let (session, subagents) = runtime.block_on(demo::populate(&client))?;
    let (work_closed, work_folded) = runtime.block_on(populate_work_lines(&client))?;
    client.set_suggestions(zaino_protocol::DirectoriesSuggestResult {
        directories: vec![zaino_protocol::SuggestedDirectory {
            path: "/work/zaino".into(),
            name: "zaino".into(),
            origin: zaino_protocol::DirectoryOrigin::Recent,
        }],
    });
    client.fail_sync_run_conflict(&["skills/auth-oauth-pkce/SKILL.md", "roles/reviewer.md"]);
    let sync_client = client.clone();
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
            gpui_platform::current_headless_renderer().context(if cfg!(target_os = "linux") {
                "Headless capture requires a Vulkan driver (Mesa lavapipe or hardware)"
            } else {
                "Headless capture requires Metal"
            })
        })
        .build();
    app.background_executor().allow_parking();
    // The headless window has system decorations. Draw the buttons as on Windows.
    app.update(|cx| cx.set_global(TitleBarOs::Windows));
    let fonts = register_bundled_fonts(app.text_system(), BundledFonts::embedded())?;
    let remote_client = Arc::new(MockDaemonClient::new());
    let remote_workspace = runtime.block_on(remote_client.workspace_add(
        zaino_protocol::WorkspaceAddParams {
            path: "/demo/vps".into(),
            confirmed_common_dir: None,
        },
    ))?;
    let remote_session = runtime.block_on(remote_client.session_create(
        zaino_protocol::SessionCreateParams {
            workspace_id: remote_workspace.workspace.id.clone(),
            title: Some("Deploy the vps daemon".into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        },
    ))?;
    remote_client.set_session_state(
        &remote_session.session.id,
        zaino_protocol::SessionStateKind::Running,
    );
    remote_client.set_session_updated_at_ms(
        &remote_session.session.id,
        crate::model::progress::now_epoch_ms().saturating_sub(24 * 60 * 60 * 1000),
    );
    let remote_session_id = remote_session.session.id.clone();
    let remote_init = runtime.block_on(remote_client.initialize())?;
    let remote_fonts = fonts.clone();
    let window = app.open_headless_window(size(px(1280.), px(800.)), |_, cx| {
        cx.new(|cx| {
            let mut shell =
                ZainoShell::new_with_client(runtime.clone(), fonts.clone(), client, init, cx);
            let peer = cx.new(|cx| {
                let page =
                    cx.new(|cx| crate::ui::views::SettingsPage::new(runtime.clone(), None, cx));
                let mut peer = ZainoShell::build(runtime.clone(), remote_fonts, page, cx);
                peer.daemon = DaemonId(Some("vps".into()));
                peer.state.navigate(NavRoute::Workspace);
                peer.attach_daemon(remote_client, remote_init, None, cx);
                peer
            });
            shell.set_remotes(vec![("vps".into(), peer)], cx);
            shell
        })
    })?;
    app.platform()
        .window(window.into())
        .context("the screenshot window is closed")?
        .simulate_scale_factor_change(1.);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.run_until_parked_with_frame();
        if window.update(&mut app, |shell, _, _| {
            shell.workspace_shell.model.session(&session).is_some()
        })? {
            break;
        }
        anyhow::ensure!(Instant::now() < deadline, "demo Session did not load");
        std::thread::yield_now();
    }
    let mut shot = |name: &str, setup: &Setup<'_>| -> anyhow::Result<()> {
        window.update(&mut app, |shell, window, cx| {
            setup(shell, window, cx);
            cx.notify();
        })?;
        // Tokio resolves mock RPCs outside GPUI's simulated clock.
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            app.run_until_parked_with_frame();
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        }
        app.run_until_parked_with_frame();
        app.background_executor()
            .advance_clock(Duration::from_millis(220));
        window.update(&mut app, |shell, window, cx| {
            if shell.state.route == NavRoute::Lineups {
                shell.toast_view.update(cx, super::toast::ToastView::clear);
                shell.lineups.settle_highlight_for_screenshot();
            }
            if shell.state.route == NavRoute::AgentConfig(AgentConfigMode::Effective) {
                shell.effective_view.update(
                    cx,
                    crate::ui::views::EffectiveConfigView::settle_for_screenshot,
                );
            }
            crate::ui::full_redraw(window);
            cx.notify();
        })?;
        app.run_until_parked_with_frame();
        let image = app
            .capture_screenshot(window.into())
            .context("cannot render Client")?;
        let size = image.size();
        let mut pixels = image.into_bytes();
        // GPUI returns BGRA. PNG stores RGBA.
        pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|pixel| pixel.swap(0, 2));
        let image =
            image::RgbaImage::from_raw(size.width.0.try_into()?, size.height.0.try_into()?, pixels)
                .context("the screenshot buffer does not match its size")?;
        assert_eq!(image.dimensions(), (1280, 800));
        image.save(output.join(format!("{name}.png")))?;
        Ok(())
    };
    shot("01-session", &|s, _, cx| {
        s.toast_view.update(cx, super::toast::ToastView::clear);
        s.change_workspace_tabs(cx, |m| m.open_session(&session, false));
    })?;
    for scale in [UiScale::Large, UiScale::Largest, UiScale::Normal] {
        shot(&format!("01-session-{}pct", scale as u8), &|s, _, cx| {
            s.settings_page
                .update(cx, |page, cx| page.set_ui_scale(scale, cx));
        })?;
    }
    shot("02-model-menu", &|s, _, cx| {
        s.screenshot_open_selection_menu(true, cx);
    })?;
    shot("260-mode-menu", &|s, _, cx| {
        s.screenshot_open_selection_menu(false, cx);
    })?;
    shot("260-role-effective", &|s, _, cx| {
        s.screenshot_close_selection_menu(cx);
        s.screenshot_open_role_panel(cx);
    })?;
    shot("sidebar-collapsed", &|s, _, _| {
        if let Some(workspace) = s.workspace_shell.model.workspaces().first() {
            s.workspace_shell.collapsed.insert(workspace.id.clone());
        }
    })?;
    shot("usage-popover", &|s, _, cx| {
        s.screenshot_close_panel(cx);
        s.workspace_shell.collapsed.clear();
        s.usage.pins_open = true;
    })?;
    shot("20-session-context-menu", &|s, w, cx| {
        s.usage.pins_open = false;
        s.open_context_menu(&session, Some(gpui::point(px(160.), px(190.))), w, cx);
    })?;
    shot("20b-session-context-menu-ticket", &|s, w, cx| {
        if let Some(current) = s.workspace_shell.model.session(&session) {
            let mut dto = (**current).clone();
            dto.progress = Some(zaino_protocol::SessionProgress {
                binding: Some(zaino_protocol::TicketBinding {
                    repo: "octo/zaino".into(),
                    number: 42,
                    source: zaino_protocol::BindingSource::Branch,
                }),
                pinned: true,
                ..Default::default()
            });
            s.workspace_shell.model.refresh_session(dto);
        }
        s.open_context_menu(&session, Some(gpui::point(px(160.), px(190.))), w, cx);
    })?;
    shot("bind-ticket", &|s, w, cx| {
        s.close_context_menu(w, cx);
        if let Some(current) = s.workspace_shell.model.session(&session) {
            let mut dto = (**current).clone();
            dto.progress = None;
            s.workspace_shell.model.refresh_session(dto);
        }
        s.open_pin(&session, w, cx);
    })?;
    shot("completion", &|s, _, cx| {
        s.pin_view.update(cx, super::ticket_pin::PinView::close);
        s.edit_prompt(&session, "/", 1, cx);
    })?;
    shot("ticket-details", &|s, w, cx| {
        s.edit_prompt(&session, "", 0, cx);
        if let Some(current) = s.workspace_shell.model.session(&session) {
            let mut dto = (**current).clone();
            dto.progress = Some(zaino_protocol::SessionProgress {
                binding: Some(zaino_protocol::TicketBinding {
                    repo: "octo/zaino".into(),
                    number: 42,
                    source: zaino_protocol::BindingSource::Branch,
                }),
                github: zaino_protocol::TicketSnapshot {
                    ticket: Some(zaino_protocol::TicketData {
                        title: "Add keyboard navigation".into(),
                        state: zaino_protocol::TicketState::Open,
                        spec: None,
                        counts: None,
                    }),
                    stale: false,
                    error_reason: None,
                    last_updated_ms: None,
                },
                ..Default::default()
            });
            s.workspace_shell.model.refresh_session(dto);
        }
        s.open_ticket_details(
            &session,
            crate::ui::views::ticket_details::TicketDetailsAnchor::Pill,
            gpui::point(px(720.), px(640.)),
            w,
            cx,
        );
    })?;
    shot("sync-conflict", &|s, _, cx| {
        s.ticket_details.close();
        s.sync.finish_sync(
            cx.background_executor().now(),
            runtime.block_on(sync_client.sync_run()),
        );
        s.sync.clear_toast();
        s.refresh_sync_state(cx);
    })?;
    shot("12-pixel-wave-early", &|s, _, cx| {
        s.sync.close_conflict_popover();
        s.show_pixel_wave_at(0.25, cx);
    })?;
    shot("12-pixel-wave-mid", &|s, _, cx| {
        s.show_pixel_wave_at(0.5, cx);
    })?;
    shot("12-pixel-wave-late", &|s, _, cx| {
        s.show_pixel_wave_at(0.75, cx);
    })?;
    shot("03-panel", &|s, _, cx| {
        s.clear_pixel_wave(cx);
        s.toggle_panel(cx);
    })?;
    shot("03-panel-page", &|s, w, cx| {
        s.activate_sidebar(SidebarItem::Lineups, w, cx);
    })?;
    shot("13-diff-list", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&session, false));
        s.show_diff_panel(cx);
    })?;
    shot("14-diff-modified", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::FILE.into(),
            })
        });
    })?;
    shot("15-diff-long-file", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::LONG_FILE.into(),
            })
        });
    })?;
    shot("15-diff-long-file", &|s, _, cx| {
        s.screenshot_scroll_diff(0.0, 750.0, cx);
    })?;
    shot("16-diff-long-lines", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::LONG_LINES_FILE.into(),
            })
        });
    })?;
    shot("16b-diff-long-lines-scrolled", &|s, _, cx| {
        s.screenshot_scroll_diff(300.0, 0.0, cx);
    })?;
    shot("17-diff-new-file", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::NEW_FILE.into(),
            })
        });
    })?;
    shot("18-diff-deleted-file", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::DELETED_FILE.into(),
            })
        });
    })?;
    shot("19-diff-binary", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::BINARY_FILE.into(),
            })
        });
    })?;
    shot("diff-failed-retry", &|s, _, cx| {
        diff_client.set_diff_failure(Some("The Daemon is offline.".into()));
        s.change_workspace_tabs(cx, |m| {
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::NEW_FILE.into(),
            })
        });
    })?;
    shot("06-new-session", &|s, _, cx| {
        diff_client.set_diff_failure(None);
        s.toggle_panel(cx);
        s.open_new_session_tab(cx);
    })?;
    shot("06-new-session-workspace-menu", &|s, _, _| {
        s.screenshot_new_session_menu("workspace");
    })?;
    shot("06-new-session-lineup-menu", &|s, _, _| {
        s.screenshot_new_session_menu("lineup");
    })?;
    shot("06-new-session-model-menu", &|s, _, _| {
        s.screenshot_new_session_menu("model");
    })?;
    shot("06-new-session-pack", &|s, _, _| {
        s.screenshot_new_session_menu("none");
        s.screenshot_expand_new_session_pack();
    })?;
    shot("07-lineups", &|s, w, cx| {
        s.activate_sidebar(SidebarItem::Lineups, w, cx);
        s.lineups.freeze_orb(0.6, None, cx);
        s.usage.freeze_fill_for_screenshot(Some(1.0));
    })?;
    for scale in [UiScale::Large, UiScale::Largest, UiScale::Normal] {
        shot(&format!("07-lineups-{}pct", scale as u8), &|s, _, cx| {
            s.settings_page
                .update(cx, |page, cx| page.set_ui_scale(scale, cx));
        })?;
    }
    shot("07-lineups-fill", &|s, _, cx| {
        s.usage.freeze_fill_for_screenshot(Some(0.5));
        s.lineups.freeze_orb(0.6, None, cx);
    })?;
    shot("07-lineups-many-roles", &|s, _, cx| {
        s.update_lineups(Some("extended".into()), cx);
        s.usage.freeze_fill_for_screenshot(Some(1.0));
        s.lineups.freeze_orb(0.6, None, cx);
    })?;
    for (name, angle) in [
        ("07-lineups-orb-t0", 0.0),
        ("07-lineups-orb-t1", 2.1),
        ("07-lineups-orb-t2", 4.2),
    ] {
        shot(name, &|s, _, cx| {
            s.update_lineups(Some(demo::FIRST_LINEUP.into()), cx);
            s.usage.freeze_fill_for_screenshot(Some(1.0));
            s.lineups.freeze_orb(angle, None, cx);
        })?;
    }
    shot("07-lineups-orb-highlight", &|s, _, cx| {
        s.lineups.toggle_role("explorer");
        s.lineups.freeze_orb(1.2, None, cx);
    })?;
    shot("07-lineups-orb-sweep", &|s, _, cx| {
        s.lineups.toggle_role("explorer");
        s.lineups.freeze_orb(1.2, Some(0.5), cx);
        let target = s.lineups.first_status().and_then(|status| {
            let active = status.active_id.as_deref()?;
            status
                .lineups
                .iter()
                .find(|lineup| lineup.id != active)
                .map(|lineup| lineup.id.clone())
        });
        if let Some(target) = target {
            s.update_lineups(Some(target), cx);
        }
    })?;
    shot("08-agent-config", &|s, _, cx| {
        s.open_store_file("skills/auth-oauth-pkce/SKILL.md", cx);
    })?;
    shot("08-agent-config-regenerate", &|s, _, cx| {
        s.files_view.update(cx, |view, cx| {
            view.freeze_regenerate_bar_for_screenshot(0.5, cx);
        });
    })?;
    shot("24-skill-in-sync", &|s, _, cx| {
        s.open_store_file("skills/rust-gpui-views/SKILL.md", cx);
    })?;
    shot("25-skill-no-frontmatter", &|s, _, cx| {
        s.open_store_file("skills/cargo-nextest/SKILL.md", cx);
    })?;
    shot("effective", &|s, _, cx| {
        s.set_agent_config_mode(AgentConfigMode::Effective, cx);
    })?;
    for (name, role) in [("effective-role", true), ("effective-directory", false)] {
        shot(name, &|s, _, cx| {
            s.effective_view
                .update(cx, |v, cx| v.preview_popover(role, cx));
        })?;
    }
    shot("10-settings", &|s, w, cx| {
        s.activate_sidebar(SidebarItem::Settings, w, cx);
    })?;
    for scale in [UiScale::Large, UiScale::Largest, UiScale::Normal] {
        shot(&format!("10-settings-{}pct", scale as u8), &|s, _, cx| {
            s.settings_page
                .update(cx, |page, cx| page.set_ui_scale(scale, cx));
        })?;
    }
    for (name, section) in [
        ("444-general", Section::General),
        ("444-daemons", Section::Daemons),
        ("444-daemon", Section::Daemon(0)),
        ("444-approvals", Section::Approvals),
        ("444-workspaces", Section::Workspaces),
    ] {
        shot(name, &|s, _, cx| {
            s.settings_page.update(cx, |page, cx| {
                page.section = section;
                cx.notify();
            });
        })?;
    }
    shot("444-save-bar", &|s, _, cx| {
        s.settings_page
            .update(cx, SettingsPage::toggle_reduce_motion);
    })?;
    shot("11-hold-to-delete", &|s, w, cx| {
        s.settings_page.update(cx, SettingsPage::discard_all);
        let fonts = s.fonts.clone();
        let dialog =
            cx.new(|cx| {
                crate::ui::hold_delete::HoldDeleteDialog::new(
                    crate::ui::hold_delete::HoldDeleteProps {
                        title: "Delete worktree".into(),
                        explanation:
                            "This removes zaino-wt-login and its 2 sessions. It can’t be undone."
                                .into(),
                        item_name: "zaino-wt-login".into(),
                        branch: "feat/pkce-login".into(),
                    },
                    fonts,
                    |_, _| {},
                    cx,
                )
            });
        dialog.update(cx, |dialog, cx| {
            dialog.show_state_for_screenshot(0.625, false, cx);
        });
        s.hold_delete_dialog = Some(dialog);
        w.defer(cx, |window, cx| {
            if let Ok(keystroke) = gpui::Keystroke::parse("f24") {
                window.dispatch_event(
                    gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                        keystroke,
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
            }
        });
    })?;
    shot("253-hold-delete-idle", &|s, _, cx| {
        if let Some(dialog) = s.hold_delete_dialog.clone() {
            dialog.update(cx, |dialog, cx| {
                dialog.show_state_for_screenshot(0.0, false, cx);
            });
        }
    })?;
    shot("253-hold-delete-done", &|s, _, cx| {
        if let Some(dialog) = s.hold_delete_dialog.clone() {
            dialog.update(cx, |dialog, cx| {
                dialog.show_state_for_screenshot(1.0, true, cx);
            });
        }
    })?;
    shot("253-hold-delete-reduced", &|s, _, cx| {
        cx.set_reduce_motion(true);
        if let Some(dialog) = s.hold_delete_dialog.clone() {
            dialog.update(cx, |dialog, cx| {
                dialog.show_state_for_screenshot(0.625, false, cx);
            });
        }
    })?;
    shot("10-settings-lower", &|s, w, cx| {
        s.hold_delete_dialog = None;
        cx.set_reduce_motion(false);
        w.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: gpui::point(px(760.), px(500.)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-1500.))),
                ..Default::default()
            }),
            cx,
        );
    })?;
    shot("skill-packages", &|s, w, cx| {
        s.activate_sidebar(SidebarItem::SkillPackages, w, cx);
    })?;
    shot("skill-packages-update", &|s, _, cx| {
        s.packages.update(cx, |page, cx| {
            cx.notify();
            if let Some(card) = page.model.packages.first_mut() {
                card.update = UpdateState::UpdateAvailable {
                    commit: "cafebabe1234567890abcdef1234567890abcdef".into(),
                };
            }
        });
    })?;
    shot("skill-packages-conflict", &|s, _, cx| {
        s.packages.update(cx, |page, cx| {
            cx.notify();
            if let Some(card) = page.model.packages.first_mut() {
                card.conflict = Some(ConflictState {
                    files: vec![
                        "skills/auth-oauth-pkce/SKILL.md".into(),
                        "skills/release-notes/SKILL.md".into(),
                    ],
                    markers_written: false,
                });
            }
        });
    })?;
    shot("skill-packages-empty", &|s, _, cx| {
        s.packages.update(cx, |page, cx| {
            page.model.packages.clear();
            cx.notify();
        });
    })?;
    shot("09-search", &|s, w, cx| s.toggle_palette(w, cx))?;
    shot("add-package", &|s, w, cx| {
        s.activate_sidebar(SidebarItem::SkillPackages, w, cx);
        s.toggle_palette(w, cx);
        s.packages
            .update(cx, |page, cx| page.packages_open_dialog(w, cx));
    })?;
    shot("add-package-discovered", &|s, _, cx| {
        s.packages.update(cx, |page, cx| {
            page.packages_set_text(
                DialogField::Repo,
                "https://github.com/acme/plugins.git".to_owned(),
                cx,
            );
        });
        s.packages
            .update(cx, super::packages::SkillPackagesPage::packages_discover);
    })?;
    shot("add-package-selected", &|s, _, cx| {
        s.packages
            .update(cx, |page, cx| page.packages_toggle_skill("code-review", cx));
    })?;
    let error_client = sync_client.clone();
    shot("add-package-error", &|s, w, cx| {
        s.packages.update(
            cx,
            super::packages::SkillPackagesPage::packages_close_dialog,
        );
        s.packages
            .update(cx, |page, cx| page.packages_open_dialog(w, cx));
        s.packages.update(cx, |page, cx| {
            page.packages_set_text(
                DialogField::Repo,
                "https://example.invalid/missing.git".to_owned(),
                cx,
            );
        });
        error_client.set_discover_result(Err("repository not reachable".to_owned()));
        s.packages
            .update(cx, super::packages::SkillPackagesPage::packages_discover);
    })?;
    shot("259-session-tool-open", &|s, _, cx| {
        s.packages.update(
            cx,
            super::packages::SkillPackagesPage::packages_close_dialog,
        );
        s.change_workspace_tabs(cx, |m| m.open_session(&session, false));
        s.screenshot_expand_tool(&session, cx);
    })?;
    shot("259-permission-done", &|s, _, cx| {
        s.screenshot_answer_permission(&session, cx);
    })?;
    shot("259-subagents-collapsed", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&subagents, false));
    })?;
    shot("04-subagents", &|s, _, cx| {
        s.screenshot_expand_tool(&subagents, cx);
    })?;
    shot("438-work-lines-closed", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&work_closed, false));
        s.screenshot_set_open_work(&work_closed, &[], cx);
    })?;
    shot("438-work-group-open", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&work_closed, false));
        s.screenshot_set_open_work(&work_closed, &["group:cmd-1", "tool:cmd-1"], cx);
    })?;
    shot("438-work-diff-open", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&work_closed, false));
        s.screenshot_set_open_work(&work_closed, &["group:edit-1"], cx);
    })?;
    shot("438-user-message-folded", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&work_folded, false));
    })?;
    shot("438-work-lines-150pct", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&work_closed, false));
        s.screenshot_set_open_work(&work_closed, &[], cx);
        s.settings_page
            .update(cx, |page, cx| page.set_ui_scale(UiScale::Largest, cx));
    })?;
    shot("05-island-collapsed", &|s, _, cx| {
        s.settings_page
            .update(cx, |page, cx| page.set_ui_scale(UiScale::Normal, cx));
        s.screenshot_close_panel(cx);
        s.change_workspace_tabs(cx, |m| m.open_session(&subagents, false));
    })?;
    shot("05-island", &|s, _, _| {
        s.screenshot_expand_island();
    })?;
    shot("260-diff-island", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| {
            m.open_session(&session, false);
            m.open(Tab::Diff {
                session: session.clone(),
                path: demo::FILE.into(),
            })
        });
    })?;
    shot("257-title-bar-close-hover", &|_, w, cx| {
        w.dispatch_event(
            gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                position: gpui::point(px(1257.), px(16.)),
                ..Default::default()
            }),
            cx,
        );
    })?;
    shot("257-title-bar-macos", &|_, _, cx| {
        cx.set_global(TitleBarOs::Macos);
    })?;
    shot("257-title-bar-windows", &|_, _, cx| {
        cx.set_global(TitleBarOs::Windows);
    })?;
    shot("sidebar-remote", &|s, _, cx| {
        if let Some(peer) = s.remotes.first().cloned() {
            peer.update(cx, |peer, cx| {
                peer.change_workspace_tabs(cx, |model| {
                    model.open_session(&remote_session_id, false)
                });
                peer.state.navigate(NavRoute::Workspace);
            });
            s.selected_remote = Some(peer);
        }
    })?;
    shot("252-toast", &|s, _, cx| {
        s.selected_remote = None;
        s.change_workspace_tabs(cx, |m| m.open_session(&session, false));
        s.show_toast("Copied feat/client-design", false, cx);
    })?;
    shot("252-settings-scrollbar", &|s, w, cx| {
        s.toast_view.update(cx, super::toast::ToastView::clear);
        s.activate_sidebar(SidebarItem::Settings, w, cx);
    })?;
    shot("252-composer-scrollbar", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(&session, false));
        s.edit_prompt(&session, &"A long prompt line.\n".repeat(12), 0, cx);
    })?;
    shot("252-offline-notice", &|s, _, cx| {
        s.edit_prompt(&session, "", 0, cx);
        s.toast_view.update(cx, super::toast::ToastView::clear);
        *s.connection = crate::model::ConnectionState::Offline {
            reason: "connection closed".into(),
        };
    })?;
    Ok(())
}

async fn populate_work_lines(client: &MockDaemonClient) -> anyhow::Result<(String, String)> {
    use zaino_protocol::{
        HarnessKind, SessionCreateParams, SessionEventEnvelope, SessionEventKind,
    };

    let workspaces = client.workspace_list().await?.workspaces;
    let workspace_id = workspaces
        .first()
        .context("demo workspace missing")?
        .id
        .clone();
    let closed = client
        .session_create(SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: Some("Work lines demo".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: Some("implementer".into()),
            model: None,
        })
        .await?
        .session
        .id;
    let record = |id: &str, seq: u64, ts: u64, event: SessionEventKind| {
        client.record_session_event(SessionEventEnvelope {
            session_id: id.to_owned(),
            seq,
            timestamp_ms: ts,
            event,
        });
    };
    record(
        &closed,
        1,
        100,
        SessionEventKind::PromptSubmitted {
            text: "Closing the active tab with Ctrl+W drops focus to the root window. Fix it and add a test.".into(),
            prompt_id: None,
        },
    );
    record(
        &closed,
        2,
        200,
        SessionEventKind::AgentMessageChunk {
            text: "Found it. close_tab changes the active tab without moving focus. I am fixing that now.".into(),
        },
    );
    record(
        &closed,
        3,
        300,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "cmd-1",
                "kind": "execute",
                "title": "cargo test -p zaino-ui",
                "status": "completed",
                "rawInput": {"command": "cargo test -p zaino-ui"},
                "rawOutput": "running 4 tests\ntest tab_bar::keeps_focus ... ok\ntest tab_bar::closes_left ... ok\ntest tab_bar::switches_set ... ok\ntest result: ok. 4 passed; 0 failed",
            }),
        },
    );
    record(
        &closed,
        4,
        1500,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "cmd-2",
                "kind": "execute",
                "title": "rg close_tab crates/",
                "status": "completed",
                "rawInput": {"command": "rg close_tab crates/"},
                "rawOutput": "crates/zaino-ui/src/tab_bar.rs:42",
            }),
        },
    );
    record(
        &closed,
        5,
        2100,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "cmd-3",
                "kind": "execute",
                "title": "cargo clippy --all-targets",
                "status": "failed",
                "rawInput": {"command": "cargo clippy --all-targets"},
                "rawOutput": "error: unused variable `ix`\nexit 101",
            }),
        },
    );
    record(
        &closed,
        6,
        2500,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "edit-1",
                "kind": "edit",
                "title": "Edit tab_bar.rs",
                "status": "completed",
                "content": [{
                    "type": "diff",
                    "path": "crates/zaino-ui/src/tab_bar.rs",
                    "oldText": "pub fn close_tab(&mut self, ix: usize) {\n    self.tabs.remove(ix);\n    self.active_ix = ix.min(self.tabs.len());\n    cx.notify();\n}\n",
                    "newText": "pub fn close_tab(&mut self, ix: usize) {\n    let was_active = ix == self.active_ix;\n    self.tabs.remove(ix);\n    self.active_ix = self.next_active(ix);\n    if was_active {\n        self.focus_tab(self.active_ix, window, cx);\n    }\n    cx.notify();\n}\n",
                }],
            }),
        },
    );
    record(
        &closed,
        7,
        3000,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "sub-1",
                "kind": "subagent",
                "title": "Check callers",
                "status": "in_progress",
            }),
        },
    );
    record(
        &closed,
        8,
        3200,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "sub-2",
                "kind": "subagent",
                "title": "Review focus handling",
                "status": "completed",
            }),
        },
    );

    let folded = client
        .session_create(SessionCreateParams {
            workspace_id,
            title: Some("Folded user message".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: Some("implementer".into()),
            model: None,
        })
        .await?
        .session
        .id;
    let long_prompt = (1..=26)
        .map(|i| format!("Line {i}: checking the timeline work line layout and wrapping."))
        .collect::<Vec<_>>()
        .join("\n");
    record(
        &folded,
        1,
        100,
        SessionEventKind::PromptSubmitted {
            text: long_prompt,
            prompt_id: None,
        },
    );
    record(
        &folded,
        2,
        200,
        SessionEventKind::AgentMessageChunk {
            text: "Got it — I see all 26 lines of your specification and will apply the changes now.".into(),
        },
    );
    Ok((closed, folded))
}
