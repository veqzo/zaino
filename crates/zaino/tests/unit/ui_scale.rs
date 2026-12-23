use std::path::Path;

#[test]
fn views_use_design_units() {
    let mut violations = Vec::new();
    scan(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/ui")
            .as_path(),
        &mut violations,
    );
    let theme = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/theme.rs");
    let source = include_str!("../../src/theme.rs");
    check_units(&theme, source, &mut violations);
    assert!(
        violations.is_empty(),
        "Use theme::unit or document a physical pixel exception:\n{}",
        violations.join("\n")
    );
}

fn scan(dir: &Path, violations: &mut Vec<String>) {
    for entry in dir.read_dir().expect("UI source directory") {
        let path = entry.expect("source entry").path();
        if matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some("tests" | "tests.rs" | "screenshots.rs")
        ) {
            continue;
        }
        if path.is_dir() {
            scan(&path, violations);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = std::fs::read_to_string(&path).expect("UI source");
            check_units(&path, &source, violations);
        }
    }
}
fn check_units(path: &Path, source: &str, violations: &mut Vec<String>) {
    let mut checking = !path.ends_with("theme.rs");
    for (index, line) in source.lines().enumerate() {
        checking |= line.contains("fn typography(");
        if !checking {
            continue;
        }
        if line.starts_with("mod tests {") {
            break;
        }
        if line.contains("// fixed-px:") {
            continue;
        }
        let code = line.split("//").next().unwrap_or_default().replace(' ', "");
        let fixed = code.match_indices("px(").any(|(i, _)| {
            if code[..i].ends_with('.') {
                return false;
            }
            let arg = &code[i + 3..];
            !arg.starts_with("0.0)")
                && !arg.starts_with("1.0)")
                && arg.starts_with(|c: char| {
                    c.is_ascii_digit()
                        || c.is_ascii_uppercase()
                        || c == '-'
                        || arg.starts_with("layout::")
                })
        });
        if fixed || code.contains("rems(") || code.contains("BASE_REM:") {
            violations.push(format!("{}:{} {line}", path.display(), index + 1));
        }
    }
}
