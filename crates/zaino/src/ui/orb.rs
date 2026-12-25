//! Isolated rotating dot-orb entity for the Lineups page (`DESIGN.md` §5.4 D, §6.3).

use std::time::Instant;

use gpui::{
    Bounds, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window, canvas, div, fill, point, px, size,
};

use crate::motion::orb::{
    BOX_HEIGHT, BOX_WIDTH, RADIANS_PER_SECOND, SWEEP_DURATION, orb_points, sweep_uses_new,
};
use crate::theme::{colors, unit};

/// Role id and its current Harness colour.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OrbRole {
    /// Role identifier such as `planner`.
    pub(crate) id: String,
    /// Harness identity colour for the Role.
    pub(crate) color: Hsla,
}

/// Rotating dot orb rendered on its own canvas.
pub(crate) struct Orb {
    roles: Vec<OrbRole>,
    selected_role: Option<String>,
    previous_roles: Option<Vec<OrbRole>>,
    sweep_start: Option<Instant>,
    angle: f32,
    last_tick: Option<Instant>,
    page_visible: bool,
    observers: Option<Vec<Subscription>>,
    #[cfg(test)]
    frozen_angle: Option<f32>,
    #[cfg(test)]
    frozen_sweep: Option<f32>,
}

#[cfg(test)]
impl Orb {
    pub(crate) fn is_sweeping(&self) -> bool {
        self.sweep_start.is_some()
    }

    pub(crate) fn selected_role(&self) -> Option<&str> {
        self.selected_role.as_deref()
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn freeze_for_screenshot(&mut self, angle: f32, sweep: Option<f32>) {
        self.frozen_angle = Some(angle);
        self.frozen_sweep = sweep;
        self.last_tick = None;
    }
}

impl Orb {
    /// Creates an idle orb with no Roles.
    pub(crate) fn new() -> Self {
        Self {
            roles: Vec::new(),
            selected_role: None,
            previous_roles: None,
            sweep_start: None,
            angle: 0.0,
            last_tick: None,
            page_visible: false,
            observers: None,
            #[cfg(test)]
            frozen_angle: None,
            #[cfg(test)]
            frozen_sweep: None,
        }
    }

    /// Updates the visible Roles and highlighted Role.
    ///
    /// A change from non-empty Roles starts a top-to-bottom colour sweep from the old colours.
    pub(crate) fn sync(
        &mut self,
        roles: Vec<OrbRole>,
        selected: Option<String>,
        now: Instant,
    ) -> bool {
        let roles_changed = self.roles != roles;
        let selected_changed = self.selected_role != selected;
        if roles_changed {
            if self.roles.is_empty() {
                self.roles = roles;
            } else {
                self.previous_roles = Some(std::mem::replace(&mut self.roles, roles));
                self.sweep_start = Some(now);
            }
        }
        self.selected_role = selected;
        roles_changed || selected_changed
    }

    /// Tells the orb whether the Lineups page is visible.
    pub(crate) fn set_page_visible(&mut self, visible: bool) -> bool {
        if self.page_visible == visible {
            return false;
        }
        self.page_visible = visible;
        if !visible {
            self.last_tick = None;
            self.previous_roles = None;
            self.sweep_start = None;
        }
        true
    }

    fn ensure_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.observers.is_some() {
            return;
        }
        let visibility = cx.observe_window_visibility(window, |orb, _, _, cx| {
            orb.last_tick = None;
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |orb, _, cx| {
            orb.last_tick = None;
            cx.notify();
        });
        self.observers = Some(vec![visibility, activation]);
    }
}

impl Render for Orb {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Orb);
        self.ensure_observers(window, cx);
        if self.roles.is_empty() {
            return div().w(unit(BOX_WIDTH)).h(unit(BOX_HEIGHT));
        }
        let now = cx.background_executor().now();
        let motion = self.page_visible
            && !cx.reduce_motion()
            && window.is_window_active()
            && window.is_visible();
        #[cfg(test)]
        let frozen = self.frozen_angle.map(|angle| (angle, self.frozen_sweep));
        #[cfg(not(test))]
        let frozen: Option<(f32, Option<f32>)> = None;
        let (angle, sweep) = if let Some((angle, sweep)) = frozen {
            self.last_tick = None;
            (angle, sweep)
        } else if motion {
            if let Some(last) = self.last_tick {
                let elapsed = now.saturating_duration_since(last).as_secs_f32();
                self.angle =
                    (self.angle + elapsed * RADIANS_PER_SECOND).rem_euclid(std::f32::consts::TAU);
            }
            self.last_tick = Some(now);
            let mut sweep = None;
            if let Some(start) = self.sweep_start {
                let progress = (now.saturating_duration_since(start).as_secs_f32()
                    / SWEEP_DURATION.as_secs_f32())
                .clamp(0.0, 1.0);
                if progress >= 1.0 {
                    self.sweep_start = None;
                    self.previous_roles = None;
                } else {
                    sweep = Some(progress);
                }
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "the orb moves all the time. Only its own view renders, and Reduce motion or a hidden window stops it"
            )]
            window.request_animation_frame();
            (self.angle, sweep)
        } else {
            self.last_tick = None;
            self.sweep_start = None;
            self.previous_roles = None;
            (self.angle, None)
        };

        let selected_index = self
            .selected_role
            .as_deref()
            .and_then(|selected| self.roles.iter().position(|role| role.id == selected));
        let role_count = self.roles.len();
        let previous_roles = self.previous_roles.as_deref();
        let dots: Vec<_> = orb_points(angle, role_count, selected_index)
            .into_iter()
            .map(|dot| {
                let new_color = self
                    .roles
                    .get(dot.role)
                    .map_or_else(|| colors::IDLE.to_hsla(), |role| role.color);
                let color = match (sweep, previous_roles) {
                    (Some(progress), Some(previous))
                        if !sweep_uses_new(dot.normalized_y, progress) =>
                    {
                        let role_id = self.roles.get(dot.role).map(|role| role.id.as_str());
                        previous
                            .iter()
                            .find(|role| Some(role.id.as_str()) == role_id)
                            .or_else(|| previous.get(dot.role))
                            .map_or(new_color, |role| role.color)
                    }
                    _ => new_color,
                };
                (dot, color.opacity(dot.alpha))
            })
            .collect();
        let scale = f32::from(unit(1.0).to_pixels(window.rem_size()));
        let canvas = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                for (dot, color) in dots {
                    let origin = bounds.origin + point(px(dot.x * scale), px(dot.y * scale));
                    let diameter = px(dot.radius * 2.0 * scale);
                    let rect = Bounds::new(origin, size(diameter, diameter));
                    window.paint_quad(fill(rect, color).corner_radii(diameter * 0.5));
                }
            },
        )
        .size_full();
        div()
            .debug_selector(|| "lineup-orb".into())
            .w(unit(BOX_WIDTH))
            .h(unit(BOX_HEIGHT))
            .child(canvas)
    }
}
