use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use toml::Value;

const MARKERS: [&str; 3] = [
    concat!("TO", "DO"),
    concat!("FIX", "ME"),
    concat!("HA", "CK"),
];
const IGNORE_ATTR: &str = concat!("#[", "ignore");
const CRATE_ALLOW: &str = concat!("#![", "allow(");
/// The only functions that convert a size-checked protocol `Frame` to `Message::Text`.
const MESSAGE_TEXT_SITES: [(&str, &str); 2] = [
    ("zaino-daemon/src/server/connection.rs", "into_message"),
    ("zaino/src/daemon_client/ws.rs", "into_message"),
];
/// The only functions that call zero-argument `TcpListener::accept` directly inside a retry loop.
const ACCEPT_SITES: [(&str, &str); 2] = [
    ("zaino-daemon/src/server.rs", "accept_with_retry"),
    ("zaino-relay/src/lib.rs", "accept_with_retry"),
];
const DEPENDENCY_DIRECTIONS: [(&str, &[&str]); 6] = [
    ("zaino-protocol", &[]),
    ("zaino-relay", &["zaino-protocol"]),
    ("zaino-config", &[]),
    ("zaino-harness", &["zaino-config", "zaino-protocol"]),
    ("zaino", &["zaino-protocol", "zaino-config", "zaino-relay"]),
    (
        "zaino-daemon",
        &[
            "zaino-protocol",
            "zaino-config",
            "zaino-harness",
            "zaino-relay",
        ],
    ),
];

// GPUI comes from the official repository at one commit, not from crates.io.
// Reason: the Client needs frames on demand on Windows (upstream #757) and frame
// records for nested cached views (upstream #648). No release has both.
// Way back: when a crates.io release has both, pin that exact version, then delete
// this rule's Git constants and the `[sources]` entries in deny.toml.
const GPUI_REPOSITORY: &str = "https://github.com/zed-industries/gpui";
const GPUI_REVISION: &str = "c267f389bcaee615f712d2dfcd9c6154471852d7";
// The Git dependencies of that commit which reach Cargo.lock. Each is pinned upstream.
const GPUI_GIT_DEPENDENCIES: [(&str, &str); 3] = [
    (
        "https://github.com/Veykril/async-task",
        "e91a66cfe9fbdbebe189d86a30d7957cececdc71",
    ),
    (
        "https://github.com/zed-industries/font-kit",
        "94b0f28166665e8fd2f53ff6d268a14955c82269",
    ),
    (
        "https://github.com/zed-industries/xim-rs.git",
        "16f35a2c881b815a2b6cdfd6687988e84f8447d8",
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
fn docker_base_runs_as_zaino_without_login_material() -> anyhow::Result<()> {
    let recipe = fs::read_to_string(workspace_root().join("Dockerfile"))?;
    assert_eq!(
        recipe.lines().rfind(|line| line.starts_with("USER ")),
        Some("USER zaino")
    );
    assert!(recipe.contains("ZAINO_CONTAINER=1"));
    assert!(!recipe.contains("OAUTH_TOKEN"));
    assert!(!recipe.contains("auth-token"));
    let context = fs::read_to_string(workspace_root().join(".dockerignore"))?;
    assert_eq!(context.lines().next(), Some("**"));
    assert!(context.lines().any(|line| line == "**/.env*"));
    Ok(())
}

#[test]
fn docker_compose_publishes_only_loopback_and_persists_native_paths() -> anyhow::Result<()> {
    let example = fs::read_to_string(workspace_root().join("compose.example.yaml"))?;
    let compose: serde_json::Value = serde_yaml_ng::from_str(&example)?;
    let daemon = &compose["services"]["daemon"];
    assert_eq!(daemon["ports"], serde_json::json!(["127.0.0.1:7432:7432"]));
    assert_eq!(daemon["environment"]["ZAINO_BIND"], "0.0.0.0:7432");
    assert!(daemon["environment"]["CLAUDE_CODE_OAUTH_TOKEN"].is_null());
    assert!(daemon["user"].is_null());
    assert_eq!(daemon["cap_drop"], serde_json::json!(["ALL"]));
    for mount in [
        "claude:/home/zaino/.claude",
        "agy:/home/zaino/.gemini",
        "store:/home/zaino/.zaino",
        "workspaces:/workspaces",
        "state:/var/lib/zaino",
    ] {
        assert!(
            daemon["volumes"]
                .as_array()
                .context("missing volumes")?
                .iter()
                .any(|entry| entry == mount)
        );
        assert!(
            compose["volumes"]
                .get(mount.split(':').next().unwrap())
                .is_some()
        );
    }
    Ok(())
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
                    let package = dependency_package(workspace, key, declaration);
                    // A crate may depend on itself only as a dev-dependency, to enable
                    // test-only features for its integration tests.
                    let is_self_dev_dependency = kind == "dev-dependencies" && package == name;
                    assert!(
                        !names.contains(&package)
                            || is_self_dev_dependency
                            || allowed.contains(&package),
                        "{name}: {kind} may not include workspace member {package}"
                    );
                    assert!(
                        external_dependency_allowed(name, kind, package),
                        "{name}: {kind} may not include {package}"
                    );
                }
            }
        }
    }
    Ok(())
}

fn external_dependency_allowed(name: &str, kind: &str, package: &str) -> bool {
    match package {
        "gpui" | "gpui_platform" | "gpui_renderer_wgpu" => name == "zaino",
        "tokio" | "tokio-util" | "tokio-tungstenite" | "anyhow" if kind == "dependencies" => {
            matches!(name, "zaino" | "zaino-daemon" | "zaino-relay")
        }
        _ => true,
    }
}

#[test]
fn desktop_and_runtime_dependencies_stay_at_the_edges() {
    for package in ["gpui", "gpui_platform", "gpui_renderer_wgpu"] {
        assert!(external_dependency_allowed(
            "zaino",
            "dependencies",
            package
        ));
        for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
            assert!(!external_dependency_allowed("zaino-daemon", kind, package));
        }
    }
    for package in ["tokio", "tokio-util", "tokio-tungstenite", "anyhow"] {
        assert!(external_dependency_allowed(
            "zaino-daemon",
            "dependencies",
            package
        ));
        for name in ["zaino-protocol", "zaino-config", "zaino-harness"] {
            assert!(!external_dependency_allowed(name, "dependencies", package));
            assert!(external_dependency_allowed(
                name,
                "dev-dependencies",
                package
            ));
        }
    }
}

// GPUI runs headless on Linux without these features and opens no window. The Client's
// dev-dependencies differ, so resolve the features that a shipped build gets.
#[test]
fn linux_client_build_keeps_the_display_features() -> anyhow::Result<()> {
    let output = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        .args([
            "tree",
            "--locked",
            "--package",
            "zaino",
            "--edges",
            "no-dev",
        ])
        .args(["--target", "x86_64-unknown-linux-gnu"])
        .args(["--prefix", "none", "--format", "{p}|{f}"])
        .output()
        .context("run cargo tree")?;
    assert!(
        output.status.success(),
        "cargo tree: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tree = String::from_utf8(output.stdout)?;
    let features = tree
        .lines()
        .find(|line| line.starts_with("gpui_platform_linux "))
        .and_then(|line| line.split('|').nth(1))
        .context("gpui_platform_linux in the Linux Client")?
        .split(',')
        .collect::<BTreeSet<_>>();
    for feature in ["wayland", "x11"] {
        assert!(
            features.contains(feature),
            "the Linux Client lost the {feature} feature of gpui_platform"
        );
    }
    Ok(())
}

#[test]
fn gpui_comes_from_one_commit_of_the_official_repository() -> anyhow::Result<()> {
    let root = workspace_root();
    let workspace = read_manifest(root)?;
    let client = read_manifest(&root.join("crates/zaino"))?;
    let mut declarations = vec![
        &workspace["workspace"]["dependencies"]["gpui"],
        &workspace["workspace"]["dependencies"]["gpui_platform"],
    ];
    let targets = client["target"].as_table().context("Client targets")?;
    declarations.extend(
        targets
            .values()
            .filter_map(|target| target.get("dev-dependencies")?.get("gpui_renderer_wgpu")),
    );
    assert_eq!(declarations.len(), 3, "declare each GPUI crate once");
    for declaration in declarations {
        assert_eq!(
            declaration.get("git").and_then(Value::as_str),
            Some(GPUI_REPOSITORY)
        );
        assert_eq!(
            declaration.get("rev").and_then(Value::as_str),
            Some(GPUI_REVISION)
        );
    }

    let expected = std::iter::once((GPUI_REPOSITORY, GPUI_REVISION))
        .chain(GPUI_GIT_DEPENDENCIES)
        .map(|(url, rev)| format!("git+{url}?rev={rev}#{rev}"))
        .collect::<BTreeSet<_>>();
    let lock: Value = toml::from_str(&fs::read_to_string(root.join("Cargo.lock"))?)?;
    let locked = lock["package"]
        .as_array()
        .context("locked packages")?
        .iter()
        .filter_map(|package| package.get("source")?.as_str())
        .filter(|source| source.starts_with("git+"))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    assert_eq!(locked, expected, "Cargo.lock Git sources");

    let deny: Value = toml::from_str(&fs::read_to_string(root.join("deny.toml"))?)?;
    let sources = &deny["sources"];
    assert_eq!(sources["unknown-git"].as_str(), Some("deny"));
    assert_eq!(sources["unknown-registry"].as_str(), Some("deny"));
    assert_eq!(sources["required-git-spec"].as_str(), Some("rev"));
    assert!(sources.get("allow-org").is_none());
    let allowed = sources["allow-git"]
        .as_array()
        .context("allowed Git sources")?
        .iter()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    let repositories = std::iter::once(GPUI_REPOSITORY)
        .chain(GPUI_GIT_DEPENDENCIES.map(|(url, _)| url))
        .collect::<BTreeSet<_>>();
    assert_eq!(allowed, repositories, "deny.toml Git sources");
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

fn message_text_constructions(
    path: &str,
    src: &str,
    allowed: &[(&str, &str)],
) -> syn::Result<Vec<String>> {
    if !src.contains("Message") || !src.contains("Text") {
        return Ok(Vec::new());
    }
    let file = syn::parse_file(src)?;
    let mut checker = MessageTextCalls {
        path,
        allowed,
        functions: Vec::new(),
        violations: Vec::new(),
    };
    checker.visit_file(&file);
    Ok(checker.violations)
}

struct MessageTextCalls<'a> {
    path: &'a str,
    allowed: &'a [(&'a str, &'a str)],
    functions: Vec<String>,
    violations: Vec<String>,
}

impl MessageTextCalls<'_> {
    fn allowed_site(&self) -> bool {
        let Some(function) = self.functions.last() else {
            return false;
        };
        self.allowed
            .iter()
            .any(|&(path, name)| path == self.path && name == function)
    }
}

fn is_message_text_path(expr: &syn::Expr) -> bool {
    let syn::Expr::Path(path) = expr else {
        return false;
    };
    let segments: Vec<String> = path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    matches!(
        segments.as_slice(),
        [.., message, text] if message == "Message" && text == "Text"
    )
}

fn meta_contains_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("not") => false,
        syn::Meta::List(list) => list
            .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
            .is_ok_and(|nested| nested.iter().any(meta_contains_test)),
        syn::Meta::NameValue(_) => false,
    }
}

fn is_test_attr(attr: &syn::Attribute) -> bool {
    if attr
        .path()
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "test")
    {
        return true;
    }
    if !attr.path().is_ident("cfg") {
        return false;
    }
    attr.parse_args::<syn::Meta>()
        .is_ok_and(|meta| meta_contains_test(&meta))
}

fn is_test_item(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(is_test_attr)
}

impl<'ast> Visit<'ast> for MessageTextCalls<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if is_test_item(&item.attrs) {
            return;
        }
        visit::visit_item_mod(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if is_test_item(&item.attrs) {
            return;
        }
        self.functions.push(item.sig.ident.to_string());
        visit::visit_item_fn(self, item);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if is_test_item(&item.attrs) {
            return;
        }
        self.functions.push(item.sig.ident.to_string());
        visit::visit_impl_item_fn(self, item);
        self.functions.pop();
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if is_message_text_path(&call.func) && !self.allowed_site() {
            self.violations.push("Message::Text".to_owned());
        }
        visit::visit_expr_call(self, call);
    }
}

#[test]
fn message_text_check_flags_constructions_and_allows_patterns_and_tests() -> anyhow::Result<()> {
    let forbidden = r"
        fn send(payload: String) {
            let _ = Message::Text(payload.into());
        }
    ";
    assert_eq!(
        message_text_constructions(
            "zaino/src/daemon_client/ws.rs",
            forbidden,
            &MESSAGE_TEXT_SITES,
        )?,
        ["Message::Text"]
    );

    let pattern = r"
        fn receive(message: Message) {
            if let Message::Text(text) = message {
                drop(text);
            }
        }
    ";
    assert_eq!(
        message_text_constructions(
            "zaino/src/daemon_client/ws.rs",
            pattern,
            &MESSAGE_TEXT_SITES,
        )?,
        Vec::<String>::new()
    );

    let test = r"
        #[cfg(test)]
        mod tests {
            #[test]
            fn fixture() {
                let _ = Message::Text(String::new().into());
            }
        }
    ";
    assert_eq!(
        message_text_constructions("zaino/src/daemon_client/ws.rs", test, &MESSAGE_TEXT_SITES,)?,
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn message_text_is_only_constructed_by_frame_converters() -> anyhow::Result<()> {
    let crates_dir = workspace_root().join("crates");
    let mut violations = Vec::new();
    for member in fs::read_dir(&crates_dir).expect("walk crates/") {
        let src = member.expect("read crate entry").path().join("src");
        if !src.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_rs_files(&src, &mut files)?;
        files.sort();
        for file in files {
            let relative = file
                .strip_prefix(&crates_dir)
                .context("source under crates/")?
                .to_string_lossy()
                .replace('\\', "/");
            let contents = fs::read_to_string(&file).expect("read Rust source");
            let found = message_text_constructions(&relative, &contents, &MESSAGE_TEXT_SITES)
                .with_context(|| format!("parse {}", file.display()))?;
            violations.extend(
                found
                    .into_iter()
                    .map(|found| format!("{relative}: {found}")),
            );
        }
    }
    assert!(
        violations.is_empty(),
        "construct Message::Text only by converting a protocol Frame:\n{}",
        violations.join("\n")
    );
    Ok(())
}

// Scan the GPUI modules for direct calls and imports. Callback targets in other modules
// and macro expansions are outside this syntax check.
#[derive(Default)]
struct GpuiBlockingCalls {
    violations: Vec<String>,
}

impl GpuiBlockingCalls {
    fn check(&mut self, segments: &[String]) {
        let names = segments.iter().map(String::as_str).collect::<Vec<_>>();
        if matches!(
            names.as_slice(),
            ["std", "fs", ..]
                | ["std", "process"]
                | ["std", "process", "Command" | "Child" | "*", ..]
                | ["std", "thread", "sleep"]
                | ["pulldown_cmark" | "serde_yaml" | "serde_yaml_ng"]
                | ["pulldown_cmark", "Parser" | "*", ..]
                | [
                    "serde_yaml" | "serde_yaml_ng",
                    "from_str" | "from_slice" | "from_reader" | "Deserializer" | "*",
                    ..
                ]
        ) {
            self.violations.push(segments.join("::"));
        }
    }

    fn check_import(&mut self, tree: &syn::UseTree, segments: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(path) => {
                segments.push(path.ident.to_string());
                self.check_import(&path.tree, segments);
                segments.pop();
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.check_import(item, segments);
                }
            }
            leaf => {
                let name = match leaf {
                    syn::UseTree::Name(name) => name.ident.to_string(),
                    syn::UseTree::Rename(rename) => rename.ident.to_string(),
                    syn::UseTree::Glob(_) => "*".to_owned(),
                    _ => unreachable!("path and group handled above"),
                };
                let adds_segment = name != "self";
                if adds_segment {
                    segments.push(name);
                }
                self.check(segments);
                if adds_segment {
                    segments.pop();
                }
            }
        }
    }
}

fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|part| part.ident.to_string())
        .collect()
}

impl<'ast> Visit<'ast> for GpuiBlockingCalls {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let test_only = item.attrs.iter().any(|attr| {
            attr.path().is_ident("cfg")
                && attr
                    .parse_args::<syn::Ident>()
                    .is_ok_and(|arg| arg == "test")
        });
        if !test_only {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.check_import(&item.tree, &mut Vec::new());
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        self.check(&path_segments(&expr.path));
        visit::visit_expr_path(self, expr);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(function) = call.func.as_ref()
            && path_segments(&function.path) == ["tokio", "task", "spawn_blocking"]
            && matches!(call.args.first(), Some(syn::Expr::Closure(_)))
        {
            return;
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "background_spawn"
            && matches!(call.args.first(), Some(syn::Expr::Async(_)))
        {
            self.visit_expr(&call.receiver);
            return;
        }
        if matches!(
            call.method.to_string().as_str(),
            "canonicalize"
                | "metadata"
                | "read_dir"
                | "read_link"
                | "symlink_metadata"
                | "try_exists"
                | "exists"
                | "is_file"
                | "is_dir"
        ) {
            self.violations.push(format!(".{}()", call.method));
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn gpui_blocking_calls(src: &str) -> syn::Result<Vec<String>> {
    const NEEDLES: [&str; 12] = [
        "fs",
        "process",
        "sleep",
        "pulldown_cmark",
        "serde_yaml",
        "canonicalize",
        "metadata",
        "read_dir",
        "read_link",
        "exists",
        "is_file",
        "is_dir",
    ];
    if !NEEDLES.iter().any(|needle| src.contains(needle)) {
        return Ok(Vec::new());
    }
    let mut check = GpuiBlockingCalls::default();
    check.visit_file(&syn::parse_file(src)?);
    Ok(check.violations)
}

#[test]
fn gpui_modules_dispatch_blocking_work_off_thread() -> anyhow::Result<()> {
    let ui = workspace_root().join("crates/zaino/src/ui");
    let mut files = vec![ui.with_extension("rs")];
    collect_rs_files(&ui, &mut files).expect("walk GPUI modules");
    files.sort();
    let mut violations = Vec::new();
    for path in files {
        let src = fs::read_to_string(&path).expect("read GPUI module");
        let calls = gpui_blocking_calls(&src)
            .map_err(|err| anyhow::anyhow!("parse {}: {err}", path.display()))?;
        violations.extend(
            calls
                .into_iter()
                .map(|call| format!("{}: {call}", path.display())),
        );
    }
    assert!(
        violations.is_empty(),
        "blocking GPUI calls:\n{}",
        violations.join("\n")
    );
    Ok(())
}

#[test]
fn gpui_check_rejects_direct_work_and_accepts_off_thread_work() {
    let direct = r#"
        use std::{process::Command as LocalCommand, path::Path};
        fn update() {
            let _ = std::fs
                ::read("settings.json");
            let _ = LocalCommand::new("editor");
            let _ = pulldown_cmark::Parser::new("notes");
            let _ = serde_yaml_ng::from_str::<String>("yaml");
            let _ = Path::new("settings.json").exists();
            cx.spawn(async move { std::fs::read("also on GPUI") });
            tokio::task::spawn_blocking(build_task(std::fs::read("eager")));
        }
    "#;
    assert_eq!(
        gpui_blocking_calls(direct).expect("parse blocking fixture"),
        [
            "std::process::Command",
            "std::fs::read",
            "pulldown_cmark::Parser::new",
            "serde_yaml_ng::from_str",
            ".exists()",
            "std::fs::read",
            "std::fs::read",
        ]
    );
    let off_thread = r#"
        fn update() {
            // std::fs::read("comment only");
            let _ = "std::fs::read";
            tokio::task::spawn_blocking(move || std::fs::read("settings.json"));
            cx.background_spawn(async move {
                use std::process::Command;
                Command::new("editor").output()
            });
        }
    "#;
    assert_eq!(
        gpui_blocking_calls(off_thread).expect("parse off-thread fixture"),
        Vec::<String>::new()
    );

    let test_only = r#"
        #[cfg(test)]
        mod tests {
            fn make_fixture() {
                let _ = std::fs::write("fixture.json", "{}");
            }
        }
    "#;
    let production = test_only.replace("#[cfg(test)]", "#[cfg(not(test))]");
    assert_eq!(
        gpui_blocking_calls(&production).expect("parse production module fixture"),
        ["std::fs::write"]
    );
    assert_eq!(
        gpui_blocking_calls(test_only).expect("parse test module fixture"),
        Vec::<String>::new(),
        "blocking calls in test-only modules are allowed"
    );
}

// These exact lines preserve the Phase 1 Store schema and
// legacy Markdown directives. Each entry covers one line, including duplicates.
const STORE_FORMAT_HARNESS_NAMES: &[(&str, &str)] = &[
    (
        "zaino-config/src/conditionals.rs",
        r#""claude-only" => Some("<!-- harness: claude -->"),"#,
    ),
    (
        "zaino-config/src/conditionals.rs",
        r#""/claude-only" => Some("<!-- /harness -->"),"#,
    ),
    (
        "zaino-config/src/structured_store/settings.rs",
        r#"const GUARDED_SECTION: &str = "claude";"#,
    ),
];

fn harness_name_lines(src: &str) -> impl Iterator<Item = usize> + '_ {
    src.lines().enumerate().filter_map(|(idx, line)| {
        let lower = line.to_ascii_lowercase();
        zaino_harness::Harness::ALL
            .iter()
            .any(|harness| lower.contains(harness.as_str()))
            .then_some(idx + 1)
    })
}

#[test]
fn shared_source_adds_no_harness_names() {
    let crates = workspace_root().join("crates");
    let mut files = Vec::new();
    for (name, _) in DEPENDENCY_DIRECTIONS {
        collect_rs_files(&crates.join(name).join("src"), &mut files).expect("walk crate source");
    }
    files.sort();
    let mut violations = Vec::new();
    let mut exceptions = STORE_FORMAT_HARNESS_NAMES.to_vec();
    for file in files {
        let relative = file
            .strip_prefix(&crates)
            .expect("file under crates/")
            .to_string_lossy()
            .replace('\\', "/");
        if matches!(
            relative.as_str(),
            "zaino-protocol/src/harness_kind.rs"
                | "zaino/src/harness_look.rs"
                | "zaino-harness/src/agy.rs"
                | "zaino-harness/src/claude.rs"
                | "zaino-harness/src/codex.rs"
                | "zaino-harness/src/opencode.rs"
                | "zaino-harness/src/harness.rs"
                | "zaino-harness/src/lib.rs"
        ) || relative.starts_with("zaino-harness/src/claude/")
            || relative.starts_with("zaino-harness/src/agy/")
            || relative.starts_with("zaino-harness/src/codex/")
            || relative.starts_with("zaino-harness/src/opencode/")
        {
            continue;
        }
        let src = fs::read_to_string(&file).expect("read Rust source");
        for (line, content) in src.lines().enumerate() {
            if harness_name_lines(content).next().is_none() {
                continue;
            }
            if let Some(index) = exceptions
                .iter()
                .position(|&(path, expected)| relative == path && content.trim() == expected)
            {
                exceptions.swap_remove(index);
            } else {
                violations.push(format!("{relative}:{}: {content}", line + 1));
            }
        }
    }
    assert!(
        exceptions.is_empty(),
        "remove unused Store format exceptions: {exceptions:?}"
    );
    assert!(
        violations.is_empty(),
        "use Harness adapter dispatch:\n{}",
        violations.join("\n")
    );
}

#[test]
fn harness_name_check_catches_variants_identifiers_and_literals() {
    let source = r#"
        Harness::Claude
        let config = ".agy";
        let native = CLAUDE_CONFIG_DIR;
        adapter.usage_reader()
    "#;
    assert_eq!(harness_name_lines(source).collect::<Vec<_>>(), [2, 3, 4]);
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
fn clippy_forbids_unbounded_lines_accept_and_ctrl_c() -> anyhow::Result<()> {
    let clippy: Value = toml::from_str(&fs::read_to_string(workspace_root().join("clippy.toml"))?)?;
    let entries = clippy["disallowed-methods"]
        .as_array()
        .context("clippy.toml disallowed-methods")?;
    for path in [
        "tokio::io::AsyncBufReadExt::lines",
        "tokio::io::AsyncBufReadExt::read_line",
        "tokio::io::Lines::next_line",
        "std::io::BufRead::lines",
        "tokio::net::TcpListener::accept",
        "tokio::signal::ctrl_c",
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry.get("path").and_then(Value::as_str) == Some(path))
            .with_context(|| format!("clippy.toml must disallow {path}"))?;
        let reason = entry.get("reason").and_then(Value::as_str).unwrap_or("");
        assert!(
            !reason.is_empty(),
            "clippy.toml entry for {path} needs a reason"
        );
    }
    Ok(())
}

#[test]
fn clippy_forbids_raw_file_replacement() -> anyhow::Result<()> {
    let clippy: Value = toml::from_str(&fs::read_to_string(workspace_root().join("clippy.toml"))?)?;
    let entries = clippy["disallowed-methods"]
        .as_array()
        .context("clippy.toml disallowed-methods")?;
    for path in [
        "tempfile::NamedTempFile::persist",
        "tempfile::TempPath::persist",
        "std::fs::rename",
        "tokio::fs::rename",
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry.get("path").and_then(Value::as_str) == Some(path))
            .with_context(|| format!("clippy.toml must disallow {path}"))?;
        let reason = entry.get("reason").and_then(Value::as_str).unwrap_or("");
        assert!(
            !reason.is_empty(),
            "clippy.toml entry for {path} needs a reason"
        );
    }
    Ok(())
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

#[test]
fn orchestration_caller_uses_constant_time_comparison() -> anyhow::Result<()> {
    // Successful and failed requests alone cannot detect an early-exit comparison.
    let source = include_str!("../src/session/orchestration.rs");
    let (_, body) = source
        .split_once("async fn caller(")
        .context("Session caller")?;
    let (caller, _) = body.split_once("\n    }").context("caller body")?;
    assert!(caller.contains(".ct_eq("));
    Ok(())
}

// Shared Daemon code must not spell native MCP config keys: each Harness adapter
// owns its own config format (JSON `mcpServers` or TOML `mcp_servers`).
const MCP_LITERAL_KEYS: [&str; 2] = [r#""mcpServers""#, r#""mcp_servers""#];
// Permanent exception: the ACP protocol request field itself, matched by exact
// occurrence count so moved lines stay allowed but new uses do not.
const ACP_MCP_LITERAL_ALLOW: (&str, usize) = ("zaino-daemon/src/session/acp/protocol.rs", 2);

fn mcp_literal_hits(src: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in src.lines().enumerate() {
        for key in MCP_LITERAL_KEYS {
            for _ in 0..line.matches(key).count() {
                hits.push((idx + 1, key));
            }
        }
    }
    hits
}

fn mcp_literal_violations(
    sources: &[(&str, &str)],
    permanent_allow: (&str, usize),
    shrinking_allow: &[&str],
) -> Vec<String> {
    let (permanent_path, expected_permanent) = permanent_allow;
    let mut remaining = shrinking_allow.to_vec();
    let mut permanent_hits = 0usize;
    let mut violations = Vec::new();
    for &(relative, src) in sources {
        let hits = mcp_literal_hits(src);
        if relative == permanent_path {
            permanent_hits += hits.len();
            continue;
        }
        if let Some(index) = remaining.iter().position(|&path| path == relative) {
            remaining.swap_remove(index);
            if hits.is_empty() {
                violations.push(format!(
                    "{relative}: remove stale shrinking allowlist entry (no MCP key literal remains)"
                ));
            }
            continue;
        }
        for (line, key) in hits {
            violations.push(format!(
                "{relative}:{line}: raw native MCP key {key}; parse it in the Harness adapter"
            ));
        }
    }
    if permanent_hits != expected_permanent {
        violations.push(format!(
            "{permanent_path}: expected {expected_permanent} ACP protocol MCP key literal(s), found {permanent_hits}"
        ));
    }
    for stale in remaining {
        violations.push(format!(
            "{stale}: remove stale shrinking allowlist entry (file not found)"
        ));
    }
    violations
}

#[test]
fn shared_daemon_source_adds_no_native_mcp_key_literals() {
    let crates = workspace_root().join("crates");
    let mut files = Vec::new();
    collect_rs_files(&crates.join("zaino-daemon/src"), &mut files).expect("walk daemon source");
    files.sort();
    let mut sources = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&crates)
            .expect("file under crates/")
            .to_string_lossy()
            .replace('\\', "/");
        let src = fs::read_to_string(&file).expect("read Rust source");
        sources.push((relative, src));
    }
    let sources = sources
        .iter()
        .map(|(relative, src)| (relative.as_str(), src.as_str()))
        .collect::<Vec<_>>();
    let violations = mcp_literal_violations(&sources, ACP_MCP_LITERAL_ALLOW, &[]);
    assert!(
        violations.is_empty(),
        "native MCP key literals in shared Daemon code:\n{}",
        violations.join("\n")
    );
}

#[test]
fn mcp_literal_guard_catches_macro_literals_and_stale_allowlists() {
    let permanent = ("zaino-daemon/src/session/acp/protocol.rs", 2);
    let shrinking = &["zaino-daemon/src/drift.rs"];
    let synthetic = [
        ("zaino-daemon/src/new.rs", "let key = \"mcpServers\";\n"),
        (
            "zaino-daemon/src/other.rs",
            "let params = serde_json::json!({\"mcp_servers\": {}});\n",
        ),
        (
            "zaino-daemon/src/session/acp/protocol.rs",
            "json!({\"mcpServers\": []});\njson!({\"mcpServers\": []});\n",
        ),
        ("zaino-daemon/src/drift.rs", "let key = \"mcpServers\";\n"),
    ];
    let violations = mcp_literal_violations(&synthetic, permanent, shrinking);
    assert_eq!(violations.len(), 2, "unexpected violations: {violations:?}");
    assert!(
        violations
            .iter()
            .any(|v| v.contains("zaino-daemon/src/new.rs:1") && v.contains("\"mcpServers\"")),
        "missed plain literal: {violations:?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("zaino-daemon/src/other.rs:1") && v.contains("\"mcp_servers\"")),
        "missed json! macro literal: {violations:?}"
    );

    let cleaned = [
        ("zaino-daemon/src/drift.rs", "let cleaned = 1;\n"),
        (
            "zaino-daemon/src/session/acp/protocol.rs",
            "json!({\"mcpServers\": []});\njson!({\"mcpServers\": []});\n",
        ),
    ];
    let stale = mcp_literal_violations(&cleaned, permanent, shrinking);
    assert_eq!(stale.len(), 1, "unexpected violations: {stale:?}");
    assert!(
        stale[0].contains("zaino-daemon/src/drift.rs")
            && stale[0].contains("stale shrinking allowlist"),
        "stale shrinking entry was not reported: {stale:?}"
    );

    let extra_acp = [(
        "zaino-daemon/src/session/acp/protocol.rs",
        "json!({\"mcpServers\": []});\njson!({\"mcpServers\": []});\njson!({\"mcpServers\": []});\n",
    )];
    let shifted = mcp_literal_violations(&extra_acp, permanent, &[]);
    assert_eq!(shifted.len(), 1, "unexpected violations: {shifted:?}");
    assert!(
        shifted[0].contains("expected 2"),
        "permanent allowance must keep an exact count: {shifted:?}"
    );
}

#[test]
fn harness_protocol_guard_rejects_other_imports() -> syn::Result<()> {
    for source in [
        "use zaino_protocol::SessionDto;",
        "use zaino_protocol::{HarnessKind, SessionDto as Dto};",
        "use zaino_protocol::*;",
        "use zaino_protocol as wire;",
        "extern crate zaino_protocol as wire;",
        "type Dto = zaino_protocol::SessionDto;",
    ] {
        assert!(!valid_harness_imports(source)?, "{source}");
    }
    assert!(valid_harness_imports("use zaino_protocol::HarnessKind;")?);
    Ok(())
}

#[test]
fn harness_only_imports_protocol_identity() -> anyhow::Result<()> {
    let mut files = Vec::new();
    collect_rs_files(
        &workspace_root().join("crates/zaino-harness/src"),
        &mut files,
    )?;
    for file in files {
        assert!(
            valid_harness_imports(&fs::read_to_string(&file)?)?,
            "{}: only use zaino_protocol::HarnessKind is allowed",
            file.display()
        );
    }
    Ok(())
}

fn valid_harness_imports(source: &str) -> syn::Result<bool> {
    struct Imports {
        valid: bool,
    }

    impl<'ast> Visit<'ast> for Imports {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            if let syn::UseTree::Path(path) = &item.tree
                && path.ident == "zaino_protocol"
                && let syn::UseTree::Name(name) = &*path.tree
                && name.ident == "HarnessKind"
            {
                return;
            }
            visit::visit_item_use(self, item);
        }

        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if ident == "zaino_protocol" || ident == "r#zaino_protocol" {
                self.valid = false;
            }
        }
    }

    if !source.contains("zaino_protocol") {
        return Ok(true);
    }
    let mut imports = Imports { valid: true };
    imports.visit_file(&syn::parse_file(source)?);
    Ok(imports.valid)
}

// Files under `crates/zaino/src/ui/views/` must not depend on `ui/shell` or
// `ZainoShell`. Each entry is a file that still does; delete the entry when the file
// stops referencing the shell, so the list only shrinks.
// `crates/zaino/src/ui/sidebar.rs:35` stays a known exception until #314 (outside views/).
const VIEW_SHELL_ALLOWLIST: [&str; 2] = [
    "zaino/src/ui/views/settings.rs",
    "zaino/src/ui/views/skill_packages.rs",
];

#[derive(Default)]
struct ViewShellPaths {
    violations: Vec<String>,
}

impl ViewShellPaths {
    fn check(&mut self, segments: &[String]) {
        let forbidden = segments.iter().any(|segment| segment == "ZainoShell")
            || segments.iter().enumerate().any(|(index, segment)| {
                segment == "shell"
                    && segments[..index]
                        .last()
                        .is_some_and(|part| part == "ui" || part == "super")
            });
        if forbidden {
            self.violations.push(segments.join("::"));
        }
    }

    fn check_import(&mut self, tree: &syn::UseTree, segments: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(path) => {
                segments.push(path.ident.to_string());
                self.check_import(&path.tree, segments);
                segments.pop();
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.check_import(item, segments);
                }
            }
            leaf => {
                let name = match leaf {
                    syn::UseTree::Name(name) => name.ident.to_string(),
                    syn::UseTree::Rename(rename) => rename.ident.to_string(),
                    syn::UseTree::Glob(_) => "*".to_owned(),
                    _ => unreachable!("path and group handled above"),
                };
                let adds_segment = name != "self";
                if adds_segment {
                    segments.push(name);
                }
                self.check(segments);
                if adds_segment {
                    segments.pop();
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for ViewShellPaths {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.check_import(&item.tree, &mut Vec::new());
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.check(&path_segments(path));
        visit::visit_path(self, path);
    }
}

fn view_shell_references(src: &str) -> syn::Result<Vec<String>> {
    if !src.contains("ZainoShell") && !src.contains("shell") {
        return Ok(Vec::new());
    }
    let mut check = ViewShellPaths::default();
    check.visit_file(&syn::parse_file(src)?);
    Ok(check.violations)
}

fn check_views_for_shell(
    files: &[(&str, &str)],
    allowlist: &[&str],
) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let mut stale = allowlist
        .iter()
        .map(|allowed| (*allowed).to_owned())
        .collect::<Vec<_>>();
    let mut violations = Vec::new();
    for (path, src) in files {
        let found = view_shell_references(src).with_context(|| format!("parse {path}"))?;
        if found.is_empty() {
            continue;
        }
        if let Some(position) = stale.iter().position(|allowed| allowed == path) {
            stale.remove(position);
        } else {
            violations.extend(found.into_iter().map(|found| format!("{path}: {found}")));
        }
    }
    Ok((violations, stale))
}

#[test]
fn views_do_not_reference_shell() -> anyhow::Result<()> {
    let crates_dir = workspace_root().join("crates");
    let mut paths = Vec::new();
    collect_rs_files(&crates_dir.join("zaino/src/ui/views"), &mut paths).expect("walk views");
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        let relative = path
            .strip_prefix(&crates_dir)
            .context("view under crates/")?
            .to_string_lossy()
            .replace('\\', "/");
        let src = fs::read_to_string(&path).expect("read view source");
        files.push((relative, src));
    }
    let borrowed = files
        .iter()
        .map(|(path, src)| (path.as_str(), src.as_str()))
        .collect::<Vec<_>>();
    let (violations, stale) = check_views_for_shell(&borrowed, &VIEW_SHELL_ALLOWLIST)?;
    assert!(
        stale.is_empty(),
        "remove stale view shell allowlist entries: {stale:?}"
    );
    assert!(
        violations.is_empty(),
        "views must not reference ui::shell or ZainoShell:\n{}",
        violations.join("\n")
    );
    Ok(())
}

#[test]
fn views_shell_guard_catches_paths_imports_reexports_and_stale_allowlist() -> anyhow::Result<()> {
    let cases = [
        (
            "crate::ui::shell import",
            "use crate::ui::shell::SkillPackagesPage;",
        ),
        (
            "super::...::shell import",
            "use super::super::shell::daemons::Connections;",
        ),
        (
            "grouped import",
            "use crate::ui::{components::icon, shell};",
        ),
        ("re-export import", "use crate::ui::ZainoShell;"),
        (
            "path reference",
            "fn render(connections: crate::ui::shell::daemons::Connections) {}",
        ),
    ];
    for (label, src) in cases {
        let (violations, stale) =
            check_views_for_shell(&[("zaino/src/ui/views/new.rs", src)], &[])?;
        assert!(!violations.is_empty(), "{label} must be caught: {src}");
        assert!(stale.is_empty(), "{label}: no allowlist entries");
    }

    let unrelated = "use crate::ui::sidebar::Sidebar;\nuse crate::ui::components::icon;";
    let (violations, stale) =
        check_views_for_shell(&[("zaino/src/ui/views/new.rs", unrelated)], &[])?;
    assert!(
        violations.is_empty(),
        "unrelated import flagged: {violations:?}"
    );
    assert_eq!(stale, Vec::<String>::new());

    let allowed = "use crate::ui::shell::daemons::Connections;";
    let (violations, stale) = check_views_for_shell(
        &[("zaino/src/ui/views/settings.rs", allowed)],
        &["zaino/src/ui/views/settings.rs"],
    )?;
    assert!(
        violations.is_empty(),
        "allowlisted file flagged: {violations:?}"
    );
    assert!(stale.is_empty(), "used allowlist entry reported stale");

    let (violations, stale) = check_views_for_shell(
        &[("zaino/src/ui/views/new.rs", "fn render() {}")],
        &["zaino/src/ui/views/settings.rs"],
    )?;
    assert_eq!(violations, Vec::<String>::new());
    assert_eq!(stale, ["zaino/src/ui/views/settings.rs"]);
    Ok(())
}

const SIZE_CEILINGS: [(&str, usize); 6] = [
    ("zaino-config", 800),
    ("zaino-harness", 800),
    ("zaino-daemon", 800),
    ("zaino", 800),
    ("zaino-protocol", 1000),
    ("zaino-relay", 800),
];
const SIZE_SPLIT_GUIDANCE: &str = "extract a cohesive submodule with a narrow pub(crate) API; do not create *_helpers.rs, *_part2.rs, or thin pass-through wrappers; prefer flat module files foo/bar.rs";

fn normalize_source_path(path: &str) -> String {
    path.replace('\\', "/")
}

#[test]
fn selection_guard_rejects_old_search_and_accepts_action_ids() -> anyhow::Result<()> {
    let old = r"
pub(super) struct PaletteView {
    shell: WeakEntity<ZainoShell>,
    models: Vec<Entity<Arc<Workspaces>>>,
    observations: Vec<Subscription>,
    open: bool,
    query: String,
    selected: usize,
    pub(super) focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    focus_pending: bool,
    rise: Tween,
    scrim: Tween,
    scroll: ScrollHandle,
}
";
    let new = old.replace("selected: usize", "selection: Selection<PaletteAction>");
    assert_eq!(selection_fields(old)?, ["PaletteView.selected"]);
    assert_eq!(selection_fields(&new)?, Vec::<String>::new());
    Ok(())
}

fn is_row_number(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    let Some(segment) = path.path.segments.last() else {
        return false;
    };
    segment.ident == "usize"
        || segment.ident == "Option"
            && matches!(
                &segment.arguments,
                syn::PathArguments::AngleBracketed(args)
                    if matches!(args.args.first(), Some(syn::GenericArgument::Type(inner)) if is_row_number(inner))
            )
}

#[derive(Default)]
struct SelectionFields(Vec<String>);

impl<'ast> Visit<'ast> for SelectionFields {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test_item(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !is_test_item(&item.attrs) {
            visit::visit_item_fn(self, item);
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if is_test_item(&item.attrs) {
            return;
        }
        for field in &item.fields {
            if let Some(name) = &field.ident
                && name.to_string().contains("selected")
                && !is_test_item(&field.attrs)
                && is_row_number(&field.ty)
            {
                self.0.push(format!("{}.{name}", item.ident));
            }
        }
    }
}

fn selection_fields(source: &str) -> syn::Result<Vec<String>> {
    if !source.contains("selected") || !source.contains("usize") {
        return Ok(Vec::new());
    }
    let mut fields = SelectionFields::default();
    fields.visit_file(&syn::parse_file(source)?);
    Ok(fields.0)
}

fn check_selections(files: &[(String, String)], exceptions: &[&str]) -> anyhow::Result<()> {
    let mut stale: BTreeSet<_> = exceptions.iter().copied().collect();
    for (path, source) in files {
        if is_test_only_path(path) {
            continue;
        }
        for field in selection_fields(source)? {
            let key = format!("{path}:{field}");
            anyhow::ensure!(
                stale.remove(key.as_str()),
                "{key}: store the row id with Selection"
            );
        }
    }
    anyhow::ensure!(stale.is_empty(), "stale selection exceptions: {stale:?}");
    Ok(())
}

#[test]
fn ui_selections_use_row_ids() -> anyhow::Result<()> {
    let root = workspace_root().join("crates/zaino/src/ui");
    let mut paths = Vec::new();
    collect_rs_files(&root, &mut paths)?;
    let mut files = Vec::new();
    for path in paths {
        let relative = normalize_source_path(&path.strip_prefix(&root)?.to_string_lossy());
        files.push((relative, fs::read_to_string(path)?));
    }
    check_selections(
        &files,
        &[
            // Both views index the constant HarnessKind::ALL array.
            "shell/usage.rs:UsageView.pin_selected",
            "shell/usage.rs:UsageSidebarSnapshot.pin_selected",
            // Connections owns immutable rows. Rebuilding it maps the previous Daemon by id.
            "shell/daemons.rs:Connections.selected",
        ],
    )
}

#[test]
fn selection_guard_checks_optional_indices_and_stale_exceptions() -> anyhow::Result<()> {
    let files = [(
        "menu.rs".to_owned(),
        "struct Menu { pin_selected: Option<usize> }".to_owned(),
    )];
    let exceptions = ["menu.rs:Menu.pin_selected"];
    assert!(check_selections(&files, &[]).is_err());
    check_selections(&files, &exceptions)?;
    assert!(check_selections(&[], &exceptions).is_err());
    Ok(())
}

fn is_test_only_path(path: &str) -> bool {
    let components = path.split('/').collect::<Vec<_>>();
    components.contains(&"tests")
        || matches!(
            components.last().copied(),
            Some("tests.rs" | "mock.rs" | "fake_acp_agent.rs")
        )
}

fn is_inline_tests_module(line: &str) -> bool {
    let code = line.split("//").next().unwrap_or_default().trim();
    let Some(index) = code.find("mod tests") else {
        return false;
    };
    let mut prefix = code[..index].trim();
    while let Some(attribute) = prefix.strip_prefix("#[") {
        let Some(end) = attribute.find(']') else {
            return false;
        };
        prefix = attribute[end + 1..].trim();
    }
    let valid_prefix = prefix.is_empty()
        || prefix == "pub"
        || (prefix.starts_with("pub(") && prefix.ends_with(')'));
    if !valid_prefix {
        return false;
    }
    code[index + "mod tests".len()..]
        .trim_start()
        .starts_with('{')
}

fn production_line_count(source: &str) -> usize {
    let lines = source.lines().collect::<Vec<_>>();
    let Some(module) = lines.iter().position(|line| is_inline_tests_module(line)) else {
        return lines.len();
    };
    let mut start = module;
    while start > 0 && lines[start - 1].trim_start().starts_with("#[") {
        start -= 1;
    }
    start
}

fn check_file_sizes(
    files: &[(&str, &str)],
    baseline: &BTreeMap<String, usize>,
) -> anyhow::Result<Vec<String>> {
    let mut remaining = baseline
        .iter()
        .map(|(path, allowed)| (normalize_source_path(path), *allowed))
        .collect::<BTreeMap<_, _>>();
    let mut violations = Vec::new();
    for &(path, source) in files {
        let path = normalize_source_path(path);
        if is_test_only_path(&path) {
            continue;
        }
        let crate_name = path.split('/').next().unwrap_or_default();
        let ceiling = SIZE_CEILINGS
            .iter()
            .find_map(|&(name, ceiling)| (name == crate_name).then_some(ceiling))
            .with_context(|| format!("{path}: unknown crate `{crate_name}`"))?;
        let count = production_line_count(source);
        if let Some(allowed) = remaining.remove(&path) {
            if count <= ceiling {
                violations.push(format!(
                    "{path}: stale size baseline entry; production lines {count} <= ceiling {ceiling}; remove it from tidy_size_baseline.toml"
                ));
            } else if count > allowed {
                violations.push(format!(
                    "{path}: {count} production lines exceeds baseline limit {allowed} (ceiling {ceiling}); {SIZE_SPLIT_GUIDANCE}"
                ));
            }
            continue;
        }
        if count > ceiling {
            violations.push(format!(
                "{path}: {count} production lines exceeds ceiling {ceiling}; {SIZE_SPLIT_GUIDANCE}"
            ));
        }
    }
    for (path, allowed) in remaining {
        violations.push(format!(
            "{path}: stale size baseline entry; baseline limit {allowed}, file not found; remove it from tidy_size_baseline.toml"
        ));
    }
    Ok(violations)
}

#[test]
fn workspace_respects_size_and_complexity_limits() -> anyhow::Result<()> {
    let crates_dir = workspace_root().join("crates");
    let mut paths = Vec::new();
    collect_rs_files(&crates_dir, &mut paths)?;
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        let relative = path
            .strip_prefix(&crates_dir)
            .context("source under crates/")?
            .to_string_lossy()
            .replace('\\', "/");
        let source =
            fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        files.push((relative, source));
    }
    let borrowed = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect::<Vec<_>>();
    let baseline_path = workspace_root().join("crates/zaino-daemon/tests/tidy_size_baseline.toml");
    let baseline_contents = fs::read_to_string(&baseline_path)
        .with_context(|| format!("read {}", baseline_path.display()))?;
    let baseline: BTreeMap<String, usize> = toml::from_str(&baseline_contents)
        .with_context(|| format!("parse {}", baseline_path.display()))?;
    let lint_errors = check_expectations(&borrowed, LINE_CAPS)?;
    assert!(lint_errors.is_empty(), "{}", lint_errors.join("\n"));
    let violations = check_file_sizes(&borrowed, &baseline)?;
    assert!(
        violations.is_empty(),
        "production file size violations:\n{}",
        violations.join("\n")
    );
    Ok(())
}

fn sized_source(lines: usize) -> String {
    "fn item() {}\n".repeat(lines)
}

fn size_baseline(entries: &[(&str, usize)]) -> BTreeMap<String, usize> {
    entries
        .iter()
        .map(|&(path, count)| (path.to_owned(), count))
        .collect()
}

#[test]
fn production_line_count_stops_before_inline_tests_module() {
    let attributed = "fn one() {}\nfn two() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn fixture() {}\n}\n";
    assert_eq!(production_line_count(attributed), 3);

    let bare = "fn one() {}\nmod tests {\n}\n";
    assert_eq!(production_line_count(bare), 1);

    let same_line_attribute = "fn one() {}\n#[cfg(test)] mod tests {\n}\n";
    assert_eq!(production_line_count(same_line_attribute), 1);

    let declaration = "fn one() {}\nmod tests;\nfn two() {}\n";
    assert_eq!(production_line_count(declaration), 3);

    let commented = "fn one() {}\n// mod tests {\nfn two() {}\n";
    assert_eq!(production_line_count(commented), 3);
}

#[test]
fn size_guard_skips_test_only_files() {
    let oversized = sized_source(801);
    let files = [
        ("zaino-daemon/tests/integration/big.rs", oversized.as_str()),
        ("zaino-daemon/src/thing/tests.rs", oversized.as_str()),
        ("zaino/src/daemon_client/mock.rs", oversized.as_str()),
        ("zaino-daemon/src/bin/fake_acp_agent.rs", oversized.as_str()),
    ];
    let violations = check_file_sizes(&files, &BTreeMap::new()).expect("known crates");
    assert!(
        violations.is_empty(),
        "test-only files counted: {violations:?}"
    );
}

#[test]
fn size_guard_rejects_new_file_over_ceiling_with_split_guidance() -> anyhow::Result<()> {
    let at_ceiling = sized_source(800);
    let over = sized_source(801);
    let files = [
        ("zaino-daemon/src/fits.rs", at_ceiling.as_str()),
        ("zaino-daemon/src/over.rs", over.as_str()),
    ];
    let violations = check_file_sizes(&files, &BTreeMap::new())?;
    assert_eq!(violations.len(), 1, "{violations:?}");
    let message = &violations[0];
    for expected in [
        "zaino-daemon/src/over.rs",
        "801",
        "800",
        "cohesive submodule",
        "pub(crate)",
        "*_helpers.rs",
        "*_part2.rs",
        "foo/bar.rs",
    ] {
        assert!(
            message.contains(expected),
            "missing {expected:?}: {message}"
        );
    }

    let protocol_ok = sized_source(1000);
    let protocol_over = sized_source(1001);
    let protocol = [
        ("zaino-protocol/src/fits.rs", protocol_ok.as_str()),
        ("zaino-protocol/src/over.rs", protocol_over.as_str()),
    ];
    let protocol_violations = check_file_sizes(&protocol, &BTreeMap::new())?;
    assert_eq!(protocol_violations.len(), 1, "{protocol_violations:?}");
    assert!(protocol_violations[0].contains("zaino-protocol/src/over.rs"));
    Ok(())
}

#[test]
fn size_guard_rejects_unknown_crate() {
    let result = check_file_sizes(&[("mystery/src/lib.rs", "fn a() {}\n")], &BTreeMap::new());
    let error = result.expect_err("unknown crate must fail");
    let message = format!("{error:#}");
    assert!(message.contains("mystery"), "{message}");
    assert!(message.contains("unknown crate"), "{message}");
}

#[test]
fn size_guard_ratchets_baseline_down() -> anyhow::Result<()> {
    let baseline = size_baseline(&[("zaino-daemon/src/legacy.rs", 900)]);
    let at_baseline = sized_source(900);
    let passed = check_file_sizes(
        &[("zaino-daemon\\src\\legacy.rs", at_baseline.as_str())],
        &baseline,
    )?;
    assert!(
        passed.is_empty(),
        "normalized baseline match failed: {passed:?}"
    );

    let grown = sized_source(901);
    let grown_violations =
        check_file_sizes(&[("zaino-daemon/src/legacy.rs", grown.as_str())], &baseline)?;
    assert_eq!(grown_violations.len(), 1, "{grown_violations:?}");
    let message = &grown_violations[0];
    for expected in [
        "zaino-daemon/src/legacy.rs",
        "901",
        "900",
        "cohesive submodule",
        "pub(crate)",
        "*_helpers.rs",
        "*_part2.rs",
        "foo/bar.rs",
    ] {
        assert!(
            message.contains(expected),
            "missing {expected:?}: {message}"
        );
    }

    let shrunk = sized_source(850);
    let shrunk_violations = check_file_sizes(
        &[("zaino-daemon/src/legacy.rs", shrunk.as_str())],
        &baseline,
    )?;
    assert!(
        shrunk_violations.is_empty(),
        "shrinking above ceiling must pass: {shrunk_violations:?}"
    );
    Ok(())
}

#[test]
fn size_guard_rejects_stale_baseline_entries() -> anyhow::Result<()> {
    let baseline = size_baseline(&[
        ("zaino-daemon/src/at_ceiling.rs", 900),
        ("zaino-daemon/src/below_ceiling.rs", 900),
        ("zaino-daemon/src/gone.rs", 900),
    ]);
    let at_ceiling = sized_source(800);
    let below_ceiling = sized_source(650);
    let violations = check_file_sizes(
        &[
            ("zaino-daemon/src/at_ceiling.rs", at_ceiling.as_str()),
            ("zaino-daemon/src/below_ceiling.rs", below_ceiling.as_str()),
        ],
        &baseline,
    )?;
    assert_eq!(violations.len(), 3, "{violations:?}");
    for path in [
        "zaino-daemon/src/at_ceiling.rs",
        "zaino-daemon/src/below_ceiling.rs",
        "zaino-daemon/src/gone.rs",
    ] {
        assert!(
            violations
                .iter()
                .any(|violation| violation.contains(path) && violation.contains("stale")),
            "missing stale entry for {path}: {violations:?}"
        );
    }
    assert!(
        violations
            .iter()
            .any(|violation| violation.contains("800") && violation.contains("stale")),
        "stale at-ceiling entry must name its count: {violations:?}"
    );
    Ok(())
}

#[test]
fn usage_app_server_uses_windows_job() {
    let source = include_str!("../src/usage/app_server.rs");
    let spawn = source
        .split("fn spawn_app_server(")
        .nth(1)
        .unwrap_or_default()
        .split("async fn write_json_line")
        .next()
        .unwrap_or_default();
    assert!(spawn.contains("windows_job::create_kill_on_close("));
    assert!(spawn.contains("windows_job::spawn("));
    assert!(spawn.contains("assign_process("));
}

fn dependency_package<'a>(workspace: &'a Value, key: &'a str, declaration: &'a Value) -> &'a str {
    let declaration = if declaration.get("workspace") == Some(&Value::Boolean(true)) {
        &workspace["dependencies"][key]
    } else {
        declaration
    };
    declaration
        .get("package")
        .and_then(Value::as_str)
        .unwrap_or(key)
}

#[test]
fn expectations_are_local_and_do_not_stack() -> anyhow::Result<()> {
    for wrapper in [
        "@ fn f() {}",
        "impl T { @ fn f() {} }",
        "trait T { @ fn f() {} }",
        "mod m { mod n { @ fn f() {} } }",
    ] {
        for attrs in [
            "#[expect(clippy::too_many_lines, OTHER)]",
            "#[expect(clippy::too_many_lines)] #[expect(OTHER)]",
            "#[cfg_attr(test, expect(clippy::too_many_lines), cfg_attr(unix, expect(OTHER)))]",
        ] {
            for other in [
                "clippy::cognitive_complexity",
                "clippy::excessive_nesting",
                "unused",
            ] {
                let src = wrapper.replace('@', attrs).replace("OTHER", other);
                let errors = check_expectations(&[("a/src/lib.rs", &src)], &[("a", 1)])?;
                assert_eq!(errors.is_empty(), other == "unused", "{src}: {errors:?}");
            }
        }
    }
    Ok(())
}

#[test]
fn expectations_cannot_cover_whole_scopes() -> anyhow::Result<()> {
    for wrapper in [
        "#![expect(L)] fn f() {}",
        "mod m { #![expect(L)] fn f() {} }",
        "#[expect(L)] mod m {}",
        "#[cfg_attr(test, expect(L))] impl T {}",
        "#[expect(L)] trait T {}",
    ] {
        for lint in [
            "clippy::too_many_lines",
            "clippy::cognitive_complexity",
            "clippy::excessive_nesting",
            "unused",
        ] {
            let src = wrapper.replace('L', lint);
            let errors = check_expectations(
                &[("a/src/lib.rs", &src)],
                &[("a", usize::from(lint == "clippy::too_many_lines"))],
            )?;
            assert_eq!(errors.is_empty(), lint == "unused", "{src}: {errors:?}");
        }
    }
    Ok(())
}

#[test]
fn expectation_caps_are_exact_and_include_tests() -> anyhow::Result<()> {
    let files = [
        (
            "a/tests/example.rs",
            "#[cfg_attr(test, expect(clippy::too_many_lines))] fn f() {}",
        ),
        (
            "b/src/lib.rs",
            "#[expect(clippy::excessive_nesting)] fn f() {}",
        ),
    ];
    let accepted = check_expectations(&files, &[("a", 1), ("b", 0)])?;
    assert!(accepted.is_empty(), "{accepted:?}");
    let errors = check_expectations(&files, &[("a", 0), ("b", 1)])?;
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().any(|e| e.contains("RenderOnce")));
    assert!(errors.iter().any(|e| e.contains("stale")));
    assert!(check_expectations(&files, &[("a", 1)]).is_err());
    Ok(())
}

const LINE_CAPS: &[(&str, usize)] = &[
    ("zaino", 5),
    ("zaino-daemon", 11),
    ("zaino-config", 0),
    ("zaino-harness", 1),
    ("zaino-protocol", 0),
    ("zaino-relay", 0),
];
const SPLIT_ADVICE: &str = "extract a focused function or a GPUI RenderOnce component";

#[derive(Default)]
struct Expectations {
    lines: usize,
    branch: bool,
}

impl Expectations {
    fn record(&mut self, meta: &syn::Meta) -> syn::Result<()> {
        let syn::Meta::List(attribute) = meta else {
            return Ok(());
        };
        let conditional = attribute.path.is_ident("cfg_attr");
        if !conditional && !attribute.path.is_ident("expect") {
            return Ok(());
        }
        let args =
            attribute.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)?;
        for arg in args.iter().skip(usize::from(conditional)) {
            if conditional {
                self.record(arg)?;
                continue;
            }
            match path_segments(arg.path()).as_slice() {
                [tool, lint] if tool == "clippy" && lint == "too_many_lines" => self.lines += 1,
                [tool, lint]
                    if tool == "clippy"
                        && matches!(
                            lint.as_str(),
                            "cognitive_complexity" | "excessive_nesting"
                        ) =>
                {
                    self.branch = true;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

struct ExpectationCheck<'a> {
    path: &'a str,
    violations: &'a mut Vec<String>,
    total: Expectations,
}

impl ExpectationCheck<'_> {
    fn check(&mut self, attrs: &[syn::Attribute], item: &str) {
        let mut found = Expectations::default();
        for attr in attrs {
            if found.record(&attr.meta).is_err() {
                return;
            }
        }
        if found.lines == 0 && !found.branch {
            return;
        }
        if matches!(item, "file" | "module" | "impl" | "trait") {
            self.violations.push(format!(
                "{}: {item} cannot suppress length, complexity or nesting for its functions",
                self.path
            ));
        } else if found.lines > 0 && found.branch {
            self.violations.push(format!(
                "{}: {item} stacks too_many_lines with complexity or nesting. {SPLIT_ADVICE}",
                self.path
            ));
        }
    }
}

impl<'ast> Visit<'ast> for ExpectationCheck<'_> {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if let Err(error) = self.total.record(&attr.meta) {
            self.violations
                .push(format!("{}: invalid lint attribute: {error}", self.path));
        }
    }

    fn visit_file(&mut self, file: &'ast syn::File) {
        self.check(&file.attrs, "file");
        visit::visit_file(self, file);
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        use syn::Item;
        match item {
            Item::Mod(i) => self.check(&i.attrs, "module"),
            Item::Impl(i) => self.check(&i.attrs, "impl"),
            Item::Trait(i) => self.check(&i.attrs, "trait"),
            Item::Fn(i) => self.check(&i.attrs, &format!("fn {}", i.sig.ident)),
            Item::Const(i) => self.check(&i.attrs, "const"),
            Item::Static(i) => self.check(&i.attrs, "static"),
            Item::Enum(i) => self.check(&i.attrs, "enum"),
            Item::Struct(i) => self.check(&i.attrs, "struct"),
            Item::Union(i) => self.check(&i.attrs, "union"),
            Item::Type(i) => self.check(&i.attrs, "type"),
            Item::Macro(i) => self.check(&i.attrs, "macro"),
            Item::Use(i) => self.check(&i.attrs, "use"),
            Item::ExternCrate(i) => self.check(&i.attrs, "extern crate"),
            Item::ForeignMod(i) => self.check(&i.attrs, "extern block"),
            Item::TraitAlias(i) => self.check(&i.attrs, "trait alias"),
            _ => {}
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        self.check(&f.attrs, &format!("fn {}", f.sig.ident));
        visit::visit_impl_item_fn(self, f);
    }

    fn visit_trait_item_fn(&mut self, f: &'ast syn::TraitItemFn) {
        self.check(&f.attrs, &format!("fn {}", f.sig.ident));
        visit::visit_trait_item_fn(self, f);
    }
}

fn check_expectations(
    files: &[(&str, &str)],
    caps: &[(&str, usize)],
) -> anyhow::Result<Vec<String>> {
    let mut counts: BTreeMap<_, _> = caps.iter().map(|&(name, _)| (name, 0usize)).collect();
    let mut violations = Vec::new();
    for &(path, source) in files {
        let path = normalize_source_path(path);
        let name = path.split('/').next().unwrap_or_default();
        let count = counts
            .get_mut(name)
            .with_context(|| format!("{path}: unknown crate, define its too_many_lines cap"))?;
        if !source.contains("too_many_lines")
            && !source.contains("cognitive_complexity")
            && !source.contains("excessive_nesting")
        {
            continue;
        }
        let file = syn::parse_file(source).with_context(|| format!("parse {path}"))?;
        let mut check = ExpectationCheck {
            path: &path,
            violations: &mut violations,
            total: Expectations::default(),
        };
        check.visit_file(&file);
        *count += check.total.lines;
    }
    for &(name, cap) in caps {
        let count = counts[name];
        if count > cap {
            violations.push(format!(
                "{name}: {count} too_many_lines expectations exceed cap {cap}. {SPLIT_ADVICE}"
            ));
        } else if count < cap {
            violations.push(format!(
                "{name}: stale too_many_lines cap {cap}, lower it to {count}"
            ));
        }
    }
    Ok(violations)
}

fn check_complexity_settings(files: &[(&str, &str)]) -> anyhow::Result<()> {
    let parse = |path: &str| -> anyhow::Result<Value> {
        let (_, src) = files
            .iter()
            .find(|(name, _)| *name == path)
            .with_context(|| format!("missing {path}"))?;
        toml::from_str(src).with_context(|| format!("parse {path}"))
    };
    let mut root = parse("clippy.toml")?;
    for (key, value) in [
        ("too-many-lines-threshold", 150),
        ("cognitive-complexity-threshold", 20),
        ("excessive-nesting-threshold", 5),
        ("too-many-arguments-threshold", 7),
        ("max-struct-bools", 3),
    ] {
        anyhow::ensure!(
            root.get(key).and_then(Value::as_integer) == Some(value),
            "clippy.toml requires {key} = {value}"
        );
    }
    root["excessive-nesting-threshold"] = Value::Integer(7);
    anyhow::ensure!(
        parse("crates/zaino/clippy.toml")? == root,
        "Client clippy.toml must match root except for excessive-nesting-threshold = 7"
    );
    let cargo = parse("Cargo.toml")?;
    let lints = cargo
        .get("workspace")
        .and_then(|w| w.get("lints"))
        .and_then(|l| l.get("clippy"))
        .context("missing workspace.lints.clippy")?;
    for lint in [
        "too_many_lines",
        "cognitive_complexity",
        "excessive_nesting",
        "too_many_arguments",
        "struct_excessive_bools",
        "type_complexity",
    ] {
        anyhow::ensure!(
            matches!(
                lints.get(lint).and_then(Value::as_str),
                Some("warn" | "deny" | "forbid")
            ),
            "enable {lint} in workspace.lints.clippy"
        );
    }
    Ok(())
}

#[test]
fn settings_reject_drift_and_disabled_lints() -> anyhow::Result<()> {
    let root = workspace_root();
    let cargo = fs::read_to_string(root.join("Cargo.toml"))?;
    let clippy = fs::read_to_string(root.join("clippy.toml"))?;
    let client = fs::read_to_string(root.join("crates/zaino/clippy.toml"))?;
    let check = |manifest: &str, backend: &str, desktop: &str| {
        check_complexity_settings(&[
            ("Cargo.toml", manifest),
            ("clippy.toml", backend),
            ("crates/zaino/clippy.toml", desktop),
        ])
    };
    check(&cargo, &clippy, &client)?;
    assert!(check(&cargo, &clippy, &clippy).is_err());
    assert!(check(&cargo, &clippy, &format!("extra = true\n{client}")).is_err());
    assert!(
        check(
            &cargo,
            &clippy.replace("150", "151"),
            &client.replace("150", "151")
        )
        .is_err()
    );
    assert!(
        check(
            &cargo.replace("type_complexity", "other_lint"),
            &clippy,
            &client
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn daemon_children_use_token_free_commands() -> anyhow::Result<()> {
    for package in ["zaino-daemon", "zaino-config", "zaino-harness"] {
        let root = workspace_root().join("crates").join(package).join("src");
        let mut files = Vec::new();
        collect_rs_files(&root, &mut files)?;
        for file in files {
            let path = file
                .strip_prefix(&root)?
                .to_string_lossy()
                .replace('\\', "/");
            if is_test_only_path(&path) || (package == "zaino-daemon" && path == "arena.rs") {
                continue;
            }
            let source = fs::read_to_string(&file)?;
            let mut lines = source
                .lines()
                .take(production_line_count(&source))
                .peekable();
            while let Some(line) = lines.next() {
                assert!(
                    !line.contains("Command::new(")
                        || lines.peek().is_some_and(
                            |next| next.trim() == r#".env_remove("ZAINO_RELAY_TOKEN")"#
                        ),
                    "strip Relay token in {package}/{path}"
                );
            }
        }
    }
    Ok(())
}

struct TcpAcceptCalls<'a> {
    path: &'a str,
    allowed: &'a [(&'a str, &'a str)],
    functions: Vec<String>,
    violations: Vec<String>,
}

impl TcpAcceptCalls<'_> {
    fn allowed_site(&self) -> bool {
        let Some(function) = self.functions.last() else {
            return false;
        };
        self.allowed
            .iter()
            .any(|&(path, name)| path == self.path && name == function)
    }
}

impl<'ast> Visit<'ast> for TcpAcceptCalls<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if is_test_item(&item.attrs) {
            return;
        }
        visit::visit_item_mod(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if is_test_item(&item.attrs) {
            return;
        }
        self.functions.push(item.sig.ident.to_string());
        visit::visit_item_fn(self, item);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if is_test_item(&item.attrs) {
            return;
        }
        self.functions.push(item.sig.ident.to_string());
        visit::visit_impl_item_fn(self, item);
        self.functions.pop();
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "accept" && call.args.is_empty() && !self.allowed_site() {
            self.violations.push(".accept()".to_owned());
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn tcp_accept_calls(path: &str, src: &str, allowed: &[(&str, &str)]) -> syn::Result<Vec<String>> {
    if !src.contains("accept") {
        return Ok(Vec::new());
    }
    let file = syn::parse_file(src)?;
    let mut checker = TcpAcceptCalls {
        path,
        allowed,
        functions: Vec::new(),
        violations: Vec::new(),
    };
    checker.visit_file(&file);
    Ok(checker.violations)
}

#[test]
fn tcp_accept_check_rejects_direct_accept_and_allows_retry_helpers() -> anyhow::Result<()> {
    let bypassed = r#"
        async fn serve(listener: TcpListener) {
            #[expect(
                clippy::disallowed_methods,
                reason = "An accept error terminates serve instead of retrying in a busy loop."
            )]
            let _ = listener.accept().await;
        }
    "#;
    assert_eq!(
        tcp_accept_calls("zaino-relay/src/lib.rs", bypassed, &ACCEPT_SITES)?,
        [".accept()"]
    );

    let allowed = r"
        async fn accept_with_retry(listener: &TcpListener) {
            let _ = listener.accept().await;
        }
        fn handshake(daemon: &mut Noise) {
            let _ = daemon.accept(&finish, |_| true);
        }
        #[cfg(test)]
        mod tests {
            async fn fixture(socket: TcpListener) {
                let _ = socket.accept().await;
            }
        }
    ";
    assert_eq!(
        tcp_accept_calls("zaino-relay/src/lib.rs", allowed, &ACCEPT_SITES)?,
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn tcp_accept_is_only_called_by_retry_helpers() -> anyhow::Result<()> {
    let crates_dir = workspace_root().join("crates");
    let mut violations = Vec::new();
    for member in fs::read_dir(&crates_dir).expect("walk crates/") {
        let src = member.expect("read crate entry").path().join("src");
        if !src.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_rs_files(&src, &mut files)?;
        files.sort();
        for file in files {
            let relative = file
                .strip_prefix(&crates_dir)
                .context("source under crates/")?
                .to_string_lossy()
                .replace('\\', "/");
            if is_test_only_path(&relative) {
                continue;
            }
            let contents = fs::read_to_string(&file).expect("read Rust source");
            let found = tcp_accept_calls(&relative, &contents, &ACCEPT_SITES)
                .with_context(|| format!("parse {}", file.display()))?;
            violations.extend(
                found
                    .into_iter()
                    .map(|found| format!("{relative}: {found}")),
            );
        }
    }
    assert!(
        violations.is_empty(),
        "call TcpListener::accept only through an allowlisted accept_with_retry helper:\n{}",
        violations.join("\n")
    );
    Ok(())
}

fn strip_parentheticals(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn backtick_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut parts = text.split('`');
    let _ = parts.next();
    while let Some(token) = parts.next() {
        tokens.push(token.trim().to_owned());
        let _ = parts.next();
    }
    tokens
}

fn parse_architecture_crate_map(doc: &str) -> anyhow::Result<BTreeMap<String, BTreeSet<String>>> {
    let mut lines = doc
        .lines()
        .skip_while(|line| line.trim() != "## Crate Map and Dependency Direction");
    anyhow::ensure!(
        lines.next().is_some(),
        "missing `## Crate Map and Dependency Direction` section in ARCHITECTURE.md"
    );
    let mut table = lines
        .skip_while(|line| !line.trim_start().starts_with('|'))
        .take_while(|line| line.trim_start().starts_with('|'));
    anyhow::ensure!(table.next().is_some(), "missing crate map table header");
    anyhow::ensure!(table.next().is_some(), "missing crate map table separator");

    let mut map = BTreeMap::new();
    for row in table {
        let cells: Vec<&str> = row.trim().trim_matches('|').split('|').collect();
        anyhow::ensure!(cells.len() >= 2, "malformed crate map row: {row}");
        let crate_tokens = backtick_tokens(cells[0]);
        anyhow::ensure!(
            crate_tokens.len() == 1,
            "expected one backtick crate name in row: {row}"
        );
        let crate_name = crate_tokens[0].clone();
        let deps_cell = strip_parentheticals(cells[1]);
        let deps = if deps_cell.trim().eq_ignore_ascii_case("none") {
            BTreeSet::new()
        } else {
            backtick_tokens(&deps_cell).into_iter().collect()
        };
        anyhow::ensure!(
            map.insert(crate_name.clone(), deps).is_none(),
            "duplicate crate row in ARCHITECTURE.md: {crate_name}"
        );
    }
    Ok(map)
}

fn check_architecture_crate_map(doc: &str, expected: &[(&str, &[&str])]) -> anyhow::Result<()> {
    let actual = parse_architecture_crate_map(doc)?;
    let expected_map: BTreeMap<String, BTreeSet<String>> = expected
        .iter()
        .map(|(name, deps)| {
            (
                (*name).to_owned(),
                deps.iter().map(|dep| (*dep).to_owned()).collect(),
            )
        })
        .collect();
    anyhow::ensure!(
        actual == expected_map,
        "ARCHITECTURE.md crate map drifted from DEPENDENCY_DIRECTIONS:\nactual:   {actual:?}\nexpected: {expected_map:?}"
    );
    Ok(())
}

#[test]
fn architecture_crate_map_matches_dependency_directions() -> anyhow::Result<()> {
    let doc = fs::read_to_string(workspace_root().join("ARCHITECTURE.md"))?;
    check_architecture_crate_map(&doc, &DEPENDENCY_DIRECTIONS)
}

#[test]
fn architecture_crate_map_check_rejects_missing_dependency_and_stale_row() -> anyhow::Result<()> {
    let valid = "\
## Crate Map and Dependency Direction

| Crate | Workspace dependencies | Responsibility |
| --- | --- | --- |
| `zaino-protocol` | None | Wire types |
| `zaino-relay` | `zaino-protocol` | Relay |
| `zaino-harness` | `zaino-protocol` (only `HarnessKind`) | Adapters |
| `zaino-daemon` | `zaino-protocol`, `zaino-relay` | Daemon |
";
    let expected: [(&str, &[&str]); 4] = [
        ("zaino-protocol", &[]),
        ("zaino-relay", &["zaino-protocol"]),
        ("zaino-harness", &["zaino-protocol"]),
        ("zaino-daemon", &["zaino-protocol", "zaino-relay"]),
    ];
    check_architecture_crate_map(valid, &expected)?;

    // Planted mistake from #490 before 7eae7536: zaino-daemon omits zaino-relay.
    let missing_dep = valid.replace("`zaino-protocol`, `zaino-relay`", "`zaino-protocol`");
    assert!(check_architecture_crate_map(&missing_dep, &expected).is_err());

    // Planted stale crate row not in DEPENDENCY_DIRECTIONS.
    let extra_row = format!("{valid}| `zaino-old` | None | Removed crate |\n");
    assert!(check_architecture_crate_map(&extra_row, &expected).is_err());
    Ok(())
}

#[derive(Default)]
struct AnyhowReferences {
    violations: Vec<String>,
}

impl AnyhowReferences {
    fn check_use_tree(&mut self, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(path) if path.ident == "anyhow" => {
                self.violations.push("use anyhow::...".to_owned());
            }
            syn::UseTree::Name(name) if name.ident == "anyhow" => {
                self.violations.push("use anyhow".to_owned());
            }
            syn::UseTree::Rename(rename) if rename.ident == "anyhow" => {
                self.violations.push("use anyhow as ...".to_owned());
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.check_use_tree(item);
                }
            }
            _ => {}
        }
    }
}

impl<'ast> Visit<'ast> for AnyhowReferences {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if is_test_item(&item.attrs) {
            return;
        }
        visit::visit_item_mod(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if is_test_item(&item.attrs) {
            return;
        }
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if is_test_item(&item.attrs) {
            return;
        }
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if is_test_item(&item.attrs) {
            return;
        }
        self.check_use_tree(&item.tree);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path
            .segments
            .first()
            .is_some_and(|segment| segment.ident == "anyhow")
        {
            self.violations.push(path_segments(path).join("::"));
        }
        visit::visit_path(self, path);
    }
}

fn library_anyhow_references(src: &str) -> syn::Result<Vec<String>> {
    if !src.contains("anyhow") {
        return Ok(Vec::new());
    }
    let file = syn::parse_file(src)?;
    let mut checker = AnyhowReferences::default();
    checker.visit_file(&file);
    Ok(checker.violations)
}

#[test]
fn library_anyhow_check_rejects_imports_types_and_macros_and_allows_tests() -> anyhow::Result<()> {
    let forbidden = r#"
        use anyhow::Result;
        pub fn serve() -> anyhow::Result<()> {
            anyhow::bail!("boom")
        }
    "#;
    assert_eq!(
        library_anyhow_references(forbidden)?,
        ["use anyhow::...", "anyhow::Result", "anyhow::bail"]
    );

    let allowed = r#"
        pub fn serve() -> Result<(), Error> {
            Ok(())
        }
        #[cfg(test)]
        mod tests {
            use anyhow::Result;
            #[test]
            fn fixture() -> Result<()> {
                let _ = anyhow::anyhow!("ok in tests");
                Ok(())
            }
        }
    "#;
    assert_eq!(library_anyhow_references(allowed)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn library_modules_do_not_use_anyhow() -> anyhow::Result<()> {
    let crates_dir = workspace_root().join("crates");
    let mut violations = Vec::new();
    for package in [
        "zaino-protocol",
        "zaino-config",
        "zaino-harness",
        "zaino-relay",
    ] {
        let src = crates_dir.join(package).join("src");
        if !src.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_rs_files(&src, &mut files)?;
        files.sort();
        for file in files {
            let relative = file
                .strip_prefix(&src)
                .context("source under crate src/")?
                .to_string_lossy()
                .replace('\\', "/");
            if relative == "main.rs" || is_test_only_path(&relative) {
                continue;
            }
            let contents = fs::read_to_string(&file).expect("read Rust source");
            let found = library_anyhow_references(&contents)
                .with_context(|| format!("parse {}", file.display()))?;
            violations.extend(
                found
                    .into_iter()
                    .map(|found| format!("{package}/src/{relative}: {found}")),
            );
        }
    }
    assert!(
        violations.is_empty(),
        "use thiserror instead of anyhow in library modules:\n{}",
        violations.join("\n")
    );
    Ok(())
}
