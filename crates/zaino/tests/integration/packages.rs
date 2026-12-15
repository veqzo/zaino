use std::pin::pin;

use futures_util::poll;
use zaino::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification, MockDaemonClient};
use zaino::model::{
    AddDialogPhase, AddPackageDialog, AddSkillChoice, PackageBusy, ShellState,
    SkillPackagesViewModel, UpdateChecks, UpdateState,
};
use zaino_protocol::{
    ConfigCategoryKind, DiscoveredSkillDto, PackageListItemDto, PackageSkillPatchDto,
    PackageUpdateCheckDto, PackageUpdateOutcomeDto, PackagesAddResult, PackagesCheckUpdatesResult,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveResult, PackagesUpdateResult,
    StoreEntrySummary, UpstreamStatusDto,
};

const PACKAGE_NAME: &str = "acme-skills";
const COMMIT: &str = "abcdef1234567890abcdef1234567890abcdef12";
const NEXT_COMMIT: &str = "cafebabe1234567890abcdef1234567890abcdef";
const UPSTREAM_COMMIT: &str = "beef1234567890abcdef1234567890abcdef12";

fn skill_entry(name: &str, tokens: usize) -> StoreEntrySummary {
    StoreEntrySummary {
        path: format!("skills/{name}/SKILL.md"),
        category: ConfigCategoryKind::Skills,
        name: name.to_owned(),
        approx_tokens: Some(tokens),
        drifted: false,
        native_path: None,
        one_to_one: false,
        adopt_into_source: false,
    }
}

fn package(name: &str, upstream: UpstreamStatusDto) -> PackageListItemDto {
    PackageListItemDto {
        name: name.to_owned(),
        repo: "https://github.com/acme/skills.git".to_owned(),
        git_ref: None,
        commit: COMMIT.to_owned(),
        license: Some("MIT".to_owned()),
        skills: vec!["alpha".to_owned(), "beta".to_owned()],
        patches: vec![
            PackageSkillPatchDto {
                skill: "alpha".to_owned(),
                added: 2,
                removed: 1,
                patch_path: Some(format!("packages/{name}/patches/alpha.patch")),
            },
            PackageSkillPatchDto {
                skill: "beta".to_owned(),
                added: 0,
                removed: 0,
                patch_path: None,
            },
        ],
        upstream,
    }
}

fn update_available() -> UpstreamStatusDto {
    UpstreamStatusDto::UpdateAvailable {
        commit: UPSTREAM_COMMIT.to_owned(),
    }
}

fn package_with_commit(
    name: &str,
    upstream: UpstreamStatusDto,
    commit: &str,
) -> PackageListItemDto {
    let mut item = package(name, upstream);
    commit.clone_into(&mut item.commit);
    item
}

fn updated_outcome(conflicts: Vec<String>) -> PackageUpdateOutcomeDto {
    PackageUpdateOutcomeDto {
        name: PACKAGE_NAME.to_owned(),
        old_commit: COMMIT.to_owned(),
        new_commit: NEXT_COMMIT.to_owned(),
        updated: true,
        conflicts,
    }
}

#[tokio::test]
async fn load_builds_cards_with_repo_commit_license_skill_tokens_and_patches() -> anyhow::Result<()>
{
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, update_available())],
    });
    mock.set_skill_entries(vec![skill_entry("alpha", 120), skill_entry("beta", 240)]);

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;

    assert!(!view_model.is_empty());
    assert_eq!(view_model.packages.len(), 1);
    let card = &view_model.packages[0];
    assert_eq!(card.repo_display, "acme/skills");
    assert_eq!(card.short_commit, "abcdef1");
    assert_eq!(card.license.as_deref(), Some("MIT"));
    assert_eq!(card.skills.len(), 2);
    assert_eq!(card.skills[0].name, "alpha");
    assert_eq!(card.skills[0].approx_tokens, Some(120));
    assert_eq!(
        card.skills[0]
            .patch
            .map(|patch| (patch.added, patch.removed)),
        Some((2, 1))
    );
    assert_eq!(card.skills[0].store_path, "skills/alpha/SKILL.md");
    assert_eq!(card.skills[1].approx_tokens, Some(240));
    assert!(card.skills[1].patch.is_none());
    assert_ne!(card.busy, PackageBusy::Updating);
    assert!(matches!(card.update, UpdateState::UpdateAvailable { .. }));
    assert_eq!(view_model.update_count, 1);
    Ok(())
}

#[tokio::test]
async fn check_updates_updates_cards_and_sidebar_count() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![
            package(PACKAGE_NAME, UpstreamStatusDto::UpToDate),
            package("other", UpstreamStatusDto::UpToDate),
        ],
    });
    mock.set_check_updates_result(PackagesCheckUpdatesResult {
        packages: vec![
            PackageUpdateCheckDto {
                name: PACKAGE_NAME.to_owned(),
                current_commit: COMMIT.to_owned(),
                upstream: update_available(),
            },
            PackageUpdateCheckDto {
                name: "other".to_owned(),
                current_commit: COMMIT.to_owned(),
                upstream: UpstreamStatusDto::UpToDate,
            },
        ],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert_eq!(view_model.update_count, 0);

    view_model.check_updates(&mock).await;

    assert_eq!(mock.check_updates_calls(), 1);
    assert_eq!(view_model.update_count, 1);
    assert!(matches!(
        view_model.package(PACKAGE_NAME).map(|card| &card.update),
        Some(UpdateState::UpdateAvailable { commit }) if commit == UPSTREAM_COMMIT
    ));
    assert_eq!(
        view_model.package("other").map(|card| &card.update),
        Some(&UpdateState::UpToDate)
    );

    let mut state = ShellState::default();
    view_model.apply_sidebar_hint(&mut state);
    assert_eq!(state.update_hint().as_deref(), Some("1 update"));
    Ok(())
}

#[tokio::test]
async fn load_without_skill_entries_shows_unknown_tokens() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;

    let card = view_model.package(PACKAGE_NAME).expect("card");
    assert!(
        card.skills
            .iter()
            .all(|skill| skill.approx_tokens.is_none())
    );
    Ok(())
}

#[tokio::test]
async fn update_package_marks_busy_then_applies_new_commit() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, update_available())],
    });
    mock.set_update_result(PackagesUpdateResult {
        outcomes: vec![updated_outcome(Vec::new())],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(matches!(
        view_model.package(PACKAGE_NAME).map(|card| &card.update),
        Some(UpdateState::UpdateAvailable { .. })
    ));

    assert!(view_model.begin_update(PACKAGE_NAME));
    assert_eq!(
        view_model.package(PACKAGE_NAME).map(|card| card.busy),
        Some(PackageBusy::Updating)
    );
    assert!(!view_model.begin_update(PACKAGE_NAME));

    let result = SkillPackagesViewModel::fetch_update(&mock, PACKAGE_NAME, false).await;
    view_model.apply_update_result(PACKAGE_NAME, result, false);

    let calls = mock.update_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name.as_deref(), Some(PACKAGE_NAME));
    assert!(!calls[0].write_conflicts);

    let card = view_model.package(PACKAGE_NAME).expect("updated card");
    assert_eq!(card.commit, NEXT_COMMIT);
    assert_eq!(card.short_commit, "cafebab");
    assert_eq!(card.update, UpdateState::UpToDate);
    assert_eq!(card.busy, PackageBusy::Idle);
    assert_eq!(view_model.update_count, 0);
    Ok(())
}

#[tokio::test]
async fn structured_conflict_data_shows_files_and_resolves_cleanly() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, update_available())],
    });
    mock.set_update_error(
        "update aborted due to conflicts",
        Some(serde_json::json!({
            "kind": "merge_conflict",
            "packages": [PACKAGE_NAME],
            "conflicts": ["skills/alpha/SKILL.md", "skills/beta/SKILL.md"],
        })),
    );

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(view_model.begin_update(PACKAGE_NAME));
    let result = SkillPackagesViewModel::fetch_update(&mock, PACKAGE_NAME, false).await;
    view_model.apply_update_result(PACKAGE_NAME, result, false);

    let card = view_model.package(PACKAGE_NAME).expect("conflict card");
    assert_eq!(card.busy, PackageBusy::Idle);
    let conflict = card.conflict.as_ref().expect("conflict state");
    assert_eq!(
        conflict.files,
        vec![
            "skills/alpha/SKILL.md".to_owned(),
            "skills/beta/SKILL.md".to_owned()
        ]
    );
    assert!(!conflict.markers_written);

    // An unresolved conflict stays visible through a reload.
    let generation = view_model.begin_load();
    let loaded = SkillPackagesViewModel::fetch_packages(&mock).await;
    view_model.apply_load_result(generation, loaded);
    let conflict = view_model
        .package(PACKAGE_NAME)
        .and_then(|card| card.conflict.as_ref())
        .expect("unresolved conflict survives reload");
    assert!(!conflict.markers_written);
    assert_eq!(conflict.files.len(), 2);

    mock.set_update_result(PackagesUpdateResult {
        outcomes: vec![updated_outcome(vec!["skills/alpha/SKILL.md".to_owned()])],
    });
    assert!(view_model.begin_update(PACKAGE_NAME));
    let result = SkillPackagesViewModel::fetch_update(&mock, PACKAGE_NAME, true).await;
    view_model.apply_update_result(PACKAGE_NAME, result, true);

    let calls = mock.update_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].write_conflicts);
    assert!(
        view_model
            .package(PACKAGE_NAME)
            .and_then(|card| card.conflict.as_ref())
            .is_some_and(|conflict| conflict.markers_written)
    );

    // A written conflict also stays visible through a reload.
    let generation = view_model.begin_load();
    let loaded = SkillPackagesViewModel::fetch_packages(&mock).await;
    view_model.apply_load_result(generation, loaded);
    assert!(
        view_model
            .package(PACKAGE_NAME)
            .and_then(|card| card.conflict.as_ref())
            .is_some_and(|conflict| conflict.markers_written)
    );

    // Only an explicit Dismiss clears it.
    view_model.dismiss_conflict(PACKAGE_NAME);
    assert!(
        view_model
            .package(PACKAGE_NAME)
            .is_some_and(|card| card.conflict.is_none())
    );

    // An update with no remaining conflicts also clears the card.
    mock.set_update_result(PackagesUpdateResult {
        outcomes: vec![updated_outcome(Vec::new())],
    });
    assert!(view_model.begin_update(PACKAGE_NAME));
    let result = SkillPackagesViewModel::fetch_update(&mock, PACKAGE_NAME, true).await;
    view_model.apply_update_result(PACKAGE_NAME, result, true);
    assert!(
        view_model
            .package(PACKAGE_NAME)
            .is_some_and(|card| card.conflict.is_none())
    );
    Ok(())
}

#[tokio::test]
async fn add_dialog_discovers_selects_and_installs_skills() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_discover_result(Ok(PackagesDiscoverResult {
        repo: "https://github.com/acme/plugins.git".to_owned(),
        commit: COMMIT.to_owned(),
        skills: vec![
            DiscoveredSkillDto {
                name: "alpha".to_owned(),
                rel_path: "skills/alpha".to_owned(),
                license: Some("MIT".to_owned()),
            },
            DiscoveredSkillDto {
                name: "beta".to_owned(),
                rel_path: "skills/beta".to_owned(),
                license: None,
            },
        ],
    }));
    mock.set_add_result(PackagesAddResult {
        name: "plugins".to_owned(),
        commit: COMMIT.to_owned(),
        skills: vec!["alpha".to_owned()],
        notices_path: "/tmp/.zaino/THIRD_PARTY_NOTICES.md".to_owned(),
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.open_add_dialog();
    view_model.append_dialog_repo("https://github.com/acme/plugins.git");
    view_model.append_dialog_ref("main");

    let request = view_model.begin_discover().expect("discover request");
    assert!(view_model.is_busy());
    let result = SkillPackagesViewModel::fetch_discover(&mock, &request).await;
    view_model.apply_discover_result(request.generation, result);

    let dialog = view_model.add_dialog.as_ref().expect("dialog open");
    assert!(matches!(dialog.phase, AddDialogPhase::Discovered { .. }));
    assert!(!view_model.can_install());

    view_model.toggle_discovered_skill("alpha");
    assert!(view_model.can_install());
    let params = view_model.begin_install().expect("install request");
    assert!(view_model.installing);
    let result = SkillPackagesViewModel::fetch_add(&mock, params).await;
    view_model.apply_install_result(result);
    assert!(!view_model.installing);

    let add_calls = mock.add_calls();
    assert_eq!(add_calls.len(), 1);
    assert_eq!(add_calls[0].repo, "https://github.com/acme/plugins.git");
    assert_eq!(add_calls[0].git_ref.as_deref(), Some("main"));
    assert_eq!(add_calls[0].skills, vec!["skills/alpha".to_owned()]);
    assert!(view_model.add_dialog.is_none());
    Ok(())
}

#[tokio::test]
async fn discover_error_is_shown_under_the_fields() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_discover_result(Err("repository not reachable".to_owned()));

    let mut view_model = SkillPackagesViewModel::new();
    view_model.open_add_dialog();
    view_model.append_dialog_repo("https://example.invalid/repo.git");
    let request = view_model.begin_discover().expect("discover request");
    let result = SkillPackagesViewModel::fetch_discover(&mock, &request).await;
    view_model.apply_discover_result(request.generation, result);

    let dialog = view_model.add_dialog.as_ref().expect("dialog stays open");
    assert!(matches!(dialog.phase, AddDialogPhase::Editing));
    assert_eq!(dialog.error.as_deref(), Some("repository not reachable"));
    Ok(())
}

#[tokio::test]
async fn remove_package_marks_busy_then_drops_the_card() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });
    mock.set_remove_result(PackagesRemoveResult {
        name: PACKAGE_NAME.to_owned(),
        removed_skills: vec!["alpha".to_owned(), "beta".to_owned()],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(view_model.begin_remove(PACKAGE_NAME));
    assert_eq!(
        view_model.package(PACKAGE_NAME).map(|card| card.busy),
        Some(PackageBusy::Removing)
    );
    let result = SkillPackagesViewModel::fetch_remove(&mock, PACKAGE_NAME).await;
    view_model.apply_remove_result(PACKAGE_NAME, result);

    let calls = mock.remove_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, PACKAGE_NAME);
    assert!(!calls[0].force);
    assert!(view_model.is_empty());
    assert_eq!(view_model.update_count, 0);
    Ok(())
}

#[tokio::test]
async fn remove_error_resets_busy_and_keeps_the_card() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });
    mock.set_remove_error("package has local edits");

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(view_model.begin_remove(PACKAGE_NAME));
    let result = SkillPackagesViewModel::fetch_remove(&mock, PACKAGE_NAME).await;
    view_model.apply_remove_result(PACKAGE_NAME, result);

    let card = view_model.package(PACKAGE_NAME).expect("card stays");
    assert_eq!(card.busy, PackageBusy::Idle);
    assert_eq!(
        view_model.action_error.as_deref(),
        Some("package has local edits")
    );
    Ok(())
}

#[tokio::test]
async fn packages_changed_notification_reloads_and_updates_sidebar_hint() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert_eq!(view_model.packages.len(), 1);

    let old_release = mock.hold_packages_list();
    let old_generation = view_model.begin_load();
    let mut old = pin!(SkillPackagesViewModel::fetch_packages(&mock));
    assert!(poll!(old.as_mut()).is_pending());
    assert!(view_model.is_loading());

    let mut notifications = mock.subscribe_notifications();
    let latest = PackagesListResult {
        packages: vec![
            package(PACKAGE_NAME, update_available()),
            package("other", UpstreamStatusDto::UpToDate),
        ],
    };
    mock.emit_notification(DaemonNotification::PackagesChanged(
        zaino_protocol::PackagesChangedNotification {
            reason: "add".to_owned(),
        },
    ));
    let notification = notifications.recv().await?;
    assert!(view_model.apply_notification(&notification));
    assert!(
        !view_model.apply_notification(&DaemonNotification::ConfigChanged(
            zaino_protocol::ConfigChangedNotification {
                paths: vec!["rules/a.md".to_owned()],
                reason: "filesystem".to_owned(),
            },
        ))
    );

    let release = mock.hold_packages_list();
    let generation = view_model.begin_load();
    let mut current = pin!(SkillPackagesViewModel::fetch_packages(&mock));
    assert!(poll!(current.as_mut()).is_pending());
    assert!(view_model.is_loading());
    assert_eq!(view_model.packages.len(), 1);
    view_model.open_add_dialog();
    view_model.append_dialog_repo("final draft");
    release.send(Ok(latest)).expect("current load waiting");
    view_model.apply_load_result(generation, current.await);
    assert!(!view_model.is_loading());
    let accepted = view_model.clone();
    old_release
        .send(Ok(PackagesListResult { packages: vec![] }))
        .expect("old load waiting");
    view_model.apply_load_result(old_generation, old.await);
    assert_eq!(
        view_model, accepted,
        "stale load changed the accepted state"
    );
    assert_eq!(
        view_model
            .add_dialog
            .as_ref()
            .map(|dialog| dialog.repo.as_str()),
        Some("final draft")
    );

    assert_eq!(view_model.packages.len(), 2);
    assert_eq!(view_model.update_count, 1);
    let mut state = ShellState::default();
    view_model.apply_sidebar_hint(&mut state);
    assert_eq!(state.update_hint().as_deref(), Some("1 update"));
    Ok(())
}

#[tokio::test]
async fn stale_load_results_are_dropped() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, update_available())],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(view_model.begin_update(PACKAGE_NAME));
    let stale_release = mock.hold_packages_list();
    let stale_generation = view_model.begin_load();
    let mut stale = pin!(SkillPackagesViewModel::fetch_packages(&mock));
    assert!(poll!(stale.as_mut()).is_pending());

    let current_release = mock.hold_packages_list();
    let current_generation = view_model.begin_load();
    let mut current = pin!(SkillPackagesViewModel::fetch_packages(&mock));
    assert!(poll!(current.as_mut()).is_pending());

    let error = || DaemonClientError::Transport {
        detail: "load unavailable".to_owned(),
    };
    current_release
        .send(Err(error()))
        .expect("current load waiting");
    view_model.apply_load_result(current_generation, current.await);
    assert!(!view_model.is_loading());
    assert!(
        view_model
            .load_error
            .as_deref()
            .is_some_and(|error| error.contains("load unavailable"))
    );
    assert!(view_model.is_busy());
    let latest_generation = view_model.begin_load();
    let pending = view_model.clone();

    stale_release
        .send(Err(error()))
        .expect("stale load waiting");
    view_model.apply_load_result(stale_generation, stale.await);
    assert_eq!(
        view_model, pending,
        "stale RPC failure changed the pending load"
    );
    view_model.fail_load(stale_generation);
    assert_eq!(
        view_model, pending,
        "lost stale response changed the pending load"
    );
    assert!(view_model.is_loading());

    view_model.apply_load_result(
        latest_generation,
        SkillPackagesViewModel::fetch_packages(&mock).await,
    );
    assert!(view_model.load_error.is_none());
    assert!(!view_model.is_loading());
    assert_eq!(
        view_model.package(PACKAGE_NAME).map(|card| card.busy),
        Some(PackageBusy::Updating)
    );
    Ok(())
}

#[tokio::test]
async fn load_preserves_dialog_text_and_busy_cards() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, update_available())],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    view_model.open_add_dialog();
    view_model.append_dialog_repo("typed but not submitted");
    assert!(view_model.begin_update(PACKAGE_NAME));

    mock.set_packages(PackagesListResult {
        packages: vec![package_with_commit(
            PACKAGE_NAME,
            update_available(),
            NEXT_COMMIT,
        )],
    });
    let generation = view_model.begin_load();
    let result = SkillPackagesViewModel::fetch_packages(&mock).await;
    view_model.apply_load_result(generation, result);

    assert_eq!(
        view_model
            .add_dialog
            .as_ref()
            .map(|dialog| dialog.repo.as_str()),
        Some("typed but not submitted")
    );
    let card = view_model.package(PACKAGE_NAME).expect("card");
    assert_eq!(card.commit, NEXT_COMMIT);
    assert_eq!(card.busy, PackageBusy::Updating);
    Ok(())
}

#[tokio::test]
async fn typing_during_discovery_cancels_the_stale_result() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    let discovered = PackagesDiscoverResult {
        repo: "https://github.com/acme/plugins.git".to_owned(),
        commit: COMMIT.to_owned(),
        skills: vec![DiscoveredSkillDto {
            name: "alpha".to_owned(),
            rel_path: "skills/alpha".to_owned(),
            license: None,
        }],
    };

    let mut view_model = SkillPackagesViewModel::new();
    view_model.open_add_dialog();
    view_model.append_dialog_repo("https://github.com/acme/plugins.git");
    let old_release = mock.hold_packages_discover();
    let old_request = view_model.begin_discover().expect("discover request");
    let mut old = pin!(SkillPackagesViewModel::fetch_discover(&mock, &old_request));
    assert!(poll!(old.as_mut()).is_pending());
    assert!(view_model.is_busy());
    view_model.append_dialog_repo("x");
    assert!(!view_model.is_busy());

    let release = mock.hold_packages_discover();
    let request = view_model.begin_discover().expect("replacement discovery");
    let mut current = pin!(SkillPackagesViewModel::fetch_discover(&mock, &request));
    assert!(poll!(current.as_mut()).is_pending());
    let pending = view_model.clone();
    view_model.fail_discover(old_request.generation);
    assert_eq!(
        view_model, pending,
        "lost stale discovery cleared the replacement"
    );

    release
        .send(Ok(discovered.clone()))
        .expect("replacement waiting");
    view_model.apply_discover_result(request.generation, current.await);
    assert!(!view_model.is_busy());
    assert!(matches!(
        view_model.add_dialog.as_ref().map(|dialog| &dialog.phase),
        Some(AddDialogPhase::Discovered { commit, skills })
            if commit == COMMIT && skills.iter().any(|skill| skill.name == "alpha")
    ));

    view_model.append_dialog_ref("final-ref");
    let edited = view_model.clone();
    old_release
        .send(Ok(discovered))
        .expect("old discovery waiting");
    view_model.apply_discover_result(old_request.generation, old.await);
    assert_eq!(view_model, edited, "stale discovery changed the final edit");

    let dialog = view_model.add_dialog.as_ref().expect("dialog open");
    assert!(matches!(dialog.phase, AddDialogPhase::Editing));
    assert_eq!(dialog.repo, "https://github.com/acme/plugins.gitx");
    assert_eq!(dialog.git_ref, "final-ref");
    Ok(())
}

#[tokio::test]
async fn editing_discovered_fields_returns_to_editing_and_drops_skills() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_discover_result(Ok(PackagesDiscoverResult {
        repo: "https://github.com/acme/plugins.git".to_owned(),
        commit: COMMIT.to_owned(),
        skills: vec![DiscoveredSkillDto {
            name: "alpha".to_owned(),
            rel_path: "skills/alpha".to_owned(),
            license: None,
        }],
    }));

    let mut view_model = SkillPackagesViewModel::new();
    view_model.open_add_dialog();
    view_model.append_dialog_repo("https://github.com/acme/plugins.git");
    let request = view_model.begin_discover().expect("discover request");
    let result = SkillPackagesViewModel::fetch_discover(&mock, &request).await;
    view_model.apply_discover_result(request.generation, result);
    view_model.toggle_discovered_skill("alpha");
    assert!(view_model.can_install());

    view_model.append_dialog_repo("x");
    let dialog = view_model.add_dialog.as_ref().expect("dialog open");
    assert!(matches!(dialog.phase, AddDialogPhase::Editing));
    assert!(!view_model.can_install());
    assert!(view_model.begin_install().is_none());

    // Ref edits reset the same way.
    let request = view_model
        .begin_discover()
        .expect("second discover request");
    let result = SkillPackagesViewModel::fetch_discover(&mock, &request).await;
    view_model.apply_discover_result(request.generation, result);
    view_model.toggle_discovered_skill("alpha");
    assert!(view_model.can_install());
    view_model.append_dialog_ref("main");
    let dialog = view_model.add_dialog.as_ref().expect("dialog open");
    assert!(matches!(dialog.phase, AddDialogPhase::Editing));
    assert!(!view_model.can_install());
    Ok(())
}

#[tokio::test]
async fn repeated_actions_are_ignored_while_busy() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;

    assert!(view_model.begin_check_updates());
    assert!(view_model.is_busy());
    assert!(!view_model.begin_update(PACKAGE_NAME));
    assert!(!view_model.begin_remove(PACKAGE_NAME));
    assert!(!view_model.begin_check_updates());

    view_model.apply_check_updates_result(Ok(UpdateChecks { states: Vec::new() }));
    assert!(!view_model.is_busy());

    assert!(view_model.begin_update(PACKAGE_NAME));
    assert!(!view_model.begin_check_updates());
    Ok(())
}

#[tokio::test]
async fn editor_results_show_and_clear_toasts() {
    let mut view_model = SkillPackagesViewModel::new();
    assert!(view_model.toast().is_none());

    view_model.show_editor_result("skills/alpha/SKILL.md", Ok(()));
    let toast = view_model.toast().expect("success toast");
    assert_eq!(toast.text, "Opened skills/alpha/SKILL.md in editor");
    assert!(!toast.is_error);
    let success_id = view_model.toast_id();

    view_model.show_editor_result("skills/alpha/SKILL.md", Err("boom".to_owned()));
    let toast = view_model.toast().expect("error toast");
    assert!(toast.is_error);
    assert!(toast.text.contains("boom"));
    assert_ne!(view_model.toast_id(), success_id);

    view_model.clear_toast();
    assert!(view_model.toast().is_none());
}

#[tokio::test]
async fn per_operation_transport_failures_clear_only_their_state() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;

    assert!(view_model.begin_check_updates());
    SkillPackagesViewModel::fail_check_updates(&mut view_model);
    assert!(!view_model.checking);
    assert!(!view_model.is_busy());
    assert!(view_model.action_error.is_some());

    assert!(view_model.begin_update(PACKAGE_NAME));
    SkillPackagesViewModel::fail_update(&mut view_model, PACKAGE_NAME);
    assert_eq!(
        view_model.package(PACKAGE_NAME).map(|card| card.busy),
        Some(PackageBusy::Idle)
    );

    view_model.open_add_dialog();
    view_model.append_dialog_repo("https://github.com/acme/plugins.git");
    let request = view_model.begin_discover().expect("discover request");
    SkillPackagesViewModel::fail_discover(&mut view_model, request.generation);
    let dialog = view_model.add_dialog.as_ref().expect("dialog open");
    assert!(matches!(dialog.phase, AddDialogPhase::Editing));
    assert!(dialog.error.is_some());

    assert!(view_model.begin_editor_launch());
    SkillPackagesViewModel::fail_editor_launch(&mut view_model);
    assert!(!view_model.editor_launching);
    Ok(())
}

#[tokio::test]
async fn lost_reload_does_not_clear_an_in_flight_update() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(view_model.begin_update(PACKAGE_NAME));

    let generation = view_model.begin_load();
    view_model.fail_load(generation);
    assert!(!view_model.is_loading());
    assert!(view_model.load_error.is_some());

    assert_eq!(
        view_model.package(PACKAGE_NAME).map(|card| card.busy),
        Some(PackageBusy::Updating)
    );
    assert!(view_model.is_busy());
    Ok(())
}

#[tokio::test]
async fn backspace_on_empty_fields_keeps_discovered_phase() {
    let mut view_model = SkillPackagesViewModel::new();
    view_model.add_dialog = Some(AddPackageDialog {
        repo: String::new(),
        git_ref: String::new(),
        phase: AddDialogPhase::Discovered {
            commit: COMMIT.to_owned(),
            skills: vec![AddSkillChoice {
                name: "alpha".to_owned(),
                rel_path: "skills/alpha".to_owned(),
                license: None,
                selected: true,
            }],
        },
        error: None,
    });

    view_model.backspace_dialog_repo();
    assert!(matches!(
        view_model.add_dialog.as_ref().map(|dialog| &dialog.phase),
        Some(AddDialogPhase::Discovered { .. })
    ));
    assert!(view_model.can_install());

    view_model.backspace_dialog_ref();
    assert!(matches!(
        view_model.add_dialog.as_ref().map(|dialog| &dialog.phase),
        Some(AddDialogPhase::Discovered { .. })
    ));
    assert!(view_model.can_install());

    // A real deletion still resets the discovered selection.
    if let Some(dialog) = view_model.add_dialog.as_mut() {
        dialog.repo.push('x');
    }
    view_model.backspace_dialog_repo();
    assert!(matches!(
        view_model.add_dialog.as_ref().map(|dialog| &dialog.phase),
        Some(AddDialogPhase::Editing)
    ));
}

#[tokio::test]
async fn busy_discovery_reports_wait_error() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut view_model = SkillPackagesViewModel::new();
    view_model.load(&mock).await;
    assert!(view_model.begin_update(PACKAGE_NAME));
    view_model.open_add_dialog();
    view_model.append_dialog_repo("https://github.com/acme/plugins.git");

    assert!(view_model.begin_discover().is_none());
    assert_eq!(
        view_model
            .add_dialog
            .as_ref()
            .and_then(|dialog| dialog.error.as_deref()),
        Some("Wait for the current operation")
    );
    Ok(())
}

#[tokio::test]
async fn editor_launch_is_single_flight() {
    let mut view_model = SkillPackagesViewModel::new();
    assert!(view_model.begin_editor_launch());
    assert!(!view_model.begin_editor_launch());
    assert!(view_model.editor_launching);

    view_model.apply_editor_result("skills/alpha/SKILL.md", Ok(()));
    assert!(!view_model.editor_launching);
    assert!(view_model.toast().is_some());
}
