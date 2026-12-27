use super::*;
use crate::ui::components::DialogKind;

#[gpui::test]
async fn shared_dialog_keyboard(app: &mut TestAppContext) {
    use DialogKind::*;
    for &kind in DialogKind::ALL {
        for key in ["escape", "enter", "space"] {
            let mut f = Fixture::new(app).await.unwrap();
            f.activate();
            let (selector, count) = open(&mut f, kind);
            f.wait(selector);
            if key == "escape" {
                cycle(&mut f, kind, count);
            } else {
                match kind {
                    Quit | Leave | RemoveDaemon => press(&mut f, "tab"),
                    AddDaemon | Package => press(&mut f, "shift-tab"),
                    Restart | Pin | Hold => {}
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
    }
}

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

fn cycle(f: &mut Fixture, kind: DialogKind, count: usize) {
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
        press(f, key);
        assert_eq!(focus(f), start, "{kind:?} {key} did not wrap");
    }
}
