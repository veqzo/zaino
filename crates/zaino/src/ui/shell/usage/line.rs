//! Pure selection of the Harnesses and values shown on the Sidebar Usage line.

use std::collections::BTreeSet;
use zaino_protocol::{HarnessKind, UsageGetResult, UsageSnapshot, UsageStatus};

use super::WindowLength;

/// A Harness row on the Sidebar Usage line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui::shell) struct UsageLineEntry {
    pub(super) harness: HarnessKind,
    pub(super) five_hour: Option<f64>,
    pub(super) weekly: Option<f64>,
}

impl UsageLineEntry {
    pub(in crate::ui::shell) fn has_data(self) -> bool {
        self.five_hour.is_some() || self.weekly.is_some()
    }
}

fn snapshot_for(observed: Option<&UsageGetResult>, harness: HarnessKind) -> Option<&UsageSnapshot> {
    observed?.harnesses.get(harness.as_str())
}

fn window_value(snapshot: Option<&UsageSnapshot>, length: WindowLength) -> Option<f64> {
    snapshot?
        .windows
        .iter()
        .filter(|window| WindowLength::classify(window.duration_seconds) == length)
        .filter_map(|window| window.used_percent)
        .max_by(f64::total_cmp)
}

pub(super) fn window_reset(snapshot: Option<&UsageSnapshot>, length: WindowLength) -> Option<u64> {
    let snapshot = snapshot?;
    snapshot
        .windows
        .iter()
        .find(|window| {
            WindowLength::classify(window.duration_seconds) == length
                && window.resets_at_epoch_seconds.is_some()
        })
        .and_then(|window| window.resets_at_epoch_seconds)
        .or(snapshot.resets_at_epoch_seconds)
}

pub(in crate::ui::shell) fn entry_for(
    observed: Option<&UsageGetResult>,
    harness: HarnessKind,
) -> UsageLineEntry {
    let snapshot = snapshot_for(observed, harness);
    UsageLineEntry {
        harness,
        five_hour: window_value(snapshot, WindowLength::FiveHours),
        weekly: window_value(snapshot, WindowLength::Weekly),
    }
}

fn has_usage_data(observed: Option<&UsageGetResult>, harness: HarnessKind) -> bool {
    let Some(snapshot) = snapshot_for(observed, harness) else {
        return false;
    };
    entry_for(observed, harness).has_data() || snapshot.status == UsageStatus::Limited
}

pub(in crate::ui::shell) fn pinned_harnesses(pins: Option<&[String]>) -> BTreeSet<HarnessKind> {
    let Some(pins) = pins else {
        return BTreeSet::new();
    };
    HarnessKind::ALL
        .into_iter()
        .filter(|harness| pins.iter().any(|pin| pin == harness.as_str()))
        .collect()
}

/// The Harnesses shown on the line, in display order, with both values.
pub(in crate::ui::shell) fn line_entries(
    observed: Option<&UsageGetResult>,
    pins: Option<&[String]>,
) -> Vec<UsageLineEntry> {
    let Some(pins) = pins else {
        return HarnessKind::ALL
            .into_iter()
            .filter(|&harness| has_usage_data(observed, harness))
            .map(|harness| entry_for(observed, harness))
            .collect();
    };
    let pinned = pinned_harnesses(Some(pins));
    HarnessKind::ALL
        .into_iter()
        .filter(|harness| pinned.contains(harness))
        .map(|harness| entry_for(observed, harness))
        .collect()
}

/// Whether a Harness row has a pin check mark in the popover.
pub(in crate::ui::shell) fn is_pinned(
    observed: Option<&UsageGetResult>,
    pins: Option<&[String]>,
    harness: HarnessKind,
) -> bool {
    match pins {
        None => has_usage_data(observed, harness),
        Some(_) => pinned_harnesses(pins).contains(&harness),
    }
}

/// The explicit pins after toggling `harness`. Without an earlier choice, the
/// data Harnesses that the line shows become the starting pins.
pub(in crate::ui::shell) fn toggled_pins(
    observed: Option<&UsageGetResult>,
    pins: Option<&[String]>,
    harness: HarnessKind,
) -> Vec<String> {
    let mut current: Vec<String> = match pins {
        Some(list) => list.to_vec(),
        None => line_entries(observed, None)
            .into_iter()
            .map(|entry| entry.harness.as_str().to_owned())
            .collect(),
    };
    let id = harness.as_str();
    if current.iter().any(|pin| pin == id) {
        current.retain(|pin| pin != id);
    } else {
        current.push(id.to_owned());
    }
    let mut ordered: Vec<String> = HarnessKind::ALL
        .into_iter()
        .filter(|candidate| current.iter().any(|pin| pin == candidate.as_str()))
        .map(|candidate| candidate.as_str().to_owned())
        .collect();
    for pin in current {
        if !ordered.contains(&pin) {
            ordered.push(pin);
        }
    }
    ordered
}

pub(in crate::ui::shell) fn value_label(value: Option<f64>) -> String {
    value.map_or_else(|| "–".to_owned(), |value| format!("{value:.0}%"))
}

/// Distance until a Usage window resets, or an en dash when unknown.
pub(in crate::ui::shell) fn reset_label(
    reset_epoch_seconds: Option<u64>,
    now_epoch_seconds: u64,
) -> String {
    let Some(reset) = reset_epoch_seconds else {
        return "–".to_owned();
    };
    let seconds = reset.saturating_sub(now_epoch_seconds);
    if seconds == 0 {
        return "now".to_owned();
    }
    if seconds < 60 {
        return "in <1m".to_owned();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("in {minutes}m");
    }
    let hours = minutes / 60;
    if hours < 24 {
        let remaining_minutes = minutes % 60;
        return if remaining_minutes == 0 {
            format!("in {hours}h")
        } else {
            format!("in {hours}h {remaining_minutes}m")
        };
    }
    let days = hours / 24;
    let remaining_hours = hours % 24;
    if remaining_hours == 0 {
        format!("in {days}d")
    } else {
        format!("in {days}d {remaining_hours}h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use zaino_protocol::UsageWindowDto;

    const NOW: u64 = 1_800_000_000;

    fn snapshot(five_hour: Option<f64>, weekly: Option<f64>) -> UsageSnapshot {
        let mut windows = Vec::new();
        if let Some(value) = five_hour {
            windows.push(UsageWindowDto {
                id: "5h".into(),
                label: "5-hour".into(),
                duration_seconds: Some(18_000),
                used_percent: Some(value),
                resets_at_epoch_seconds: Some(NOW + 7_200),
            });
        }
        if let Some(value) = weekly {
            windows.push(UsageWindowDto {
                id: "week".into(),
                label: "Weekly".into(),
                duration_seconds: Some(604_800),
                used_percent: Some(value),
                resets_at_epoch_seconds: Some(NOW + 3 * 86_400),
            });
        }
        UsageSnapshot {
            status: UsageStatus::Available,
            windows,
            ..UsageSnapshot::default()
        }
    }

    fn usage(entries: &[(HarnessKind, UsageSnapshot)]) -> UsageGetResult {
        UsageGetResult {
            harnesses: entries
                .iter()
                .map(|(harness, entry)| (harness.as_str().to_owned(), entry.clone()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    #[test]
    fn without_a_saved_choice_the_line_shows_only_harnesses_with_data() {
        let observed = usage(&[
            (HarnessKind::Claude, snapshot(Some(86.0), Some(41.0))),
            (HarnessKind::Agy, UsageSnapshot::default()),
            (HarnessKind::Codex, snapshot(None, Some(28.0))),
        ]);
        let entries = line_entries(Some(&observed), None);
        assert_eq!(
            entries,
            vec![
                UsageLineEntry {
                    harness: HarnessKind::Claude,
                    five_hour: Some(86.0),
                    weekly: Some(41.0),
                },
                UsageLineEntry {
                    harness: HarnessKind::Codex,
                    five_hour: None,
                    weekly: Some(28.0),
                },
            ]
        );
        assert_eq!(value_label(entries[0].five_hour), "86%");
        assert_eq!(value_label(entries[0].weekly), "41%");
        assert_eq!(value_label(entries[1].five_hour), "–");
    }

    #[test]
    fn saved_pins_show_pinned_harnesses_even_without_data_and_empty_is_distinct() {
        let observed = usage(&[(HarnessKind::Claude, snapshot(Some(86.0), Some(41.0)))]);
        let pinned = vec!["agy".to_owned(), "claude".to_owned()];
        let entries = line_entries(Some(&observed), Some(&pinned));
        assert_eq!(
            entries,
            vec![
                UsageLineEntry {
                    harness: HarnessKind::Claude,
                    five_hour: Some(86.0),
                    weekly: Some(41.0),
                },
                UsageLineEntry {
                    harness: HarnessKind::Agy,
                    five_hour: None,
                    weekly: None,
                },
            ]
        );
        assert_eq!(line_entries(Some(&observed), Some(&[])).len(), 0);
        let unknown = vec!["claude".to_owned(), "future-harness".to_owned()];
        assert_eq!(
            line_entries(Some(&observed), Some(&unknown))
                .iter()
                .map(|entry| entry.harness)
                .collect::<Vec<_>>(),
            vec![HarnessKind::Claude]
        );
    }

    #[test]
    fn toggling_pins_starts_from_the_shown_harnesses_and_reaches_an_empty_choice() {
        let observed = usage(&[
            (HarnessKind::Claude, snapshot(Some(86.0), Some(41.0))),
            (HarnessKind::Codex, snapshot(Some(10.0), Some(20.0))),
        ]);
        assert_eq!(
            toggled_pins(Some(&observed), None, HarnessKind::Agy),
            vec!["claude", "agy", "codex"]
        );
        assert_eq!(
            toggled_pins(Some(&observed), None, HarnessKind::Claude),
            vec!["codex"]
        );
        assert_eq!(
            toggled_pins(
                Some(&observed),
                Some(&["claude".to_owned(), "future".to_owned()]),
                HarnessKind::Claude
            ),
            vec!["future"]
        );
        assert_eq!(
            toggled_pins(Some(&observed), Some(&[]), HarnessKind::Agy),
            vec!["agy"]
        );
        assert!(is_pinned(Some(&observed), None, HarnessKind::Claude));
        assert!(!is_pinned(Some(&observed), None, HarnessKind::Agy));
        assert!(is_pinned(
            Some(&observed),
            Some(&["agy".into()]),
            HarnessKind::Agy
        ));
        assert!(!is_pinned(Some(&observed), Some(&[]), HarnessKind::Claude));
    }

    #[test]
    fn reset_labels_show_the_distance_to_the_reset() {
        assert_eq!(reset_label(None, NOW), "–");
        assert_eq!(reset_label(Some(NOW), NOW), "now");
        assert_eq!(reset_label(Some(NOW + 30), NOW), "in <1m");
        assert_eq!(reset_label(Some(NOW + 45 * 60), NOW), "in 45m");
        assert_eq!(reset_label(Some(NOW + 2 * 3600), NOW), "in 2h");
        assert_eq!(
            reset_label(Some(NOW + 2 * 3600 + 15 * 60), NOW),
            "in 2h 15m"
        );
        assert_eq!(reset_label(Some(NOW + 3 * 86_400), NOW), "in 3d");
        assert_eq!(
            reset_label(Some(NOW + 3 * 86_400 + 5 * 3600), NOW),
            "in 3d 5h"
        );
    }
}
