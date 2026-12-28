use super::{Draft, ZainoShell};
use crate::daemon_client::DaemonClient;
use crate::theme::unit;
use crate::ui::components::{Button, button as shared_button};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::{Context, PathPromptOptions};
use gpui::{
    Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    Window, div,
};
use std::{io::Read as _, path::PathBuf, sync::Arc};
use zaino_protocol::SessionDto;

impl ZainoShell {
    pub(super) fn attachment_button(
        session: &SessionDto,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let target = session.id.clone();
        let (selector, label) = draft.attachment.button_label();
        let mut button = shared_button(selector, Button::Quiet, true, window, cx);
        if let Attachment::Ready(_, _, Some(preview)) = &draft.attachment {
            use gpui::StyledImage as _;
            button = button.child(
                div()
                    .debug_selector(|| "session-image-preview".into())
                    .size(unit(24.0))
                    .child(
                        gpui::img(preview.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    ),
            );
        }
        button
            .debug_selector(move || selector.into())
            .child(label)
            .on_click(cx.listener(move |shell, _, _, cx| shell.pick_attachment(&target, cx)))
    }

    fn pick_attachment(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        if matches!(draft.attachment, Attachment::Uploading) || draft.sending {
            return;
        }
        draft.prompt_id = None;
        if matches!(draft.attachment, Attachment::Ready(..)) {
            draft.attachment = Attachment::Empty;
            cx.notify();
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let rt = self.tokio_rt.clone();
        let id = id.to_owned();
        draft.attachment = Attachment::Uploading;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => rt
                    .spawn(upload(client, id.clone(), paths.remove(0)))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(std::convert::identity)
                    .map(Some),
                Ok(Err(e)) => Err(e.to_string()),
                _ => Ok(None),
            };
            drop(this.update(cx, |shell, cx| {
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) {
                    draft.attachment = Attachment::Empty;
                    match result {
                        Ok(Some(attachment)) => draft.attachment = attachment,
                        Ok(None) => {}
                        Err(message) => shell.show_toast(message, true, cx),
                    }
                    cx.notify();
                }
            }));
        })
        .detach();
    }
}

async fn upload(
    client: Arc<dyn DaemonClient>,
    session_id: String,
    path: PathBuf,
) -> Result<Attachment, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid file name")?
        .to_owned();
    let image = zaino_protocol::upload::image_type(&name);
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("txt") => "text/plain",
        Some("md") => "text/markdown",
        _ => image
            .ok_or("Select a .txt, .md, PNG, JPEG, GIF or WebP file.")?
            .mime_type(),
    };
    let bytes = tokio::task::spawn_blocking(move || {
        if !path.symlink_metadata()?.is_file() {
            return Err(std::io::Error::other("Select a regular file"));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(10 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
        return Err("Select a nonempty file up to 10 MiB.".to_owned());
    }
    let (bytes, preview) = if let Some(media) = image {
        let loaded = tokio::task::spawn_blocking(move || {
            super::super::agent_images::decode_image_bytes(bytes, media)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|_| "Invalid image. Check the file type and dimensions.")?;
        (loaded.bytes, Some(loaded.first_frame))
    } else {
        (Arc::new(bytes), None)
    };
    let mut offset = 0;
    for data in bytes.chunks(256 * 1024) {
        let reply = client
            .session_upload(zaino_protocol::upload::Chunk {
                name: name.clone(),
                session_id: session_id.clone(),
                mime: mime.to_owned(),
                offset,
                total: bytes.len(),
                data: STANDARD.encode(data),
            })
            .await
            .map_err(|e| e.to_string())?;
        offset += data.len();
        if let Some(path) = reply.path
            && offset == bytes.len()
        {
            return Ok(Attachment::Ready(name, path, preview));
        }
    }
    Err("Upload incomplete".to_owned())
}
#[derive(Default)]
pub(super) enum Attachment {
    #[default]
    Empty,
    Uploading,
    Ready(String, String, Option<Arc<gpui::RenderImage>>),
}

impl Attachment {
    pub(super) fn files(&self) -> Vec<zaino_protocol::upload::PromptAttachment> {
        match self {
            Self::Ready(name, path, _) => vec![zaino_protocol::upload::PromptAttachment {
                name: name.clone(),
                path: path.clone(),
            }],
            Self::Empty | Self::Uploading => Vec::new(),
        }
    }

    pub(super) fn is_image(&self) -> bool {
        matches!(self, Self::Ready(_, _, Some(_)))
    }

    fn button_label(&self) -> (&'static str, String) {
        match self {
            Attachment::Empty => ("session-attach", "+".to_owned()),
            Attachment::Uploading => ("session-attach", "Uploading…".to_owned()),
            Attachment::Ready(name, ..) => (
                "session-attached",
                format!("{} ×", name.chars().take(18).collect::<String>()),
            ),
        }
    }
}
