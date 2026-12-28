//! Client-side loading, caching, inline rendering, and lightbox for agent-attached images.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;

use std::time::Duration;

use base64::Engine as _;
use gpui::{
    AnyElement, ClipboardItem, ClipboardKind, Context, FocusHandle, Image, ImageFormat, ImageFrame,
    InteractiveElement as _, IntoElement as _, ObjectFit, ParentElement as _, RenderImage,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, div, img,
};
use image::{AnimationDecoder as _, RgbaImage};
use zaino_protocol::{
    ImageMediaType, MAX_IMAGE_BYTES, MAX_IMAGE_CHUNK_BYTES, SessionImageReadParams, fit_image_size,
};

use crate::daemon_client::DaemonClient;
use crate::theme::{colors, unit};
use crate::ui::shell::ZainoShell;

/// Maximum inline width of an agent-attached image in pixels (`DESIGN.md` §17.2).
pub(super) const INLINE_MAX_WIDTH: f32 = 480.0;
/// Maximum inline height of an agent-attached image in pixels (`DESIGN.md` §17.2).
pub(super) const INLINE_MAX_HEIGHT: f32 = 360.0;

pub(super) type ImageCacheKey = (String, String);

#[derive(Clone)]
pub(in crate::ui::shell) struct AgentImageRow {
    pub(in crate::ui::shell) image_id: String,
    pub(in crate::ui::shell) name: SharedString,
    pub(in crate::ui::shell) caption: Option<SharedString>,
    pub(in crate::ui::shell) media_type: ImageMediaType,
    pub(in crate::ui::shell) width: u32,
    pub(in crate::ui::shell) height: u32,
}

impl AgentImageRow {
    pub(super) fn label(&self) -> SharedString {
        self.caption
            .as_ref()
            .filter(|text| !text.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| self.name.clone())
    }
}

pub(in crate::ui::shell) struct LoadedImage {
    decoded_bytes: u64,
    pub(super) bytes: Arc<Vec<u8>>,
    pub(super) clipboard_image: Arc<Image>,
    pub(super) animated: Arc<RenderImage>,
    pub(super) first_frame: Arc<RenderImage>,
}

pub(in crate::ui::shell) enum CachedImage {
    Loading,
    Loaded(LoadedImage),
    Failed { reason: SharedString },
}

pub(in crate::ui::shell) struct ImageLightbox {
    pub(in crate::ui::shell) session_id: String,
    pub(in crate::ui::shell) image: AgentImageRow,
    pub(super) focus: FocusHandle,
}

#[derive(Default)]
pub(in crate::ui::shell) struct AgentImageCache {
    pub(in crate::ui::shell) visible: Rc<RefCell<HashSet<ImageCacheKey>>>,
    over_budget: bool,
    order: std::collections::VecDeque<ImageCacheKey>,
    pub(super) entries: HashMap<ImageCacheKey, CachedImage>,
    pub(in crate::ui::shell) lightbox: Option<ImageLightbox>,
}

impl AgentImageCache {
    pub(super) fn retain_sessions(&mut self, keep: impl Fn(&str) -> bool) {
        self.entries.retain(|(id, _), _| keep(id));
        self.order.retain(|(id, _)| keep(id));
        self.visible.borrow_mut().retain(|(id, _)| keep(id));
        if self
            .lightbox
            .as_ref()
            .is_some_and(|open| !keep(&open.session_id))
        {
            self.lightbox = None;
        }
    }

    pub(in crate::ui::shell) fn get(
        &self,
        session_id: &str,
        image_id: &str,
    ) -> Option<&CachedImage> {
        self.entries
            .get(&(session_id.to_owned(), image_id.to_owned()))
    }

    pub(super) fn insert_loaded(
        &mut self,
        session_id: String,
        image_id: String,
        loaded: LoadedImage,
    ) {
        let key = (session_id, image_id);
        self.order.push_back(key.clone());
        self.entries.insert(key, CachedImage::Loaded(loaded));
        self.trim();
    }

    pub(in crate::ui::shell) fn begin_frame(&mut self, cx: &mut Context<ZainoShell>) {
        self.visible.borrow_mut().clear();
        if self.over_budget {
            let shell = cx.weak_entity();
            cx.defer(move |cx| {
                drop(shell.update(cx, |shell, _| shell.workspace_shell.sessions.images.trim()));
            });
        }
    }

    fn trim(&mut self) {
        const BUDGET: u64 = 256 * 1024 * 1024;
        let mut total = self
            .entries
            .values()
            .filter_map(|entry| match entry {
                CachedImage::Loaded(image) => Some(image.decoded_bytes),
                _ => None,
            })
            .sum::<u64>();
        let visible = self.visible.borrow();
        self.order.retain(|key| {
            if total <= BUDGET
                || visible.contains(key)
                || self
                    .lightbox
                    .as_ref()
                    .is_some_and(|open| open.session_id == key.0 && open.image.image_id == key.1)
            {
                return true;
            }
            if let Some(CachedImage::Loaded(old)) = self.entries.remove(key) {
                total -= old.decoded_bytes;
            }
            false
        });
        self.over_budget = total > BUDGET;
    }

    pub(super) fn insert_failed(&mut self, session_id: String, image_id: String, reason: String) {
        self.entries.insert(
            (session_id, image_id),
            CachedImage::Failed {
                reason: reason.into(),
            },
        );
    }

    pub(super) fn mark_loading(&mut self, session_id: &str, image_id: &str) -> bool {
        let key = (session_id.to_owned(), image_id.to_owned());
        if self.entries.contains_key(&key) {
            return false;
        }
        self.entries.insert(key, CachedImage::Loading);
        true
    }
}

fn to_gpui_format(media: ImageMediaType) -> ImageFormat {
    match media {
        ImageMediaType::Png => ImageFormat::PNG,
        ImageMediaType::Jpeg => ImageFormat::JPEG,
        ImageMediaType::Webp => ImageFormat::WEBP,
        ImageMediaType::Gif => ImageFormat::GIF,
    }
}

fn rgba_to_bgra(mut frame: RgbaImage) -> RgbaImage {
    let (pixels, _) = frame.as_chunks_mut::<4>();
    for pixel in pixels {
        pixel.swap(0, 2);
    }
    frame
}

fn limit_decoder(decoder: &mut impl image::ImageDecoder) -> Result<u64, String> {
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels > 40_000_000 {
        return Err("Image exceeds 40 megapixels.".into());
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits.max_image_width = Some(zaino_protocol::MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(zaino_protocol::MAX_IMAGE_DIMENSION);
    decoder.set_limits(limits).map_err(|err| err.to_string())?;
    Ok(pixels)
}

pub(super) fn decode_image_bytes(
    bytes: Vec<u8>,
    media_type: ImageMediaType,
) -> Result<LoadedImage, String> {
    if bytes.is_empty() {
        return Err("Image file is empty.".to_owned());
    }
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err("Image exceeds the 10 MB limit.".to_owned());
    }
    let pixels;
    let frames: Vec<ImageFrame> = if media_type == ImageMediaType::Gif {
        let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(&bytes))
            .map_err(|err| format!("Cannot decode GIF: {err}"))?;
        pixels = limit_decoder(&mut decoder)?;
        let mut out = Vec::new();
        for (index, frame) in decoder.into_frames().enumerate() {
            if index >= 120 || (index as u64 + 1) * pixels * 4 > 160_000_000 {
                out.truncate(1);
                break;
            }
            let frame = frame.map_err(|err| format!("Cannot decode GIF frame: {err}"))?;
            let (numer, denom) = frame.delay().numer_denom_ms();
            let delay_ms = if denom == 0 {
                100
            } else {
                u64::from(numer) / u64::from(denom)
            };
            let bgra = rgba_to_bgra(frame.into_buffer());
            let (w, h) = bgra.dimensions();
            let img_frame =
                ImageFrame::from_bgra(w, h, bgra.into_raw(), Duration::from_millis(delay_ms))
                    .map_err(|err| format!("Invalid GIF frame: {err}"))?;
            out.push(img_frame);
        }
        out
    } else {
        let format = match media_type {
            ImageMediaType::Png => image::ImageFormat::Png,
            ImageMediaType::Jpeg => image::ImageFormat::Jpeg,
            ImageMediaType::Webp => image::ImageFormat::WebP,
            ImageMediaType::Gif => image::ImageFormat::Gif,
        };
        let mut decoder = image::ImageReader::with_format(Cursor::new(&bytes), format)
            .into_decoder()
            .map_err(|err| format!("Cannot read image header: {err}"))?;
        pixels = limit_decoder(&mut decoder)?;
        let image = image::DynamicImage::from_decoder(decoder)
            .map_err(|err| format!("Cannot decode image: {err}"))?;
        let bgra = rgba_to_bgra(image.into_rgba8());
        let (w, h) = bgra.dimensions();
        vec![
            ImageFrame::from_bgra(w, h, bgra.into_raw(), Duration::ZERO)
                .map_err(|err| format!("Invalid image frame: {err}"))?,
        ]
    };
    let decoded_bytes = pixels * 4 * frames.len() as u64;
    let first = frames
        .first()
        .cloned()
        .ok_or_else(|| "Image has no frames.".to_owned())?;
    let first_frame = Arc::new(RenderImage::from_frames(vec![first]));
    let animated = if frames.len() == 1 {
        Arc::clone(&first_frame)
    } else {
        Arc::new(RenderImage::from_frames(frames))
    };
    let clipboard_image = Arc::new(Image::from_bytes(to_gpui_format(media_type), bytes.clone()));
    Ok(LoadedImage {
        decoded_bytes,
        bytes: Arc::new(bytes),
        clipboard_image,
        animated,
        first_frame,
    })
}

pub(super) async fn fetch_and_decode(
    client: Arc<dyn DaemonClient>,
    session_id: String,
    image_id: String,
    _expected_media: ImageMediaType,
) -> Result<LoadedImage, String> {
    let mut offset = 0u64;
    let mut raw = Vec::new();
    let mut media_type;
    loop {
        let chunk = client
            .session_image_read(SessionImageReadParams {
                session_id: session_id.clone(),
                image_id: image_id.clone(),
                offset,
                length: u32::try_from(MAX_IMAGE_CHUNK_BYTES).unwrap_or(512 * 1024),
            })
            .await
            .map_err(|err| err.to_string())?;
        media_type = chunk.media_type;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(chunk.data_base64)
            .map_err(|_| "Corrupt image chunk encoding.".to_owned())?;
        if (raw.len() as u64).saturating_add(decoded.len() as u64) > MAX_IMAGE_BYTES {
            return Err("Image exceeds the 10 MB limit.".to_owned());
        }
        offset = offset.saturating_add(decoded.len() as u64);
        raw.extend(decoded);
        if !chunk.has_more {
            break;
        }
        if offset == 0 {
            return Err("Image stream made no progress.".to_owned());
        }
    }
    tokio::task::spawn_blocking(move || decode_image_bytes(raw, media_type))
        .await
        .map_err(|err| err.to_string())?
}

pub(super) fn request_image_load(
    shell: &mut ZainoShell,
    session_id: String,
    image: &AgentImageRow,
    cx: &mut Context<ZainoShell>,
) {
    if !shell
        .workspace_shell
        .sessions
        .images
        .mark_loading(&session_id, &image.image_id)
    {
        return;
    }
    let Some(client) = shell.client.clone() else {
        shell.workspace_shell.sessions.images.insert_failed(
            session_id,
            image.image_id.clone(),
            "Daemon is offline.".to_owned(),
        );
        return;
    };
    let image_id = image.image_id.clone();
    let media_type = image.media_type;
    let load_session_id = session_id.clone();
    let load_image_id = image_id.clone();
    let task = shell.tokio_rt.spawn(async move {
        fetch_and_decode(client, load_session_id, load_image_id, media_type).await
    });
    cx.spawn(async move |this, cx| {
        let result = task.await.unwrap_or_else(|err| Err(err.to_string()));
        drop(this.update(cx, |shell, cx| {
            if !matches!(
                shell
                    .workspace_shell
                    .sessions
                    .images
                    .get(&session_id, &image_id),
                Some(CachedImage::Loading)
            ) {
                return;
            }
            match result {
                Ok(loaded) => {
                    shell
                        .workspace_shell
                        .sessions
                        .images
                        .insert_loaded(session_id, image_id, loaded);
                }
                Err(reason) => {
                    shell
                        .workspace_shell
                        .sessions
                        .images
                        .insert_failed(session_id, image_id, reason);
                }
            }
            cx.notify();
        }));
    })
    .detach();
}

pub(super) fn render_inline_image(
    session_id: &str,
    image: &AgentImageRow,
    cached: Option<&CachedImage>,
    reduce_motion: bool,
    shell: &gpui::WeakEntity<ZainoShell>,
) -> AnyElement {
    let label = image.label();
    let (w, h) = fit_image_size(
        image.width,
        image.height,
        INLINE_MAX_WIDTH,
        INLINE_MAX_HEIGHT,
    );
    match cached {
        Some(CachedImage::Failed { reason }) => div()
            .text_size(unit(11.5))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(format!("{}: {}", image.name, reason))
            .into_any_element(),
        Some(CachedImage::Loaded(loaded)) => {
            let source = if reduce_motion {
                Arc::clone(&loaded.first_frame)
            } else {
                Arc::clone(&loaded.animated)
            };
            let open_session = session_id.to_owned();
            let open_image = image.clone();
            let open_shell = shell.clone();
            let key_session = session_id.to_owned();
            let key_image = image.clone();
            let key_shell = shell.clone();
            let element_id = SharedString::from(format!("agent-image-{}", image.image_id));
            div()
                .flex()
                .flex_col()
                .gap(unit(6.0))
                .child(
                    div()
                        .id(element_id)
                        .debug_selector(|| "agent-inline-image".to_owned())
                        .w(unit(w))
                        .h(unit(h))
                        .rounded(unit(12.0))
                        .border_1()
                        .border_color(colors::BORDER_CARD.to_hsla())
                        .bg(colors::BG_CARD.to_hsla())
                        .overflow_hidden()
                        .cursor_pointer()
                        .focusable()
                        .on_click(move |_, window, cx| {
                            drop(open_shell.update(cx, |shell, cx| {
                                shell.open_image_lightbox(
                                    open_session.clone(),
                                    open_image.clone(),
                                    window,
                                    cx,
                                );
                            }));
                        })
                        .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.key == "enter" {
                                drop(key_shell.update(cx, |shell, cx| {
                                    shell.open_image_lightbox(
                                        key_session.clone(),
                                        key_image.clone(),
                                        window,
                                        cx,
                                    );
                                }));
                            }
                        })
                        .child(img(source).w_full().h_full().object_fit(ObjectFit::Contain)),
                )
                .child(
                    div()
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(label),
                )
                .into_any_element()
        }
        Some(CachedImage::Loading) | None => div()
            .flex()
            .flex_col()
            .gap(unit(6.0))
            .child(
                div()
                    .w(unit(w))
                    .h(unit(h))
                    .rounded(unit(12.0))
                    .border_1()
                    .border_color(colors::BORDER_CARD.to_hsla())
                    .bg(colors::BG_CARD.to_hsla()),
            )
            .child(
                div()
                    .text_size(unit(11.5))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(label),
            )
            .into_any_element(),
    }
}

pub(in crate::ui::shell) fn render_lightbox(
    lightbox: &ImageLightbox,
    cached: Option<&CachedImage>,
    reduce_motion: bool,
    cx: &Context<ZainoShell>,
) -> AnyElement {
    let label = lightbox.image.label();
    let image_content: AnyElement = match cached {
        Some(CachedImage::Loaded(loaded)) => {
            let source = if reduce_motion {
                Arc::clone(&loaded.first_frame)
            } else {
                Arc::clone(&loaded.animated)
            };
            img(source)
                .max_w(unit(1080.0))
                .max_h(unit(640.0))
                .object_fit(ObjectFit::Contain)
                .rounded(unit(12.0))
                .border_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .into_any_element()
        }
        Some(CachedImage::Failed { reason }) => div()
            .text_size(unit(13.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(format!("{}: {}", lightbox.image.name, reason))
            .into_any_element(),
        Some(CachedImage::Loading) | None => div()
            .w(unit(320.0))
            .h(unit(200.0))
            .rounded(unit(12.0))
            .bg(colors::BG_CARD.to_hsla())
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .into_any_element(),
    };

    div()
        .id("agent-image-lightbox")
        .track_focus(&lightbox.focus)
        .absolute()
        .inset_0()
        .bg(colors::IMAGE_SCRIM.to_rgba())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(unit(12.0))
        .p(unit(24.0))
        .on_key_down(cx.listener(|shell, event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" {
                shell.close_image_lightbox(cx);
                cx.stop_propagation();
            }
        }))
        .on_click(cx.listener(|shell, _, _, cx| {
            shell.close_image_lightbox(cx);
        }))
        .child(
            div()
                .id("agent-image-lightbox-body")
                .flex()
                .flex_col()
                .items_center()
                .gap(unit(12.0))
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(image_content)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(12.0))
                        .child(
                            div()
                                .text_size(unit(12.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(label),
                        )
                        .child(
                            div()
                                .id("agent-image-copy")
                                .px(unit(12.0))
                                .py(unit(6.0))
                                .rounded(unit(8.0))
                                .bg(colors::BG_RAISED.to_hsla())
                                .border_1()
                                .border_color(colors::BORDER_STRONG.to_hsla())
                                .text_size(unit(12.0))
                                .text_color(colors::TEXT_BODY.to_hsla())
                                .cursor_pointer()
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.copy_lightbox_image(cx);
                                }))
                                .child("Copy"),
                        )
                        .child(
                            div()
                                .id("agent-image-save")
                                .px(unit(12.0))
                                .py(unit(6.0))
                                .rounded(unit(8.0))
                                .bg(colors::BG_RAISED.to_hsla())
                                .border_1()
                                .border_color(colors::BORDER_STRONG.to_hsla())
                                .text_size(unit(12.0))
                                .text_color(colors::TEXT_BODY.to_hsla())
                                .cursor_pointer()
                                .on_click(cx.listener(|shell, _, window, cx| {
                                    shell.save_lightbox_image(window, cx);
                                }))
                                .child("Save"),
                        ),
                ),
        )
        .into_any_element()
}

pub(super) fn copy_image_to_clipboard(loaded: &LoadedImage, cx: &mut Context<ZainoShell>) {
    cx.write_clipboard(
        ClipboardKind::Standard,
        ClipboardItem::new_image(&loaded.clipboard_image),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_gif_keeps_only_the_first_frame() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for _ in 0..121 {
                encoder
                    .encode_frame(image::Frame::new(RgbaImage::new(1, 1)))
                    .expect("gif");
            }
        }
        let loaded = decode_image_bytes(bytes, ImageMediaType::Gif).expect("decode");
        assert!(Arc::ptr_eq(&loaded.animated, &loaded.first_frame));
    }

    #[test]
    fn refuses_large_png_before_reading_pixels() {
        let mut bytes = tiny_png();
        bytes[16..24].copy_from_slice(&[0, 0, 31, 64, 0, 0, 19, 137]);
        bytes[29..33].copy_from_slice(&[247, 182, 136, 252]);
        assert_eq!(
            decode_image_bytes(bytes, ImageMediaType::Png)
                .err()
                .as_deref(),
            Some("Image exceeds 40 megapixels.")
        );
    }

    #[test]
    fn visible_images_survive_pressure_until_scrolled_away() {
        let mut cache = AgentImageCache::default();
        for id in ["a", "b"] {
            cache.visible.borrow_mut().insert(("s".into(), id.into()));
            cache.insert_loaded("s".into(), id.into(), large_image());
        }
        for id in ["a", "b"] {
            assert!(!cache.mark_loading("s", id));
        }
        cache.visible.borrow_mut().clear();
        cache.trim();
        assert!(cache.mark_loading("s", "a"));
    }

    #[gpui::test]
    fn lightbox_image_survives_pressure(app: &mut gpui::TestAppContext) {
        let mut cache = AgentImageCache::default();
        cache.insert_loaded("s".into(), "a".into(), large_image());
        cache.lightbox = Some(ImageLightbox {
            session_id: "s".into(),
            image: AgentImageRow {
                image_id: "a".into(),
                name: "a.png".into(),
                caption: None,
                media_type: ImageMediaType::Png,
                width: 4,
                height: 4,
            },
            focus: app.update(|cx| cx.focus_handle()),
        });
        cache.insert_loaded("s".into(), "b".into(), large_image());
        assert!(matches!(cache.get("s", "a"), Some(CachedImage::Loaded(_))));
    }

    fn large_image() -> LoadedImage {
        let mut image = decode_image_bytes(tiny_png(), ImageMediaType::Png).expect("decode");
        image.decoded_bytes = 140 * 1024 * 1024;
        image
    }

    #[test]
    fn decoded_cache_releases_old_images_for_reload() {
        let mut bytes = Cursor::new(Vec::new());
        RgbaImage::new(2048, 2048)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .expect("encode");
        let loaded = decode_image_bytes(bytes.into_inner(), ImageMediaType::Png).expect("decode");
        let mut cache = AgentImageCache::default();
        for index in 0..17 {
            let id = index.to_string();
            assert!(cache.mark_loading("session", &id));
            cache.insert_loaded(
                "session".into(),
                id,
                LoadedImage {
                    decoded_bytes: loaded.decoded_bytes,
                    bytes: Arc::clone(&loaded.bytes),
                    clipboard_image: Arc::clone(&loaded.clipboard_image),
                    animated: Arc::clone(&loaded.animated),
                    first_frame: Arc::clone(&loaded.first_frame),
                },
            );
        }
        assert!(cache.get("session", "16").is_some());
        assert!(cache.mark_loading("session", "0"));
    }

    fn tiny_png() -> Vec<u8> {
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([20, 120, 220, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    #[test]
    fn decodes_valid_png_and_rejects_corrupt_bytes() {
        let decoded = decode_image_bytes(tiny_png(), ImageMediaType::Png).expect("decode");
        assert_eq!(
            decoded.animated.size(0),
            gpui::size(gpui::DevicePixels(4), gpui::DevicePixels(4))
        );
        assert!(decode_image_bytes(b"not an image".to_vec(), ImageMediaType::Png).is_err());
    }
}
