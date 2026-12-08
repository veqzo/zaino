use std::fs;
use std::path::{Path, PathBuf};

const MARKERS: [&str; 3] = [
    concat!("TO", "DO"),
    concat!("FIX", "ME"),
    concat!("HA", "CK"),
];
const IGNORE_ATTR: &str = concat!("#[", "ignore");
const CRATE_ALLOW: &str = concat!("#![", "allow(");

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
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("crates");
    let mut files = Vec::new();
    collect_rs_files(&crates_dir, &mut files).expect("walk crates/");
    let mut violations = Vec::new();
    for file in files {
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
