//! Client keyboard shortcut table and user overrides (#471).

use std::collections::BTreeMap;

use gpui::{Keystroke, OperatingSystem};

/// A Client action with a keyboard shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Action {
    NewSession,
    Search,
    TogglePanel,
    Undo,
    Redo,
    Quit,
    Minimize,
    ToggleFullScreen,
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

impl Action {
    pub(crate) const ALL: [Self; 11] = [
        Self::NewSession,
        Self::Search,
        Self::TogglePanel,
        Self::Undo,
        Self::Redo,
        Self::Quit,
        Self::Minimize,
        Self::ToggleFullScreen,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomReset,
    ];

    /// The action identifier used in Client config `shortcuts` overrides.
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::NewSession => "new_session",
            Self::Search => "search",
            Self::TogglePanel => "toggle_panel",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Quit => "quit",
            Self::Minimize => "minimize",
            Self::ToggleFullScreen => "toggle_full_screen",
            Self::ZoomIn => "zoom_in",
            Self::ZoomOut => "zoom_out",
            Self::ZoomReset => "zoom_reset",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id() == id)
    }

    fn default_bindings(self, os: OperatingSystem, macos_window: bool) -> Vec<&'static str> {
        match self {
            Self::NewSession => vec!["secondary-n"],
            Self::Search => vec!["secondary-k"],
            Self::TogglePanel => vec!["secondary-b"],
            Self::Undo => vec!["secondary-z"],
            Self::Redo => {
                let mut keys = vec!["secondary-shift-z"];
                if !matches!(os, OperatingSystem::Mac | OperatingSystem::Ios) {
                    keys.push("ctrl-y");
                }
                keys
            }
            Self::Quit if macos_window => vec!["cmd-q"],
            Self::Quit => vec!["ctrl-q"],
            Self::Minimize if macos_window => vec!["cmd-m"],
            Self::ToggleFullScreen if macos_window => vec!["ctrl-cmd-f"],
            Self::Minimize | Self::ToggleFullScreen => Vec::new(),
            // UI scale keeps accepting Ctrl and Cmd on every platform, with or without Shift.
            Self::ZoomIn => vec![
                "ctrl-=",
                "ctrl-shift-=",
                "ctrl-+",
                "ctrl-shift-+",
                "cmd-=",
                "cmd-shift-=",
                "cmd-+",
                "cmd-shift-+",
            ],
            Self::ZoomOut => vec!["ctrl--", "cmd--"],
            Self::ZoomReset => vec!["ctrl-0", "cmd-0"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    key: Keystroke,
    source: String,
}

impl Binding {
    fn parse(source: &str, os: OperatingSystem) -> Result<Self, String> {
        let raw = source.trim();
        if raw.is_empty() {
            return Err("empty key".to_owned());
        }
        let key = Keystroke::parse_with_os(raw, os).map_err(|error| error.to_string())?;
        if key.key.is_empty() || key.is_modifier_key() {
            return Err("a modifier alone is not a key".to_owned());
        }
        if !is_known_key(&key.key) {
            return Err(format!("unknown key `{}`", key.key));
        }
        let printable = key.key.chars().count() == 1 || key.key == "space";
        let has_shortcut_modifier =
            key.modifiers.control || key.modifiers.alt || key.modifiers.platform;
        if printable && !has_shortcut_modifier {
            return Err("a printable key needs Ctrl, Alt or Cmd".to_owned());
        }
        Ok(Self {
            source: key.unparse(os),
            key,
        })
    }

    fn matches(&self, keystroke: &Keystroke) -> bool {
        self.key.modifiers == keystroke.modifiers
            && (self.key.key == keystroke.key
                || keystroke.key_char.as_deref() == Some(self.key.key.as_str()))
    }

    fn label(&self, os: OperatingSystem) -> String {
        let macos = matches!(os, OperatingSystem::Mac | OperatingSystem::Ios);
        let modifiers = self.key.modifiers;
        let mut label = String::new();
        if macos {
            if modifiers.control {
                label.push('⌃');
            }
            if modifiers.alt {
                label.push('⌥');
            }
            if modifiers.shift {
                label.push('⇧');
            }
            if modifiers.platform {
                label.push('⌘');
            }
            label.push_str(&key_label(&self.key.key, true));
        } else {
            let mut parts = Vec::new();
            if modifiers.control {
                parts.push("Ctrl".to_owned());
            }
            if modifiers.alt {
                parts.push("Alt".to_owned());
            }
            if modifiers.shift {
                parts.push("Shift".to_owned());
            }
            if modifiers.platform {
                parts.push("Cmd".to_owned());
            }
            parts.push(key_label(&self.key.key, false));
            label = parts.join("+");
        }
        label
    }
}

fn is_known_key(key: &str) -> bool {
    key.chars().count() == 1
        || matches!(
            key,
            "enter"
                | "tab"
                | "escape"
                | "space"
                | "backspace"
                | "delete"
                | "left"
                | "right"
                | "up"
                | "down"
                | "pageup"
                | "pagedown"
                | "insert"
                | "home"
                | "end"
                | "back"
                | "forward"
        )
        || key
            .strip_prefix('f')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=35).contains(&number))
}

fn key_label(key: &str, macos: bool) -> String {
    match key {
        "enter" => if macos { "⏎" } else { "Enter" }.to_owned(),
        "escape" => if macos { "⎋" } else { "Esc" }.to_owned(),
        "tab" => if macos { "⇥" } else { "Tab" }.to_owned(),
        "backspace" => if macos { "⌫" } else { "Backspace" }.to_owned(),
        "delete" => if macos { "⌦" } else { "Delete" }.to_owned(),
        "up" => if macos { "↑" } else { "Up" }.to_owned(),
        "down" => if macos { "↓" } else { "Down" }.to_owned(),
        "left" => if macos { "←" } else { "Left" }.to_owned(),
        "right" => if macos { "→" } else { "Right" }.to_owned(),
        "space" => "Space".to_owned(),
        key if key.chars().count() == 1 => key.to_ascii_uppercase(),
        key => key.to_owned(),
    }
}

fn collision_issues(bindings: &BTreeMap<Action, Vec<Binding>>) -> Vec<String> {
    let mut issues = Vec::new();
    let mut seen: Vec<(&Binding, Action)> = Vec::new();
    for action in Action::ALL {
        let Some(action_bindings) = bindings.get(&action) else {
            continue;
        };
        for binding in action_bindings {
            if let Some((_, other)) = seen
                .iter()
                .find(|(seen, other)| *other != action && seen.key == binding.key)
            {
                issues.push(format!(
                    "shortcut collision: `{}` is used by both `{}` and `{}`",
                    binding.source,
                    other.id(),
                    action.id()
                ));
            } else {
                seen.push((binding, action));
            }
        }
    }
    issues
}

/// Resolved Client keybindings and the override entries that were rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Keymap {
    bindings: BTreeMap<Action, Vec<Binding>>,
    issues: Vec<String>,
    os: OperatingSystem,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            bindings: BTreeMap::new(),
            issues: Vec::new(),
            os: OperatingSystem::Unknown,
        }
    }
}

impl Keymap {
    /// Resolves defaults with user overrides. Invalid overrides keep the default and become issues.
    pub(crate) fn resolve(
        overrides: &BTreeMap<String, String>,
        os: OperatingSystem,
        macos_window: bool,
    ) -> Self {
        let mut bindings = BTreeMap::new();
        for action in Action::ALL {
            let defaults = action
                .default_bindings(os, macos_window)
                .into_iter()
                .filter_map(|source| Binding::parse(source, os).ok())
                .collect();
            bindings.insert(action, defaults);
        }
        let mut issues = Vec::new();
        for (id, raw) in overrides {
            let Some(action) = Action::from_id(id) else {
                issues.push(format!("unknown shortcut action `{id}`"));
                continue;
            };
            match Binding::parse(raw, os) {
                Ok(binding) => {
                    bindings.insert(action, vec![binding]);
                }
                Err(reason) => {
                    issues.push(format!("invalid key `{raw}` for shortcut `{id}`: {reason}"));
                }
            }
        }
        issues.extend(collision_issues(&bindings));
        Self {
            bindings,
            issues,
            os,
        }
    }

    /// Whether `keystroke` runs `action`.
    pub(crate) fn matches(&self, action: Action, keystroke: &Keystroke) -> bool {
        self.bindings
            .get(&action)
            .is_some_and(|bindings| bindings.iter().any(|binding| binding.matches(keystroke)))
    }

    /// The display label of the first binding for `action`.
    pub(crate) fn label(&self, action: Action) -> Option<String> {
        self.bindings
            .get(&action)
            .and_then(|bindings| bindings.first())
            .map(|binding| binding.label(self.os))
    }

    /// Key strings for GPUI action bindings.
    pub(crate) fn sources(&self, action: Action) -> impl Iterator<Item = &str> {
        self.bindings
            .get(&action)
            .into_iter()
            .flatten()
            .map(|binding| binding.source.as_str())
    }

    /// User override entries that were rejected.
    pub(crate) fn issues(&self) -> &[String] {
        &self.issues
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Keymap};
    use gpui::{Keystroke, Modifiers, OperatingSystem};
    use std::collections::BTreeMap;

    #[test]
    fn unmodified_printable_override_is_rejected() {
        let overrides = BTreeMap::from([("toggle_panel".to_owned(), "x".to_owned())]);
        let keymap = Keymap::resolve(&overrides, OperatingSystem::Windows, false);
        assert!(
            keymap
                .issues()
                .iter()
                .any(|issue| issue.contains("toggle_panel") && issue.contains("printable")),
            "{:?}",
            keymap.issues()
        );
        let typed = Keystroke {
            modifiers: Modifiers::default(),
            key: "x".into(),
            key_char: Some("x".into()),
        };
        assert!(!keymap.matches(Action::TogglePanel, &typed));
    }

    #[test]
    fn collision_between_overrides_is_reported() {
        let overrides = BTreeMap::from([
            ("new_session".to_owned(), "secondary-shift-n".to_owned()),
            ("search".to_owned(), "secondary-shift-n".to_owned()),
        ]);
        let keymap = Keymap::resolve(&overrides, OperatingSystem::Linux, false);
        assert!(
            keymap.issues().iter().any(|issue| {
                issue.contains("collision")
                    && issue.contains("new_session")
                    && issue.contains("search")
            }),
            "{:?}",
            keymap.issues()
        );
    }
}
