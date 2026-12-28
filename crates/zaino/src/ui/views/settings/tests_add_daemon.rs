use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use gpui::{Modifiers, TestAppContext, TestBackgroundExecutorExt as _};
use tempfile::TempDir;
use zaino_protocol::{DaemonCapabilities, InitializeResult, ProtocolVersion};

use super::add_daemon::{ProbeStatus, SshProbeFn};
use super::*;
use crate::daemon_client::ssh::SshProbeFailure;
use crate::model::settings::{CLIENT_SETTINGS_FILE, RemoteDaemon};
use crate::ui::test_frames::DrawnBounds as _;

fn rt() -> Arc<tokio::runtime::Runtime> {
    Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    )
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn wait_until(
    rt: &tokio::runtime::Runtime,
    view: &mut gpui::VisualTestContext,
    description: &str,
    mut condition: impl FnMut(&mut gpui::VisualTestContext) -> bool,
) {
    let deadline = crate::test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if condition(view) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
    }
}

fn sample_init(version: &str, machine: Option<&str>) -> InitializeResult {
    InitializeResult {
        container: false,
        host_paths: std::collections::BTreeMap::default(),
        protocol_version: ProtocolVersion::CURRENT,
        daemon_proof: None,
        daemon_version: version.to_owned(),
        machine: machine.map(str::to_owned),
        capabilities: DaemonCapabilities::default(),
    }
}

#[gpui::test]
fn add_daemon_fills_name_from_host_until_edited(app: &mut TestAppContext) {
    let rt = rt();
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page
    });
    view.run_until_parked_with_frame();
    let add = view.drawn_bounds("settings-add-daemon").unwrap();
    view.simulate_click(add.center(), Modifiers::default());
    view.run_until_parked_with_frame();

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
        assert_eq!(page.add_daemon.as_ref().unwrap().name, "build-server");
        page.set_add_daemon_destination("me@prod.example.com:2222".into(), cx);
        assert_eq!(page.add_daemon.as_ref().unwrap().name, "prod.example.com");
        page.set_add_daemon_name("Custom Name".into(), cx);
        page.set_add_daemon_destination("me@other-host".into(), cx);
        assert_eq!(page.add_daemon.as_ref().unwrap().name, "Custom Name");
    });
}

#[gpui::test]
fn add_daemon_refuses_bad_destination_without_probing(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(sample_init("0.1.0", Some("host"))) })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    page.update(&mut view, |page, _| {
        page.add_daemon = None;
    });
    let add = view.drawn_bounds("settings-add-daemon").unwrap();
    view.simulate_click(add.center(), Modifiers::default());
    view.run_until_parked_with_frame();

    for bad in ["-oProxyCommand=id", "me@host\nwhoami", "me@host\0"] {
        page.update(&mut view, |page, cx| {
            page.set_add_daemon_destination(bad.into(), cx);
            let state = page.add_daemon.as_ref().unwrap();
            assert!(matches!(state.status, ProbeStatus::Error(_)), "{bad:?}");
            assert!(!state.can_submit());
        });
        view.background_executor()
            .advance_clock(Duration::from_secs(1));
        view.run_until_parked_with_frame();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[gpui::test]
fn add_daemon_shows_already_added_error_without_probing(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(sample_init("0.1.0", Some("vps"))) })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        let mut settings = page.model.client_settings().clone();
        settings.daemons.push(RemoteDaemon {
            transport: crate::model::settings::RemoteTransport::SshBridge {
                destination: "me@vps".into(),
            },
            label: "vps".into(),
        });
        page.model.set_client_settings(settings);
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    let add = view.drawn_bounds("settings-add-daemon").unwrap();
    view.simulate_click(add.center(), Modifiers::default());
    view.run_until_parked_with_frame();

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@vps".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(
            matches!(&state.status, ProbeStatus::Error(msg) if msg.contains("already added")),
            "{:?}",
            state.status
        );
        assert!(!state.can_submit());
    });
    view.background_executor()
        .advance_clock(Duration::from_secs(1));
    view.run_until_parked_with_frame();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[gpui::test]
fn add_daemon_probe_success_and_error_states(app: &mut TestAppContext) {
    let rt = rt();
    let probe: SshProbeFn = Arc::new(move |dest| {
        Box::pin(async move {
            if dest == "me@good" {
                Ok(sample_init("0.1.0", Some("Linux")))
            } else {
                Err(SshProbeFailure::ZainoNotInstalled(
                    "Zaino is not installed on this Machine. Install it there, then try again."
                        .into(),
                ))
            }
        })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    let add = view.drawn_bounds("settings-add-daemon").unwrap();
    view.simulate_click(add.center(), Modifiers::default());
    view.run_until_parked_with_frame();

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@missing".into(), cx);
    });
    view.simulate_keystrokes("enter");
    wait_until(&rt, &mut view, "missing probe error", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon.as_ref().is_some_and(
                |s| matches!(&s.status, ProbeStatus::Error(msg) if msg.contains("Install")),
            )
        })
    });
    page.read_with(&view, |page, _| {
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
    });

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@good".into(), cx);
    });
    view.simulate_keystrokes("enter");
    wait_until(&rt, &mut view, "good probe success", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon
                .as_ref()
                .is_some_and(|s| matches!(&s.status, ProbeStatus::Found(_)))
        })
    });
    page.read_with(&view, |page, _| {
        let state = page.add_daemon.as_ref().unwrap();
        assert_eq!(
            state.status,
            ProbeStatus::Found("Daemon found · v0.1.0 · Linux".into())
        );
        assert!(state.can_submit());
    });
}

struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn click_settings_add_daemon(view: &mut gpui::VisualTestContext) {
    let add = view.drawn_bounds("settings-add-daemon").unwrap();
    view.simulate_click(add.center(), Modifiers::default());
    view.run_until_parked_with_frame();
}

fn settle(rt: &tokio::runtime::Runtime, view: &mut gpui::VisualTestContext) {
    for _ in 0..5 {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
    }
}

#[gpui::test]
fn add_daemon_cancel_stops_running_probe(app: &mut TestAppContext) {
    let rt = rt();
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let started_probe = started.clone();
    let dropped_probe = dropped.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        started_probe.store(true, Ordering::SeqCst);
        let flag = DropFlag(dropped_probe.clone());
        Box::pin(async move {
            let _flag = flag;
            std::future::pending::<Result<InitializeResult, SshProbeFailure>>().await
        })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    let add = view.drawn_bounds("settings-add-daemon").unwrap();
    view.simulate_click(add.center(), Modifiers::default());
    view.run_until_parked_with_frame();

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@slow".into(), cx);
    });
    view.simulate_keystrokes("enter");
    wait_until(&rt, &mut view, "slow probe running", |_| {
        started.load(Ordering::SeqCst)
    });

    assert!(!dropped.load(Ordering::SeqCst), "the probe must be running");
    let cancel = view.drawn_bounds("add-daemon-cancel").unwrap();
    view.simulate_click(cancel.center(), Modifiers::default());
    wait_until(&rt, &mut view, "probe cancelled", |_| {
        dropped.load(Ordering::SeqCst)
    });

    page.read_with(&view, |page, _| assert!(!page.add_daemon_open()));
    assert!(
        dropped.load(Ordering::SeqCst),
        "running probe future must be dropped on close"
    );
}

#[gpui::test]
fn add_daemon_typing_alone_starts_no_probe(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(sample_init("0.1.0", Some("build"))) })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
    });
    view.background_executor()
        .advance_clock(Duration::from_secs(2));
    settle(&rt, &mut view);

    assert_eq!(calls.load(Ordering::SeqCst), 0, "typing must not start SSH");
    page.read_with(&view, |page, _| {
        assert_eq!(page.add_daemon.as_ref().unwrap().status, ProbeStatus::Idle);
    });
    assert!(view.drawn_bounds("add-daemon-status-hint").is_some());
}

#[gpui::test]
fn add_daemon_enter_starts_probe_and_blur_does_not_repeat_it(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(sample_init("0.1.0", Some("build"))) })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
    });
    view.simulate_keystrokes("enter");
    wait_until(&rt, &mut view, "enter probe success", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon
                .as_ref()
                .is_some_and(|s| matches!(s.status, ProbeStatus::Found(_)))
        })
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let name = view.drawn_bounds("add-daemon-name").unwrap();
    view.simulate_click(name.center(), Modifiers::default());
    settle(&rt, &mut view);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "leaving the field with a result must not test the same destination again"
    );
}

#[gpui::test]
fn add_daemon_blur_starts_probe(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(sample_init("0.1.0", Some("build"))) })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
    });
    let name = view.drawn_bounds("add-daemon-name").unwrap();
    view.simulate_click(name.center(), Modifiers::default());
    view.update(|window, cx| drop(window.draw(cx)));
    wait_until(&rt, &mut view, "blur probe success", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon
                .as_ref()
                .is_some_and(|s| matches!(s.status, ProbeStatus::Found(_)))
        })
    });
}

#[gpui::test]
fn add_daemon_enter_after_failure_tests_again(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        let attempt = calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if attempt == 0 {
                Err(SshProbeFailure::HostUnreachable(
                    "Host is not reachable. Check the hostname, network, and SSH port, then try again."
                        .into(),
                ))
            } else {
                Ok(sample_init("0.1.0", Some("build")))
            }
        })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
    });
    view.simulate_keystrokes("enter");
    wait_until(&rt, &mut view, "first probe fails", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon
                .as_ref()
                .is_some_and(|s| matches!(s.status, ProbeStatus::Error(_)))
        })
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    view.simulate_keystrokes("enter");
    wait_until(&rt, &mut view, "second probe succeeds", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon
                .as_ref()
                .is_some_and(|s| matches!(s.status, ProbeStatus::Found(_)))
        })
    });
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[gpui::test]
fn add_daemon_submit_without_test_runs_probe_then_adds(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(sample_init("0.1.0", Some("build"))) })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
    });
    view.run_until_parked_with_frame();
    page.read_with(&view, |page, _| {
        let state = page.add_daemon.as_ref().unwrap();
        assert_eq!(state.status, ProbeStatus::Idle);
        assert!(state.can_submit());
    });
    let submit = view.drawn_bounds("add-daemon-submit").unwrap();
    view.simulate_click(submit.center(), Modifiers::default());
    wait_until(&rt, &mut view, "daemon added after test", |view| {
        page.read_with(view, |page, _| {
            !page.add_daemon_open()
                && page
                    .model
                    .client_settings()
                    .daemons
                    .iter()
                    .any(|entry| entry.transport.id() == "me@build-server")
        })
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    page.read_with(&view, |page, _| {
        let daemons = &page.model.client_settings().daemons;
        assert_eq!(daemons.len(), 1);
        assert_eq!(daemons[0].label, "build-server");
    });
}

#[gpui::test]
fn add_daemon_submit_failure_keeps_dialog_open(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_probe = calls.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
        calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Err(SshProbeFailure::LoginRefused(
                "SSH login was refused. Check your SSH key, user name, and host key, then try again."
                    .into(),
            ))
        })
    });
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@build-server".into(), cx);
    });
    view.run_until_parked_with_frame();
    let submit = view.drawn_bounds("add-daemon-submit").unwrap();
    view.simulate_click(submit.center(), Modifiers::default());
    wait_until(&rt, &mut view, "submit failure shown", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon.as_ref().is_some_and(
                |s| matches!(&s.status, ProbeStatus::Error(msg) if msg.contains("SSH login was refused")),
            )
        })
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    page.read_with(&view, |page, _| {
        assert!(page.add_daemon_open());
        assert_eq!(page.model.client_settings().daemons, []);
    });
}

#[gpui::test]
fn add_daemon_close_while_submit_test_runs_adds_nothing(app: &mut TestAppContext) {
    let rt = rt();
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let probe: SshProbeFn = {
        let calls = calls.clone();
        let started = started.clone();
        let dropped = dropped.clone();
        Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            started.store(true, Ordering::SeqCst);
            let flag = DropFlag(dropped.clone());
            Box::pin(async move {
                let _flag = flag;
                std::future::pending::<Result<InitializeResult, SshProbeFailure>>().await
            })
        })
    };
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@slow".into(), cx);
    });
    view.run_until_parked_with_frame();
    let submit = view.drawn_bounds("add-daemon-submit").unwrap();
    view.simulate_click(submit.center(), Modifiers::default());
    wait_until(&rt, &mut view, "submit probe running", |_| {
        started.load(Ordering::SeqCst)
    });

    let submit = view.drawn_bounds("add-daemon-submit").unwrap();
    view.simulate_click(submit.center(), Modifiers::default());
    settle(&rt, &mut view);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a second click does nothing"
    );

    view.simulate_keystrokes("escape");
    wait_until(&rt, &mut view, "submit probe cancelled", |_| {
        dropped.load(Ordering::SeqCst)
    });
    settle(&rt, &mut view);
    page.read_with(&view, |page, _| {
        assert!(!page.add_daemon_open());
        assert_eq!(page.model.client_settings().daemons, []);
    });
}

#[gpui::test]
fn add_and_remove_daemon_persist_without_writing_general_draft_or_losing_usage_pins(
    app: &mut TestAppContext,
) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(CLIENT_SETTINGS_FILE);
    let pin = zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned();
    let initial = ClientSettings {
        usage_pins: Some(vec![pin.clone()]),
        reduce_motion: false,
        ..ClientSettings::default()
    };
    initial.save_to_path(&path).unwrap();

    let rt = rt();
    let (page, mut view) =
        app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx));
    view.run_until_parked_with_frame();
    // Wait for initial load from disk.
    wait_until(&rt, &mut view, "initial client settings load", |view| {
        page.read_with(view, |p, _| p.client_settings_loaded())
    });

    // Dirty a General draft without saving.
    page.update(&mut view, |page, cx| {
        page.toggle_reduce_motion(cx);
        page.add_remote_daemon(
            RemoteDaemon {
                transport: crate::model::settings::RemoteTransport::SshBridge {
                    destination: "me@build".into(),
                },
                label: "build".into(),
            },
            cx,
        )
        .unwrap();
    });
    wait_until(&rt, &mut view, "added daemon persisted", |_| {
        ClientSettings::load_from_path(&path).is_ok_and(|saved| !saved.daemons.is_empty())
    });
    let saved = ClientSettings::load_from_path(&path).unwrap();
    assert_eq!(saved.daemons.len(), 1);
    assert_eq!(saved.daemons[0].transport.id(), "me@build");
    assert_eq!(saved.usage_pins, Some(vec![pin.clone()]));
    assert!(
        !saved.reduce_motion,
        "unsaved General draft must not be written"
    );

    page.update(&mut view, |page, cx| {
        assert!(page.remove_remote_daemon("me@build", cx));
    });
    wait_until(&rt, &mut view, "removed daemon persisted", |_| {
        ClientSettings::load_from_path(&path).is_ok_and(|saved| saved.daemons.is_empty())
    });
    let saved = ClientSettings::load_from_path(&path).unwrap();
    assert_eq!(saved.daemons, []);
    assert_eq!(saved.usage_pins, Some(vec![pin.clone()]));
    assert!(
        !saved.reduce_motion,
        "unsaved General draft must not be written"
    );
}

#[gpui::test]
fn add_daemon_enter_acts_on_the_focused_control(app: &mut TestAppContext) {
    let rt = rt();
    let probe: SshProbeFn =
        Arc::new(|_| Box::pin(async { Ok(sample_init("0.1.0", Some("build"))) }));
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        page.section = Section::Daemons;
        page.set_ssh_probe_for_test(probe);
        page
    });
    view.run_until_parked_with_frame();
    let mut enter_after = |destination: &str, steps: usize| {
        click_settings_add_daemon(&mut view);
        page.update(&mut view, |page, cx| {
            page.set_add_daemon_destination(destination.into(), cx);
        });
        view.run_until_parked_with_frame();
        for _ in 0..steps {
            view.update(Window::focus_next);
            settle(&rt, &mut view);
        }
        view.simulate_keystrokes("enter");
        wait_until(&rt, &mut view, "dialog closed", |view| {
            page.read_with(view, |page, _| !page.add_daemon_open())
        });
        page.read_with(&view, |page, _| page.model.client_settings().daemons.len())
    };
    assert_eq!(enter_after("", 2), 0, "Cancel with an empty form");
    assert_eq!(enter_after("me@build-server", 2), 0, "Cancel");
    assert_eq!(enter_after("me@build-server", 1), 1, "name field");
}

#[gpui::test]
fn relay_add_accepts_uri_and_manual_fields(app: &mut TestAppContext) {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt(), cx);
        page.section = Section::Daemons;
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);
    let switch = view.drawn_bounds("add-daemon-relay").unwrap();
    view.simulate_click(switch.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("relay-token").is_some());
    view.simulate_keystrokes("f6");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("add-daemon-destination").is_some());
    view.simulate_keystrokes("f6");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("relay-token").is_some());
    let pairing = zaino_relay::Pairing {
        relay_url: "ws://localhost".into(),
        daemon_id: zaino_relay::DaemonId::from_public_key([1; 32]),
        daemon_pubkey: [2; 32],
        one_time_secret: [3; 32],
    };
    page.update(&mut view, |page, cx| {
        page.set_relay_field(0, pairing.uri().unwrap(), cx);
        page.set_relay_field(4, "synthetic-token".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
        let target = state.transport();
        let saved = serde_json::to_string(&target).unwrap();
        assert!(!saved.contains("synthetic-token"));
        assert!(!saved.contains("secret"));
        assert_eq!(target, serde_json::from_str(&saved).unwrap());
        page.set_relay_field(0, pairing.relay_url, cx);
        assert!(!page.add_daemon.as_ref().unwrap().can_submit());
        for i in 1_u8..=3 {
            page.set_relay_field(usize::from(i), URL_SAFE_NO_PAD.encode([i; 32]), cx);
        }
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
        assert_eq!(target, state.transport());
        page.add_remote_daemon(
            RemoteDaemon {
                transport: target,
                label: "Test".into(),
            },
            cx,
        )
        .unwrap();
        page.set_relay_field(2, URL_SAFE_NO_PAD.encode([9; 32]), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(matches!(&state.status,ProbeStatus::Error(message) if message.contains("key")));
        assert!(!state.can_submit());
    });
}
