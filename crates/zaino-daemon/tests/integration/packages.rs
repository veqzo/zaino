use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_config::PackageManifest;
use zaino_daemon::{ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_STORE_DIR};

fn daemon_cmd(home: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env(ENV_HOME, home.path())
        .env(ENV_CONFIG_DIR, home.path().join("config"))
        .env(ENV_DATA_DIR, home.path().join("data"));
    cmd
}

#[expect(clippy::expect_used, reason = "test helper")]
fn init_daemon(home: &TempDir) {
    let out = daemon_cmd(home)
        .args(["init", "--machine", "test-machine"])
        .output()
        .expect("run init");
    assert!(
        out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[expect(clippy::expect_used, reason = "test helper")]
fn run_git_ok(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct BareRepoFixture {
    _root: TempDir,
    bare_dir: PathBuf,
    work_dir: PathBuf,
}

#[expect(clippy::expect_used, reason = "test fixture helper")]
impl BareRepoFixture {
    fn new(repo_name: &str) -> Self {
        let root = TempDir::new().expect("create repo temp dir");
        let bare_dir = root.path().join(format!("{repo_name}.git"));
        let work_dir = root.path().join("work");

        fs::create_dir_all(&bare_dir).expect("create bare dir");
        fs::create_dir_all(&work_dir).expect("create work dir");

        run_git_ok(&bare_dir, &["init", "--bare", "--initial-branch=main"]);
        run_git_ok(&work_dir, &["init", "--initial-branch=main"]);
        run_git_ok(&work_dir, &["config", "user.name", "Zaino Test"]);
        run_git_ok(&work_dir, &["config", "user.email", "test@zaino.local"]);
        run_git_ok(
            &work_dir,
            &["remote", "add", "origin", &bare_dir.to_string_lossy()],
        );

        Self {
            _root: root,
            bare_dir,
            work_dir,
        }
    }

    fn write_file(&self, rel: &str, content: &str) {
        let path = self.work_dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, content).expect("write fixture file");
    }

    fn commit_and_push(&self, message: &str) -> String {
        run_git_ok(&self.work_dir, &["add", "-A"]);
        run_git_ok(&self.work_dir, &["commit", "-m", message]);
        run_git_ok(&self.work_dir, &["push", "-u", "origin", "main"]);
        run_git_ok(&self.work_dir, &["rev-parse", "HEAD"])
    }

    fn repo_arg(&self) -> String {
        self.bare_dir.to_string_lossy().into_owned()
    }
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn package_add_vendors_selected_skills_copies_licenses_updates_notices_and_caches_outside_store() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("acme-skills");
    fixture.write_file(
        "LICENSE",
        "MIT License\n\nPermission is hereby granted, free of charge, to any person obtaining a copy without restriction.\n",
    );
    fixture.write_file(
        "skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Alpha skill\n---\n\nLine 1\nLine 2\n",
    );
    fixture.write_file("skills/alpha/references/guide.md", "Reference guide\n");
    fixture.write_file(
        "skills/beta/SKILL.md",
        "---\nname: beta\ndescription: Beta skill\n---\n\nBeta body\n",
    );
    fixture.write_file("skills/beta/LICENSE.txt", "Apache License, Version 2.0\n");
    let commit = fixture.commit_and_push("initial skills");

    let out = daemon_cmd(&home)
        .args([
            "package",
            "add",
            &fixture.repo_arg(),
            "--ref",
            "main",
            "--skill",
            "skills/alpha",
        ])
        .output()
        .expect("run package add");
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert!(stdout_text(&out).contains("Added package `acme-skills`"));

    let store = home.path().join(".zaino");
    // Only alpha should be vendored; beta was not selected.
    assert!(store.join("skills/alpha/SKILL.md").is_file());
    assert!(store.join("skills/alpha/references/guide.md").is_file());
    assert!(store.join("skills/alpha/LICENSE").is_file());
    assert!(!store.join("skills/beta").exists());

    // Manifest written under packages/acme-skills.toml.
    let manifest_raw =
        fs::read_to_string(store.join("packages/acme-skills.toml")).expect("read manifest");
    let manifest = PackageManifest::from_toml_str(&manifest_raw).expect("parse manifest");
    assert_eq!(manifest.commit, commit);
    assert_eq!(manifest.git_ref.as_deref(), Some("main"));
    assert_eq!(manifest.license.as_deref(), Some("MIT"));
    assert_eq!(manifest.skills.len(), 1);
    assert_eq!(manifest.skills[0].name, "alpha");
    assert_eq!(manifest.skills[0].upstream_path, "skills/alpha");
    assert_eq!(manifest.skills[0].license_file.as_deref(), Some("LICENSE"));
    assert!(manifest.skills[0].license_from_root);

    // THIRD_PARTY_NOTICES.md updated.
    let notices = fs::read_to_string(store.join("THIRD_PARTY_NOTICES.md")).expect("read notices");
    assert!(notices.contains("## acme-skills"));
    assert!(notices.contains(&commit));
    assert!(notices.contains("MIT"));

    // Pristine upstream cache lives outside ~/.zaino.
    let cache_dir = home.path().join("data/cache/packages/acme-skills");
    assert!(cache_dir.join(".git").is_dir());
    assert!(!cache_dir.starts_with(&store));

    // No local patches on initial add (even though root LICENSE was copied into skill dir).
    assert!(
        !store
            .join("packages/acme-skills/patches/alpha.patch")
            .exists()
    );
}

#[test]
fn package_list_generates_computed_patches_and_checks_upstream_via_ls_remote() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("patch-pack");
    fixture.write_file(
        "LICENSE",
        "MIT License\n\nPermission is hereby granted, free of charge, to any person obtaining a copy without restriction.\n",
    );
    fixture.write_file(
        "skills/greet/SKILL.md",
        "---\nname: greet\ndescription: Greet\n---\n\nHello\nWorld\n",
    );
    fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    // Edit vendored skill directly in ~/.zaino/skills/greet/SKILL.md.
    let store = home.path().join(".zaino");
    let skill_md = store.join("skills/greet/SKILL.md");
    fs::write(
        &skill_md,
        "---\nname: greet\ndescription: Greet\n---\n\nHello\nLocal Zaino Edit\n",
    )
    .expect("edit vendored skill");

    // Push a new upstream commit so `ls-remote` detects an available update.
    fixture.write_file("skills/greet/EXTRA.md", "Upstream extra doc\n");
    let new_commit = fixture.commit_and_push("v2");

    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list");
    assert!(
        list_out.status.success(),
        "stderr: {}",
        stderr_text(&list_out)
    );
    let stdout = stdout_text(&list_out);
    assert!(stdout.contains("patch-pack"), "stdout: {stdout}");
    assert!(
        stdout.contains(&format!("update available ({})", &new_commit[..7])),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("patched (+1 -1, packages/patch-pack/patches/greet.patch)"),
        "stdout: {stdout}"
    );

    let patch_file = store.join("packages/patch-pack/patches/greet.patch");
    assert!(patch_file.is_file());
    let patch_text = fs::read_to_string(&patch_file).expect("read patch");
    assert!(patch_text.contains("+Local Zaino Edit"));
    assert!(patch_text.contains("-World"));
}

#[test]
fn package_update_merges_non_conflicting_changes_via_merge_file() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("merge-pack");
    fixture.write_file("LICENSE", "MIT License\n");
    fixture.write_file(
        "skills/editor/SKILL.md",
        "---\nname: editor\ndescription: Editor\n---\n\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n",
    );
    let v1 = fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    // Local edit near the bottom of SKILL.md.
    let store = home.path().join(".zaino");
    let skill_md = store.join("skills/editor/SKILL.md");
    fs::write(
        &skill_md,
        "---\nname: editor\ndescription: Editor\n---\n\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nlocal line 7\n",
    )
    .expect("edit local skill");

    // Upstream edit near the top of SKILL.md (non-conflicting).
    fixture.write_file(
        "skills/editor/SKILL.md",
        "---\nname: editor\ndescription: Editor\n---\n\nupstream line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n",
    );
    let v2 = fixture.commit_and_push("v2");

    let update_out = daemon_cmd(&home)
        .args(["package", "update", "merge-pack"])
        .output()
        .expect("run package update");
    assert!(
        update_out.status.success(),
        "stderr: {}",
        stderr_text(&update_out)
    );
    let stdout = stdout_text(&update_out);
    assert!(stdout.contains(&format!("{} -> {}", &v1[..7], &v2[..7])));

    let merged = fs::read_to_string(&skill_md).expect("read merged SKILL.md");
    assert!(merged.contains("upstream line 1"));
    assert!(merged.contains("local line 7"));
    assert!(!merged.contains("<<<<<<<"));

    // Manifest updated to v2 and computed patch still reflects only the local edit.
    let manifest = PackageManifest::from_toml_str(
        &fs::read_to_string(store.join("packages/merge-pack.toml")).expect("read manifest"),
    )
    .expect("parse manifest");
    assert_eq!(manifest.commit, v2);

    let patch = fs::read_to_string(store.join("packages/merge-pack/patches/editor.patch"))
        .expect("read recomputed patch");
    assert!(patch.contains("+local line 7"));
    assert!(!patch.contains("upstream line 1"));
}

#[test]
fn package_update_conflict_aborts_cleanly_by_default_and_writes_markers_with_flag() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("conflict-pack");
    fixture.write_file(
        "skills/core/SKILL.md",
        "---\nname: core\ndescription: Core\n---\n\nshared line\n",
    );
    let v1 = fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let store = home.path().join(".zaino");
    let skill_md = store.join("skills/core/SKILL.md");
    let local_content = "---\nname: core\ndescription: Core\n---\n\nlocal override\n";
    fs::write(&skill_md, local_content).expect("write local edit");

    // Conflicting upstream edit on the exact same line.
    fixture.write_file(
        "skills/core/SKILL.md",
        "---\nname: core\ndescription: Core\n---\n\nupstream override\n",
    );
    let v2 = fixture.commit_and_push("v2");

    // Default update must fail and leave the Store completely unchanged.
    let abort_out = daemon_cmd(&home)
        .args(["package", "update", "conflict-pack"])
        .output()
        .expect("run package update without write-conflicts");
    assert!(!abort_out.status.success());
    let err = stderr_text(&abort_out);
    assert!(err.contains("skills/core/SKILL.md"), "stderr: {err}");

    assert_eq!(
        fs::read_to_string(&skill_md).expect("read skill after aborted update"),
        local_content
    );
    let manifest_before = PackageManifest::from_toml_str(
        &fs::read_to_string(store.join("packages/conflict-pack.toml")).expect("read manifest"),
    )
    .expect("parse manifest");
    assert_eq!(manifest_before.commit, v1);

    // With `--write-conflicts`, conflict markers are written to the Store.
    let write_out = daemon_cmd(&home)
        .args(["package", "update", "conflict-pack", "--write-conflicts"])
        .output()
        .expect("run package update with --write-conflicts");
    assert!(
        write_out.status.success(),
        "stderr: {}",
        stderr_text(&write_out)
    );
    assert!(stdout_text(&write_out).contains("conflict: skills/core/SKILL.md"));

    let conflicted = fs::read_to_string(&skill_md).expect("read conflicted skill");
    assert!(conflicted.contains("<<<<<<< local"));
    assert!(conflicted.contains("local override"));
    assert!(conflicted.contains("======="));
    assert!(conflicted.contains("upstream override"));
    assert!(conflicted.contains(">>>>>>> upstream"));

    let manifest_after = PackageManifest::from_toml_str(
        &fs::read_to_string(store.join("packages/conflict-pack.toml")).expect("read manifest"),
    )
    .expect("parse manifest");
    assert_eq!(manifest_after.commit, v2);
}

#[test]
fn package_remove_cleans_manifest_patches_vendored_skills_and_notices() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("remove-pack");
    fixture.write_file("LICENSE", "MIT License\n");
    fixture.write_file(
        "skills/cleanup/SKILL.md",
        "---\nname: cleanup\ndescription: Cleanup\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let store = home.path().join(".zaino");
    fs::write(
        store.join("skills/cleanup/SKILL.md"),
        "---\nname: cleanup\ndescription: Cleanup\n---\n\nEdited\n",
    )
    .expect("edit skill");
    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list");
    assert!(list_out.status.success());
    assert!(
        store
            .join("packages/remove-pack/patches/cleanup.patch")
            .is_file()
    );

    let rm_out = daemon_cmd(&home)
        .args(["package", "remove", "remove-pack"])
        .output()
        .expect("run package remove");
    assert!(rm_out.status.success(), "stderr: {}", stderr_text(&rm_out));
    assert!(stdout_text(&rm_out).contains("Removed package `remove-pack`"));

    assert!(!store.join("packages/remove-pack.toml").exists());
    assert!(!store.join("packages/remove-pack").exists());
    assert!(!store.join("skills/cleanup").exists());
    assert!(!store.join("THIRD_PARTY_NOTICES.md").exists());
    assert!(!home.path().join("data/cache/packages/remove-pack").exists());
}

#[test]
fn generate_runs_completely_offline_after_upstream_repo_is_removed() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let bare_root = TempDir::new().expect("create bare root");
    let bare_dir = bare_root.path().join("offline-pack.git");
    let work_dir = bare_root.path().join("work");
    fs::create_dir_all(&bare_dir).expect("create bare");
    fs::create_dir_all(&work_dir).expect("create work");

    run_git_ok(&bare_dir, &["init", "--bare", "--initial-branch=main"]);
    run_git_ok(&work_dir, &["init", "--initial-branch=main"]);
    run_git_ok(&work_dir, &["config", "user.name", "Zaino Test"]);
    run_git_ok(&work_dir, &["config", "user.email", "test@zaino.local"]);
    run_git_ok(
        &work_dir,
        &["remote", "add", "origin", &bare_dir.to_string_lossy()],
    );
    fs::write(work_dir.join("LICENSE"), "MIT License\n").expect("write license");
    fs::create_dir_all(work_dir.join("skills/offline-skill")).expect("create skill dir");
    fs::write(
        work_dir.join("skills/offline-skill/SKILL.md"),
        "---\nname: offline-skill\ndescription: Offline skill\n---\n\nWorks offline.\n",
    )
    .expect("write SKILL.md");
    run_git_ok(&work_dir, &["add", "-A"]);
    run_git_ok(&work_dir, &["commit", "-m", "init"]);
    run_git_ok(&work_dir, &["push", "-u", "origin", "main"]);

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &bare_dir.to_string_lossy()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    // Delete the upstream bare repository completely before running `generate`.
    drop(bare_root);

    let gen_out = daemon_cmd(&home)
        .args(["generate"])
        .output()
        .expect("run generate offline");
    assert!(
        gen_out.status.success(),
        "stderr: {}",
        stderr_text(&gen_out)
    );

    assert!(
        home.path()
            .join(".claude/skills/offline-skill/SKILL.md")
            .is_file()
    );
    assert!(
        home.path()
            .join(".claude/skills/offline-skill/LICENSE")
            .is_file()
    );
    assert!(
        home.path()
            .join(".gemini/config/skills/offline-skill/SKILL.md")
            .is_file()
    );
}

#[test]
fn package_add_and_update_reject_option_like_repo_and_ref_without_running_git() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);
    let cache = home.path().join("data/cache/packages");

    let fixture = BareRepoFixture::new("inject-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");

    let bad_ref = daemon_cmd(&home)
        .args([
            "package",
            "add",
            &fixture.repo_arg(),
            "--ref=--upload-pack=x",
        ])
        .output()
        .expect("run package add with option-like ref");
    assert!(!bad_ref.status.success());
    assert!(
        stderr_text(&bad_ref).contains("must not start with `-`"),
        "stderr: {}",
        stderr_text(&bad_ref)
    );

    let bad_repo = daemon_cmd(&home)
        .args(["package", "add", "--", "--upload-pack=x"])
        .output()
        .expect("run package add with option-like repo");
    assert!(!bad_repo.status.success());
    assert!(
        stderr_text(&bad_repo).contains("must not start with `-`"),
        "stderr: {}",
        stderr_text(&bad_repo)
    );
    assert!(!cache.exists(), "no git clone may run for rejected input");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let bad_update = daemon_cmd(&home)
        .args(["package", "update", "inject-pack", "--ref=--upload-pack=x"])
        .output()
        .expect("run package update with option-like ref");
    assert!(!bad_update.status.success());
    assert!(
        stderr_text(&bad_update).contains("must not start with `-`"),
        "stderr: {}",
        stderr_text(&bad_update)
    );
}

#[test]
fn package_update_all_is_all_or_nothing_when_a_later_package_conflicts() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let clean = BareRepoFixture::new("aaa-clean");
    clean.write_file(
        "skills/clean/SKILL.md",
        "---\nname: clean\ndescription: Clean\n---\n\nold\n",
    );
    let clean_v1 = clean.commit_and_push("v1");
    let clash = BareRepoFixture::new("zzz-clash");
    clash.write_file(
        "skills/clash/SKILL.md",
        "---\nname: clash\ndescription: Clash\n---\n\nshared\n",
    );
    let clash_v1 = clash.commit_and_push("v1");

    for repo in [clean.repo_arg(), clash.repo_arg()] {
        let out = daemon_cmd(&home)
            .args(["package", "add", &repo])
            .output()
            .expect("run package add");
        assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    }

    let store = home.path().join(".zaino");
    let clean_md = store.join("skills/clean/SKILL.md");
    let clash_md = store.join("skills/clash/SKILL.md");
    let clash_local = "---\nname: clash\ndescription: Clash\n---\n\nlocal\n";
    fs::write(&clash_md, clash_local).expect("write local edit");
    let clean_before = fs::read_to_string(&clean_md).expect("read clean skill");
    let notices_before = fs::read(store.join("THIRD_PARTY_NOTICES.md")).ok();

    clean.write_file(
        "skills/clean/SKILL.md",
        "---\nname: clean\ndescription: Clean\n---\n\nnew\n",
    );
    clean.commit_and_push("v2");
    clash.write_file(
        "skills/clash/SKILL.md",
        "---\nname: clash\ndescription: Clash\n---\n\nupstream\n",
    );
    clash.commit_and_push("v2");

    let out = daemon_cmd(&home)
        .args(["package", "update"])
        .output()
        .expect("run package update");
    assert!(!out.status.success());
    assert!(stderr_text(&out).contains("skills/clash/SKILL.md"));

    assert_eq!(fs::read_to_string(&clean_md).expect("read"), clean_before);
    assert_eq!(fs::read_to_string(&clash_md).expect("read"), clash_local);
    assert_eq!(
        fs::read(store.join("THIRD_PARTY_NOTICES.md")).ok(),
        notices_before
    );
    for (name, v1) in [("aaa-clean", clean_v1), ("zzz-clash", clash_v1)] {
        let manifest = PackageManifest::from_toml_str(
            &fs::read_to_string(store.join(format!("packages/{name}.toml"))).expect("manifest"),
        )
        .expect("parse manifest");
        assert_eq!(manifest.commit, v1, "{name} must stay at v1");
    }
}

#[test]
fn package_add_reports_unknown_ref_as_invalid_ref() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("noref-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");

    let out = daemon_cmd(&home)
        .args([
            "package",
            "add",
            &fixture.repo_arg(),
            "--ref",
            "no-such-ref",
        ])
        .output()
        .expect("run package add");
    assert!(!out.status.success());
    assert!(
        stderr_text(&out).contains("could not resolve ref `no-such-ref`"),
        "stderr: {}",
        stderr_text(&out)
    );
}

#[test]
fn package_update_modify_delete_conflicts_abort_by_default_and_report_kept_side_with_flag() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("moddel-pack");
    fixture.write_file(
        "skills/core/SKILL.md",
        "---\nname: core\ndescription: Core\n---\n\nbody\n",
    );
    fixture.write_file("skills/core/local-edited.md", "original\n");
    fixture.write_file("skills/core/local-deleted.md", "original\n");
    fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let skill_dir = home.path().join(".zaino/skills/core");
    fs::write(skill_dir.join("local-edited.md"), "local edit\n").expect("edit locally");
    fs::remove_file(skill_dir.join("local-deleted.md")).expect("delete locally");

    fs::remove_file(fixture.work_dir.join("skills/core/local-edited.md")).expect("delete upstream");
    fixture.write_file("skills/core/local-deleted.md", "upstream edit\n");
    fixture.commit_and_push("v2");

    let abort_out = daemon_cmd(&home)
        .args(["package", "update", "moddel-pack"])
        .output()
        .expect("run package update");
    assert!(!abort_out.status.success());
    assert!(stderr_text(&abort_out).contains("local-edited.md"));
    assert!(!skill_dir.join("local-deleted.md").exists());

    let write_out = daemon_cmd(&home)
        .args(["package", "update", "moddel-pack", "--write-conflicts"])
        .output()
        .expect("run package update with --write-conflicts");
    assert!(
        write_out.status.success(),
        "stderr: {}",
        stderr_text(&write_out)
    );
    let stdout = stdout_text(&write_out);
    assert!(
        stdout.contains(
            "conflict: skills/core/local-edited.md (modify/delete: kept local file, upstream deleted it)"
        ),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains(
            "conflict: skills/core/local-deleted.md (delete/modify: kept upstream file, you deleted it locally)"
        ),
        "stdout: {stdout}"
    );
    assert_eq!(
        fs::read_to_string(skill_dir.join("local-edited.md")).expect("kept local file"),
        "local edit\n"
    );
    assert_eq!(
        fs::read_to_string(skill_dir.join("local-deleted.md")).expect("kept upstream file"),
        "upstream edit\n"
    );
}

#[test]
fn package_add_rejects_unsafe_skill_name_before_writing_any_skill() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("badname-pack");
    fixture.write_file(
        "skills/aaa-good/SKILL.md",
        "---\nname: good\ndescription: Good\n---\n\nBody\n",
    );
    fixture.write_file(
        "skills/bad name/SKILL.md",
        "---\nname: bad\ndescription: Bad\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");

    let out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(!out.status.success());
    assert!(
        stderr_text(&out).contains("safe directory name"),
        "stderr: {}",
        stderr_text(&out)
    );

    let store = home.path().join(".zaino");
    assert!(
        !store.join("skills/aaa-good").exists(),
        "no orphan skill dir"
    );
    assert!(!store.join("packages/badname-pack.toml").exists());
}

#[test]
fn package_list_reports_commit_pin_instead_of_a_failed_upstream_check() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("pinned-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nBody\n",
    );
    let sha = fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg(), "--ref", &sha])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list");
    assert!(list_out.status.success());
    let stdout = stdout_text(&list_out);
    assert!(
        stdout.contains("pinned to commit, no upstream ref to compare"),
        "stdout: {stdout}"
    );
    assert!(
        !stdout.contains("upstream check failed"),
        "stdout: {stdout}"
    );
}

#[test]
fn package_add_resolves_relative_revision_refs() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("relrev-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nv1\n",
    );
    let v1 = fixture.commit_and_push("v1");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nv2\n",
    );
    fixture.commit_and_push("v2");

    let out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg(), "--ref", "main~1"])
        .output()
        .expect("run package add");
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));

    let manifest = PackageManifest::from_toml_str(
        &fs::read_to_string(home.path().join(".zaino/packages/relrev-pack.toml"))
            .expect("read manifest"),
    )
    .expect("parse manifest");
    assert_eq!(manifest.commit, v1);
}

#[test]
fn package_list_matches_full_ref_name_pins_for_annotated_tags() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("fullref-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");
    run_git_ok(&fixture.work_dir, &["tag", "-a", "v1", "-m", "release v1"]);
    run_git_ok(&fixture.work_dir, &["push", "origin", "v1"]);

    let add_out = daemon_cmd(&home)
        .args([
            "package",
            "add",
            &fixture.repo_arg(),
            "--ref",
            "refs/tags/v1",
        ])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list");
    assert!(list_out.status.success());
    let stdout = stdout_text(&list_out);
    assert!(stdout.contains("up to date"), "stdout: {stdout}");
    assert!(
        !stdout.contains("upstream check failed"),
        "stdout: {stdout}"
    );
}

#[test]
fn package_list_reports_relative_revision_pin_instead_of_a_failed_upstream_check() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("relrev-list-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nv1\n",
    );
    fixture.commit_and_push("v1");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nv2\n",
    );
    fixture.commit_and_push("v2");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg(), "--ref", "main~1"])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list");
    assert!(
        list_out.status.success(),
        "stderr: {}",
        stderr_text(&list_out)
    );
    let stdout = stdout_text(&list_out);
    assert!(
        stdout.contains("pinned to commit, no upstream ref to compare"),
        "stdout: {stdout}"
    );
    assert!(
        !stdout.contains("upstream check failed"),
        "stdout: {stdout}"
    );
}

#[test]
fn package_list_does_not_report_false_edit_for_dot_slash_license_file() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("dot-license-pack");
    fixture.write_file("LICENSE", "MIT License\n");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    let manifest_path = home.path().join(".zaino/packages/dot-license-pack.toml");
    let raw = fs::read_to_string(&manifest_path).expect("read manifest");
    let updated = raw.replace("license_file = \"LICENSE\"", "license_file = \"./LICENSE\"");
    assert_ne!(
        raw, updated,
        "expected license_file = \"LICENSE\" in:\n{raw}"
    );
    fs::write(&manifest_path, updated).expect("write manifest");

    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list");
    assert!(
        list_out.status.success(),
        "stderr: {}",
        stderr_text(&list_out)
    );
    let stdout = stdout_text(&list_out);
    assert!(!stdout.contains(".patch"), "stdout: {stdout}");
    assert!(
        !home
            .path()
            .join(".zaino/packages/dot-license-pack/patches/one.patch")
            .exists()
    );
}
