//! Captures for design pictures that have no scene in another screenshot module.

use super::Setup;

pub(super) fn capture(
    shot: &mut impl FnMut(&str, &Setup<'_>) -> anyhow::Result<()>,
    session: &str,
) -> anyhow::Result<()> {
    shot("446-search-empty", &|s, w, cx| {
        s.toast_view
            .update(cx, super::super::toast::ToastView::clear);
        s.toggle_palette(w, cx);
    })?;
    shot("446-sidebar-one-line", &|s, w, cx| {
        s.toggle_palette(w, cx);
        s.change_workspace_tabs(cx, |model| model.open_session(session, false));
    })?;
    Ok(())
}
