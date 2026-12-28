//! Undo and redo in the Message composer (#470).
use super::*;
use gpui::{ClipboardItem, ClipboardKind};

const UNDO: &str = if cfg!(target_os = "macos") {
    "cmd-z"
} else {
    "ctrl-z"
};
const REDO: &str = if cfg!(target_os = "macos") {
    "cmd-shift-z"
} else {
    "ctrl-shift-z"
};
const PASTE: &str = if cfg!(target_os = "macos") {
    "cmd-v"
} else {
    "ctrl-v"
};
const COPY: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};

fn draft_text(fixture: &Fixture) -> String {
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .sessions
            .draft_text(&fixture.session_id)
            .unwrap_or_default()
            .to_owned()
    })
}

fn press(fixture: &mut Fixture, keys: &str) {
    fixture.view.simulate_keystrokes(keys);
    fixture.view.run_until_parked_with_frame();
}

fn set_clipboard(fixture: &Fixture, text: &str) {
    fixture.view.platform().write_clipboard(
        ClipboardKind::Standard,
        ClipboardItem::new_string(text.to_owned()),
    );
}

fn copy_selected(fixture: &mut Fixture) -> String {
    set_clipboard(fixture, "kept");
    fixture.view.simulate_keystrokes(COPY);
    fixture
        .view
        .platform()
        .read_clipboard(ClipboardKind::Standard)
        .and_then(|item| item.text())
        .unwrap_or_default()
}

fn open_composer(fixture: &mut Fixture) {
    fixture.open_session();
    fixture.click("session-composer");
}

#[gpui::test]
async fn composer_undo_redo_restores_text_and_selection(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    open_composer(&mut fixture);
    fixture.view.simulate_input("alpha beta");
    fixture.view.run_until_parked_with_frame();

    press(&mut fixture, "shift-left shift-left shift-left shift-left");
    assert_eq!(copy_selected(&mut fixture), "beta");
    press(&mut fixture, "backspace");
    assert_eq!(draft_text(&fixture), "alpha ");

    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "alpha beta");
    assert_eq!(
        copy_selected(&mut fixture),
        "beta",
        "undo restores the selection"
    );

    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "alpha ");

    set_clipboard(&fixture, "gamma");
    press(&mut fixture, PASTE);
    assert_eq!(draft_text(&fixture), "alpha gamma");

    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "alpha ");
    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "alpha beta");
    assert_eq!(
        copy_selected(&mut fixture),
        "beta",
        "undo restores the pre-delete selection"
    );

    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "alpha ");
    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "alpha gamma");
    fixture.view.simulate_input("!");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        draft_text(&fixture),
        "alpha gamma!",
        "redo restores the caret after paste"
    );
}

#[gpui::test]
async fn ime_composition_is_one_undo_step(app: &mut TestAppContext) {
    use gpui::PlatformWindow as _;

    let mut fixture = Fixture::new(app).await.unwrap();
    open_composer(&mut fixture);
    fixture.view.simulate_input("start ");
    fixture.view.run_until_parked_with_frame();

    let mut platform = fixture.view.platform_window();
    let mut handler = platform
        .take_input_handler()
        .expect("composer input handler");
    handler.replace_and_mark_text_in_range(None, "k", Some(1..1));
    handler.replace_and_mark_text_in_range(None, "ka", Some(2..2));
    handler.replace_and_mark_text_in_range(None, "か", Some(1..1));
    handler.unmark_text();
    platform.set_input_handler(handler);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(draft_text(&fixture), "start か");

    press(&mut fixture, UNDO);
    assert_eq!(
        draft_text(&fixture),
        "start ",
        "one composition is one undo step"
    );
    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "start か");
}

#[gpui::test]
async fn undo_keeps_file_references_consistent(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .set_workspace_paths(vec!["src/lib.rs".into()]);
    open_composer(&mut fixture);
    fixture.view.simulate_input("read @lib");
    fixture.wait("completion-src/lib.rs");
    fixture.click("completion-src/lib.rs");
    assert_eq!(draft_text(&fixture), "read src/lib.rs");

    fixture.view.simulate_keystrokes("home");
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(draft_text(&fixture), "xread src/lib.rs");

    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "read src/lib.rs");
    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "read @lib");
    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "read src/lib.rs");
    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "xread src/lib.rs");

    fixture.click("session-send");
    fixture.wait("session-user-1");
    let calls = fixture.client.session_prompt_calls();
    let prompt = calls.last().expect("sent prompt");
    assert_eq!(prompt.text, "xread src/lib.rs");
    assert_eq!(
        prompt.paths,
        vec![zaino_protocol::PromptPath {
            start: 6,
            path: "src/lib.rs".into(),
        }]
    );
}

#[gpui::test]
async fn edit_or_send_clears_redo_history(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    open_composer(&mut fixture);
    fixture.view.simulate_input("abc");
    fixture.view.run_until_parked_with_frame();
    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "ab");

    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(draft_text(&fixture), "abx");
    press(&mut fixture, REDO);
    assert_eq!(
        draft_text(&fixture),
        "abx",
        "a new edit clears the redo history"
    );

    fixture.click("session-send");
    fixture.wait("session-user-1");
    fixture.wait_until("draft cleared", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("")
        })
    });
    fixture.click("session-composer");
    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "");
    press(&mut fixture, REDO);
    assert_eq!(
        draft_text(&fixture),
        "",
        "sending clears undo and redo history"
    );

    fixture.view.simulate_input("n");
    fixture.view.run_until_parked_with_frame();
    press(&mut fixture, UNDO);
    assert_eq!(draft_text(&fixture), "", "undo only reaches the new edit");
    press(&mut fixture, REDO);
    assert_eq!(draft_text(&fixture), "n");
}
