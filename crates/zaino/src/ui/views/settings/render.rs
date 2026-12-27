use super::*;
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Button, button, chip};
use crate::{theme::unit, ui::components::card};

mod approvals;
mod daemons;
mod general;
mod review;
mod workspaces;
impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.approval_refresh.renders += 1;
        }
        self.schedule_approval_refresh(window, cx);
        crate::ui::count_render!(crate::ui::redraw_budget::View::Settings);
        let cards = self.section_cards(window, cx);
        let compact = self.compact;
        let sections = div()
            .flex()
            .when(!compact, |list| list.flex_col().w(unit(150.)))
            .flex_none()
            .children(
                [
                    ("General", Section::General),
                    ("Daemons", Section::Daemons),
                    ("Workspaces", Section::Workspaces),
                    ("Approvals", Section::Approvals),
                ]
                .into_iter()
                .map(|(name, section)| {
                    let selected = self.section == section
                        || section == Section::Daemons
                            && matches!(self.section, Section::Daemon(_));
                    div()
                        .id(name)
                        .keyboard_control()
                        .when(section == Section::Daemons, |row| {
                            row.track_focus(&self.focus.daemons)
                        })
                        .role(gpui::Role::Tab)
                        .aria_label(name)
                        .aria_selected(selected)
                        .debug_selector(move || name.into())
                        .flex()
                        .items_center()
                        .h(unit(34.))
                        .px(unit(10.))
                        .rounded(unit(9.))
                        .cursor_pointer()
                        .text_size(unit(14.))
                        .text_color(colors::TEXT.to_hsla())
                        .when(selected, |row| row.bg(colors::BG_SELECTED.to_hsla()))
                        .on_click(cx.listener(move |page, _, _, cx| {
                            page.section = section;
                            cx.notify();
                        }))
                        .child(name)
                }),
            );
        let content = crate::ui::scrollbar::scrolled(
            "settings-scroll",
            div()
                .id("settings-scroll")
                .flex_1()
                .min_h(unit(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(cards),
        )
        .in_right_gutter();

        let dirty = self.dirty(cx);
        if !dirty && self.save_bar_top.replace(None).is_some() {
            let page = cx.entity().downgrade();
            cx.defer(move |cx| {
                drop(page.update(cx, |_, cx| cx.emit(super::SettingsEvent::SaveBarChanged)));
            });
        }
        let save_bar_shows_local_error =
            dirty && self.model.daemon_fields_dirty() && self.model.error().is_some();
        let mut page = div()
            .w_full()
            .max_w(unit(810.))
            .h_full()
            .flex()
            .flex_col()
            .gap(unit(10.0))
            .when(!dirty, |page| page.pb(unit(self.pill_clearance)))
            .when(!matches!(self.section, Section::Daemon(_)), |page| {
                page.on_key_down(cx.listener(Self::handle_key_down))
            })
            .child(
                div()
                    .text_size(unit(22.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Settings"),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(unit(0.))
                    .when(dirty, |body| body.mb(unit(self.pill_clearance)))
                    .when(!compact, |body| body.gap(unit(36.)))
                    .when(compact, |body| body.flex_col().gap(unit(10.)))
                    .child(sections)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h(unit(0.))
                            .min_w(unit(0.))
                            .child(content),
                    ),
            )
            .when(dirty, |page| page.child(self.render_save_bar(window, cx)));

        if let Some(notice) = self.model.notice() {
            let selector = format!("settings-notice-{notice}");
            page = page.child(
                div()
                    .debug_selector(move || selector.clone())
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(notice.to_owned()),
            );
        }
        if !save_bar_shows_local_error && let Some(error) = self.model.error() {
            let selector = format!("settings-error-{error}");
            page = page.child(
                div()
                    .debug_selector(move || selector.clone())
                    .text_size(unit(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }

        div()
            .debug_selector(|| "settings-panel".into())
            .relative()
            .size_full()
            .p(unit(24.))
            .flex()
            .justify_center()
            .child(page)
            .when(!self.shell_hosts_dialogs, |div| {
                div.children(self.render_add_daemon_dialog(window, cx))
                    .children(self.render_remove_daemon_dialog(window, cx))
            })
    }
}

impl SettingsPage {
    /// Reserves space for the Session island at the end of the page, or above the save bar.
    pub(crate) fn set_pill_clearance(&mut self, clearance: f32, cx: &mut Context<Self>) {
        self.pill_clearance = clearance;
        cx.notify();
    }

    fn target_title(&self, title: &str, cx: &Context<Self>) -> String {
        if self.peers.len() > 1
            && let Some(group) = &self.connections
        {
            let group = group.read(cx);
            return format!("{title} · {}", group.name(group.selected()));
        }
        title.to_owned()
    }
    fn section_cards(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let cards = div()
            .debug_selector(|| "settings-content".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(unit(12.0));
        match self.section {
            Section::General => cards
                .child(self.render_appearance_card(window, cx))
                .child(self.render_motion_card(window, cx))
                .child(self.render_editor_card(window, cx)),
            Section::Workspaces => cards
                .child(self.render_session_progress_card(window, cx))
                .child(self.render_workspaces_card(window, cx))
                .children(self.render_worktree_cards(window, cx))
                .children(self.render_script_card(window, cx)),
            Section::Approvals => cards.child(self.render_scripts(window, cx)),
            Section::Daemons => cards.child(self.render_daemons_section(window, cx)),
            Section::Daemon(index) => {
                let target = self.page_at(index, cx);
                let detail = if target == cx.entity() {
                    self.detail(index, window, cx)
                } else {
                    target.update(cx, |page, cx| page.detail(index, window, cx))
                };
                cards
                    .child(
                        div().flex().child(
                            button("settings-back", Button::Quiet, true, window, cx)
                                .role(gpui::Role::Button)
                                .aria_label("Back to Daemons")
                                .debug_selector(|| "settings-back".into())
                                .px(unit(0.))
                                .on_click(cx.listener(|page, _, window, cx| {
                                    page.section = Section::Daemons;
                                    window.focus(&page.focus.daemons, cx);
                                    cx.notify();
                                }))
                                .child("‹ Daemons"),
                        ),
                    )
                    .child(detail)
            }
        }
    }

    fn render_save_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let enabled = !self.saving(cx);
        let bar_top = self.save_bar_top.clone();
        let bar_page = cx.entity().downgrade();
        let measure = gpui::canvas(
            |_, _, _| {},
            move |bounds, (), _window, cx| {
                let top = bounds.top();
                if bar_top.get() != Some(top) {
                    bar_top.set(Some(top));
                    let page = bar_page.clone();
                    cx.defer(move |cx| {
                        drop(page.update(cx, |_, cx| {
                            cx.emit(super::SettingsEvent::SaveBarChanged);
                        }));
                    });
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        div()
            .debug_selector(|| "settings-save-bar".into())
            .relative()
            .flex()
            .items_center()
            .gap(unit(10.))
            .p(unit(10.))
            .rounded(unit(12.))
            .bg(colors::BG_SELECTED.to_hsla())
            .text_size(unit(13.))
            .text_color(colors::TEXT.to_hsla())
            .child(measure)
            .child(
                div().flex_1().child("Unsaved changes").children(
                    self.each_page(cx, |_, name, page| {
                        if !page.model.daemon_fields_dirty() {
                            return None;
                        }
                        let error = page.model.error()?;
                        let selector = format!("settings-failed-{name}");
                        Some(
                            div()
                                .debug_selector(move || selector.clone())
                                .text_color(colors::DANGER.to_hsla())
                                .child(format!("{name} · {error}")),
                        )
                    })
                    .into_iter()
                    .flatten(),
                ),
            )
            .child(
                button("settings-discard", Button::Bordered, enabled, window, cx)
                    .debug_selector(|| "settings-discard".into())
                    .on_click(cx.listener(|page, _, _, cx| page.discard_all(cx)))
                    .child("Discard"),
            )
            .child(
                button("settings-save", Button::Primary, enabled, window, cx)
                    .debug_selector(|| "settings-save".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_all(cx);
                    }))
                    .child("Save settings"),
            )
    }

    fn edit_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: &str,
        placeholder: &'static str,
        field: SettingsField,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(unit(4.0))
            .child(
                div()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(label),
            )
            .child(text_field(id, value, placeholder, field, &self.focus, cx))
    }
}

fn read_only_row(label: &'static str, value: &str) -> Div {
    div()
        .flex()
        .w_full()
        .min_w(unit(0.0))
        .items_center()
        .gap(unit(10.0))
        .child(
            div()
                .flex_none()
                .w(unit(90.0))
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(unit(0.0))
                .truncate()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(value.to_owned()),
        )
}

/// Splits script output into all lines but the last, and the last line, with
/// control characters escaped.
fn visible_script_output(output: &str) -> (String, String) {
    let mut lines: Vec<String> = output
        .strip_suffix('\n')
        .unwrap_or(output)
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            escape_terminal_text(&line.replace('\t', "    "))
        })
        .collect();
    let tail = lines.pop().unwrap_or_default();
    (lines.join("\n"), tail)
}

/// Returns the command behind an approval preview of a Workspace script.
///
/// The Daemon sends the command as a quoted debug string, with control characters as
/// escapes and runs of spaces as `\x20{n}`. Other text is returned as it is.
fn approval_command(shown: &str) -> String {
    let Some(mut rest) = shown
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    else {
        return shown.to_owned();
    };
    let mut command = String::new();
    while let Some((plain, escape)) = rest.split_once('\\') {
        command.push_str(plain);
        let mut chars = escape.chars();
        let Some(kind) = chars.next() else {
            rest = "\\";
            break;
        };
        rest = chars.as_str();
        match kind {
            'n' => command.push('\n'),
            'r' => command.push('\r'),
            't' => command.push('\t'),
            '0' => command.push('\0'),
            '\\' | '"' | '\'' => command.push(kind),
            'x' | 'u' => {
                let prefix = if kind == 'x' { "20{" } else { "{" };
                let decoded = rest
                    .strip_prefix(prefix)
                    .and_then(|body| body.split_once('}'))
                    .and_then(|(digits, after)| {
                        let text = if kind == 'x' {
                            // Bounded by the 64 KiB size limit of `zaino.toml`.
                            " ".repeat(digits.parse::<usize>().ok()?.min(64 * 1024))
                        } else {
                            char::from_u32(u32::from_str_radix(digits, 16).ok()?)?.to_string()
                        };
                        Some((text, after))
                    });
                if let Some((text, after)) = decoded {
                    command.push_str(&text);
                    rest = after;
                } else {
                    command.push('\\');
                    command.push(kind);
                }
            }
            _ => {
                command.push('\\');
                command.push(kind);
            }
        }
    }
    command.push_str(rest);
    command
}

/// Script interpreters whose argument is a file inside the checkout.
const SCRIPT_INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "pwsh",
    "powershell",
    "python",
    "python3",
    "py",
    "node",
    "nodejs",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
];

/// Returns a short warning when `command` runs a file inside the checkout.
///
/// Heuristic: splits `command` on whitespace and strips surrounding quotes. It flags a
/// relative checkout path token with a path separator (`/` or `\`), such as
/// `./scripts/check.sh` or `scripts/check.sh`, and an interpreter command whose script
/// argument is a checkout-relative file without a separator, such as `bash check.sh` or
/// `python check.py`. Absolute paths (`/`, `\`, drive prefixes), home paths (`~`) and URLs
/// point outside the checkout and do not match. Bare tool invocations like `cargo test` do
/// not match.
fn script_checkout_path_warning(command: &str) -> Option<&'static str> {
    let tokens: Vec<&str> = command
        .split_whitespace()
        .map(|raw| raw.trim_matches(|ch| ch == '"' || ch == '\''))
        .filter(|token| !token.is_empty())
        .collect();
    let names_checkout_path = tokens.iter().any(|token| {
        !token.starts_with('-')
            && (token.contains('/') || token.contains('\\'))
            && is_checkout_relative(token)
    });
    let runs_checkout_script =
        interpreter_script_argument(&tokens).is_some_and(is_checkout_relative);
    (names_checkout_path || runs_checkout_script).then_some(
        "Warning: the file behind this command can be edited by an agent after approval.",
    )
}

/// Returns the script argument when `tokens` starts with an interpreter command.
fn interpreter_script_argument<'a>(tokens: &[&'a str]) -> Option<&'a str> {
    let program = program_name(tokens.first()?);
    let program = program
        .strip_suffix(".exe")
        .or_else(|| program.strip_suffix(".EXE"))
        .unwrap_or(program);
    if !SCRIPT_INTERPRETERS
        .iter()
        .any(|interpreter| program.eq_ignore_ascii_case(interpreter))
    {
        return None;
    }
    for token in tokens.iter().skip(1) {
        if token.starts_with('-') {
            // Inline code, module selection or encoded commands end the script-file search:
            // the body after these options is not a checkout script path.
            let flag = token.to_ascii_lowercase();
            if matches!(
                flag.as_str(),
                "-c" | "-e" | "-m" | "--eval" | "--command" | "-command" | "-encodedcommand"
            ) {
                return None;
            }
            continue;
        }
        return Some(token);
    }
    None
}

fn program_name(program: &str) -> &str {
    program.rsplit(['/', '\\']).next().unwrap_or(program)
}

/// Returns false for tokens that name a path outside the checkout or a URL.
fn is_checkout_relative(token: &str) -> bool {
    if token.starts_with('/')
        || token.starts_with('\\')
        || token.starts_with('~')
        || token.contains("://")
    {
        return false;
    }
    let mut chars = token.chars();
    if let (Some(first), Some(':')) = (chars.next(), chars.next())
        && first.is_ascii_alphabetic()
    {
        return false;
    }
    // A path that walks above its starting directory leaves the checkout.
    let mut depth = 0usize;
    for segment in token.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

fn text_field(
    id: &'static str,
    value: &str,
    placeholder: &'static str,
    field: SettingsField,
    focus: &super::SettingsFocus,
    cx: &mut Context<SettingsPage>,
) -> impl IntoElement {
    let focus = focus.handle(field);
    let input = div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .track_focus(focus)
        .flex_1()
        .px(unit(10.0))
        .py(unit(6.0))
        .rounded(unit(8.0))
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .bg(colors::BG_INPUT.to_hsla())
        .text_size(unit(12.0))
        .min_w(unit(0.0))
        .cursor_text();
    crate::ui::text_input::text_field(
        input,
        value,
        placeholder,
        focus,
        cx.listener(move |view, text: &str, _, cx| view.set_text(field, text.to_owned(), cx)),
    )
}

#[cfg(test)]
mod warning_tests {
    use super::{approval_command, script_checkout_path_warning, visible_script_output};

    // The Daemon sends `{command:?}` with runs of spaces marked.
    fn warns(shown: &str) -> bool {
        script_checkout_path_warning(&approval_command(shown)).is_some()
    }

    #[test]
    fn checkout_warning_reads_the_command_behind_the_escapes() {
        assert!(warns(r#""bash\x20{2}check.sh""#));
        assert!(warns(r#""python\x20{3}check.py""#));
        assert!(warns(r#"".\\scripts\\check.ps1""#));
        assert!(!warns(r#""cargo\x20{2}test""#));
        assert!(!warns(r#""echo\x20{2}ok""#));
        assert!(!warns(r#""cargo test\ncargo lint""#));
        assert_eq!(
            approval_command(r#""a \\x20{2} \u{202e}""#),
            "a \\x20{2} \u{202e}"
        );
    }

    #[test]
    fn script_output_keeps_lines_and_escapes_controls() {
        assert_eq!(
            visible_script_output("a\u{1b}[2J\r\nb\u{202e}\nc\n"),
            ("a\\u{1b}[2J\nb\\u{202e}".to_owned(), "c".to_owned())
        );
    }
}
