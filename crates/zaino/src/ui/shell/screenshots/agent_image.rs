use super::Setup;
use crate::daemon_client::{DaemonClient, MockDaemonClient};
use zaino_protocol::{
    HarnessKind, ImageMediaType, SessionCreateParams, SessionEventEnvelope, SessionEventKind,
    SessionStateKind, WorkspaceAddParams,
};

fn demo_screenshot_png() -> anyhow::Result<Vec<u8>> {
    let width = 640u32;
    let height = 400u32;
    let mut img =
        image::RgbaImage::from_pixel(width, height, image::Rgba([0x10, 0x10, 0x11, 0xff]));
    // Draw a subtle dark mock window layout resembling a Session capture.
    for x in 0..140u32 {
        for y in 0..height {
            img.put_pixel(x, y, image::Rgba([0x0c, 0x0c, 0x0d, 0xff]));
        }
    }
    for y in [48u32, 82, 116, 150, 210, 244, 278] {
        for x in 18..118u32 {
            for dy in 0..10u32 {
                if y + dy < height {
                    img.put_pixel(x, y + dy, image::Rgba([0x24, 0x24, 0x27, 0xff]));
                }
            }
        }
    }
    // Message card & composer bar on the right.
    for x in 190..590u32 {
        for y in 60..140u32 {
            img.put_pixel(x, y, image::Rgba([0x19, 0x19, 0x1c, 0xff]));
        }
        for y in 165..225u32 {
            img.put_pixel(x, y, image::Rgba([0x14, 0x14, 0x16, 0xff]));
        }
        for y in 310..370u32 {
            img.put_pixel(x, y, image::Rgba([0x16, 0x16, 0x18, 0xff]));
        }
    }
    // Accent pill highlight.
    for x in 205..285u32 {
        for y in 325..345u32 {
            img.put_pixel(x, y, image::Rgba([0x8b, 0x7c, 0xff, 0xff]));
        }
    }
    // Border line separating sidebar.
    for y in 0..height {
        img.put_pixel(140, y, image::Rgba([0x24, 0x24, 0x27, 0xff]));
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

pub(super) async fn populate_agent_image(client: &MockDaemonClient) -> anyhow::Result<String> {
    let now = crate::model::progress::now_epoch_ms();
    let ws = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/zaino".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let session_id = client
        .session_create(SessionCreateParams {
            workspace_id: ws.id,
            title: Some("Screenshot from agent".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await?
        .session
        .id;
    client.set_session_updated_at_ms(&session_id, now.saturating_sub(60 * 1000));

    let png = demo_screenshot_png()?;
    let byte_len = png.len() as u64;
    let image_id = "img-demo-session-view".to_owned();
    client.set_session_image(&session_id, &image_id, ImageMediaType::Png, png);

    client.record_session_event(SessionEventEnvelope {
        session_id: session_id.clone(),
        seq: 1,
        timestamp_ms: 1_700_000_000_000,
        event: SessionEventKind::AgentMessageChunk {
            text: "The new Session view is ready. This is how it looks at 1280 × 800:".into(),
        },
    });
    client.record_session_event(SessionEventEnvelope {
        session_id: session_id.clone(),
        seq: 2,
        timestamp_ms: 1_700_000_000_001,
        event: SessionEventKind::AgentImageAttached {
            image_id,
            name: "session-view.png".into(),
            caption: Some("session-view.png".into()),
            media_type: ImageMediaType::Png,
            width: 640,
            height: 400,
            byte_len,
        },
    });
    client.record_session_event(SessionEventEnvelope {
        session_id: session_id.clone(),
        seq: 3,
        timestamp_ms: 1_700_000_000_002,
        event: SessionEventKind::AgentMessageChunk {
            text: "The spacing between the grey lines is smaller now. Is it right for you?".into(),
        },
    });
    client.set_session_state(&session_id, SessionStateKind::Idle);
    Ok(session_id)
}

pub(super) fn capture_agent_image_shots(
    session_id: &str,
    shot: &mut impl FnMut(&str, &Setup<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    shot("448-agent-image", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(session_id, false));
    })?;
    shot("448-agent-image-lightbox", &|s, w, cx| {
        s.open_image_lightbox(
            session_id.to_owned(),
            super::super::workspaces::session::agent_images::AgentImageRow {
                image_id: "img-demo-session-view".to_owned(),
                name: "session-view.png".into(),
                caption: Some("session-view.png".into()),
                media_type: ImageMediaType::Png,
                width: 640,
                height: 400,
            },
            w,
            cx,
        );
    })?;
    Ok(())
}
