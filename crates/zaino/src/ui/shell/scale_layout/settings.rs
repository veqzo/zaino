use super::*;
impl Fixture {
    fn show_control(&mut self, selector: &str) {
        self.settings_section(match selector {
            "settings-restart" | "settings-root-path-0" => Section::Daemon(0),
            "settings-reduce-motion" => Section::General,
            _ => Section::Workspaces,
        });
    }
    fn edit_motion(&mut self) {
        self.shell.update(&mut self.view, |shell, cx| {
            shell
                .settings_page
                .update(cx, SettingsPage::toggle_reduce_motion);
        });
        self.settle();
    }
}
struct LongSettings {
    fixture: Fixture,
    managed_id: String,
    workspace_path: String,
    search_root: String,
}

fn fixture_with_long_settings(app: &mut TestAppContext) -> anyhow::Result<LongSettings> {
    let workspace_path = format!(
        "/work/{}checkout",
        "long-workspace-directory-segment/".repeat(8)
    );
    let common_dir = format!(
        "/work/{}.git",
        "long-repository-directory-segment/".repeat(8)
    );
    let search_root = format!(
        "/data/{}projects",
        "long-search-root-directory-segment/".repeat(8)
    );
    let managed = Rc::new(RefCell::new(String::new()));
    let managed_setup = Rc::clone(&managed);
    let workspace_setup = workspace_path.clone();
    let common_setup = common_dir.clone();
    let git_dir = format!("{common_dir}/worktrees/wt-demo");
    let search_root_setup = search_root.clone();
    let fixture = Fixture::with(app, move |client| {
        let workspace = client.add_managed_worktree("/work/root/wt-demo", "wt-demo", "feat/demo");
        *managed_setup.borrow_mut() = workspace.id;
        client.require_workspace_confirmation(workspace_setup, common_setup, git_dir);
        if let Some(mut settings) = client.settings() {
            settings.search_roots = vec![search_root_setup];
            client.set_settings(settings);
        }
    })?;
    Ok(LongSettings {
        fixture,
        managed_id: managed.borrow().clone(),
        workspace_path,
        search_root,
    })
}

#[gpui::test]
fn settings_fits_without_horizontal_scroll_at_150_percent(app: &mut TestAppContext) {
    let mut setup = fixture_with_long_settings(app).unwrap();
    let fixture = &mut setup.fixture;
    fixture.show(Page::Settings);
    fixture.edit_motion();
    fixture.enter_long_workspace_path(&setup.workspace_path);

    let main = fixture.wait("main-panel");
    let confirm = fixture.wait("workspace-confirm-card");
    let path = fixture.wait("workspace-confirm-path");
    assert!(
        path.left() >= confirm.left() - px(1.0) && path.right() <= confirm.right() + px(1.0),
        "long Workspace path leaves the confirm card: path {path:?}, card {confirm:?}"
    );
    fixture.settings_section(Section::Daemon(0));
    let directories = fixture.wait("Directories");
    let root = fixture.wait("settings-root-path-0");
    assert!(
        root.left() >= directories.left() - px(1.0)
            && root.right() <= directories.right() + px(1.0),
        "long search root {:?} leaves its card: {root:?}, card {directories:?}",
        setup.search_root
    );
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() >= main.left() - px(1.0) && content.right() <= main.right() + px(1.0),
        "Settings needs horizontal scroll at 150 %: content {content:?}, main {main:?}"
    );
    let archive: &'static str = format!("settings-archive-{}", setup.managed_id).leak();
    for selector in [
        "settings-save",
        "settings-restart",
        "settings-add-workspace",
        archive,
        "settings-reduce-motion",
        "settings-github-tickets-0",
        "workspace-confirm-path",
        "workspace-confirm-common-dir",
        "workspace-confirm-add",
        "workspace-confirm-cancel",
        "settings-root-path-0",
    ] {
        fixture.show_control(selector);
        let bounds = fixture.wait(selector);
        assert!(
            inside_horizontally(bounds, main),
            "{selector} is cut off at 150 %: {bounds:?} in {main:?}"
        );
    }
}

#[gpui::test]
fn settings_scrolls_to_complete_right_edge_with_panel_open_at_150_percent(
    app: &mut TestAppContext,
) {
    let mut setup = fixture_with_long_settings(app).unwrap();
    let fixture = &mut setup.fixture;
    fixture.show(Page::Session);
    fixture.open_right_panel();
    fixture.show(Page::Settings);
    fixture.edit_motion();
    fixture.enter_long_workspace_path(&setup.workspace_path);

    let main = fixture.wait("main-panel");
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() >= main.left() - px(1.0) && content.right() > main.right() + px(1.0),
        "Settings should start at the left and scroll with the panel open: content {content:?}, main {main:?}"
    );
    for selector in ["workspace-confirm-add", "workspace-confirm-cancel"] {
        let bounds = fixture.wait(selector);
        assert!(
            inside_horizontally(bounds, main),
            "{selector} is cut off at the start: {bounds:?} in {main:?}"
        );
    }
    fixture.scroll(
        main.center(),
        point(px(-4000.0), px(0.0)), // fixed-px: scroll distance
    );
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() < main.left() - px(1.0),
        "Settings did not scroll right: content {content:?}, main {main:?}"
    );
    assert!(
        content.right() <= main.right() + px(1.0) && content.right() >= main.right() - px(1.0),
        "scroll end does not show the complete right edge: content {content:?}, main {main:?}"
    );
    let archive: &'static str = format!("settings-archive-{}", setup.managed_id).leak();
    for selector in [
        "settings-save",
        "settings-restart",
        "settings-add-workspace",
        archive,
        "settings-reduce-motion",
        "settings-github-tickets-0",
    ] {
        fixture.show_control(selector);
        let bounds = fixture.wait(selector);
        assert!(
            inside_horizontally(bounds, main),
            "{selector} is not reachable at the scroll end: {bounds:?} in {main:?}"
        );
    }
    let confirm = fixture.wait("workspace-confirm-card");
    let path = fixture.wait("workspace-confirm-path");
    assert!(
        path.right() <= confirm.right() + px(1.0),
        "long Workspace path leaves the confirm card: path {path:?}, card {confirm:?}"
    );
    assert!(
        path.right() <= main.right() + px(1.0),
        "long Workspace path is cut off at the scroll end: {path:?} in {main:?}"
    );
    fixture.settings_section(Section::Daemon(0));
    let directories = fixture.wait("Directories");
    let root = fixture.wait("settings-root-path-0");
    assert!(
        root.right() <= directories.right() + px(1.0),
        "long search root leaves its card: {root:?}, card {directories:?}"
    );
    assert!(
        root.right() <= main.right() + px(1.0),
        "long search root is cut off at the scroll end: {root:?} in {main:?}"
    );
}
