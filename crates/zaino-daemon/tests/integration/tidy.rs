use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use toml::Value;

const MARKERS: [&str; 3] = [
    concat!("TO", "DO"),
    concat!("FIX", "ME"),
    concat!("HA", "CK"),
];
const IGNORE_ATTR: &str = concat!("#[", "ignore");
const CRATE_ALLOW: &str = concat!("#![", "allow(");
const DEPENDENCY_DIRECTIONS: [(&str, &[&str]); 5] = [
    ("zaino-protocol", &[]),
    ("zaino-config", &[]),
    ("zaino-harness", &["zaino-config"]),
    ("zaino", &["zaino-protocol"]),
    (
        "zaino-daemon",
        &["zaino-protocol", "zaino-config", "zaino-harness"],
    ),
];

fn workspace_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read_manifest(dir: &Path) -> anyhow::Result<Value> {
    let path = dir.join("Cargo.toml");
    let contents = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    toml::from_str(&contents).with_context(|| format!("parse {}", path.display()))
}

#[test]
fn workspace_manifests_respect_architecture() -> anyhow::Result<()> {
    let root = workspace_root();
    let workspace_manifest = read_manifest(root)?;
    let workspace = &workspace_manifest["workspace"];
    assert_eq!(
        workspace["members"].as_array().expect("workspace members"),
        &[Value::String("crates/*".to_owned())],
        "update tidy's member discovery when the workspace layout changes"
    );
    assert!(
        workspace.get("exclude").is_none(),
        "update tidy's member discovery when workspace exclusions are added"
    );
    let mut members = fs::read_dir(root.join("crates"))
        .expect("walk crates/")
        .map(|entry| entry.expect("read crate directory entry").path())
        .filter(|dir| dir.join("Cargo.toml").is_file())
        .collect::<Vec<_>>();
    members.sort();
    let manifests = members
        .iter()
        .map(|dir| read_manifest(dir))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let names = manifests
        .iter()
        .map(|manifest| manifest["package"]["name"].as_str().expect("package name"))
        .collect::<Vec<_>>();

    for (name, manifest) in names.iter().copied().zip(&manifests) {
        let (_, allowed) = DEPENDENCY_DIRECTIONS
            .iter()
            .find(|(member, _)| *member == name)
            .with_context(|| format!("{name}: define its workspace dependency directions"))?;
        assert_eq!(
            manifest
                .get("lints")
                .and_then(|lints| lints.get("workspace")),
            Some(&Value::Boolean(true)),
            "{name}: inherit workspace lints"
        );

        let targets = manifest.get("target").and_then(Value::as_table);
        for scope in std::iter::once(manifest).chain(targets.into_iter().flat_map(|t| t.values())) {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                let Some(dependencies) = scope.get(kind).and_then(Value::as_table) else {
                    continue;
                };
                for (key, declaration) in dependencies {
                    let declaration = if declaration.get("workspace") == Some(&Value::Boolean(true))
                    {
                        &workspace["dependencies"][key.as_str()]
                    } else {
                        declaration
                    };
                    let package = declaration
                        .get("package")
                        .and_then(Value::as_str)
                        .unwrap_or(key);
                    assert!(
                        !names.contains(&package) || allowed.contains(&package),
                        "{name}: {kind} may not include workspace member {package}"
                    );
                    assert!(
                        !(matches!(name, "zaino-config" | "zaino-harness")
                            && kind == "dependencies"
                            && package == "tokio"),
                        "{name}: normal dependencies may not include tokio"
                    );
                }
            }
        }
    }
    Ok(())
}

fn check_source(path: &Path, src: &str, violations: &mut Vec<String>) {
    for (idx, line) in src.lines().enumerate() {
        let lineno = idx + 1;
        let (code, comment) = split_comment(line);
        if let Some(text) = comment {
            for marker in MARKERS {
                if has_word(text, marker) {
                    violations.push(format!(
                        "{}:{lineno}: banned `{marker}` comment",
                        path.display()
                    ));
                }
            }
        }
        if code.contains(CRATE_ALLOW) {
            violations.push(format!(
                "{}:{lineno}: banned crate-wide `{CRATE_ALLOW}`",
                path.display()
            ));
        }
        if let Some(pos) = code.find(IGNORE_ATTR) {
            let attr = code[pos..].split(']').next().unwrap_or(&code[pos..]);
            let has_issue = attr
                .as_bytes()
                .windows(2)
                .any(|w| w[0] == b'#' && w[1].is_ascii_digit());
            if !has_issue {
                violations.push(format!(
                    "{}:{lineno}: bare `{IGNORE_ATTR}` without `#<issue>`",
                    path.display()
                ));
            }
        }
    }
}

fn split_comment(line: &str) -> (&str, Option<&str>) {
    let mut start = 0;
    while let Some(pos) = line[start..].find("//") {
        let abs = start + pos;
        if abs == 0 || !line[..abs].ends_with(':') {
            return (&line[..abs], Some(&line[abs..]));
        }
        start = abs + 2;
    }
    (line, None)
}

fn has_word(text: &str, needle: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(needle).any(|(start, _)| {
        let left =
            start == 0 || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let end = start + needle.len();
        let right =
            end == bytes.len() || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'_');
        left && right
    })
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

#[test]
fn workspace_is_tidy() {
    let crates_dir = workspace_root().join("crates");
    let mut files = Vec::new();
    collect_rs_files(&crates_dir, &mut files).expect("walk crates/");
    files.sort();
    let mut violations = Vec::new();
    for file in files {
        let relative = file.strip_prefix(&crates_dir).expect("file under crates/");
        if relative
            .components()
            .nth(1)
            .is_some_and(|part| part.as_os_str() == "src")
            && relative.file_name().is_some_and(|name| name == "mod.rs")
        {
            violations.push(format!("{}: use a named module file", relative.display()));
        }
        let src = fs::read_to_string(&file).expect("read Rust source");
        check_source(&file, &src, &mut violations);
    }
    assert!(
        violations.is_empty(),
        "tidy violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn tidy_checker_flags_violations_and_accepts_clean_code() {
    let dummy = Path::new("sample.rs");
    let bad = format!(
        "//{m1}: later\n//{m2} now\n//{m3} workaround\n{allow}clippy::all)]\n{ign}]\n{ign} = \"flaky\"]\n",
        m1 = MARKERS[0],
        m2 = MARKERS[1],
        m3 = MARKERS[2],
        allow = CRATE_ALLOW,
        ign = IGNORE_ATTR,
    );
    let mut found = Vec::new();
    check_source(dummy, &bad, &mut found);
    assert_eq!(found.len(), 6, "unexpected violations: {found:?}");

    let clean = format!(
        "// https://example.com explains the OS quirk.\n#[expect(dead_code, reason = \"used in next step\")]\n{IGNORE_ATTR} = \"tracked in #57\"]\n",
    );
    let mut clean_found = Vec::new();
    check_source(dummy, &clean, &mut clean_found);
    assert_eq!(clean_found, Vec::<String>::new());
}
