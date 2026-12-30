use super::*;
use crate::{
    theme::unit,
    ui::components::{Button, button, card},
};
use qrcode::QrCode;
use zaino_protocol::relay::{PairedClient, RelayAction};

#[derive(Default)]
pub(super) struct Panel {
    busy: bool,
    clients: Option<Vec<PairedClient>>,
    invitation: Option<(String, Arc<QrCode>)>,
}

impl SettingsPage {
    fn manage_relay(&mut self, action: RelayAction, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.relay.busy {
            return;
        }
        self.relay.busy = true;
        self.relay.invitation = None;
        cx.notify();
        let revoking = matches!(action, RelayAction::Revoke { .. });
        let task = self.rt.spawn(async move {
            let response = client
                .relay_manage(action)
                .await
                .map_err(|e| e.to_string())?;
            let invitation = response
                .uri
                .map(|uri| {
                    let qr = QrCode::new(&uri)
                        .map_err(|_| "Invitation too long for a QR code".to_owned())?;
                    Ok::<_, String>((uri, Arc::new(qr)))
                })
                .transpose()?;
            Ok::<_, String>((response.clients, invitation))
        });
        let owner = self.client.clone();
        cx.spawn(async move |this, cx| {
            let outcome = task
                .await
                .unwrap_or_else(|_| Err("Relay request stopped".into()));
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .zip(owner.as_ref())
                    .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
                {
                    return;
                }
                page.relay.busy = false;
                match outcome {
                    Ok((clients, invitation)) => {
                        page.relay.clients = Some(clients);
                        page.relay.invitation = invitation;
                    }
                    Err(message) => {
                        Self::emit_toast(message, true, cx);
                        if revoking {
                            page.manage_relay(RelayAction::List, cx);
                        }
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn relay_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let enabled = self.client.is_some() && !self.relay.busy;
        let mut panel = card("Relay").child(
            div()
                .flex()
                .gap(unit(8.))
                .child(
                    button("relay-list", Button::Bordered, enabled, window, cx)
                        .debug_selector(|| "relay-list".into())
                        .on_click(
                            cx.listener(|page, _, _, cx| page.manage_relay(RelayAction::List, cx)),
                        )
                        .child("List Clients"),
                )
                .child(
                    button("relay-pair", Button::Bordered, enabled, window, cx)
                        .debug_selector(|| "relay-pair".into())
                        .on_click(
                            cx.listener(|page, _, _, cx| page.manage_relay(RelayAction::Pair, cx)),
                        )
                        .child("Pair Client"),
                ),
        );
        if let Some(clients) = &self.relay.clients {
            if clients.is_empty() {
                panel = panel.child("No paired Clients");
            }
            for (index, client) in clients.iter().enumerate() {
                let id = client.id.clone();
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(8.))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .child(client.name.as_str().to_owned()),
                        )
                        .child(div().text_size(unit(11.)).child(id.clone()))
                        .child(
                            button(
                                gpui::ElementId::named_usize("relay-revoke", index),
                                Button::Bordered,
                                enabled,
                                window,
                                cx,
                            )
                            .debug_selector(move || format!("relay-revoke-{index}"))
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.manage_relay(RelayAction::Revoke { client: id.clone() }, cx);
                            }))
                            .child("Revoke"),
                        ),
                );
            }
        }
        if let Some((uri, code)) = &self.relay.invitation {
            let lines = uri
                .chars()
                .enumerate()
                .fold(String::new(), |mut text, (i, c)| {
                    if i > 0 && i % 52 == 0 {
                        text.push('\n');
                    }
                    text.push(c);
                    text
                });
            panel = panel
                .child("Use once within 5 minutes. A new invitation replaces this one.")
                .child(
                    button("relay-copy", Button::Bordered, true, window, cx)
                        .debug_selector(|| "relay-copy".into())
                        .on_click({
                            let text = uri.clone();
                            move |_, _, cx| {
                                cx.write_clipboard(
                                    gpui::ClipboardKind::Standard,
                                    gpui::ClipboardItem::new_string(text.clone()),
                                );
                            }
                        })
                        .child("Copy URI"),
                )
                .child(
                    div()
                        .debug_selector(|| "relay-qr".into())
                        .child(qr_view(code.clone())),
                )
                .child(div().text_size(unit(11.)).child(lines));
        }
        panel
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "QR grid coordinates up to 177 fit exactly in f32"
)]
fn qr_view(code: Arc<QrCode>) -> impl IntoElement {
    use gpui::{Bounds, canvas, fill, point, px, size};
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let width = code.width();
            let side = f32::from(bounds.size.width);
            let scale = (side / (width + 8) as f32).floor().max(1.);
            let padding = ((side - width as f32 * scale) / 2.).floor();
            window.paint_quad(fill(bounds, colors::TEXT.to_hsla()));
            for y in 0..width {
                for x in 0..width {
                    if code[(x, y)] == qrcode::Color::Dark {
                        let origin = bounds.origin
                            + point(
                                px(padding + x as f32 * scale),
                                px(padding + y as f32 * scale),
                            );
                        window.paint_quad(fill(
                            Bounds::new(origin, size(px(scale), px(scale))),
                            colors::BG_WINDOW.to_hsla(),
                        ));
                    }
                }
            }
        },
    )
    .size(unit(320.))
}
