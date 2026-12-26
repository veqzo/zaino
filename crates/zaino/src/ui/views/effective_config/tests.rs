use super::TokenCountUp;
use super::state::import_confirmation;
use crate::daemon_client::DaemonClientError;
use crate::model::effective::ImportConfirmationKind;
use zaino_protocol::{INVALID_PARAMS, ImportFileErrorData};

#[test]
fn count_up_eases_twenty_percent_per_frame_and_snaps_within_six() {
    let mut count = TokenCountUp::new(false);
    count.retarget(1200, false);
    assert_eq!(count.displayed(), 0);
    assert!(count.active());
    count.step();
    assert!((count.current - 240.0).abs() < 1e-3);
    count.step();
    assert!((count.current - 432.0).abs() < 1e-3);
    let mut steps = 2;
    while count.active() && steps < 100 {
        count.step();
        steps += 1;
    }
    assert_eq!(count.displayed(), 1200);
    assert_eq!(count.current, 1200.0);
    assert!(!count.active());

    let mut near = TokenCountUp::new(false);
    near.retarget(5, false);
    near.step();
    assert_eq!(near.displayed(), 5);
    assert_eq!(near.current, 5.0);
    assert!(!near.active());
}

#[test]
fn count_up_retargets_from_the_current_value() {
    let mut count = TokenCountUp::new(false);
    count.retarget(1200, false);
    count.step();
    count.step();
    let current = count.current;
    count.retarget(600, false);
    assert_eq!(count.current, current);
    assert!(count.active());
    count.step();
    assert!((count.current - (current + (600.0 - current) * 0.2)).abs() < 1e-3);
}

#[test]
fn count_up_jumps_to_the_target_under_reduce_motion() {
    let mut count = TokenCountUp::new(false);
    count.retarget(1200, false);
    count.step();
    assert!(count.active());
    count.set_reduce_motion(true);
    assert_eq!(count.displayed(), 1200);
    assert!(!count.active());

    let mut reduced = TokenCountUp::new(true);
    reduced.retarget(900, true);
    assert_eq!(reduced.displayed(), 900);
    assert!(!reduced.active());
    assert!(!reduced.step());
}

#[test]
fn unconfirmed_changes_reopens_the_inline_confirmation() {
    let data = serde_json::to_value(ImportFileErrorData::UnconfirmedChanges {
        store_paths: vec!["mcp/second.toml".to_owned()],
        preview: "preview-id".to_owned(),
    })
    .expect("serialize import error");
    let error = DaemonClientError::Rpc {
        code: INVALID_PARAMS,
        message: "Import confirmation does not cover every changed Store path".to_owned(),
        data: Some(data),
    };
    assert_eq!(
        import_confirmation(&error),
        Some((
            ImportConfirmationKind::UnconfirmedChanges,
            vec!["mcp/second.toml".to_owned()],
            "preview-id".to_owned(),
        ))
    );
}

#[test]
fn destination_exists_uses_the_overwrite_confirmation() {
    let data = serde_json::to_value(ImportFileErrorData::DestinationExists {
        store_paths: vec!["settings.toml".to_owned()],
        preview: "preview-id".to_owned(),
    })
    .expect("serialize import error");
    let error = DaemonClientError::Rpc {
        code: INVALID_PARAMS,
        message: "Store destination already exists".to_owned(),
        data: Some(data),
    };
    assert_eq!(
        import_confirmation(&error),
        Some((
            ImportConfirmationKind::DestinationExists,
            vec!["settings.toml".to_owned()],
            "preview-id".to_owned(),
        ))
    );
}
