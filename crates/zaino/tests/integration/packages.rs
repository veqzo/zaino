use zaino::daemon_client::{DaemonNotification, MockDaemonClient};
use zaino::model::packages::{AddDialogPhase, SkillPackagesViewModel, UpdateState};
use zaino_protocol::{
    ConfigCategoryKind, DiscoveredSkillDto, PackageListItemDto, PackageSkillPatchDto,
    PackageUpdateCheckDto, PackageUpdateOutcomeDto, PackagesAddResult, PackagesCheckUpdatesResult,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveResult, PackagesUpdateResult,
    StoreEntrySummary, UpstreamStatusDto,
};

const PACKAGE_NAME: &str = "acme-skills";
const COMMIT: &str = "abcdef1234567890abcdef1234567890abcdef12";

fn skill_entry(name: &str, tokens: usize) -> StoreEntrySummary {
    StoreEntrySummary {
        path: format!("skills/{name}/SKILL.md"),
        category: ConfigCategoryKind::Skills,
        name: name.to_owned(),
        approx_tokens: Some(tokens),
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

#[tokio::test]
async fn load_builds_cards_with_repo_commit_license_skill_tokens_and_patches() -> anyhow::Result<()>
{
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(
            PACKAGE_NAME,
            UpstreamStatusDto::UpdateAvailable {
                commit: "beef1234567890abcdef1234567890abcdef12".to_owned(),
            },
        )],
    });
    mock.set_config_entries(vec![skill_entry("alpha", 120), skill_entry("beta", 240)]);

    let mut vm = SkillPackagesViewModel::new();
    vm.load(&mock).await;

    assert!(!vm.is_empty());
    assert_eq!(vm.packages.len(), 1);
    let card = &vm.packages[0];
    assert_eq!(card.repo_display, "acme/skills");
    assert_eq!(card.short_commit, "abcdef1");
    assert_eq!(card.license.as_deref(), Some("MIT"));
    assert_eq!(card.skills.len(), 2);
    assert_eq!(card.skills[0].name, "alpha");
    assert_eq!(card.skills[0].approx_tokens, Some(120));
    assert_eq!(
        card.skills[0].patch.map(|p| (p.added, p.removed)),
        Some((2, 1))
    );
    assert_eq!(card.skills[0].store_path, "skills/alpha/SKILL.md");
    assert_eq!(card.skills[1].approx_tokens, Some(240));
    assert!(card.skills[1].patch.is_none());
    assert!(matches!(card.update, UpdateState::UpdateAvailable { .. }));
    assert_eq!(vm.update_count, 1);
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
                upstream: UpstreamStatusDto::UpdateAvailable {
                    commit: "beef1234567890abcdef1234567890abcdef12".to_owned(),
                },
            },
            PackageUpdateCheckDto {
                name: "other".to_owned(),
                current_commit: COMMIT.to_owned(),
                upstream: UpstreamStatusDto::UpToDate,
            },
        ],
    });

    let mut vm = SkillPackagesViewModel::new();
    vm.load(&mock).await;
    assert_eq!(vm.update_count, 0);

    vm.check_updates(&mock).await;

    assert_eq!(mock.check_updates_calls(), 1);
    assert_eq!(vm.update_count, 1);
    assert!(matches!(
        vm.package(PACKAGE_NAME).map(|card| &card.update),
        Some(UpdateState::UpdateAvailable { commit })
            if commit == "beef1234567890abcdef1234567890abcdef12"
    ));
    assert_eq!(
        vm.package("other").map(|card| &card.update),
        Some(&UpdateState::UpToDate)
    );
    Ok(())
}

#[tokio::test]
async fn update_package_calls_rpc_and_applies_new_commit() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(
            PACKAGE_NAME,
            UpstreamStatusDto::UpdateAvailable {
                commit: "beef1234567890abcdef1234567890abcdef12".to_owned(),
            },
        )],
    });
    mock.set_update_result(Ok(PackagesUpdateResult {
        outcomes: vec![PackageUpdateOutcomeDto {
            name: PACKAGE_NAME.to_owned(),
            old_commit: COMMIT.to_owned(),
            new_commit: "cafebabe1234567890abcdef1234567890abcdef".to_owned(),
            updated: true,
            conflicts: Vec::new(),
        }],
    }));

    let mut vm = SkillPackagesViewModel::new();
    vm.load(&mock).await;
    assert!(matches!(
        vm.package(PACKAGE_NAME).map(|card| &card.update),
        Some(UpdateState::UpdateAvailable { .. })
    ));
    vm.update_package(&mock, PACKAGE_NAME).await;

    let calls = mock.update_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name.as_deref(), Some(PACKAGE_NAME));
    assert!(!calls[0].write_conflicts);

    let card = vm.package(PACKAGE_NAME).expect("updated card");
    assert_eq!(card.commit, "cafebabe1234567890abcdef1234567890abcdef");
    assert_eq!(card.short_commit, "cafebab");
    assert_eq!(card.update, UpdateState::UpToDate);
    assert_eq!(vm.update_count, 0);
    Ok(())
}

#[tokio::test]
async fn conflicting_update_shows_files_and_write_markers_calls_update() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(
            PACKAGE_NAME,
            UpstreamStatusDto::UpdateAvailable {
                commit: "beef1234567890abcdef1234567890abcdef12".to_owned(),
            },
        )],
    });
    mock.set_update_result(Err(
        "update aborted for package(s) `acme-skills` due to conflicts (store unchanged):\n  skills/alpha/SKILL.md\n  skills/beta/SKILL.md".to_owned(),
    ));

    let mut vm = SkillPackagesViewModel::new();
    vm.load(&mock).await;
    vm.update_package(&mock, PACKAGE_NAME).await;

    let conflict = vm
        .package(PACKAGE_NAME)
        .and_then(|card| card.conflict.as_ref())
        .expect("conflict card");
    assert_eq!(
        conflict.files,
        vec![
            "skills/alpha/SKILL.md".to_owned(),
            "skills/beta/SKILL.md".to_owned()
        ]
    );
    assert!(!conflict.markers_written);

    mock.set_update_result(Ok(PackagesUpdateResult {
        outcomes: vec![PackageUpdateOutcomeDto {
            name: PACKAGE_NAME.to_owned(),
            old_commit: COMMIT.to_owned(),
            new_commit: "cafebabe1234567890abcdef1234567890abcdef".to_owned(),
            updated: true,
            conflicts: vec!["skills/alpha/SKILL.md".to_owned()],
        }],
    }));

    vm.write_conflict_markers(&mock, PACKAGE_NAME).await;

    let calls = mock.update_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].write_conflicts);
    let conflict = vm
        .package(PACKAGE_NAME)
        .and_then(|card| card.conflict.as_ref())
        .expect("conflict card after write");
    assert!(conflict.markers_written);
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

    let mut vm = SkillPackagesViewModel::new();
    vm.open_add_dialog();
    vm.append_dialog_repo("https://github.com/acme/plugins.git");
    vm.append_dialog_ref("main");
    vm.discover(&mock).await;

    let dialog = vm.add_dialog.as_ref().expect("dialog open");
    assert!(matches!(dialog.phase, AddDialogPhase::Discovered { .. }));
    assert!(!vm.can_install());

    vm.toggle_discovered_skill("alpha");
    assert!(vm.can_install());
    vm.install_selected(&mock).await;

    let add_calls = mock.add_calls();
    assert_eq!(add_calls.len(), 1);
    assert_eq!(add_calls[0].repo, "https://github.com/acme/plugins.git");
    assert_eq!(add_calls[0].git_ref.as_deref(), Some("main"));
    assert_eq!(add_calls[0].skills, vec!["skills/alpha".to_owned()]);
    assert!(vm.add_dialog.is_none());
    Ok(())
}

#[tokio::test]
async fn discover_error_is_shown_under_the_fields() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_discover_result(Err("repository not reachable".to_owned()));

    let mut vm = SkillPackagesViewModel::new();
    vm.open_add_dialog();
    vm.append_dialog_repo("https://example.invalid/repo.git");
    vm.discover(&mock).await;

    let dialog = vm.add_dialog.as_ref().expect("dialog stays open");
    assert!(matches!(dialog.phase, AddDialogPhase::Editing));
    assert_eq!(dialog.error.as_deref(), Some("repository not reachable"));
    Ok(())
}

#[tokio::test]
async fn remove_package_calls_rpc_and_drops_the_card() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });
    mock.set_remove_result(Ok(PackagesRemoveResult {
        name: PACKAGE_NAME.to_owned(),
        removed_skills: vec!["alpha".to_owned(), "beta".to_owned()],
    }));

    let mut vm = SkillPackagesViewModel::new();
    vm.load(&mock).await;
    vm.remove_package(&mock, PACKAGE_NAME).await;

    let calls = mock.remove_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, PACKAGE_NAME);
    assert!(!calls[0].force);
    assert!(vm.is_empty());
    assert_eq!(vm.update_count, 0);
    Ok(())
}

#[tokio::test]
async fn packages_changed_notification_requests_reload_that_picks_up_new_state()
-> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_packages(PackagesListResult {
        packages: vec![package(PACKAGE_NAME, UpstreamStatusDto::UpToDate)],
    });

    let mut vm = SkillPackagesViewModel::new();
    vm.load(&mock).await;
    assert_eq!(vm.packages.len(), 1);

    mock.set_packages(PackagesListResult {
        packages: vec![
            package(PACKAGE_NAME, UpstreamStatusDto::UpToDate),
            package("other", UpstreamStatusDto::UpToDate),
        ],
    });

    assert!(vm.apply_notification(&DaemonNotification::PackagesChanged(
        zaino_protocol::PackagesChangedNotification {
            reason: "add".to_owned(),
        },
    )));
    assert!(!vm.apply_notification(&DaemonNotification::ConfigChanged(
        zaino_protocol::ConfigChangedNotification {
            paths: vec!["rules/a.md".to_owned()],
            reason: "filesystem".to_owned(),
        },
    )));

    vm.load(&mock).await;
    assert_eq!(vm.packages.len(), 2);
    Ok(())
}
