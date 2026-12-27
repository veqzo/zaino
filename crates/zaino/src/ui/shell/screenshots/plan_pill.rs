//! Demo Session Progress data for the #440 plan pill screenshots.

use gpui::{Context, Window, point, px};
use zaino_protocol::{
    BindingSource, SessionProgress, SessionStep, StepEntry, StepStatus, TicketBinding, TicketData,
    TicketSnapshot, TicketState,
};

use super::super::{ZainoShell, toast};
use crate::ui::views::ticket_details::TicketDetailsAnchor;

fn demo_plan_progress(last_updated_ms: Option<u64>) -> SessionProgress {
    SessionProgress {
        binding: Some(TicketBinding {
            repo: "octo/zaino".into(),
            number: 42,
            source: BindingSource::Branch,
        }),
        github: TicketSnapshot {
            ticket: Some(TicketData {
                title: "Fix GPUI focus ring".into(),
                state: TicketState::Open,
                spec: None,
                counts: None,
            }),
            last_updated_ms,
            ..Default::default()
        },
        step: Some(SessionStep {
            position: 3,
            count: 4,
            text: "Add a GPUI test".into(),
            entries: vec![
                StepEntry {
                    text: "Inspect close_tab and focus wiring".into(),
                    status: StepStatus::Done,
                },
                StepEntry {
                    text: "Restore focus to the adjacent tab".into(),
                    status: StepStatus::Done,
                },
                StepEntry {
                    text: "Add a GPUI test".into(),
                    status: StepStatus::Current,
                },
                StepEntry {
                    text: "Run UI tests and verify".into(),
                    status: StepStatus::Rest,
                },
            ],
        }),
        ..Default::default()
    }
}

pub(super) fn prepare_ticket_details(
    shell: &mut ZainoShell,
    session: &str,
    window: &mut Window,
    cx: &mut Context<ZainoShell>,
) {
    shell.edit_prompt(session, "", 0, cx);
    if let Some(current) = shell.workspace_shell.model.session(session) {
        let mut dto = (**current).clone();
        dto.progress = Some(SessionProgress {
            binding: Some(TicketBinding {
                repo: "octo/zaino".into(),
                number: 42,
                source: BindingSource::Branch,
            }),
            github: TicketSnapshot {
                ticket: Some(TicketData {
                    title: "Add keyboard navigation".into(),
                    state: TicketState::Open,
                    spec: None,
                    counts: None,
                }),
                stale: false,
                error_reason: None,
                last_updated_ms: None,
            },
            ..Default::default()
        });
        shell.workspace_shell.model.refresh_session(dto);
    }
    shell.open_ticket_details(
        session,
        TicketDetailsAnchor::Pill,
        point(px(720.), px(640.)), // fixed-px: pointer position
        window,
        cx,
    );
}

pub(super) fn prepare_session_pill(
    shell: &mut ZainoShell,
    session: &str,
    cx: &mut Context<ZainoShell>,
) {
    shell.ticket_details.close();
    shell.publish_ticket_details(cx);
    shell.toast_view.update(cx, toast::ToastView::clear);
    let progress = demo_plan_progress(Some(crate::model::progress::now_epoch_ms()));
    if let Some(current) = shell.workspace_shell.model.session(session) {
        let mut dto = (**current).clone();
        dto.progress = Some(progress);
        shell.workspace_shell.model.refresh_session(dto);
    }
    shell.change_workspace_tabs(cx, |model| model.open_session(session, false));
    cx.notify();
}

pub(super) fn open_plan_popover(
    shell: &mut ZainoShell,
    session: &str,
    window: &mut Window,
    cx: &mut Context<ZainoShell>,
) {
    shell.open_ticket_details(
        session,
        TicketDetailsAnchor::Pill,
        point(px(720.), px(640.)), // fixed-px: pointer position
        window,
        cx,
    );
}
