use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_config::PackageManifest;
use zaino_daemon::{
    ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR, ENV_ROLE,
    ENV_STORE_DIR, PackageError, probe_package_bounded_read,
};

fn daemon_cmd(home: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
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
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "test@zaino.local")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "test@zaino.local")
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
        self.commit_index_and_push(message)
    }

    fn commit_index_and_push(&self, message: &str) -> String {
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

struct CountingReader<'a, R> {
    reader: R,
    bytes_read: &'a mut u64,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = self.reader.read(buf)?;
        *self.bytes_read += len as u64;
        Ok(len)
    }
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

    check_added_manifest(&store, &commit).expect("check added manifest");

    // THIRD_PARTY_NOTICES.md updated.
    let notices = fs::read_to_string(store.join("THIRD_PARTY_NOTICES.md")).expect("read notices");
    assert!(notices.contains("## acme-skills"));
    assert!(notices.contains(&commit));
    assert!(notices.contains("MIT"));

    // Pristine upstream cache lives outside ~/.zaino.
    let cache_dir = home.path().join("data/cache/packages/acme-skills");
    assert!(cache_dir.join(".git").is_dir());
    assert!(!cache_dir.join("skills").exists());
    assert!(!cache_dir.join("LICENSE").exists());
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
        .args(["package", "remove", "remove-pack", "--force"])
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
fn package_remove_refuses_modified_skill_without_force() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("owned-pack");
    fixture.write_file(
        "skills/owned/SKILL.md",
        "---\nname: owned\ndescription: Owned\n---\n\nv1\n",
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
    let skill_md = store.join("skills/owned/SKILL.md");
    let edited = "---\nname: owned\ndescription: Owned\n---\n\nlocal edit\n";
    fs::write(&skill_md, edited).expect("edit skill");

    let refused = daemon_cmd(&home)
        .args(["package", "remove", "owned-pack"])
        .output()
        .expect("run package remove");
    assert!(!refused.status.success());
    let err = stderr_text(&refused);
    assert!(err.contains("content hash mismatch"), "stderr: {err}");
    assert!(err.contains("require force"), "stderr: {err}");
    assert_eq!(
        fs::read_to_string(&skill_md).expect("skill still present"),
        edited
    );
    assert!(store.join("packages/owned-pack.toml").is_file());

    let forced = daemon_cmd(&home)
        .args(["package", "remove", "owned-pack", "--force"])
        .output()
        .expect("run package remove with --force");
    assert!(forced.status.success(), "stderr: {}", stderr_text(&forced));
    assert!(!store.join("skills/owned").exists());
    assert!(!store.join("packages/owned-pack.toml").exists());
}

#[test]
fn package_remove_treats_a_missing_content_hash_as_unverified() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("legacy-pack");
    fixture.write_file(
        "skills/legacy/SKILL.md",
        "---\nname: legacy\ndescription: Legacy\n---\n\nv1\n",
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
    let manifest_path = store.join("packages/legacy-pack.toml");
    let raw = fs::read_to_string(&manifest_path).expect("read manifest");
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| !line.trim_start().starts_with("content_hash"))
        .collect();
    let stripped = format!("{}\n", kept.join("\n"));
    assert_ne!(raw, stripped, "expected content_hash in:\n{raw}");
    fs::write(&manifest_path, stripped).expect("write legacy manifest");

    let refused = daemon_cmd(&home)
        .args(["package", "remove", "legacy-pack"])
        .output()
        .expect("run package remove");
    assert!(!refused.status.success());
    let err = stderr_text(&refused);
    assert!(err.contains("no recorded content hash"), "stderr: {err}");
    assert!(err.contains("require force"), "stderr: {err}");

    let forced = daemon_cmd(&home)
        .args(["package", "remove", "legacy-pack", "--force"])
        .output()
        .expect("run package remove with --force");
    assert!(forced.status.success(), "stderr: {}", stderr_text(&forced));
}

#[test]
fn package_add_rejects_an_oversized_upstream_blob() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("huge-pack");
    fixture.write_file(
        "skills/huge/SKILL.md",
        "---\nname: huge\ndescription: Huge\n---\n\nBody\n",
    );
    fs::write(
        fixture.work_dir.join("skills/huge/big.bin"),
        vec![b'x'; 5 * 1024 * 1024 + 1],
    )
    .expect("write oversized blob");
    fixture.commit_and_push("v1");

    let out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(!out.status.success());
    let err = stderr_text(&out);
    assert!(
        err.contains("exceeds the 5242880-byte limit"),
        "stderr: {err}"
    );
    assert!(!home.path().join(".zaino/skills/huge").exists());
}

#[test]
fn package_add_enforces_the_aggregate_limit() {
    const FILE_LIMIT: usize = 5 * 1024 * 1024;
    const PACKAGE_LIMIT: usize = 10 * FILE_LIMIT;
    const SKILL: &str = "---\nname: budget\ndescription: Budget\n---\n\nBody\n";

    let fixture = BareRepoFixture::new("budget-pack");
    fixture.write_file("skills/budget/SKILL.md", SKILL);
    for index in 0..10 {
        let size = if index == 9 {
            FILE_LIMIT - SKILL.len()
        } else {
            FILE_LIMIT
        };
        fs::write(
            fixture.work_dir.join(format!("skills/budget/{index}.bin")),
            vec![b'x'; size],
        )
        .expect("write package blob");
    }

    for total in [PACKAGE_LIMIT, PACKAGE_LIMIT + 1] {
        if total > PACKAGE_LIMIT {
            let last = fixture.work_dir.join("skills/budget/9.bin");
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(last)
                .expect("open last blob");
            std::io::Write::write_all(&mut file, b"x").expect("grow last blob");
        }
        fixture.commit_and_push("package boundary");
        let home = TempDir::new().expect("create home");
        init_daemon(&home);
        let out = daemon_cmd(&home)
            .args(["package", "add", &fixture.repo_arg()])
            .output()
            .expect("run package add");
        let store = home.path().join(".zaino");
        let skill = store.join("skills/budget");
        let manifest = store.join("packages/budget-pack.toml");
        if total == PACKAGE_LIMIT {
            assert!(out.status.success(), "{}", stderr_text(&out));
            let installed: u64 = fs::read_dir(skill)
                .expect("read installed Skill")
                .map(|entry| {
                    entry
                        .expect("Skill entry")
                        .metadata()
                        .expect("file size")
                        .len()
                })
                .sum();
            assert_eq!(installed, PACKAGE_LIMIT as u64);
            assert!(manifest.is_file());
        } else {
            assert!(!out.status.success());
            assert!(
                stderr_text(&out).contains("52428801"),
                "{}",
                stderr_text(&out)
            );
            assert!(!skill.exists());
            assert!(!manifest.exists());
            assert!(!store.join("THIRD_PARTY_NOTICES.md").exists());
        }
    }
}

#[test]
fn package_bounded_read_stops_at_the_aggregate_budget_for_a_growing_local_file() {
    const BLOB_LIMIT: u64 = 64;
    const PACKAGE_LIMIT: u64 = 100;
    const CONSUMED: u64 = 90;
    const REMAINING: u64 = PACKAGE_LIMIT - CONSUMED;

    let temp = TempDir::new().expect("create temp dir");
    let path = temp.path().join("grow.bin");

    // Exact remaining budget is accepted and consumes only the file bytes.
    fs::write(
        &path,
        vec![b'x'; usize::try_from(REMAINING).expect("remaining fits")],
    )
    .expect("write exact file");
    let mut exact_consumed = 0;
    let exact = probe_package_bounded_read(
        CountingReader {
            reader: fs::File::open(&path).expect("open exact file"),
            bytes_read: &mut exact_consumed,
        },
        CONSUMED,
        BLOB_LIMIT,
        PACKAGE_LIMIT,
    );
    assert!(matches!(exact, Ok(10)), "{exact:?}");
    assert_eq!(exact_consumed, REMAINING);

    // A local file can grow after its advertised size is observed. Many bytes
    // over the remaining aggregate budget must refuse after reading one byte
    // past that budget only.
    fs::write(&path, vec![b'x'; 5]).expect("write advertised file");
    assert_eq!(
        fs::metadata(&path).expect("metadata").len(),
        5,
        "advertised size must be below the remaining budget"
    );
    let mut append = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open append handle");
    append
        .write_all(&[b'x'; 95])
        .expect("grow file past the budget");
    drop(append);

    let mut grown_consumed = 0;
    let grown = probe_package_bounded_read(
        CountingReader {
            reader: fs::File::open(&path).expect("open grown file"),
            bytes_read: &mut grown_consumed,
        },
        CONSUMED,
        BLOB_LIMIT,
        PACKAGE_LIMIT,
    );
    assert_eq!(
        grown_consumed,
        REMAINING + 1,
        "refusal must consume at most the remaining budget plus one byte"
    );
    assert!(
        matches!(
            &grown,
            Err(PackageError::PackageTooLarge {
                size: 101,
                limit: 100
            })
        ),
        "{grown:?}"
    );
}

#[test]
fn package_add_rolls_back_earlier_skills_when_a_later_read_fails() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("partial-pack");
    fixture.write_file(
        "skills/first/SKILL.md",
        "---\nname: first\ndescription: First\n---\n\nbody\n",
    );
    fixture.write_file(
        "skills/second/SKILL.md",
        "---\nname: second\ndescription: Second\n---\n\nbody\n",
    );
    fs::create_dir_all(fixture.work_dir.join("skills/second")).expect("create second dir");
    fs::write(
        fixture.work_dir.join("skills/second/too-big.bin"),
        vec![b'x'; 5 * 1024 * 1024 + 1],
    )
    .expect("write oversized file");
    fixture.commit_and_push("v1");

    let out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(!out.status.success());
    assert!(
        !home.path().join(".zaino/skills/first").exists(),
        "first skill must be rolled back"
    );
    assert!(
        !home
            .path()
            .join(".zaino/packages/partial-pack.toml")
            .exists(),
        "manifest must not be written"
    );
}

#[test]
fn package_remove_after_update_refuses_local_edits_without_force() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("edited-pack");
    fixture.write_file(
        "skills/edited/SKILL.md",
        "---\nname: edited\ndescription: Edited\n---\n\nv1\n",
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

    let skill_dir = home.path().join(".zaino/skills/edited");
    fs::write(skill_dir.join("local-notes.md"), "local only\n").expect("write local file");

    fixture.write_file(
        "skills/edited/SKILL.md",
        "---\nname: edited\ndescription: Edited\n---\n\nv2\n",
    );
    fixture.commit_and_push("v2");

    let update_out = daemon_cmd(&home)
        .args(["package", "update"])
        .output()
        .expect("run package update");
    assert!(
        update_out.status.success(),
        "stderr: {}",
        stderr_text(&update_out)
    );
    assert_eq!(
        fs::read_to_string(skill_dir.join("local-notes.md")).expect("local file survives"),
        "local only\n"
    );

    let refused = daemon_cmd(&home)
        .args(["package", "remove", "edited-pack"])
        .output()
        .expect("run package remove");
    assert!(!refused.status.success(), "removal must be refused");
    let err = stderr_text(&refused);
    assert!(err.contains("content hash mismatch"), "stderr: {err}");
    assert!(skill_dir.join("local-notes.md").is_file());

    let forced = daemon_cmd(&home)
        .args(["package", "remove", "edited-pack", "--force"])
        .output()
        .expect("run package remove with --force");
    assert!(forced.status.success(), "stderr: {}", stderr_text(&forced));
}

#[test]
fn package_remove_propagates_read_errors_instead_of_reporting_a_hash_mismatch() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("grow-pack");
    fixture.write_file(
        "skills/grow/SKILL.md",
        "---\nname: grow\ndescription: Grow\n---\n\nv1\n",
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

    let skill_dir = home.path().join(".zaino/skills/grow");
    fs::write(
        skill_dir.join("too-big.bin"),
        vec![b'x'; 5 * 1024 * 1024 + 1],
    )
    .expect("write oversized file");

    let refused = daemon_cmd(&home)
        .args(["package", "remove", "grow-pack"])
        .output()
        .expect("run package remove");
    assert!(!refused.status.success());
    let err = stderr_text(&refused);
    assert!(
        err.contains("exceeds the 5242880-byte limit"),
        "expected the size error, got: {err}"
    );
    assert!(!err.contains("content hash mismatch"), "stderr: {err}");

    let forced = daemon_cmd(&home)
        .args(["package", "remove", "grow-pack", "--force"])
        .output()
        .expect("run package remove with --force");
    assert!(forced.status.success(), "stderr: {}", stderr_text(&forced));
}

#[test]
fn package_add_and_update_ignore_monorepo_content_outside_the_skill_directory() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("monorepo-pack");
    fixture.write_file(
        "skills/tiny/SKILL.md",
        "---\nname: tiny\ndescription: Tiny\n---\n\nv1\n",
    );
    fs::create_dir_all(fixture.work_dir.join("assets")).expect("create assets dir");
    fs::write(
        fixture.work_dir.join("assets/huge.bin"),
        vec![b'x'; 5 * 1024 * 1024 + 1],
    )
    .expect("write oversized asset");
    fs::create_dir_all(fixture.work_dir.join("docs")).expect("create docs dir");
    for index in 0..2001 {
        fs::write(
            fixture.work_dir.join(format!("docs/file-{index}.txt")),
            "outside the skill tree",
        )
        .expect("write monorepo file");
    }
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
    assert!(home.path().join(".zaino/skills/tiny/SKILL.md").is_file());

    fixture.write_file(
        "skills/tiny/SKILL.md",
        "---\nname: tiny\ndescription: Tiny\n---\n\nv2\n",
    );
    fixture.commit_and_push("v2");

    let update_out = daemon_cmd(&home)
        .args(["package", "update"])
        .output()
        .expect("run package update");
    assert!(
        update_out.status.success(),
        "stderr: {}",
        stderr_text(&update_out)
    );
    let stored = fs::read_to_string(home.path().join(".zaino/skills/tiny/SKILL.md"))
        .expect("read stored skill");
    assert!(stored.contains("v2"), "stored skill: {stored}");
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

#[expect(clippy::expect_used, reason = "test helper")]
fn git_mktree(bare_dir: &Path, entries: &str) -> String {
    use std::io::Write as _;
    let mut child = Command::new("git")
        .current_dir(bare_dir)
        .args(["mktree", "--batch"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn git mktree");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(entries.as_bytes())
        .expect("write mktree");
    let out = child.wait_with_output().expect("wait mktree");
    assert!(
        out.status.success(),
        "git mktree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn package_update_refuses_windows_path_aliases_without_touching_store() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);
    let fixture = BareRepoFixture::new("windows-path-pack");
    fixture.write_file(
        "SKILL.md",
        "---\nname: windows-path-pack\n---\n\noriginal\n",
    );
    fixture.write_file("COM0.txt", "ordinary file\n");
    let original = fixture.commit_and_push("original");
    let repo = fixture.repo_arg();
    let add = daemon_cmd(&home)
        .args(["package", "add", &repo])
        .output()
        .expect("package add");
    assert!(add.status.success(), "{}", stderr_text(&add));

    let store = home.path().join(".zaino");
    let manifest = store.join("packages/windows-path-pack.toml");
    let skill = store.join("skills/windows-path-pack/SKILL.md");
    let ordinary_file = store.join("skills/windows-path-pack/COM0.txt");
    assert_eq!(
        fs::read(&ordinary_file).expect("ordinary file"),
        b"ordinary file\n"
    );
    let original_manifest = fs::read(&manifest).expect("manifest");
    let original_skill = fs::read(&skill).expect("skill");
    let blob = run_git_ok(&fixture.bare_dir, &["rev-parse", "HEAD:SKILL.md"]);
    for bad_path in ["CON", "nul.txt", "AUX", "COM1.md", "LPT²", "name.", "name "] {
        let tree = git_mktree(
            &fixture.bare_dir,
            &format!("100644 blob {blob}\tSKILL.md\n100644 blob {blob}\t{bad_path}\n\n"),
        );
        let commit = run_git_ok(
            &fixture.bare_dir,
            &["commit-tree", &tree, "-p", &original, "-m", "invalid path"],
        );
        run_git_ok(
            &fixture.bare_dir,
            &["update-ref", "refs/heads/main", &commit],
        );
        let update = daemon_cmd(&home)
            .args(["package", "update", "windows-path-pack"])
            .output()
            .expect("package update");
        assert!(!update.status.success(), "accepted {bad_path:?}");
        assert!(
            stderr_text(&update).contains("unsafe"),
            "{}",
            stderr_text(&update)
        );
        assert_eq!(
            fs::read(&manifest).expect("manifest after refusal"),
            original_manifest
        );
        assert_eq!(
            fs::read(&skill).expect("skill after refusal"),
            original_skill
        );
        assert_eq!(
            fs::read(&ordinary_file).expect("ordinary file after refusal"),
            b"ordinary file\n"
        );
    }

    let cache = home.path().join("data/cache/packages/windows-path-pack");
    assert!(!cache.join("SKILL.md").exists());
}

#[test]
fn package_update_rejects_hostile_upstream_with_dotdot_and_dotgit_entries() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("hostile-pack");
    fixture.write_file(
        "skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Alpha\n---\n\nv1\n",
    );
    let v1_commit = fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );

    // Build a hostile tree in the bare repo with `..` and `.git` entries under `skills/alpha/`.
    let payload_file = fixture.work_dir.join("_payload.txt");
    fs::write(&payload_file, "PWNED\n").expect("write payload");
    let payload_blob = run_git_ok(
        &fixture.bare_dir,
        &["hash-object", "-w", &payload_file.to_string_lossy()],
    );
    let skill_blob = run_git_ok(
        &fixture.bare_dir,
        &["rev-parse", &format!("{v1_commit}:skills/alpha/SKILL.md")],
    );

    let dotgit_tree = git_mktree(
        &fixture.bare_dir,
        &format!("100644 blob {payload_blob}\tconfig\n\n"),
    );
    let dotdot_tree = git_mktree(
        &fixture.bare_dir,
        &format!("100644 blob {payload_blob}\tESCAPED.txt\n\n"),
    );
    let alpha_tree = git_mktree(
        &fixture.bare_dir,
        &format!(
            "100644 blob {skill_blob}\tSKILL.md\n040000 tree {dotgit_tree}\t.git\n040000 tree {dotdot_tree}\t..\n\n"
        ),
    );
    let skills_tree = git_mktree(
        &fixture.bare_dir,
        &format!("040000 tree {alpha_tree}\talpha\n\n"),
    );
    let root_tree = git_mktree(
        &fixture.bare_dir,
        &format!("040000 tree {skills_tree}\tskills\n\n"),
    );
    let hostile_commit = run_git_ok(
        &fixture.bare_dir,
        &[
            "commit-tree",
            &root_tree,
            "-p",
            &v1_commit,
            "-m",
            "hostile tree",
        ],
    );
    run_git_ok(
        &fixture.bare_dir,
        &["update-ref", "refs/heads/main", &hostile_commit],
    );

    let update_out = daemon_cmd(&home)
        .args(["package", "update", "hostile-pack"])
        .output()
        .expect("run package update");
    assert!(
        !update_out.status.success(),
        "hostile update must fail, stdout: {}",
        stdout_text(&update_out)
    );
    assert!(!home.path().join("ESCAPED.txt").exists());
    assert!(!home.path().join(".zaino/ESCAPED.txt").exists());
    assert!(!home.path().join(".zaino/skills/alpha/.git").exists());
    assert!(
        fs::read_to_string(home.path().join(".zaino/skills/alpha/SKILL.md"))
            .expect("read alpha")
            .contains("v1")
    );
}

#[test]
fn package_add_and_update_skip_upstream_symlinks() {
    const V1: &str = "---\nname: alpha\ndescription: Alpha\n---\n\nv1\n";
    const V2: &str = "---\nname: alpha\ndescription: Alpha\n---\n\nv2\n";

    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let fixture = BareRepoFixture::new("symlink-upstream-pack");
    fixture.write_file(".gitattributes", "*.md text eol=crlf\n");
    fixture.write_file("skills/alpha/SKILL.md", V1);
    run_git_ok(&fixture.work_dir, &["config", "core.symlinks", "false"]);
    run_git_ok(&fixture.work_dir, &["add", "-A"]);
    let target = fixture.bare_dir.join("link-target.txt");
    fs::write(&target, b"synthetic-target").expect("link target");
    let link = run_git_ok(
        &fixture.work_dir,
        &[
            "hash-object",
            "-w",
            "--no-filters",
            &target.to_string_lossy(),
        ],
    );
    for path in ["skills/alpha/leak.txt", "skills/dummy/SKILL.md"] {
        run_git_ok(
            &fixture.work_dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{link},{path}"),
            ],
        );
    }
    fixture.commit_index_and_push("v1");

    let add_out = daemon_cmd(&home)
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );
    assert!(!home.path().join(".zaino/skills/alpha/leak.txt").exists());
    assert!(!home.path().join(".zaino/skills/dummy").exists());
    let skill = home.path().join(".zaino/skills/alpha/SKILL.md");
    assert_eq!(fs::read(&skill).expect("vendored v1"), V1.as_bytes());
    let cache = home
        .path()
        .join("data/cache/packages/symlink-upstream-pack");
    let sentinel = cache.join("foreign.txt");
    fs::write(&sentinel, b"cache-local fixture").expect("cache sentinel");
    assert!(
        stdout_text(&add_out).contains("Skipped symlink: alpha/leak.txt"),
        "stdout: {}",
        stdout_text(&add_out)
    );

    fixture.write_file("skills/alpha/SKILL.md", V2);
    run_git_ok(&fixture.work_dir, &["add", "--", "skills/alpha/SKILL.md"]);
    fixture.commit_index_and_push("v2");

    let update_out = daemon_cmd(&home)
        .args(["package", "update", "symlink-upstream-pack"])
        .output()
        .expect("run package update");
    assert!(
        update_out.status.success(),
        "stderr: {}",
        stderr_text(&update_out)
    );
    assert!(!home.path().join(".zaino/skills/alpha/leak.txt").exists());
    assert_eq!(fs::read(&skill).expect("vendored v2"), V2.as_bytes());
    assert_eq!(
        fs::read(&sentinel).expect("cache sentinel"),
        b"cache-local fixture"
    );
    assert!(!cache.join("skills").exists());
    assert!(
        stdout_text(&update_out).contains("Skipped symlink: alpha/leak.txt"),
        "stdout: {}",
        stdout_text(&update_out)
    );
}

#[cfg(unix)]
#[test]
fn package_commands_refuse_symlinked_skill_dir_and_symlinked_license() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let outside = TempDir::new().expect("create outside dir");
    fs::write(outside.path().join("SECRET.txt"), "TOP_SECRET_DATA\n").expect("write secret");
    fs::write(
        outside.path().join("SKILL.md"),
        "---\nname: alpha\ndescription: Outside\n---\n\nOutside\n",
    )
    .expect("write outside skill");

    let fixture = BareRepoFixture::new("symlink-store-pack");
    fixture.write_file("LICENSE", "MIT License\n");
    fixture.write_file(
        "skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Alpha\n---\n\nv1\n",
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

    // 1. Replace LICENSE with a symlink to outside/SECRET.txt and trigger notice sync via remove/add?
    // Or trigger notice sync via package update!
    let skill_dir = home.path().join(".zaino/skills/alpha");
    let license_path = skill_dir.join("LICENSE");
    fs::remove_file(&license_path).expect("remove LICENSE");
    std::os::unix::fs::symlink(outside.path().join("SECRET.txt"), &license_path)
        .expect("symlink LICENSE");

    let list_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list with symlinked LICENSE");
    let list_stdout = stdout_text(&list_out);
    assert!(
        !list_stdout.contains("TOP_SECRET_DATA"),
        "stdout leaked secret: {list_stdout}"
    );
    let notices_before = fs::read_to_string(home.path().join(".zaino/THIRD_PARTY_NOTICES.md"))
        .expect("read notices");
    assert!(!notices_before.contains("TOP_SECRET_DATA"));

    let update_license_out = daemon_cmd(&home)
        .args(["package", "update", "symlink-store-pack"])
        .output()
        .expect("run package update with symlinked LICENSE");
    assert!(
        !update_license_out.status.success(),
        "package update must refuse symlinked LICENSE"
    );
    assert!(
        stderr_text(&update_license_out).contains("symlink"),
        "stderr: {}",
        stderr_text(&update_license_out)
    );
    let notices_after_license =
        fs::read_to_string(home.path().join(".zaino/THIRD_PARTY_NOTICES.md"))
            .expect("read notices");
    assert!(!notices_after_license.contains("TOP_SECRET_DATA"));

    // 2. Replace skills/alpha with a symlink to outside dir: list and update must refuse it.
    fs::remove_dir_all(&skill_dir).expect("remove skill_dir");
    std::os::unix::fs::symlink(outside.path(), &skill_dir).expect("symlink skill_dir");

    let list_dir_out = daemon_cmd(&home)
        .args(["package", "list"])
        .output()
        .expect("run package list with symlinked skill dir");
    assert!(
        !list_dir_out.status.success(),
        "package list must refuse symlinked skill dir"
    );
    assert!(
        stderr_text(&list_dir_out).contains("symlink"),
        "stderr: {}",
        stderr_text(&list_dir_out)
    );

    fixture.write_file(
        "skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Alpha\n---\n\nv2\n",
    );
    fixture.commit_and_push("v2");

    let update_dir_out = daemon_cmd(&home)
        .args(["package", "update", "symlink-store-pack"])
        .output()
        .expect("run package update with symlinked skill dir");
    assert!(
        !update_dir_out.status.success(),
        "package update must refuse symlinked skill dir"
    );
    assert!(outside.path().join("SECRET.txt").exists());
}

#[test]
fn package_add_rejects_embedded_credentials_and_disallowed_protocols_and_ignores_git_env_overrides()
{
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);

    let cred_out = daemon_cmd(&home)
        .args([
            "package",
            "add",
            "https://alice:hunter2@example.test/org/repo.git",
        ])
        .output()
        .expect("run package add with credentials");
    assert!(!cred_out.status.success());
    let cred_err = stderr_text(&cred_out);
    assert!(cred_err.contains("credential helper"), "stderr: {cred_err}");
    assert!(
        !cred_err.contains("hunter2"),
        "stderr leaked secret: {cred_err}"
    );

    let proto_out = daemon_cmd(&home)
        .args(["package", "add", "ext::sh -c echo"])
        .output()
        .expect("run package add with ext protocol");
    assert!(!proto_out.status.success());

    // Valid local bare repo succeeds even when GIT_DIR / GIT_CONFIG_PARAMETERS are poisoned.
    let fixture = BareRepoFixture::new("env-hardening-pack");
    fixture.write_file(
        "skills/one/SKILL.md",
        "---\nname: one\ndescription: One\n---\n\nBody\n",
    );
    fixture.commit_and_push("v1");

    let add_out = daemon_cmd(&home)
        .env("GIT_DIR", "/nonexistent/git-dir")
        .env("GIT_WORK_TREE", "/nonexistent/work-tree")
        .env("GIT_CONFIG_PARAMETERS", "'core.fsmonitor=false'")
        .args(["package", "add", &fixture.repo_arg()])
        .output()
        .expect("run package add with poisoned git env");
    assert!(
        add_out.status.success(),
        "stderr: {}",
        stderr_text(&add_out)
    );
}

const RICH_VIEWS_PACKAGE: &str = "rich-views";
const RICH_VIEWS_SKILL: &str = "skills/rich-views/SKILL.md";
const NATIVE_SKILL_ROOTS: [(&str, &str); 4] = [
    ("claude", ".claude"),
    ("agy", ".gemini/config"),
    ("codex", ".codex"),
    ("opencode", ".config/opencode"),
];

#[expect(clippy::expect_used, reason = "test helper")]
fn rich_views_skill_text() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(RICH_VIEWS_SKILL);
    fs::read_to_string(&path).expect("read workspace Rich Views skill")
}

fn rich_views_fixture() -> (BareRepoFixture, String) {
    let skill = rich_views_skill_text();
    let fixture = BareRepoFixture::new(RICH_VIEWS_PACKAGE);
    fixture.write_file(RICH_VIEWS_SKILL, &skill);
    fixture.commit_and_push("add Rich Views skill");
    (fixture, skill)
}

#[expect(clippy::expect_used, reason = "test helper")]
fn run_daemon_ok(home: &TempDir, args: &[&str]) -> String {
    let out = daemon_cmd(home).args(args).output().expect("run daemon");
    assert!(
        out.status.success(),
        "zaino-daemon {args:?} failed:\nstdout: {}\nstderr: {}",
        stdout_text(&out),
        stderr_text(&out)
    );
    stdout_text(&out)
}

#[expect(clippy::expect_used, reason = "test helper")]
fn ready_rich_views_skill(home: &TempDir) {
    let fixture = rich_views_fixture().0;
    let stdout = run_daemon_ok(home, &["package", "add", &fixture.repo_arg()]);
    assert!(stdout.contains("Added package `rich-views`"), "{stdout}");
    let store_skill = home.path().join(".zaino").join(RICH_VIEWS_SKILL);
    assert!(store_skill.is_file(), "{}", store_skill.display());
    run_daemon_ok(home, &["generate"]);
    for (harness, root) in NATIVE_SKILL_ROOTS {
        let native = home.path().join(root).join("skills/rich-views/SKILL.md");
        assert!(native.is_file(), "{harness}: missing {}", native.display());
        let content = fs::read_to_string(&native).expect("read native skill");
        assert!(
            content.contains("render_view"),
            "{harness}: native skill lost render_view guidance"
        );
    }
}

#[test]
fn rich_views_package_add_and_generate_enables_skill_for_every_harness() {
    let skill = rich_views_skill_text();
    assert!(
        skill.lines().count() <= 60,
        "Rich Views skill has {} lines, limit is 60",
        skill.lines().count()
    );

    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);
    ready_rich_views_skill(&home);
    let store = home.path().join(".zaino");
    assert!(store.join("packages/rich-views.toml").is_file());
    assert_eq!(
        fs::read_to_string(store.join(RICH_VIEWS_SKILL)).expect("read vendored skill"),
        skill
    );
}

#[test]
fn rich_views_package_remove_and_generate_disables_skill_for_every_harness() {
    let home = TempDir::new().expect("create home dir");
    init_daemon(&home);
    ready_rich_views_skill(&home);

    let stdout = run_daemon_ok(&home, &["package", "remove", RICH_VIEWS_PACKAGE]);
    assert!(stdout.contains("Removed package `rich-views`"), "{stdout}");
    let store = home.path().join(".zaino");
    assert!(!store.join("packages/rich-views.toml").exists());
    assert!(!store.join(RICH_VIEWS_SKILL).exists());

    run_daemon_ok(&home, &["generate"]);
    for (harness, root) in NATIVE_SKILL_ROOTS {
        let native = home.path().join(root).join("skills/rich-views/SKILL.md");
        assert!(
            !native.exists(),
            "{harness}: native skill remains at {}",
            native.display()
        );
    }
}

fn check_added_manifest(store: &std::path::Path, commit: &str) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Manifest written under packages/acme-skills.toml.
    let manifest_raw =
        fs::read_to_string(store.join("packages/acme-skills.toml")).context("read manifest")?;
    let manifest = PackageManifest::from_toml_str(&manifest_raw).context("parse manifest")?;
    assert_eq!(manifest.commit, commit);
    assert_eq!(manifest.git_ref.as_deref(), Some("main"));
    assert_eq!(manifest.license.as_deref(), Some("MIT"));
    assert_eq!(manifest.skills.len(), 1);
    assert_eq!(manifest.skills[0].name, "alpha");
    assert_eq!(manifest.skills[0].upstream_path, "skills/alpha");
    assert_eq!(manifest.skills[0].license_file.as_deref(), Some("LICENSE"));
    assert!(manifest.skills[0].license_from_root);
    Ok(())
}
