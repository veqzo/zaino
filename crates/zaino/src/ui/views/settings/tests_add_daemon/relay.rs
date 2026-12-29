use gpui::{AppContext as _, Modifiers, TestAppContext};
use tempfile::TempDir;

use super::super::add_daemon::ProbeStatus;
use super::super::daemon::RelayEditorField;
use super::super::{Section, SettingsPage};
use super::{click_settings_add_daemon, rt, wait_until};
use crate::model::settings::relay::EditorSettings;
use crate::model::settings::{CLIENT_SETTINGS_FILE, ClientSettings, RemoteDaemon, RemoteTransport};
use crate::model::workspaces::DaemonId;
use crate::ui::test_frames::DrawnBounds as _;

fn relay_target_and_id() -> (crate::model::settings::relay::Target, String) {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let fields = [
        "ws://localhost".to_owned(),
        URL_SAFE_NO_PAD.encode([1_u8; 32]),
        URL_SAFE_NO_PAD.encode([2_u8; 32]),
        URL_SAFE_NO_PAD.encode([3_u8; 32]),
        String::new(),
    ];
    let target = crate::model::settings::relay::parse(&fields)
        .expect("relay target")
        .0;
    let id = target.id.clone();
    (target, id)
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

#[gpui::test]
fn relay_add_validates_and_stores_optional_editor_targets(app: &mut TestAppContext) {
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
    assert!(view.drawn_bounds("relay-ssh-destination").is_some());
    assert!(view.drawn_bounds("relay-editor-url").is_some());

    let pairing = zaino_relay::Pairing {
        relay_url: "ws://localhost".into(),
        daemon_id: zaino_relay::DaemonId::from_public_key([1; 32]),
        daemon_pubkey: [2; 32],
        one_time_secret: [3; 32],
    };
    page.update(&mut view, |page, cx| {
        page.set_relay_field(0, pairing.uri().unwrap(), cx);
        page.set_relay_ssh_destination("-oProxyCommand=id".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(
            matches!(&state.status, ProbeStatus::Error(message) if message.contains("Invalid SSH destination"))
        );
        assert!(!state.can_submit());

        page.set_relay_ssh_destination("me@relay-host".into(), cx);
        page.set_relay_editor_url_template("https://vscode.dev/tunnel/dev{path}".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
        let transport = state.transport();
        let json = serde_json::to_string(&transport).unwrap();
        assert!(json.contains("me@relay-host"));
        assert!(json.contains("https://vscode.dev/tunnel/dev{path}"));
        let parsed: RemoteTransport = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, transport);

        page.set_relay_editor_url_template("file:///etc/passwd".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(!state.can_submit());
        assert!(
            matches!(&state.status, ProbeStatus::Error(message) if message.contains("http://"))
        );
    });
}

#[gpui::test]
fn relay_daemon_settings_edit_validates_and_persists(app: &mut TestAppContext) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(CLIENT_SETTINGS_FILE);
    let (target, relay_id) = relay_target_and_id();
    let initial = ClientSettings {
        daemons: vec![RemoteDaemon {
            transport: RemoteTransport::Relay {
                target,
                editor: EditorSettings::default(),
            },
            label: "Relay".into(),
        }],
        ..ClientSettings::default()
    };
    initial.save_to_path(&path).unwrap();
    let rt = rt();
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), Some(path.clone()), cx);
        page.daemon = DaemonId(Some(relay_id.clone()));
        page.section = Section::Daemon(0);
        page
    });
    view.run_until_parked_with_frame();
    wait_until(&rt, &mut view, "relay settings loaded", |view| {
        page.read_with(view, |page, _| {
            page.client_settings_loaded() && page.relay_editor_display().is_some()
        })
    });
    page.update(&mut view, |page, _| {
        page.model
            .apply_daemon_status(zaino_protocol::DaemonStatusResult {
                version: "0.1.0".into(),
                protocol_version: zaino_protocol::ProtocolVersion::CURRENT,
                machine: None,
                store_root: "/repo/store".into(),
                config_dir: "/repo/config".into(),
                data_dir: "/repo/data".into(),
                remote: None,
                supported_harnesses: Vec::new(),
            });
    });
    view.run_until_parked_with_frame();
    assert!(
        view.drawn_bounds("settings-relay-ssh-destination")
            .is_some()
    );
    assert!(view.drawn_bounds("settings-relay-editor-url").is_some());
    page.read_with(&view, |page, _| {
        assert!(page.editor().path("/repo/store").is_err());
        let display = page.relay_editor_display().unwrap();
        assert_eq!(display.ssh_destination, "");
        assert_eq!(display.editor_url_template, "");
    });

    page.update(&mut view, |page, cx| {
        page.set_relay_editor_field(
            RelayEditorField::SshDestination,
            "-oProxyCommand=id".into(),
            cx,
        );
    });
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("settings-relay-editor-error").is_some());
    page.read_with(&view, |page, _| {
        let display = page.relay_editor_display().unwrap();
        assert_eq!(display.ssh_destination, "-oProxyCommand=id");
        assert!(
            display
                .error
                .unwrap_or_default()
                .contains("Invalid SSH destination")
        );
        assert_eq!(
            page.model
                .client_settings()
                .relay_editor(&relay_id)
                .unwrap()
                .ssh_destination,
            None
        );
        assert!(
            page.store_editor_disabled()
                .unwrap()
                .contains("SSH destination")
        );
    });

    page.update(&mut view, |page, cx| {
        page.set_relay_editor_field(RelayEditorField::SshDestination, "me@relay-host".into(), cx);
    });
    page.read_with(&view, |page, _| {
        assert!(page.editor().path("/repo/store").is_ok());
        assert!(page.store_editor_disabled().is_none());
    });
    wait_until(&rt, &mut view, "ssh destination persisted", |_| {
        ClientSettings::load_from_path(&path).is_ok_and(|saved| {
            saved
                .relay_editor(&relay_id)
                .and_then(|editor| editor.ssh_destination.as_deref())
                == Some("me@relay-host")
        })
    });

    page.update(&mut view, |page, cx| {
        page.set_relay_editor_field(
            RelayEditorField::UrlTemplate,
            "file:///etc/passwd".into(),
            cx,
        );
    });
    view.run_until_parked_with_frame();
    page.read_with(&view, |page, _| {
        let display = page.relay_editor_display().unwrap();
        assert!(display.error.unwrap_or_default().contains("http://"));
        let stored = page
            .model
            .client_settings()
            .relay_editor(&relay_id)
            .unwrap();
        assert_eq!(stored.ssh_destination.as_deref(), Some("me@relay-host"));
        assert_eq!(stored.editor_url_template, None);
    });

    page.update(&mut view, |page, cx| {
        page.set_relay_editor_field(RelayEditorField::SshDestination, String::new(), cx);
        page.set_relay_editor_field(
            RelayEditorField::UrlTemplate,
            "https://vscode.dev/tunnel/dev{path}".into(),
            cx,
        );
    });
    wait_until(&rt, &mut view, "url template persisted", |_| {
        ClientSettings::load_from_path(&path).is_ok_and(|saved| {
            saved.relay_editor(&relay_id).is_some_and(|editor| {
                editor.ssh_destination.is_none()
                    && editor.editor_url_template.as_deref()
                        == Some("https://vscode.dev/tunnel/dev{path}")
            })
        })
    });
    page.read_with(&view, |page, _| {
        assert_eq!(page.model.client_settings().daemons.len(), 1);
        assert_eq!(
            page.model.client_settings().daemons[0].transport.id(),
            relay_id
        );
        assert!(page.editor().path("/repo/store").is_ok());
        assert!(page.store_editor_disabled().is_none());
    });
}

#[gpui::test]
fn relay_daemon_settings_shows_existing_target_opens_url_and_clears(app: &mut TestAppContext) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(CLIENT_SETTINGS_FILE);
    let (target, relay_id) = relay_target_and_id();
    ClientSettings {
        daemons: vec![RemoteDaemon {
            transport: RemoteTransport::Relay {
                target,
                editor: EditorSettings {
                    ssh_destination: None,
                    editor_url_template: Some("https://vscode.dev/tunnel/dev{path}".into()),
                },
            },
            label: "Relay".into(),
        }],
        ..ClientSettings::default()
    }
    .save_to_path(&path)
    .unwrap();
    let rt = rt();
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), Some(path.clone()), cx);
        page.daemon = DaemonId(Some(relay_id.clone()));
        page.section = Section::Daemon(0);
        page
    });
    view.run_until_parked_with_frame();
    wait_until(&rt, &mut view, "relay settings loaded", |view| {
        page.read_with(view, |page, _| {
            page.client_settings_loaded() && page.relay_editor_display().is_some()
        })
    });
    page.update(&mut view, |page, _| {
        page.model
            .apply_daemon_status(zaino_protocol::DaemonStatusResult {
                version: "0.1.0".into(),
                protocol_version: zaino_protocol::ProtocolVersion::CURRENT,
                machine: None,
                store_root: "/repo/store".into(),
                config_dir: "/repo/config".into(),
                data_dir: "/repo/data".into(),
                remote: None,
                supported_harnesses: Vec::new(),
            });
    });
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("settings-relay-editor-url").is_some());
    page.read_with(&view, |page, _| {
        let display = page.relay_editor_display().unwrap();
        assert_eq!(display.ssh_destination, "");
        assert_eq!(
            display.editor_url_template,
            "https://vscode.dev/tunnel/dev{path}"
        );
    });
    page.update(&mut view, SettingsPage::open_store_in_editor);
    wait_until(&rt, &mut view, "editor URL opened", |view| {
        view.platform().opened_url().is_some()
    });
    assert_eq!(
        view.platform().opened_url().as_deref(),
        Some("https://vscode.dev/tunnel/dev/repo/store")
    );

    page.update(&mut view, |page, cx| {
        page.set_relay_editor_field(RelayEditorField::UrlTemplate, String::new(), cx);
    });
    wait_until(&rt, &mut view, "url template cleared", |_| {
        ClientSettings::load_from_path(&path).is_ok_and(|saved| {
            saved.relay_editor(&relay_id).is_some_and(|editor| {
                editor.ssh_destination.is_none() && editor.editor_url_template.is_none()
            })
        })
    });
    page.read_with(&view, |page, _| {
        assert!(page.editor().path("/repo/store").is_err());
        let reason = page.store_editor_disabled().unwrap();
        assert!(reason.contains("SSH destination"));
        assert!(reason.contains("URL template"));
    });
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn relay_daemon_editor_edit_forwards_from_daemon_page_to_local_settings(app: &mut TestAppContext) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(CLIENT_SETTINGS_FILE);
    let (target, relay_id) = relay_target_and_id();
    ClientSettings {
        daemons: vec![RemoteDaemon {
            transport: RemoteTransport::Relay {
                target,
                editor: EditorSettings::default(),
            },
            label: "Relay".into(),
        }],
        ..ClientSettings::default()
    }
    .save_to_path(&path)
    .unwrap();
    let rt = rt();
    let local = app.update(|cx| cx.new(|cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx)));
    let wait = |app: &mut TestAppContext, ready: &dyn Fn(&mut TestAppContext) -> bool| {
        let deadline = crate::test_support::deadline();
        while !ready(app) {
            assert!(std::time::Instant::now() < deadline);
            rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(2)).await });
            app.run_until_parked_with_frame();
        }
    };
    wait(app, &|app| {
        app.update(|cx| local.read(cx).client_settings_writable)
    });
    let remote = app.update(|cx| {
        cx.new(|cx| SettingsPage::for_remote(&local, DaemonId(Some(relay_id.clone())), cx))
    });
    app.update(|cx| {
        remote.update(cx, |page, cx| {
            page.set_relay_editor_field(
                RelayEditorField::SshDestination,
                "me@relay-host".into(),
                cx,
            );
        });
    });
    wait(app, &|_| {
        ClientSettings::load_from_path(&path).is_ok_and(|saved| {
            saved
                .relay_editor(&relay_id)
                .and_then(|editor| editor.ssh_destination.as_deref())
                == Some("me@relay-host")
        })
    });
    app.update(|cx| {
        assert!(local.read(cx).editor().path("/repo/store").is_ok());
        assert!(remote.read(cx).editor().path("/repo/store").is_ok());
    });
}

#[gpui::test]
fn relay_remove_deletes_only_target_token(app: &mut TestAppContext) {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest as _, Sha256};
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(CLIENT_SETTINGS_FILE);
    let (target, id) = relay_target_and_id();
    let mut settings = ClientSettings::default();
    settings.daemons.push(RemoteDaemon {
        transport: RemoteTransport::Relay {
            target,
            editor: EditorSettings::default(),
        },
        label: "Test".into(),
    });
    settings.save_to_path(&path).unwrap();
    let rt = rt();
    let dir_path = dir.path().to_path_buf();
    let token_id = id.clone();
    let (token, key) = rt
        .block_on(async move {
            tokio::task::spawn_blocking(move || {
                let relay = dir_path.join("relay");
                std::fs::create_dir(&relay).unwrap();
                let token = relay.join(
                    URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{token_id}:ws://localhost"))),
                );
                let key = relay.join("client.key");
                std::fs::write(&token, b"synthetic").unwrap();
                std::fs::write(&key, b"shared").unwrap();
                (token, key)
            })
            .await
        })
        .unwrap();
    let (page, mut view) =
        app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx));
    view.run_until_parked_with_frame();
    wait_until(&rt, &mut view, "loaded", |v| {
        page.read_with(v, |p, _| p.client_settings_loaded())
    });
    page.update(&mut view, |page, cx| {
        assert!(page.remove_remote_daemon(&id, cx));
    });
    wait_until(&rt, &mut view, "removed", |_| {
        let loaded = ClientSettings::load_from_path(&path).is_ok_and(|s| s.daemons.is_empty());
        let check = token.clone();
        loaded
            && rt
                .block_on(async move { tokio::task::spawn_blocking(move || !check.exists()).await })
                .unwrap()
    });
    assert_eq!(std::fs::read(key).unwrap(), b"shared");
}
