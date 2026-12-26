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
            destination: "me@vps".into(),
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
    view.background_executor()
        .advance_clock(Duration::from_millis(400));
    wait_until(&rt, &mut view, "missing probe error", |view| {
        page.read_with(view, |page, _| {
            page.add_daemon.as_ref().is_some_and(
                |s| matches!(&s.status, ProbeStatus::Error(msg) if msg.contains("Install")),
            )
        })
    });
    page.read_with(&view, |page, _| {
        let state = page.add_daemon.as_ref().unwrap();
        assert!(!state.can_submit());
    });

    page.update(&mut view, |page, cx| {
        page.set_add_daemon_destination("me@good".into(), cx);
    });
    view.background_executor()
        .advance_clock(Duration::from_millis(400));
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

#[gpui::test]
fn add_daemon_cancel_stops_running_probe(app: &mut TestAppContext) {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let rt = rt();
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_probe = dropped.clone();
    let probe: SshProbeFn = Arc::new(move |_| {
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
    view.background_executor()
        .advance_clock(Duration::from_millis(400));
    view.run_until_parked_with_frame();
    rt.block_on(tokio::task::yield_now());

    assert!(!dropped.load(Ordering::SeqCst), "the probe must be running");
    let cancel = view.drawn_bounds("add-daemon-cancel").unwrap();
    view.simulate_click(cancel.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    rt.block_on(tokio::task::yield_now());

    page.read_with(&view, |page, _| assert!(!page.add_daemon_open()));
    assert!(
        dropped.load(Ordering::SeqCst),
        "running probe future must be dropped on close"
    );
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
                destination: "me@build".into(),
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
    assert_eq!(saved.daemons[0].destination, "me@build");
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
