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
        "Use theme colors and theme::unit, or document physical pixels with // fixed-px:\n{}",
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

fn unscaled_dimension(prefix: &str, arg: &str) -> bool {
    let prefix = prefix.strip_suffix("gpui::").unwrap_or(prefix);
    (prefix.ends_with(".w(") || prefix.ends_with(".h("))
        && arg.split_once(')').is_some_and(|(name, _)| {
            name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn uses_fixed_units(code: &str) -> bool {
    let fixed = code.match_indices("px(").any(|(i, _)| {
        if code[..i].ends_with('.') {
            return false;
        }
        let arg = &code[i + 3..];
        unscaled_dimension(&code[..i], arg)
            || !arg.starts_with("0.0)")
                && !arg.starts_with("1.0)")
                && arg.starts_with(|c: char| {
                    c.is_ascii_digit()
                        || c.is_ascii_uppercase()
                        || c == '-'
                        || arg.starts_with("layout::")
                })
    });
    fixed || code.contains("rems(") || code.contains("BASE_REM:")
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
        let code = line.split("//").next().unwrap_or_default().replace(' ', "");
        let literal_color = ["rgb(", "rgba("].iter().any(|call| {
            code.split(call)
                .skip(1)
                .any(|arg| arg.starts_with(|c: char| c.is_ascii_digit()))
        });
        if literal_color || (!line.contains("// fixed-px:") && uses_fixed_units(&code)) {
            violations.push(format!("{}:{} {line}", path.display(), index + 1));
        }
    }
}

#[test]
fn views_reject_unscaled_dimensions_and_literal_colors() {
    let path = Path::new("view.rs");
    for line in [
        ".w(px(w))",
        ".h(gpui::px(image_height))",
        ".bg(rgba(0x00_00_00_cc))",
        ".bg(rgb(1234))",
        ".text_color(gpui::rgb(0x12_34_56))",
    ] {
        let mut violations = Vec::new();
        check_units(path, line, &mut violations);
        assert_eq!(violations.len(), 1, "{line}");
    }

    let mut violations = Vec::new();
    let valid = "
        .w(unit(w)).h(unit(h))
        .bg(colors::IMAGE_SCRIM.to_rgba())
        .w(px(placement.width)).h(px(placement.max_height))
        .h(px(divider)) // fixed-px: physical separator
    ";
    check_units(path, valid, &mut violations);
    assert!(violations.is_empty(), "{violations:?}");
}
