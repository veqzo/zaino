//! The macOS window keys and menu bar (#329). The title bar OS global stands in
//! for macOS, so these run on every test host.
use super::*;
use crate::ui::title_bar::TitleBarOs;
use gpui::{Keystroke, MenuItem};

async fn fixture_on(app: &mut TestAppContext, os: TitleBarOs) -> anyhow::Result<Fixture> {
    app.update(|cx| cx.set_global(os));
    let mut fixture = Fixture::new(app).await?;
    let shell = fixture.root_shell.clone();
    fixture
        .view
        .update(|_, cx| ZainoShell::register_quit(&shell, cx));
    fixture.activate();
    Ok(fixture)
}

/// `(minimize requests, full screen, zoomed)`.
fn window_state(fixture: &mut Fixture) -> (usize, bool, bool) {
    let minimized = fixture.view.platform_window().minimize_count();
    fixture
        .view
        .update(|window, _| (minimized, window.is_fullscreen(), window.is_maximized()))
}

fn press(fixture: &mut Fixture, keys: &str) {
    fixture.view.simulate_keystrokes(keys);
    fixture.view.run_until_parked_with_frame();
}

fn assert_window_keys_work(fixture: &mut Fixture, focus: &str) {
    let (minimized, _, _) = window_state(fixture);
    press(fixture, "cmd-m");
    assert_eq!(window_state(fixture).0, minimized + 1, "Cmd+M in {focus}");
    press(fixture, "ctrl-cmd-f");
    assert!(window_state(fixture).1, "Ctrl+Cmd+F on in {focus}");
    press(fixture, "ctrl-cmd-f");
    assert!(!window_state(fixture).1, "Ctrl+Cmd+F off in {focus}");
}

#[gpui::test]
async fn window_keys_work_in_the_composer_the_palette_and_a_dialog(app: &mut TestAppContext) {
    let mut fixture = fixture_on(app, TitleBarOs::Macos).await.unwrap();
    fixture.open_session();
    fixture.click("session-composer");
    assert_window_keys_work(&mut fixture, "the composer");

    press(
        &mut fixture,
        if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        },
    );
    fixture.wait("palette-input");
    assert_window_keys_work(&mut fixture, "the palette");
    fixture.wait("palette-input");
    press(&mut fixture, "escape");

    fixture.click("nav-skill-packages");
    fixture.click("packages-add");
    fixture.wait("add-package-repo");
    assert_window_keys_work(&mut fixture, "a dialog");
    fixture.wait("add-package-repo");
}

#[gpui::test]
async fn menu_bar_has_the_zaino_and_window_menus(app: &mut TestAppContext) {
    let mut fixture = fixture_on(app, TitleBarOs::Macos).await.unwrap();
    let menus = fixture.view.update(|_, cx| cx.get_menus()).unwrap();
    let names: Vec<_> = menus.iter().map(|menu| menu.name.to_string()).collect();
    assert_eq!(names, ["Zaino", "Window"]);

    let entries: Vec<_> = menus
        .into_iter()
        .flat_map(|menu| menu.items)
        .filter_map(|item| match item {
            MenuItem::Action { name, action, .. } => Some((name.to_string(), action)),
            _ => None,
        })
        .collect();
    let shown: Vec<_> = fixture.view.update(|window, cx| {
        entries
            .iter()
            .map(|(name, action)| {
                assert!(window.is_action_available(action.as_ref(), cx), "{name}");
                let keys = window
                    .highest_precedence_binding_for_action(action.as_ref())
                    .map(|binding| {
                        binding
                            .keystrokes()
                            .iter()
                            .map(|key| key.inner().clone())
                            .collect::<Vec<_>>()
                    });
                (name.clone(), keys)
            })
            .collect()
    });
    let key = |keys: &'static str| Some(vec![Keystroke::parse(keys).unwrap()]);
    assert_eq!(
        shown,
        [
            ("Quit Zaino".to_owned(), key("cmd-q")),
            ("Minimize".to_owned(), key("cmd-m")),
            ("Zoom".to_owned(), None),
        ]
    );
    assert!(
        shown
            .iter()
            .all(|(name, _)| !name.to_ascii_lowercase().contains("full screen")),
        "the Window menu must not add its own full screen entry: {shown:?}"
    );
    let fullscreen = fixture.view.update(|window, _| {
        window
            .highest_precedence_binding_for_action(
                &crate::ui::shell::window_actions::ToggleFullScreen,
            )
            .map(|binding| {
                binding
                    .keystrokes()
                    .iter()
                    .map(|key| key.inner().clone())
                    .collect::<Vec<_>>()
            })
    });
    assert_eq!(fullscreen, key("ctrl-cmd-f"));

    // Choosing an entry dispatches its action, as AppKit does.
    for (name, action) in entries.into_iter().skip(1) {
        let before = window_state(&mut fixture);
        fixture
            .view
            .cx
            .update(|cx| cx.dispatch_action(action.as_ref()));
        fixture.view.run_until_parked_with_frame();
        let after = window_state(&mut fixture);
        assert!(
            name == "Minimize" || name == "Zoom",
            "unexpected Window menu entry: {name}"
        );
        let expected = if name == "Minimize" {
            (before.0 + 1, before.1, before.2)
        } else {
            (before.0, before.1, !before.2)
        };
        assert_eq!(after, expected, "{name}");
    }
}

#[gpui::test]
async fn windows_and_linux_get_no_window_keys_and_no_menu(app: &mut TestAppContext) {
    for os in [TitleBarOs::Windows, TitleBarOs::Linux] {
        let mut fixture = fixture_on(app, os).await.unwrap();
        let before = window_state(&mut fixture);
        press(&mut fixture, "cmd-m");
        press(&mut fixture, "ctrl-cmd-f");
        assert_eq!(window_state(&mut fixture), before, "{os:?}");
        assert!(fixture.view.update(|_, cx| cx.get_menus()).is_none());
    }
}
