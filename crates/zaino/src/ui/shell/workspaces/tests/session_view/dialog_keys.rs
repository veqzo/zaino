use super::*;
use crate::ui::components::DialogKind;

const COVERED_DIALOG_KINDS: [DialogKind; 9] = [
    DialogKind::Package,
    DialogKind::Pin,
    DialogKind::Archive,
    DialogKind::Restart,
    DialogKind::Hold,
    DialogKind::AddDaemon,
    DialogKind::RemoveDaemon,
    DialogKind::Leave,
    DialogKind::Quit,
];

#[test]
fn all_dialog_kinds_are_covered() {
    assert_eq!(COVERED_DIALOG_KINDS, DialogKind::ALL);
}

async fn check_dialog_keyboard(app: &mut TestAppContext, kind: DialogKind) -> anyhow::Result<()> {
    use DialogKind::*;
    for key in ["escape", "enter", "space"] {
        let mut f = Fixture::new(app).await?;
        f.activate();
        let (selector, count) = open(&mut f, kind);
        f.wait(selector);
        if key == "escape" {
            cycle(&mut f, kind, count);
        } else {
            match kind {
                Quit | Leave | RemoveDaemon => press(&mut f, "tab"),
                AddDaemon | Package => press(&mut f, "shift-tab"),
                Archive | Restart | Pin | Hold => {}
            }
        }
        press(&mut f, key);
        match kind {
            Quit if key != "escape" => {
                assert!(f.root_shell.read_with(&f.view, |shell, _| shell.quitting));
            }
            Pin if key == "enter" => assert!(f.view.drawn_bounds("ticket-pin-error").is_some()),
            Hold | Pin if key != "escape" => assert!(
                f.view.drawn_bounds(selector).is_some(),
                "{kind:?} closed on {key}"
            ),
            _ => assert!(
                f.view.drawn_bounds(selector).is_none(),
                "{key} did not cancel {kind:?}"
            ),
        }
        assert_eq!(f.client.restart_count(), 0);
    }
    Ok(())
}

macro_rules! dialog_keyboard_test {
    ($name:ident, $kind:expr) => {
        #[gpui::test]
        async fn $name(app: &mut TestAppContext) {
            check_dialog_keyboard(app, $kind).await.unwrap();
        }
    };
}

dialog_keyboard_test!(shared_dialog_keyboard_quit, DialogKind::Quit);
dialog_keyboard_test!(shared_dialog_keyboard_leave, DialogKind::Leave);
dialog_keyboard_test!(shared_dialog_keyboard_archive, DialogKind::Archive);
dialog_keyboard_test!(shared_dialog_keyboard_restart, DialogKind::Restart);
dialog_keyboard_test!(shared_dialog_keyboard_add_daemon, DialogKind::AddDaemon);
dialog_keyboard_test!(
    shared_dialog_keyboard_remove_daemon,
    DialogKind::RemoveDaemon
);
dialog_keyboard_test!(shared_dialog_keyboard_package, DialogKind::Package);
dialog_keyboard_test!(shared_dialog_keyboard_pin, DialogKind::Pin);
dialog_keyboard_test!(shared_dialog_keyboard_hold, DialogKind::Hold);

fn open(f: &mut Fixture, kind: DialogKind) -> (&'static str, usize) {
    match kind {
        DialogKind::Quit => {
            f.open_session();
            f.click("session-composer");
            f.view.simulate_input("draft");
            assert!(
                f.view
                    .update(|_, cx| ZainoShell::confirm_quit(&f.root_shell, cx))
            );
            ("draft-quit", 2)
        }
        DialogKind::Leave => {
            f.click("nav-settings");
            f.click("ui-scale-125");
            f.click("nav-lineups");
            ("settings-leave-discard", 4)
        }
        DialogKind::Archive => {
            f.client
                .set_session_state(&f.session_id, SessionStateKind::WaitingForReply);
            f.advance(3000);
            f.open_session();
            open_session_context_menu(f);
            f.click("context-menu-archive");
            ("archive-confirm", 2)
        }
        DialogKind::Restart => {
            f.client
                .set_session_state(&f.session_id, SessionStateKind::NeedsYou);
            f.advance(3000);
            f.open_session();
            f.permission(1);
            f.click("nav-settings");
            f.click("Daemons");
            f.click("settings-daemon-0");
            f.click("settings-restart");
            ("restart-confirm", 2)
        }
        DialogKind::AddDaemon => {
            f.click("nav-settings");
            f.click("Daemons");
            f.click("settings-add-daemon");
            ("add-daemon-cancel", 3)
        }
        DialogKind::RemoveDaemon => {
            f.click("nav-settings");
            f.root_shell.update(&mut f.view, |shell, cx| {
                shell.settings_page.update(cx, |page, cx| {
                    page.request_remove_daemon("me@build".into(), "build".into(), cx);
                });
                cx.notify();
            });
            ("remove-daemon-cancel", 3)
        }
        DialogKind::Package => {
            f.click("nav-skill-packages");
            f.click("packages-add");
            ("add-package-repo", 4)
        }
        DialogKind::Pin => {
            f.set_progress(1, ticket_progress(42, None, None, false, None, None));
            f.open_session();
            f.click("session-progress-pill");
            f.click("ticket-details-change");
            ("ticket-pin-input", 1)
        }
        DialogKind::Hold => {
            f.root_shell.update(&mut f.view, |shell, cx| {
                shell.show_hold_delete(
                    crate::ui::views::settings::HoldDeleteRequest {
                        title: "Delete".into(),
                        explanation: "Remove worktree".into(),
                        item_name: "login".into(),
                        branch: "feat/login".into(),
                    },
                    cx,
                );
            });
            ("hold-delete-button", 1)
        }
    }
}

fn press(f: &mut Fixture, key: &str) {
    f.view.simulate_keystrokes(key);
    f.view.run_until_parked_with_frame();
}

fn cycle(f: &mut Fixture, kind: DialogKind, count: usize) -> Vec<Option<gpui::FocusHandle>> {
    let mut controls = Vec::new();
    let focus = |f: &mut Fixture| {
        f.view.update(|w, cx| {
            let focused = w.focused(cx);
            assert!(focused.is_some(), "{kind:?} lost focus");
            focused
        })
    };
    let start = focus(f);
    for key in ["tab", "shift-tab"] {
        let mut stops = vec![start.clone()];
        for _ in 1..count {
            press(f, key);
            let current = focus(f);
            assert!(
                !stops.contains(&current),
                "{kind:?} {key} repeated a stop before visiting all dialog controls"
            );
            stops.push(current);
        }
        controls = stops;
        press(f, key);
        assert_eq!(focus(f), start, "{kind:?} {key} did not wrap");
    }
    controls
}

#[gpui::test]
async fn dialog_fields_accept_a_typed_space(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    open(&mut f, DialogKind::AddDaemon);
    f.wait("add-daemon-cancel");
    press(&mut f, "tab");
    for key in ["a", "space", "b"] {
        press(&mut f, key);
    }
    let page = f
        .root_shell
        .read_with(&f.view, |shell, _| shell.settings_page.clone());
    assert_eq!(
        page.read_with(&f.view, |page, _| page.add_daemon_name_for_test()),
        "a b"
    );
}

#[gpui::test]
async fn dialog_escape_works_after_a_click_on_the_dialog(app: &mut TestAppContext) {
    let mut stuck = Vec::new();
    for &kind in DialogKind::ALL {
        let mut f = Fixture::new(app).await.unwrap();
        f.activate();
        let (selector, count) = open(&mut f, kind);
        f.wait(selector);
        let controls = cycle(&mut f, kind, count);
        let control = f.wait(selector);
        let click_body = |f: &mut Fixture| {
            for x in [8., 60.] {
                f.view.simulate_click(
                    gpui::point(control.origin.x + px(x), control.origin.y - px(14.)),
                    gpui::Modifiers::default(),
                );
                f.view.run_until_parked_with_frame();
                f.root_shell.update(&mut f.view, |_, cx| cx.notify());
                f.view.run_until_parked_with_frame();
            }
        };
        click_body(&mut f);
        if f.view.drawn_bounds(selector).is_none() {
            stuck.push(format!("{kind:?} closed on a click"));
            continue;
        }
        press(&mut f, "tab");
        let focused = f.view.update(|window, cx| window.focused(cx));
        if !controls.contains(&focused) {
            stuck.push(format!("{kind:?} Tab missed controls"));
        }
        match kind {
            DialogKind::Pin => {
                press(&mut f, "enter");
                assert!(f.view.drawn_bounds("ticket-pin-error").is_some());
            }
            DialogKind::Hold => {
                if let Ok(keystroke) = gpui::Keystroke::parse("space") {
                    f.view.simulate_event(gpui::KeyDownEvent {
                        keystroke,
                        is_held: false,
                        prefer_character_input: false,
                    });
                }
                // During a hold the first Escape releases the button.
                press(&mut f, "escape");
                assert!(f.view.drawn_bounds(selector).is_some());
            }
            _ => {}
        }
        click_body(&mut f);
        press(&mut f, "escape");
        if f.view.drawn_bounds(selector).is_some() {
            stuck.push(format!("{kind:?} ignores Escape"));
        }
    }
    assert_eq!(stuck, Vec::<String>::new());
}

#[gpui::test]
async fn dialog_recovers_after_blur(app: &mut TestAppContext) {
    for &kind in DialogKind::ALL {
        let mut f = Fixture::new(app).await.unwrap();
        f.activate();
        let (selector, count) = open(&mut f, kind);
        f.wait(selector);
        let controls = cycle(&mut f, kind, count);
        let page = f
            .root_shell
            .read_with(&f.view, |shell, _| shell.root_focus.clone());
        f.view.update(|window, cx| window.focus(&page, cx));
        f.view.run_until_parked_with_frame();
        f.view.update(|window, cx| {
            assert!(
                window.focused(cx).is_some() && !page.is_focused(window),
                "{kind:?} did not recover focus from the page"
            );
        });
        for key in ["tab", "shift-tab", "escape"] {
            f.view.update(gpui::Window::blur);
            f.view.run_until_parked_with_frame();
            press(&mut f, key);
            if key != "escape" {
                let focused = f.view.update(|window, cx| window.focused(cx));
                assert!(
                    controls.contains(&focused),
                    "{kind:?} {key} missed controls"
                );
            }
        }
        assert!(
            f.view.drawn_bounds(selector).is_none(),
            "{kind:?} ignores Escape after blur"
        );
    }
}

#[gpui::test]
async fn search_above_dialog_gets_text_and_escape(app: &mut TestAppContext) {
    for &kind in DialogKind::ALL {
        let mut f = Fixture::new(app).await.unwrap();
        f.activate();
        let (selector, _) = open(&mut f, kind);
        f.wait(selector);
        f.advance(300);
        f.view.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        });
        // An input event can force a draw before the next display tick.
        f.view.update(|window, cx| drop(window.draw(cx)));
        if matches!(kind, DialogKind::Pin | DialogKind::Package) {
            assert!(f.view.drawn_bounds("palette-input").is_none());
        } else {
            assert!(f.view.drawn_bounds("palette-input").is_some());
            let search = f.root_shell.read_with(&f.view, |shell, cx| {
                shell.palette_view.read(cx).focus.clone()
            });
            assert!(
                f.view.update(|window, _| search.is_focused(window)),
                "{kind:?} took focus from Search on its first frame"
            );
            assert!(f.view.drawn_bounds("palette-item-0").is_some());
            f.view.simulate_input("zzzznomatchingcommand");
            f.view.run_until_parked_with_frame();
            assert!(
                f.view.drawn_bounds("palette-item-0").is_none(),
                "{kind:?} took text from Search"
            );
            press(&mut f, "escape");
            assert!(
                f.view.drawn_bounds("palette-input").is_none(),
                "{kind:?} took Escape from Search"
            );
            assert!(f.view.drawn_bounds(selector).is_some());
        }
        press(&mut f, "escape");
        assert!(
            f.view.drawn_bounds(selector).is_none(),
            "{kind:?} did not regain focus"
        );
    }
}

#[gpui::test]
async fn quit_above_another_dialog_gets_escape_first(app: &mut TestAppContext) {
    for &kind in DialogKind::ALL {
        // Quit and Leave share one pending question.
        if matches!(kind, DialogKind::Quit | DialogKind::Leave) {
            continue;
        }
        let mut f = Fixture::new(app).await.unwrap();
        f.activate();
        if matches!(kind, DialogKind::AddDaemon) {
            f.open_session();
            f.click("session-composer");
            f.view.simulate_input("draft");
        }
        let (selector, _) = open(&mut f, kind);
        f.wait(selector);
        if matches!(kind, DialogKind::AddDaemon) {
            assert!(
                f.view
                    .update(|_, cx| ZainoShell::confirm_quit(&f.root_shell, cx))
            );
        } else {
            assert!(
                f.root_shell
                    .update(&mut f.view, |shell, cx| shell.ask_quit(1, |_| {}, cx))
            );
        }
        f.wait("draft-quit");
        let before = f.view.update(|window, cx| window.focused(cx));
        f.view.update(|window, cx| drop(window.draw(cx)));
        assert_eq!(
            before,
            f.view.update(|window, cx| window.focused(cx)),
            "Quit and {kind:?} traded focus between frames"
        );
        press(&mut f, "escape");
        assert!(
            f.view.drawn_bounds("draft-quit").is_none(),
            "Quit lost Escape to {kind:?}"
        );
        assert!(
            f.view.drawn_bounds(selector).is_some(),
            "{kind:?} closed behind Quit"
        );
        press(&mut f, "escape");
        assert!(
            f.view.drawn_bounds(selector).is_none(),
            "{kind:?} did not regain focus"
        );
    }
}

#[gpui::test]
async fn quit_and_leave_buttons_are_above_add_daemon(app: &mut TestAppContext) {
    for dirty in [false, true] {
        let mut f = Fixture::new(app).await.unwrap();
        f.activate();
        let (selector, _) = open(&mut f, DialogKind::AddDaemon);
        f.wait(selector);
        f.root_shell.update(&mut f.view, |shell, cx| {
            if dirty {
                shell.settings_page.update(
                    cx,
                    crate::ui::views::settings::SettingsPage::toggle_reduce_motion,
                );
                assert!(shell.ask_leave(|_| {}, cx));
            } else {
                assert!(shell.ask_quit(1, |_| {}, cx));
            }
        });
        let question = if dirty {
            "settings-leave-save"
        } else {
            "draft-quit"
        };
        f.wait(question);
        f.advance(300);
        f.click("settings-stay");
        assert!(
            f.view.drawn_bounds(question).is_none(),
            "{question} was behind Add Daemon"
        );
        assert!(f.view.drawn_bounds(selector).is_some());
        press(&mut f, "escape");
        assert!(f.view.drawn_bounds(selector).is_none());
    }
}
