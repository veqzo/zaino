//! Inline Markdown run layout, per-span font styling, selection, and link clicks.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Font, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement as _, InteractiveText, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, TextLayout, TextRun, UnderlineStyle,
    Window, div, relative,
};

use super::{MarkdownActions, MarkdownSelection};
use crate::assets::FontFamilies;
use crate::model::agent_config::markdown::{FileRef, InlineSpan, is_allowed_web_url};
use crate::theme::{colors, unit};
use crate::ui::selection::{Part, SelectableText};
use zaino_protocol::escape_terminal_text;

const INLINE_CODE_SCALE: f32 = 0.92;

#[derive(Debug, Clone, PartialEq, Eq)]
struct InlinePiece {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    link: Option<String>,
    file_link: Option<FileRef>,
}

fn inline_pieces(spans: &[InlineSpan]) -> Vec<InlinePiece> {
    let mut pieces = Vec::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        if span.code {
            pieces.push(InlinePiece {
                text: span.text.clone(),
                bold: span.bold,
                italic: span.italic,
                code: true,
                link: span.link.clone(),
                file_link: span.file_link.clone(),
            });
            continue;
        }
        let mut start = 0;
        for (index, ch) in span.text.char_indices() {
            if ch.is_whitespace() {
                let end = index + ch.len_utf8();
                push_inline_piece(&mut pieces, &span.text[start..end], span);
                start = end;
            }
        }
        if start < span.text.len() {
            push_inline_piece(&mut pieces, &span.text[start..], span);
        }
    }
    pieces
}

fn push_inline_piece(pieces: &mut Vec<InlinePiece>, text: &str, span: &InlineSpan) {
    if text.is_empty() {
        return;
    }
    pieces.push(InlinePiece {
        text: text.to_owned(),
        bold: span.bold,
        italic: span.italic,
        code: false,
        link: span.link.clone(),
        file_link: span.file_link.clone(),
    });
}

fn inline_piece_size(base_size: f32, code: bool) -> f32 {
    if code {
        base_size * INLINE_CODE_SCALE
    } else {
        base_size
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "inline renderer supports both selectable message blocks and interactive link tokens"
)]
pub(super) fn render_inline(
    id: &str,
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    base_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    line_height: f32,
    selection: Option<&MarkdownSelection>,
    part: usize,
    actions: &MarkdownActions,
) -> AnyElement {
    if let Some(sel) = selection {
        return render_selectable_inline(
            id,
            spans,
            fonts,
            base_size,
            weight,
            color,
            line_height,
            sel,
            part,
            actions,
        );
    }

    let link_color = colors::ACCENT_TEXT.to_hsla();
    let mut container = div().flex().flex_wrap().items_baseline();
    for (index, piece) in inline_pieces(spans).into_iter().enumerate() {
        let size = inline_piece_size(base_size, piece.code);
        let family = if piece.code || piece.file_link.is_some() {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        };
        let web_url = piece.link.filter(|url| is_allowed_web_url(url));
        let file_link = piece.file_link;
        let is_link = web_url.is_some() || file_link.is_some();
        let piece_color = if is_link {
            link_color
        } else if piece.code {
            colors::TEXT.to_hsla()
        } else {
            color
        };
        let mut highlights = Vec::new();
        let mut text_style = HighlightStyle::default();
        if piece.italic {
            text_style.font_style = Some(FontStyle::Italic);
        }
        if piece.code && file_link.is_none() {
            text_style.background_color = Some(colors::INLINE_CODE_BG.to_hsla());
            text_style.color = Some(colors::TEXT.to_hsla());
        }
        if is_link {
            text_style.color = Some(link_color);
            if web_url.is_some() {
                text_style.underline = Some(UnderlineStyle {
                    thickness: gpui::px(1.0),
                    color: Some(link_color),
                    wavy: false,
                });
            }
        }
        if text_style != HighlightStyle::default() {
            highlights.push((0..piece.text.len(), text_style));
        }
        let len = piece.text.len();
        let styled = StyledText::new(SharedString::from(piece.text)).with_highlights(highlights);
        let mut token = div()
            .flex_none()
            .whitespace_nowrap()
            .font_family(family)
            .when(piece.code || file_link.is_some(), |el| {
                el.font_features(crate::theme::mono_no_ligatures())
            })
            .text_size(unit(size))
            .font_weight(if piece.bold {
                FontWeight::SEMIBOLD
            } else {
                weight
            })
            .line_height(relative(line_height))
            .text_color(piece_color);
        if let Some(url) = web_url {
            let tip = InlineLink::Web(url.clone());
            let tip_actions = actions.clone();
            token = token.cursor_pointer().child(
                InteractiveText::new(SharedString::from(format!("{id}-t{index}")), styled)
                    .tooltip(move |_, _, cx| {
                        let text = tip.label(&tip_actions, cx);
                        Some(cx.new(|_| LinkTooltip::Static(text)).into())
                    })
                    .on_click(std::iter::once(0..len).collect(), move |_, _, app| {
                        if is_allowed_web_url(&url) {
                            app.open_url(&url);
                        }
                    }),
            );
        } else if let Some(file_ref) = file_link {
            let tip = InlineLink::File(file_ref.clone());
            let tip_actions = actions.clone();
            let on_file = actions.on_file_link.clone();
            token = token.cursor_pointer().child(
                InteractiveText::new(SharedString::from(format!("{id}-t{index}")), styled)
                    .tooltip(move |_, _, cx| {
                        let text = tip.label(&tip_actions, cx);
                        Some(cx.new(|_| LinkTooltip::Static(text)).into())
                    })
                    .on_click(std::iter::once(0..len).collect(), move |_, window, app| {
                        if let Some(cb) = &on_file {
                            cb(file_ref.clone(), window, app);
                        }
                    }),
            );
        } else {
            token = token.child(styled);
        }
        container = container.child(token);
    }
    container.into_any_element()
}

enum InlineLink {
    Web(String),
    File(FileRef),
}

impl InlineLink {
    fn label(&self, actions: &MarkdownActions, cx: &App) -> String {
        let text = match self {
            Self::Web(url) => url.clone(),
            Self::File(file_ref) => {
                let path = match actions
                    .file_link_label
                    .as_ref()
                    .and_then(|label| label(file_ref, cx))
                {
                    Some(full) => format!("Outside the Workspace: {full}"),
                    None => file_ref.path.clone(),
                };
                match file_ref.line {
                    Some(line) => format!("{path}:{line}"),
                    None => path,
                }
            }
        };
        escape_terminal_text(&text)
    }
}

fn link_at<'a>(
    layout: &TextLayout,
    links: &'a [(Range<usize>, InlineLink)],
    position: gpui::Point<gpui::Pixels>,
) -> Option<&'a InlineLink> {
    let offset = layout.index_for_position(position).ok()?;
    links
        .iter()
        .find(|(range, _)| range.contains(&offset))
        .map(|(_, target)| target)
}

struct LinkHoverState {
    layout: Rc<RefCell<Option<TextLayout>>>,
}

struct InlineRuns {
    text: String,
    runs: Vec<TextRun>,
    links: Vec<(Range<usize>, InlineLink)>,
}

fn build_inline_runs(
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    weight: FontWeight,
    color: gpui::Hsla,
) -> InlineRuns {
    let link_color = colors::ACCENT_TEXT.to_hsla();
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::with_capacity(spans.len());
    let mut links: Vec<(Range<usize>, InlineLink)> = Vec::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let start = text.len();
        text.push_str(&span.text);
        let end = text.len();
        let web_url = span
            .link
            .as_deref()
            .filter(|url| is_allowed_web_url(url))
            .map(str::to_owned);
        let file_link = span.file_link.clone();
        let is_link = web_url.is_some() || file_link.is_some();
        let family = if span.code || file_link.is_some() {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        };
        let is_mono = span.code || file_link.is_some();
        let font = Font {
            family,
            weight: if span.bold {
                FontWeight::SEMIBOLD
            } else {
                weight
            },
            style: if span.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            features: if is_mono {
                crate::theme::mono_no_ligatures()
            } else {
                gpui::FontFeatures::default()
            },
            ..Font::default()
        };
        let run_color = if is_link {
            link_color
        } else if span.code {
            colors::TEXT.to_hsla()
        } else {
            color
        };
        let background_color =
            (span.code && file_link.is_none()).then(|| colors::INLINE_CODE_BG.to_hsla());
        let underline = web_url.as_ref().map(|_| UnderlineStyle {
            thickness: gpui::px(1.0),
            color: Some(link_color),
            wavy: false,
        });
        runs.push(TextRun {
            len: end - start,
            font,
            color: run_color,
            background_color,
            underline,
            strikethrough: None,
        });
        if let Some(url) = web_url {
            links.push((start..end, InlineLink::Web(url)));
        } else if let Some(file_ref) = file_link {
            links.push((start..end, InlineLink::File(file_ref)));
        }
    }
    InlineRuns { text, runs, links }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders a single SelectableText with per-span fonts, inline highlights, and clickable links"
)]
fn render_selectable_inline(
    id: &str,
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    base_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    line_height: f32,
    selection: &MarkdownSelection,
    part: usize,
    actions: &MarkdownActions,
) -> AnyElement {
    let InlineRuns { text, runs, links } = build_inline_runs(spans, fonts, weight, color);

    let hover_state = (!links.is_empty()).then(|| LinkHoverState {
        layout: Rc::new(RefCell::new(None::<TextLayout>)),
    });
    let mut selectable = SelectableText::with_runs(
        selection.row,
        part,
        Part::new(text),
        runs,
        selection.selection,
        selection.painted.clone(),
    );
    if let Some(state) = &hover_state {
        selectable = selectable.with_layout_sink(state.layout.clone());
    }

    let wrapper = div()
        .font_family(fonts.ui.clone())
        .text_size(unit(base_size))
        .font_weight(weight)
        .line_height(relative(line_height))
        .text_color(color);

    if let Some(state) = hover_state {
        let on_file = actions.on_file_link.clone();
        let can_open = actions.can_open_link.clone();
        let hover_id = format!("{id}-sel-links");
        let click_id = SharedString::from(hover_id.clone());
        let links = Rc::new(links);
        let move_links = Rc::clone(&links);
        let move_actions = actions.clone();
        let move_layout = Rc::clone(&state.layout);
        let move_painted = selection.painted.clone();
        let move_id = hover_id.clone();
        let leave_painted = selection.painted.clone();
        let leave_id = hover_id.clone();
        let tip_painted = selection.painted.clone();
        let tip_id = hover_id.clone();
        let overlay_painted = selection.painted.clone();
        let overlay_id = hover_id;
        let click_layout = Rc::clone(&state.layout);
        wrapper
            .id(click_id)
            .relative()
            .child(selectable)
            .child(
                gpui::canvas(
                    {
                        let painted = overlay_painted.clone();
                        move |bounds, window, _| {
                            painted.set_view_id(window.current_view());
                            window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                        }
                    },
                    move |_, hitbox, window, _| {
                        if overlay_painted.hovered_link(&overlay_id).is_some() {
                            window.set_cursor_style(gpui::CursorStyle::PointingHand, &hitbox);
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .on_mouse_move(move |event, _, cx| {
                let next = move_layout
                    .borrow()
                    .as_ref()
                    .and_then(|layout| link_at(layout, &move_links, event.position))
                    .map(|target| target.label(&move_actions, cx));
                if move_painted.set_hovered_link(&move_id, next)
                    && let Some(view) = move_painted.view_id()
                {
                    cx.notify(view);
                }
            })
            .on_hover(move |hovered, _, cx| {
                if !hovered
                    && leave_painted.set_hovered_link(&leave_id, None)
                    && let Some(view) = leave_painted.view_id()
                {
                    cx.notify(view);
                }
            })
            .tooltip(move |_, cx| {
                let painted = tip_painted.clone();
                let id = tip_id.clone();
                cx.new(|_| LinkTooltip::Live { painted, id }).into()
            })
            .on_click(move |event, window, cx| {
                if let Some(allow) = &can_open
                    && !allow(event, cx)
                {
                    return;
                }
                let ClickEvent::Mouse(mouse) = event else {
                    return;
                };
                let Some(layout) = click_layout.borrow().clone() else {
                    return;
                };
                let Some(target) = link_at(&layout, &links, mouse.up.position) else {
                    return;
                };
                match target {
                    InlineLink::Web(url) if is_allowed_web_url(url) => {
                        cx.open_url(url);
                    }
                    InlineLink::File(file_ref) => {
                        if let Some(cb) = &on_file {
                            cb(file_ref.clone(), window, cx);
                        }
                    }
                    InlineLink::Web(_) => {}
                }
            })
            .into_any_element()
    } else {
        wrapper.child(selectable).into_any_element()
    }
}

enum LinkTooltip {
    Static(String),
    Live {
        painted: crate::ui::selection::Painted,
        id: String,
    },
}

impl gpui::Render for LinkTooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let label = match self {
            Self::Static(label) => Some(label.clone()),
            Self::Live { painted, id } => painted.hovered_link(id),
        };
        let Some(label) = label else {
            return div();
        };
        div()
            .debug_selector(|| "markdown-link-tooltip".into())
            .px(unit(8.0))
            .py(unit(4.0))
            .rounded(unit(6.0))
            .bg(colors::BG_POPOVER.to_hsla())
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_BODY.to_hsla())
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::{InlineLink, InlineSpan, inline_piece_size, inline_pieces};

    fn span(text: &str, code: bool) -> InlineSpan {
        InlineSpan {
            text: text.to_owned(),
            bold: false,
            italic: false,
            code,
            link: None,
            file_link: None,
        }
    }

    #[test]
    fn inline_code_uses_ninety_two_percent_size() {
        assert!((inline_piece_size(13.0, true) - 11.96).abs() < 1e-4);
        assert!((inline_piece_size(13.0, false) - 13.0).abs() < 1e-4);
    }

    #[test]
    fn inline_pieces_split_plain_words_and_keep_code_spans_whole() {
        let pieces = inline_pieces(&[
            span("Use ", false),
            span("cargo test", true),
            span(" now", false),
        ]);
        let texts: Vec<_> = pieces.iter().map(|piece| piece.text.as_str()).collect();
        assert_eq!(texts, ["Use ", "cargo test", " ", "now"]);
        assert!(pieces[1].code);
        assert!(!pieces[0].code);
    }

    #[gpui::test]
    fn link_labels_escape_hidden_characters(app: &mut gpui::TestAppContext) {
        let actions = super::MarkdownActions::default();
        app.read(|cx| {
            let web = InlineLink::Web("https://example.com/\u{202e}evil\u{200b}x".into());
            assert_eq!(
                web.label(&actions, cx),
                "https://example.com/\\u{202e}evil\\u{200b}x"
            );
            let file = InlineLink::File(crate::model::agent_config::markdown::FileRef {
                path: "src/\u{202e}file.rs".into(),
                line: Some(7),
            });
            assert_eq!(file.label(&actions, cx), "src/\\u{202e}file.rs:7");
        });
    }

    #[gpui::test]
    fn outside_workspace_file_link_label_shows_resolved_path(app: &mut gpui::TestAppContext) {
        let actions = super::MarkdownActions {
            file_link_label: Some(std::rc::Rc::new(|_, _| Some("/tmp/other/file.rs".into()))),
            ..Default::default()
        };
        app.read(|cx| {
            let link = InlineLink::File(crate::model::agent_config::markdown::FileRef {
                path: "file.rs".into(),
                line: Some(9),
            });
            assert_eq!(
                link.label(&actions, cx),
                "Outside the Workspace: /tmp/other/file.rs:9"
            );
        });
    }
}
