//! Agent config Effective mode view (`DESIGN.md` §14).

use crate::ui::KeyboardControl as _;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, Context, EventEmitter, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, relative,
};
use tokio::runtime::Runtime;
use zaino_protocol::{
    ConfigImportFileParams, ConfigListParams, DirectoriesSuggestParams, EffectiveConfigRowDto,
    HarnessKind, ImportFileErrorData,
};

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};
use crate::editor;
use crate::harness_look::harness_look;
use crate::model::RoleChoice;
use crate::model::agent_config::LoadStatus;
use crate::model::effective::{
    BAR_SEGMENTS, BarCategory, EffectiveModel, EffectiveState, ImportConfirmationKind, RowAction,
    SourceKind, bar_category, category_color, row_action, source_kind, source_note_color,
    source_pill, suggestion_origin_label, token_hint, token_label,
};
use crate::theme::{ColorToken, colors, tabular_figures, unit};
use crate::ui::components::{Popover, icon, section_label, surface};
use crate::ui::segmented::{
    SEGMENT_HEIGHT, SEGMENT_RADIUS, SlidingHighlight, StackedBar, highlight_overlay,
    segment_fractions,
};
use crate::ui::text_input::text_field;

mod render;
mod sections;
mod state;
#[cfg(test)]
mod tests;

fn harness_widths() -> [f32; HarnessKind::ALL.len()] {
    HarnessKind::ALL.map(|kind| harness_look(kind).segment_width)
}
const COUNT_EASE: f32 = 0.2;
const COUNT_SNAP: f32 = 6.0;

/// Frame-based token count-up (`DESIGN.md` §5.4 E).
#[derive(Debug, Clone, Copy, PartialEq)]
struct TokenCountUp {
    current: f32,
    target: f32,
    reduce_motion: bool,
}

impl TokenCountUp {
    fn new(reduce_motion: bool) -> Self {
        Self {
            current: 0.0,
            target: 0.0,
            reduce_motion,
        }
    }

    fn retarget(&mut self, target: usize, reduce_motion: bool) {
        self.target = tokens_as_f32(target);
        self.reduce_motion = reduce_motion;
        if reduce_motion {
            self.current = self.target;
        }
    }

    fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        if reduce_motion {
            self.current = self.target;
        }
    }

    fn step(&mut self) -> bool {
        if self.reduce_motion || (self.target - self.current).abs() == 0.0 {
            self.current = self.target;
            return false;
        }
        let difference = self.target - self.current;
        if difference.abs() <= COUNT_SNAP {
            self.current = self.target;
            return false;
        }
        self.current += difference * COUNT_EASE;
        if (self.target - self.current).abs() <= COUNT_SNAP {
            self.current = self.target;
        }
        self.active()
    }

    fn active(&self) -> bool {
        !self.reduce_motion && (self.target - self.current).abs() > 0.0
    }

    fn displayed(&self) -> usize {
        tokens_from_f32(self.current)
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "token counts are small enough for the count-up animation"
)]
fn tokens_as_f32(tokens: usize) -> f32 {
    tokens as f32
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the count-up value is clamped to a non-negative token count"
)]
fn tokens_from_f32(value: f32) -> usize {
    value.max(0.0).round() as usize
}

/// Events sent from the Effective mode view to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectiveEvent {
    /// Open a Store item in Agent config Files mode.
    OpenStoreFile(String),
}

impl EventEmitter<EffectiveEvent> for EffectiveConfigView {}

type RetryHandler = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static>;

/// GPUI view for the read-only Effective config inspector.
pub(crate) struct EffectiveConfigView {
    runtime: Arc<Runtime>,
    fonts: FontFamilies,
    reduce_motion: bool,
    model: EffectiveModel,
    client: Option<Arc<dyn DaemonClient>>,
    notify_client: Option<Arc<dyn DaemonClient>>,
    dir_focus: FocusHandle,
    role_focus: FocusHandle,
    role_open: bool,
    editor: editor::Editor,
    count_up: TokenCountUp,
    harness_highlight: SlidingHighlight,
    category_bar: StackedBar<BAR_SEGMENTS>,
}

impl gpui::EventEmitter<crate::ui::EditorFailure> for EffectiveConfigView {}

impl EffectiveConfigView {
    /// Creates the Effective mode view.
    pub fn new(
        runtime: Arc<Runtime>,
        fonts: FontFamilies,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            runtime,
            fonts,
            reduce_motion,
            model: EffectiveModel::new(),
            client: None,
            notify_client: None,
            dir_focus: cx.focus_handle().tab_stop(true),
            role_focus: cx.focus_handle().tab_stop(true),
            role_open: false,
            editor: editor::Editor::default(),
            count_up: TokenCountUp::new(reduce_motion),
            harness_highlight: SlidingHighlight::new_at(
                &harness_widths(),
                0,
                reduce_motion,
                cx.background_executor().now(),
            ),
            category_bar: StackedBar::new(reduce_motion),
        }
    }

    /// Attaches a live or mock [`DaemonClient`] and loads roles, suggestions, and the last directory.
    pub fn attach_client(&mut self, client: &Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        let already_listening = self
            .notify_client
            .as_ref()
            .is_some_and(|existing| Arc::ptr_eq(existing, client));
        self.client = Some(Arc::clone(client));
        if !already_listening {
            self.notify_client = Some(Arc::clone(client));
            Self::listen_for_notifications(client, cx);
        }
        self.load_roles(cx);
        self.refresh_suggestions(cx);
        self.load_last_directory(cx);
    }

    /// Updates the Reduce motion preference for the summary count-up.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        self.count_up.set_reduce_motion(reduce_motion);
        self.harness_highlight.set_reduce_motion(reduce_motion);
        self.category_bar.set_reduce_motion(reduce_motion);
    }

    /// Settles the count-up for deterministic headless screenshots.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn settle_for_screenshot(&mut self, cx: &mut Context<Self>) {
        self.count_up.current = self.count_up.target;
        cx.notify();
    }

    pub(crate) fn set_editor(&mut self, editor: editor::Editor) {
        self.editor = editor;
    }

    /// Refreshes Effective config for the current directory, Harness, and Role.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.compute(cx);
    }
}

pub(crate) fn render_source_pill(source: &SourceKind) -> AnyElement {
    let pill = source_pill(source);
    div()
        .debug_selector(move || format!("source-pill-{}", pill.label))
        .h(unit(18.0))
        .px(unit(8.0))
        .rounded(unit(6.0))
        .bg(pill.background.to_hsla())
        .flex()
        .items_center()
        .flex_shrink_0()
        .text_size(unit(11.0))
        .text_color(pill.foreground.to_hsla())
        .child(pill.label)
        .into_any_element()
}
