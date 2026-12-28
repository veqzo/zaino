use super::*;
use crate::model::settings::relay::{Invitation, Target, parse};

pub(super) struct Fields {
    values: [String; 5],
    focus: [FocusHandle; 5],
}

impl Fields {
    pub(super) fn parse(&self) -> anyhow::Result<(Target, Invitation)> {
        parse(&self.values)
    }
}

impl AddDaemonState {
    pub(super) fn valid_destination(&self) -> bool {
        match &self.relay {
            Some(fields) => fields.parse().is_ok(),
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
            let focus = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
            next.dest_focus = focus[0].clone();
            next.relay = Some(Fields {
                values: Default::default(),
                focus,
            });
        }
        *state = next;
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
        state.status = match fields.parse() {
            Ok((target, _)) => {
                if !state.name_edited {
                    state.name = format!("Relay {}", &target.id[6..14]);
                }
                if let Some(entry) = self
                    .model
                    .client_settings()
                    .daemons
                    .iter()
                    .find(|e| e.transport.id() == target.id)
                {
                    if entry.transport == (RemoteTransport::Relay { target }) {
                        ProbeStatus::Error(ALREADY_ADDED_MESSAGE.into())
                    } else {
                        ProbeStatus::Error("Daemon key or Relay address changed. Verify the key before pairing again.".into())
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
        [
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
        .collect()
    }
}
