use super::*;

pub(super) fn check_dialogs(fixture: &mut Fixture) {
    let fonts = fixture
        .shell
        .read_with(&fixture.view, |shell, _| shell.fonts.clone());
    let dialog = fixture.view.update(|_, cx| {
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
        })
    });
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.hold_delete_dialog = Some(dialog);
        cx.notify();
    });
    fixture.settle();
    for selector in [
        "hold-delete-dialog",
        "hold-delete-button",
        "hold-delete-hint",
    ] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.hold_delete_dialog = None;
        cx.notify();
    });

    fixture
        .client
        .set_discover_result(Ok(zaino_protocol::PackagesDiscoverResult {
            repo: "https://github.com/acme/plugins.git".into(),
            commit: "abcdef1234567890".into(),
            skills: (0..12)
                .map(|index| zaino_protocol::DiscoveredSkillDto {
                    name: format!("skill-{index:02}"),
                    rel_path: format!("skills/skill-{index:02}"),
                    license: Some("MIT".into()),
                })
                .collect(),
        }));
    fixture.show(Page::Packages);
    fixture.view.update(|window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell
                .packages
                .update(cx, |page, cx| page.packages_open_dialog(window, cx));
        });
    });
    fixture.settle();
    for selector in [
        "add-package-repo",
        "add-package-ref",
        "add-package-find",
        "add-package-cancel",
    ] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.packages.update(cx, |page, cx| {
            page.packages_set_text(
                crate::ui::views::skill_packages::DialogField::Repo,
                "https://github.com/acme/plugins.git".to_owned(),
                cx,
            );
        });
        shell.packages.update(
            cx,
            super::super::packages::SkillPackagesPage::packages_discover,
        );
    });
    fixture.wait_until("add package discovery", |fixture| {
        matches!(
            fixture.shell.read_with(&fixture.view, |shell, cx| shell
                .packages
                .read(cx)
                .model
                .add_dialog
                .as_ref()
                .map(|dialog| dialog.phase.clone())),
            Some(crate::model::AddDialogPhase::Discovered { .. })
        )
    });
    fixture.settle();
    assert!(inside(fixture.wait("add-package-repo"), window_bounds()));
    assert!(inside(fixture.wait("add-package-skill-0"), window_bounds()));
    assert!(fixture.view.drawn_bounds("add-package-skill-11").is_some());
    let inside_dialog = fixture.wait("add-package-skill-0");
    fixture.view.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: inside_dialog.center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-2000.))), // fixed-px: wheel delta
                ..Default::default()
            }),
            cx,
        );
    });
    fixture.settle();
    for selector in ["add-package-cancel", "add-package-add-disabled"] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.packages.update(
            cx,
            super::super::packages::SkillPackagesPage::packages_close_dialog,
        );
        cx.notify();
    });
}

pub(super) fn check_menus(fixture: &mut Fixture) {
    fixture.show(Page::NewSession);
    let content = fixture.wait("scaled-page-content");
    let workspace_trigger = fixture.wait("new-workspace");
    fixture
        .view
        .simulate_click(workspace_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("new-workspace-popover"), content));
    let id = fixture.shell.read_with(&fixture.view, |shell, _| {
        shell.workspace_shell.model.workspaces()[0].id.clone()
    });
    let option: &'static str = format!("choose-{id}").leak();
    assert!(inside(fixture.wait(option), content), "{option}");
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();
    assert!(fixture.view.drawn_bounds("new-workspace-popover").is_none());

    let lineup_trigger = fixture.wait("new-lineup");
    fixture
        .view
        .simulate_click(lineup_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("new-lineup-popover"), content));
    let lineup_option: &'static str = format!("activate-{}", demo::FIRST_LINEUP).leak();
    assert!(inside(fixture.wait(lineup_option), content));
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();

    let model_selector: &'static str =
        format!("new-model-{}-Opus 4.1", HarnessKind::DEFAULT.as_str()).leak();
    let model_trigger = fixture.wait(model_selector);
    fixture
        .view
        .simulate_click(model_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("model-override"), content));
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();

    fixture.show(Page::Effective);
    let content = fixture.wait("scaled-page-content");
    let role_trigger = fixture.wait("effective-role");
    fixture
        .view
        .simulate_click(role_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(
        fixture.wait("effective-role-option-Default"),
        content
    ));
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();
    let directory = fixture.wait("effective-directory");
    fixture
        .view
        .simulate_click(directory.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("effective-suggestions"), content));
}

#[gpui::test]
fn session_composer_fits_at_150_percent_on_the_minimum_window(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.show(Page::Session);
    fixture.view.simulate_resize(size(px(1024.0), px(700.0))); // fixed-px: minimum window size
    fixture.settle();
    let main = fixture.wait("main-panel");
    let composer = fixture.wait("session-composer-box");
    assert!(
        inside(composer, window_bounds()),
        "composer is outside the window: {composer:?}"
    );
    assert!(
        inside(composer, main),
        "composer is outside the main panel: {composer:?} in {main:?}"
    );
    assert!(
        fixture.view.drawn_bounds("scaled-page-content").is_none(),
        "the Session page must not scroll as a page"
    );
    let page = format!("scaled-page-session-{}", fixture.session);
    for name in [format!("scrollbar-{page}"), format!("scrollbar-x-{page}")] {
        let name: &'static str = name.leak();
        assert!(
            fixture.view.drawn_bounds(name).is_none(),
            "{name} shows an outer scrollbar"
        );
    }
    assert!(
        fixture
            .view
            .drawn_bounds("scrollbar-session-timeline")
            .is_some(),
        "the timeline is the one scrolling area"
    );
}
