use serde_json::json;
use zaino_protocol::heartbeat::{
    DenialReason, HeartbeatRun, ScheduleCreate, TimeTrigger, validate_trigger_mode,
};

#[test]
fn trigger_mode_limits_blank_long_and_control_values() {
    let longest = "a".repeat(256);
    for valid in [None, Some("plan"), Some("read-only"), Some(&*longest)] {
        assert_eq!(validate_trigger_mode(valid), Ok(()), "{valid:?}");
    }
    let too_long = "a".repeat(257);
    for invalid in ["", "  ", "plan\n", "\u{1b}[31mplan", &*too_long] {
        assert!(validate_trigger_mode(Some(invalid)).is_err(), "{invalid:?}");
    }
}

#[test]
fn schedule_without_optional_fields_archives_and_has_no_mode() -> serde_json::Result<()> {
    let wire = json!({
        "workspace_id": "ws-1",
        "role": "reviewer",
        "prompt": "audit",
        "trigger": {"cron": "0 9 * * *"}
    });
    let schedule: ScheduleCreate = serde_json::from_value(wire.clone())?;
    assert!(schedule.auto_archive);
    assert_eq!(schedule.mode, None);
    assert_eq!(schedule.trigger, TimeTrigger::Cron("0 9 * * *".into()));

    let mut unknown = wire;
    unknown["modes"] = json!("plan");
    assert!(serde_json::from_value::<ScheduleCreate>(unknown).is_err());
    Ok(())
}

#[test]
fn history_reads_removed_denial_reasons_as_mode_unavailable() -> serde_json::Result<()> {
    for reason in [
        "unsafe_harness",
        "asking_mode_unavailable",
        "mode_unavailable",
    ] {
        let run: HeartbeatRun = serde_json::from_value(json!({
            "scheduled_at": 60, "outcome": "refused", "reason": reason
        }))?;
        assert_eq!(run.reason, Some(DenialReason::ModeUnavailable));
        assert_eq!(serde_json::to_value(run)?["reason"], "mode_unavailable");
    }
    Ok(())
}
