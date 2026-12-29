use super::*;
use crate::model::settings::relay::{EditorSettings, Invitation, Target, parse};

pub(super) struct Fields {
    values: [String; 5],
    focus: [FocusHandle; 5],
    ssh_destination: String,
    editor_url_template: String,
    ssh_focus: FocusHandle,
    editor_url_focus: FocusHandle,
}

impl Fields {
    fn new(cx: &mut Context<SettingsPage>) -> Self {
        Self {
            values: Default::default(),
            focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            ssh_destination: String::new(),
            editor_url_template: String::new(),
            ssh_focus: cx.focus_handle().tab_stop(true),
            editor_url_focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub(super) fn parse(&self) -> anyhow::Result<(Target, Invitation)> {
        parse(&self.values)
    }

    pub(super) fn editor_settings(&self) -> EditorSettings {
        let optional = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        EditorSettings {
            ssh_destination: optional(&self.ssh_destination),
            editor_url_template: optional(&self.editor_url_template),
        }
    }
}

impl AddDaemonState {
    pub(super) fn valid_destination(&self) -> bool {
        match &self.relay {
            Some(fields) => fields.parse().is_ok() && fields.editor_settings().validate().is_ok(),
            None => {
                !self.destination.trim().is_empty()
                    && validate_ssh_destination(self.destination.trim()).is_ok()
            }
        }
    }
}

impl SettingsPage {
    pub(super) fn transport_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "f6" && !event.is_held {
            window.prevent_default();
            cx.stop_propagation();
            let relay = self.add_daemon.as_ref().is_some_and(|s| s.relay.is_some());
            self.switch_transport(!relay, cx);
        }
    }

    fn switch_transport(&mut self, relay: bool, cx: &mut Context<Self>) {
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        if state.relay.is_some() == relay {
            return;
        }
        let mut next = AddDaemonState::new(state.return_focus.take(), cx);
        if relay {
            let fields = Fields::new(cx);
            next.dest_focus = fields.focus[0].clone();
            next.relay = Some(fields);
        }
        *state = next;
        cx.notify();
    }

    fn refresh_relay_status(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        let (parsed, editor_error) = {
            let Some(fields) = state.relay.as_ref() else {
                return;
            };
            (fields.parse(), fields.editor_settings().validate().err())
        };
        state.status = match parsed {
            Ok((target, _)) => {
                if !state.name_edited {
                    state.name = format!("Relay {}", &target.id[6..14]);
                }
                if let Some(error) = editor_error {
                    ProbeStatus::Error(error.to_owned())
                } else if let Some(entry) = self
                    .model
                    .client_settings()
                    .daemons
                    .iter()
                    .find(|e| e.transport.id() == target.id)
                {
                    match &entry.transport {
                        RemoteTransport::Relay {
                            target: existing, ..
                        } if *existing == target => ProbeStatus::Error(ALREADY_ADDED_MESSAGE.into()),
                        _ => ProbeStatus::Error(
                            "Daemon key or Relay address changed. Verify the key before pairing again."
                                .into(),
                        ),
                    }
                } else {
                    ProbeStatus::Idle
                }
            }
            Err(_) => ProbeStatus::Error(
                "Enter a pairing URI or the Relay address and three base64url values.".into(),
            ),
        };
        cx.notify();
    }

    pub(in crate::ui::views::settings) fn set_relay_field(
        &mut self,
        index: usize,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        state.cancel_probe();
        let Some(fields) = &mut state.relay else {
            return;
        };
        fields.values[index] = text;
        state.probe = ProbeRun::NotRun;
        self.refresh_relay_status(cx);
    }

    pub(in crate::ui::views::settings) fn set_relay_ssh_destination(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        state.cancel_probe();
        let Some(fields) = &mut state.relay else {
            return;
        };
        fields.ssh_destination = text;
        state.probe = ProbeRun::NotRun;
        self.refresh_relay_status(cx);
    }

    pub(in crate::ui::views::settings) fn set_relay_editor_url_template(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        state.cancel_probe();
        let Some(fields) = &mut state.relay else {
            return;
        };
        fields.editor_url_template = text;
        state.probe = ProbeRun::NotRun;
        self.refresh_relay_status(cx);
    }

    pub(super) fn transport_switch(&self, cx: &mut Context<Self>) -> Div {
        let relay = self.add_daemon.as_ref().is_some_and(|s| s.relay.is_some());
        div()
            .flex()
            .items_center()
            .gap(unit(8.))
            .children(
                [
                    ("add-daemon-ssh", "SSH Bridge", false),
                    ("add-daemon-relay", "Relay", true),
                ]
                .map(|(id, label, selected)| {
                    let active = relay == selected;
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .cursor_pointer()
                        .rounded(unit(6.))
                        .px(unit(12.))
                        .py(unit(6.))
                        .text_size(unit(12.))
                        .text_color(
                            if active {
                                colors::PRIMARY_FG
                            } else {
                                colors::TEXT_2
                            }
                            .to_hsla(),
                        )
                        .bg(if active {
                            colors::PRIMARY_BG
                        } else {
                            colors::BG_HOVER
                        }
                        .to_hsla())
                        .on_click(
                            cx.listener(move |page, _, _, cx| page.switch_transport(selected, cx)),
                        )
                        .child(label)
                }),
            )
            .child(
                div()
                    .text_size(unit(11.))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("F6 to switch"),
            )
    }

    pub(super) fn relay_inputs(&self, cx: &Context<Self>) -> Vec<Div> {
        let Some(fields) = self
            .add_daemon
            .as_ref()
            .and_then(|state| state.relay.as_ref())
        else {
            return vec![];
        };
        let manual = fields.values[0].trim().starts_with("ws");
        let mut inputs: Vec<Div> = [
            (
                "relay-address",
                "Pairing URI or Relay URL",
                "zaino://pair/… or wss://…",
            ),
            ("relay-id", "Daemon ID", "Base64url"),
            ("relay-pin", "Daemon public key", "Base64url"),
            ("relay-secret", "One-time secret", "Base64url"),
            ("relay-token", "Relay token (optional)", "ZAINO_RELAY_TOKEN"),
        ]
        .into_iter()
        .enumerate()
        .filter(|(index, _)| manual || *index == 0 || *index == 4)
        .map(|(index, (id, label, hint))| {
            let page = cx.entity();
            dialog_input_field(
                id,
                label,
                &fields.values[index],
                hint,
                &fields.focus[index],
                move |text, _, cx| {
                    page.update(cx, |page, cx| {
                        page.set_relay_field(index, text.to_owned(), cx);
                    });
                },
            )
        })
        .collect();
        let page = cx.entity();
        inputs.push(dialog_input_field(
            "relay-ssh-destination",
            "SSH destination (optional)",
            &fields.ssh_destination,
            "me@build-server",
            &fields.ssh_focus,
            move |text, _, cx| {
                page.update(cx, |page, cx| {
                    page.set_relay_ssh_destination(text.to_owned(), cx);
                });
            },
        ));
        let page = cx.entity();
        inputs.push(dialog_input_field(
            "relay-editor-url",
            "Remote editor URL template (optional)",
            &fields.editor_url_template,
            "https://vscode.dev/tunnel/name{path}",
            &fields.editor_url_focus,
            move |text, _, cx| {
                page.update(cx, |page, cx| {
                    page.set_relay_editor_url_template(text.to_owned(), cx);
                });
            },
        ));
        inputs
    }
}
