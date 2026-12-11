//! Per-Harness Project discovery, `@path` import resolution, `Leak` detection, and Unmanaged native items.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use zaino_config::{ManifestEntry, StateManifest, estimate_tokens, parse_markdown_document};
use zaino_harness::Harness;

use crate::paths::paths_lexically_equal;

use super::mcp_probe::{McpProber, McpSchemaCache, probe_target_from_json};
use super::{ConfigCategory, EffectiveConfigRow, ItemSource, LoadTiming, TokenEstimate};

const MAX_IMPORT_DEPTH: usize = 5;
const MAX_IMPORT_BYTES: u64 = 1024 * 1024;

pub(crate) struct ProjectDiscovery {
    pub(crate) rows: Vec<EffectiveConfigRow>,
    pub(crate) project_skills: BTreeSet<String>,
    pub(crate) project_mcp: BTreeSet<String>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "project discovery threads shared probe state and policy flags"
)]
pub(crate) fn discover_project_items(
    dir: &Path,
    home_dir: &Path,
    claude_root: &Path,
    harness: Harness,
    manifest: Option<&StateManifest>,
    cache: &mut McpSchemaCache,
    prober: &dyn McpProber,
    cache_dirty: &mut bool,
    probe_project_mcp: bool,
) -> ProjectDiscovery {
    let mut discovery = ProjectDiscovery {
        rows: Vec::new(),
        project_skills: BTreeSet::new(),
        project_mcp: BTreeSet::new(),
    };

    let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let canon_home = std::fs::canonicalize(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());

    match harness {
        Harness::Claude => {
            let ancestors = collect_ancestors_to_root(&canon_dir);
            let mut visited_imports = BTreeSet::new();
            for ancestor in ancestors {
                if ancestor == canon_home {
                    discover_claude_home_leak(
                        &ancestor,
                        claude_root,
                        manifest,
                        &mut discovery.rows,
                    );
                    discover_claude_root_files(
                        &ancestor,
                        &mut visited_imports,
                        &mut discovery.rows,
                    );
                    discover_mcp_json(
                        &ancestor.join(".mcp.json"),
                        cache,
                        prober,
                        cache_dirty,
                        &mut discovery,
                        probe_project_mcp,
                    );
                } else {
                    discover_claude_dir(
                        &ancestor,
                        &mut visited_imports,
                        cache,
                        prober,
                        cache_dirty,
                        &mut discovery,
                        probe_project_mcp,
                    );
                }
            }
        }
        Harness::Agy => {
            let ancestors = collect_ancestors_to_git_root(&canon_dir);
            for (idx, ancestor) in ancestors.iter().enumerate() {
                let is_target_dir = idx == 0;
                discover_agy_dir(ancestor, is_target_dir, &mut discovery);
            }
        }
    }

    discovery
}

fn collect_ancestors_to_root(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(dir);
    while let Some(path) = cur {
        out.push(path.to_path_buf());
        cur = path.parent();
    }
    out
}

fn collect_ancestors_to_git_root(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(dir);
    while let Some(path) = cur {
        out.push(path.to_path_buf());
        if path.join(".git").exists() {
            return out;
        }
        cur = path.parent();
    }
    vec![dir.to_path_buf()]
}

fn discover_claude_home_leak(
    home_dir: &Path,
    claude_root: &Path,
    manifest: Option<&StateManifest>,
    rows: &mut Vec<EffectiveConfigRow>,
) {
    let dot_claude = home_dir.join(".claude");
    if !dot_claude.is_dir() {
        return;
    }
    let canon_dot_claude =
        std::fs::canonicalize(&dot_claude).unwrap_or_else(|_| dot_claude.clone());
    let canon_claude_root =
        std::fs::canonicalize(claude_root).unwrap_or_else(|_| claude_root.to_path_buf());
    let is_managed = |path: &Path| {
        managed_entry(manifest, path).is_some()
            || (canon_dot_claude != canon_claude_root
                && path
                    .strip_prefix(&dot_claude)
                    .is_ok_and(|rel| managed_entry(manifest, &claude_root.join(rel)).is_some()))
    };
    let leak_source = || ItemSource::Leak {
        reason: "Claude Code loads `~/.claude/` as a parent directory when running under `$HOME`."
            .to_owned(),
        hint: "Move workspaces outside `$HOME` or manage global config with Zaino.".to_owned(),
    };

    for file_name in ["CLAUDE.md", "settings.json", "settings.local.json"] {
        let path = dot_claude.join(file_name);
        if is_managed(&path) {
            continue;
        }
        if let Some(content) = read_optional_string(&path) {
            let category = if file_name == "CLAUDE.md" {
                ConfigCategory::Rules
            } else {
                ConfigCategory::Policy
            };
            rows.push(EffectiveConfigRow {
                name: format!("~/.claude/{file_name}"),
                path: path.display().to_string(),
                category,
                timing: LoadTiming::AtStart,
                source: leak_source(),
                tokens: TokenEstimate::Exact(estimate_tokens(&content)),
            });
        }
    }

    for rule_path in list_files_with_ext(&dot_claude.join("rules"), "md") {
        if is_managed(&rule_path) {
            continue;
        }
        if let Some(content) = read_optional_string(&rule_path) {
            let name = file_name_string(&rule_path);
            rows.push(EffectiveConfigRow {
                name: format!("~/.claude/rules/{name}"),
                path: rule_path.display().to_string(),
                category: ConfigCategory::Rules,
                timing: LoadTiming::AtStart,
                source: leak_source(),
                tokens: TokenEstimate::Exact(estimate_tokens(&content)),
            });
        }
    }

    for (skill_name, skill_md) in list_skill_mds(&dot_claude.join("skills")) {
        if is_managed(&skill_md) {
            continue;
        }
        if let Some(content) = read_optional_string(&skill_md) {
            push_skill_rows(
                &skill_name,
                &skill_md,
                &content,
                leak_source(),
                Some("~/.claude/skills/"),
                rows,
            );
        }
    }
}

fn discover_claude_root_files(
    dir: &Path,
    visited_imports: &mut BTreeSet<PathBuf>,
    rows: &mut Vec<EffectiveConfigRow>,
) {
    for rel in ["CLAUDE.md", "CLAUDE.local.md"] {
        let path = dir.join(rel);
        if let Some(content) = read_optional_string(&path) {
            rows.push(EffectiveConfigRow {
                name: rel.to_owned(),
                path: path.display().to_string(),
                category: ConfigCategory::Rules,
                timing: LoadTiming::AtStart,
                source: ItemSource::Project,
                tokens: TokenEstimate::Exact(estimate_tokens(&content)),
            });
            resolve_at_imports(&path, &content, visited_imports, rows, 0);
        }
    }
}

fn discover_claude_dir(
    dir: &Path,
    visited_imports: &mut BTreeSet<PathBuf>,
    cache: &mut McpSchemaCache,
    prober: &dyn McpProber,
    cache_dirty: &mut bool,
    discovery: &mut ProjectDiscovery,
    probe_project_mcp: bool,
) {
    discover_claude_root_files(dir, visited_imports, &mut discovery.rows);

    let dot_claude = dir.join(".claude");
    let nested_claude_md = dot_claude.join("CLAUDE.md");
    if let Some(content) = read_optional_string(&nested_claude_md) {
        discovery.rows.push(EffectiveConfigRow {
            name: ".claude/CLAUDE.md".to_owned(),
            path: nested_claude_md.display().to_string(),
            category: ConfigCategory::Rules,
            timing: LoadTiming::AtStart,
            source: ItemSource::Project,
            tokens: TokenEstimate::Exact(estimate_tokens(&content)),
        });
        resolve_at_imports(
            &nested_claude_md,
            &content,
            visited_imports,
            &mut discovery.rows,
            0,
        );
    }

    for rule_path in list_files_with_ext(&dot_claude.join("rules"), "md") {
        if let Some(content) = read_optional_string(&rule_path) {
            let name = file_name_string(&rule_path);
            let (timing, tokens) = classify_claude_rule(&content);
            discovery.rows.push(EffectiveConfigRow {
                name,
                path: rule_path.display().to_string(),
                category: ConfigCategory::Rules,
                timing,
                source: ItemSource::Project,
                tokens: TokenEstimate::Exact(tokens),
            });
        }
    }

    for (dir_name, skill_md) in list_skill_mds(&dot_claude.join("skills")) {
        if let Some(content) = read_optional_string(&skill_md) {
            push_project_skill(&dir_name, &skill_md, &content, discovery);
        }
    }

    discover_mcp_json(
        &dir.join(".mcp.json"),
        cache,
        prober,
        cache_dirty,
        discovery,
        probe_project_mcp,
    );

    for settings_name in ["settings.json", "settings.local.json"] {
        let path = dot_claude.join(settings_name);
        if let Some(content) = read_optional_string(&path)
            && let Some(tokens) = extract_claude_settings_policy_tokens(&content)
        {
            discovery.rows.push(EffectiveConfigRow {
                name: format!(".claude/{settings_name}"),
                path: path.display().to_string(),
                category: ConfigCategory::Policy,
                timing: LoadTiming::AtStart,
                source: ItemSource::Project,
                tokens: TokenEstimate::Exact(tokens),
            });
        }
    }
}

fn discover_agy_dir(dir: &Path, is_target_dir: bool, discovery: &mut ProjectDiscovery) {
    for file_name in ["AGENTS.md", "GEMINI.md"] {
        let path = dir.join(file_name);
        if let Some(content) = read_optional_string(&path) {
            discovery.rows.push(EffectiveConfigRow {
                name: file_name.to_owned(),
                path: path.display().to_string(),
                category: ConfigCategory::Rules,
                timing: LoadTiming::AtStart,
                source: ItemSource::Project,
                tokens: TokenEstimate::Exact(estimate_tokens(&content)),
            });
        }
    }

    if is_target_dir {
        let claude_md = dir.join("CLAUDE.md");
        if let Some(content) = read_optional_string(&claude_md) {
            discovery.rows.push(EffectiveConfigRow {
                name: "CLAUDE.md".to_owned(),
                path: claude_md.display().to_string(),
                category: ConfigCategory::Rules,
                timing: LoadTiming::AtStart,
                source: ItemSource::Project,
                tokens: TokenEstimate::Exact(estimate_tokens(&content)),
            });
        }
    }

    for (dir_name, skill_md) in list_skill_mds(&dir.join(".agents").join("skills")) {
        if let Some(content) = read_optional_string(&skill_md) {
            push_project_skill(&dir_name, &skill_md, &content, discovery);
        }
    }

    for rule_path in list_files_with_ext(&dir.join(".gemini").join("rules"), "md") {
        if let Some(content) = read_optional_string(&rule_path) {
            let name = file_name_string(&rule_path);
            let (timing, tokens) = classify_agy_rule(&content);
            discovery.rows.push(EffectiveConfigRow {
                name,
                path: rule_path.display().to_string(),
                category: ConfigCategory::Rules,
                timing,
                source: ItemSource::Project,
                tokens: TokenEstimate::Exact(tokens),
            });
        }
    }
}

fn resolve_at_imports(
    source_path: &Path,
    content: &str,
    visited: &mut BTreeSet<PathBuf>,
    rows: &mut Vec<EffectiveConfigRow>,
    depth: usize,
) {
    if depth >= MAX_IMPORT_DEPTH {
        return;
    }
    let Some(base_dir) = source_path.parent() else {
        return;
    };
    let mut in_fence = false;
    for raw_line in content.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        for token in extract_at_tokens(raw_line) {
            let candidate = base_dir.join(token);
            let Ok(canon) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            if !canon.is_file() || !visited.insert(canon.clone()) {
                continue;
            }
            let size = std::fs::metadata(&canon).map_or(0, |meta| meta.len());
            if size > MAX_IMPORT_BYTES {
                rows.push(EffectiveConfigRow {
                    name: format!("@{token}"),
                    path: canon.display().to_string(),
                    category: ConfigCategory::Rules,
                    timing: LoadTiming::AtStart,
                    source: ItemSource::Project,
                    tokens: TokenEstimate::Unknown {
                        hint: format!("import exceeds {MAX_IMPORT_BYTES} byte limit (not read)"),
                    },
                });
                continue;
            }
            if let Some(imported) = read_optional_string(&canon) {
                rows.push(EffectiveConfigRow {
                    name: format!("@{token}"),
                    path: canon.display().to_string(),
                    category: ConfigCategory::Rules,
                    timing: LoadTiming::AtStart,
                    source: ItemSource::Project,
                    tokens: TokenEstimate::Exact(estimate_tokens(&imported)),
                });
                resolve_at_imports(&canon, &imported, visited, rows, depth + 1);
            }
        }
    }
}

fn extract_at_tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let rest = &line[i + 1..];
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | ',' | ';'))
                .unwrap_or(rest.len());
            if end > 0 {
                out.push(&rest[..end]);
            }
            i += 1 + end;
        } else {
            i += 1;
        }
    }
    out
}

fn discover_mcp_json(
    path: &Path,
    cache: &mut McpSchemaCache,
    prober: &dyn McpProber,
    cache_dirty: &mut bool,
    discovery: &mut ProjectDiscovery,
    probe_project_mcp: bool,
) {
    let Some(content) = read_optional_string(path) else {
        return;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&content) else {
        return;
    };
    let Some(Value::Object(servers)) = root.get("mcpServers") else {
        return;
    };
    for (server_name, server_val) in servers {
        discovery.project_mcp.insert(server_name.clone());
        let tokens = match probe_target_from_json(server_val) {
            Some(target) if probe_project_mcp => {
                let cache_key = format!("project:{}:{server_name}", path.display());
                match cache.lookup_or_probe(&cache_key, server_name, &target, prober, cache_dirty) {
                    Ok(count) => TokenEstimate::Exact(count),
                    Err(hint) => TokenEstimate::Unknown { hint },
                }
            }
            Some(_) => TokenEstimate::Unknown {
                hint: "Project MCP server not probed (untrusted); run with --probe-project-mcp"
                    .to_owned(),
            },
            None => TokenEstimate::Unknown {
                hint: "invalid or incomplete MCP server config".to_owned(),
            },
        };
        discovery.rows.push(EffectiveConfigRow {
            name: server_name.clone(),
            path: path.display().to_string(),
            category: ConfigCategory::Mcp,
            timing: LoadTiming::AtStart,
            source: ItemSource::Project,
            tokens,
        });
    }
}

fn push_project_skill(
    dir_name: &str,
    skill_md: &Path,
    content: &str,
    discovery: &mut ProjectDiscovery,
) {
    let skill_name = push_skill_rows(
        dir_name,
        skill_md,
        content,
        ItemSource::Project,
        None,
        &mut discovery.rows,
    );
    discovery.project_skills.insert(skill_name);
}

fn push_skill_rows(
    dir_name: &str,
    skill_md: &Path,
    content: &str,
    source: ItemSource,
    name_prefix: Option<&str>,
    rows: &mut Vec<EffectiveConfigRow>,
) -> String {
    let (skill_name, at_start_tokens, body_tokens) = parse_skill_tokens(dir_name, content);
    let display_name = match name_prefix {
        Some(prefix) => format!("{prefix}{skill_name}"),
        None => skill_name.clone(),
    };
    rows.push(EffectiveConfigRow {
        name: display_name.clone(),
        path: skill_md.display().to_string(),
        category: ConfigCategory::Skills,
        timing: LoadTiming::AtStart,
        source: source.clone(),
        tokens: TokenEstimate::Exact(at_start_tokens),
    });
    rows.push(EffectiveConfigRow {
        name: display_name,
        path: skill_md.display().to_string(),
        category: ConfigCategory::Skills,
        timing: LoadTiming::OnDemand,
        source,
        tokens: TokenEstimate::Exact(body_tokens),
    });
    skill_name
}

pub(crate) fn discover_unmanaged_items(
    home_dir: &Path,
    claude: &zaino_harness::ClaudePaths,
    harness: Harness,
    manifest: Option<&StateManifest>,
    cache: &mut McpSchemaCache,
    prober: &dyn McpProber,
    cache_dirty: &mut bool,
) -> Vec<EffectiveConfigRow> {
    let mut rows = Vec::new();
    let is_managed = |path: &Path| managed_entry(manifest, path).is_some();

    match harness {
        Harness::Claude => {
            let root = claude.root_dir.as_path();
            let claude_md = root.join("CLAUDE.md");
            if !is_managed(&claude_md)
                && let Some(content) = read_optional_string(&claude_md)
            {
                rows.push(EffectiveConfigRow {
                    name: "CLAUDE.md".to_owned(),
                    path: claude_md.display().to_string(),
                    category: ConfigCategory::Rules,
                    timing: LoadTiming::AtStart,
                    source: ItemSource::Unmanaged,
                    tokens: TokenEstimate::Exact(estimate_tokens(&content)),
                });
            }

            for rule_path in list_files_with_ext(&root.join("rules"), "md") {
                if is_managed(&rule_path) {
                    continue;
                }
                if let Some(content) = read_optional_string(&rule_path) {
                    let (timing, tokens) = classify_claude_rule(&content);
                    rows.push(EffectiveConfigRow {
                        name: file_name_string(&rule_path),
                        path: rule_path.display().to_string(),
                        category: ConfigCategory::Rules,
                        timing,
                        source: ItemSource::Unmanaged,
                        tokens: TokenEstimate::Exact(tokens),
                    });
                }
            }

            for (dir_name, skill_md) in list_skill_mds(&root.join("skills")) {
                if is_managed(&skill_md) {
                    continue;
                }
                if let Some(content) = read_optional_string(&skill_md) {
                    let (skill_name, at_start, body) = parse_skill_tokens(&dir_name, &content);
                    rows.push(EffectiveConfigRow {
                        name: skill_name.clone(),
                        path: skill_md.display().to_string(),
                        category: ConfigCategory::Skills,
                        timing: LoadTiming::AtStart,
                        source: ItemSource::Unmanaged,
                        tokens: TokenEstimate::Exact(at_start),
                    });
                    rows.push(EffectiveConfigRow {
                        name: skill_name,
                        path: skill_md.display().to_string(),
                        category: ConfigCategory::Skills,
                        timing: LoadTiming::OnDemand,
                        source: ItemSource::Unmanaged,
                        tokens: TokenEstimate::Exact(body),
                    });
                }
            }

            let settings_path = root.join("settings.json");
            if let Some(content) = read_optional_string(&settings_path)
                && let Some(tokens) = unmanaged_claude_settings_tokens(
                    &content,
                    managed_entry(manifest, &settings_path),
                )
            {
                rows.push(EffectiveConfigRow {
                    name: "settings.json".to_owned(),
                    path: settings_path.display().to_string(),
                    category: ConfigCategory::Policy,
                    timing: LoadTiming::AtStart,
                    source: ItemSource::Unmanaged,
                    tokens: TokenEstimate::Exact(tokens),
                });
            }

            let claude_json = &claude.mcp_config_path;
            collect_unmanaged_mcp_entries(
                claude_json,
                managed_entry(manifest, claude_json),
                cache,
                prober,
                cache_dirty,
                &mut rows,
            );
        }
        Harness::Agy => {
            let root = home_dir.join(".gemini").join("config");
            let agents_md = root.join("AGENTS.md");
            if !is_managed(&agents_md)
                && let Some(content) = read_optional_string(&agents_md)
            {
                rows.push(EffectiveConfigRow {
                    name: "AGENTS.md".to_owned(),
                    path: agents_md.display().to_string(),
                    category: ConfigCategory::Rules,
                    timing: LoadTiming::AtStart,
                    source: ItemSource::Unmanaged,
                    tokens: TokenEstimate::Exact(estimate_tokens(&content)),
                });
            }

            for rule_path in list_files_with_ext(&root.join("rules"), "md") {
                if is_managed(&rule_path) {
                    continue;
                }
                if let Some(content) = read_optional_string(&rule_path) {
                    let (timing, tokens) = classify_agy_rule(&content);
                    rows.push(EffectiveConfigRow {
                        name: file_name_string(&rule_path),
                        path: rule_path.display().to_string(),
                        category: ConfigCategory::Rules,
                        timing,
                        source: ItemSource::Unmanaged,
                        tokens: TokenEstimate::Exact(tokens),
                    });
                }
            }

            for (dir_name, skill_md) in list_skill_mds(&root.join("skills")) {
                if is_managed(&skill_md) {
                    continue;
                }
                if let Some(content) = read_optional_string(&skill_md) {
                    let (skill_name, at_start, body) = parse_skill_tokens(&dir_name, &content);
                    rows.push(EffectiveConfigRow {
                        name: skill_name.clone(),
                        path: skill_md.display().to_string(),
                        category: ConfigCategory::Skills,
                        timing: LoadTiming::AtStart,
                        source: ItemSource::Unmanaged,
                        tokens: TokenEstimate::Exact(at_start),
                    });
                    rows.push(EffectiveConfigRow {
                        name: skill_name,
                        path: skill_md.display().to_string(),
                        category: ConfigCategory::Skills,
                        timing: LoadTiming::OnDemand,
                        source: ItemSource::Unmanaged,
                        tokens: TokenEstimate::Exact(body),
                    });
                }
            }

            let hooks_json = root.join("hooks.json");
            if !is_managed(&hooks_json)
                && let Some(content) = read_optional_string(&hooks_json)
            {
                rows.push(EffectiveConfigRow {
                    name: "hooks.json".to_owned(),
                    path: hooks_json.display().to_string(),
                    category: ConfigCategory::Policy,
                    timing: LoadTiming::AtStart,
                    source: ItemSource::Unmanaged,
                    tokens: TokenEstimate::Exact(estimate_tokens(&content)),
                });
            }

            let mcp_json = root.join("mcp_config.json");
            collect_unmanaged_mcp_entries(
                &mcp_json,
                managed_entry(manifest, &mcp_json),
                cache,
                prober,
                cache_dirty,
                &mut rows,
            );
        }
    }

    rows
}

pub(super) fn managed_entry<'a>(
    manifest: Option<&'a StateManifest>,
    path: &Path,
) -> Option<&'a ManifestEntry> {
    let entries = &manifest?.entries;
    entries.get(dunce::simplified(path)).or_else(|| {
        entries
            .iter()
            .find_map(|(key, entry)| paths_lexically_equal(key, path).then_some(entry))
    })
}

fn collect_unmanaged_mcp_entries(
    path: &Path,
    manifest_entry: Option<&zaino_config::ManifestEntry>,
    cache: &mut McpSchemaCache,
    prober: &dyn McpProber,
    cache_dirty: &mut bool,
    rows: &mut Vec<EffectiveConfigRow>,
) {
    let Some(content) = read_optional_string(path) else {
        return;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&content) else {
        return;
    };
    let Some(Value::Object(servers)) = root.get("mcpServers") else {
        return;
    };
    let managed_names: BTreeSet<&str> = manifest_entry
        .and_then(|entry| entry.owned_sub_entries.as_ref())
        .and_then(|subs| subs.get("mcpServers"))
        .map_or_default(|map| map.keys().map(String::as_str).collect());
    let whole_section_managed = manifest_entry.is_some_and(|e| !e.is_partial_json());

    if whole_section_managed {
        return;
    }

    for (server_name, server_val) in servers {
        if managed_names.contains(server_name.as_str()) {
            continue;
        }
        let tokens = match probe_target_from_json(server_val) {
            Some(target) => {
                let cache_key = format!("unmanaged:{}:{server_name}", path.display());
                match cache.lookup_or_probe(&cache_key, server_name, &target, prober, cache_dirty) {
                    Ok(count) => TokenEstimate::Exact(count),
                    Err(hint) => TokenEstimate::Unknown { hint },
                }
            }
            None => TokenEstimate::Unknown {
                hint: "invalid or incomplete MCP server config".to_owned(),
            },
        };
        rows.push(EffectiveConfigRow {
            name: server_name.clone(),
            path: path.display().to_string(),
            category: ConfigCategory::Mcp,
            timing: LoadTiming::AtStart,
            source: ItemSource::Unmanaged,
            tokens,
        });
    }
}

fn unmanaged_claude_settings_tokens(
    content: &str,
    manifest_entry: Option<&zaino_config::ManifestEntry>,
) -> Option<usize> {
    let Value::Object(obj) = serde_json::from_str::<Value>(content).ok()? else {
        return None;
    };
    let owned_sections = manifest_entry.and_then(|e| e.owned_sections.as_ref());
    let mut unmanaged = Map::new();
    for key in ["permissions", "hooks"] {
        let is_owned = owned_sections.is_some_and(|s| s.contains_key(key));
        if !is_owned && let Some(val) = obj.get(key) {
            unmanaged.insert(key.to_owned(), val.clone());
        }
    }
    if unmanaged.is_empty() {
        return None;
    }
    let encoded = serde_json::to_string(&Value::Object(unmanaged)).ok()?;
    Some(estimate_tokens(&encoded))
}

fn extract_claude_settings_policy_tokens(content: &str) -> Option<usize> {
    let Value::Object(obj) = serde_json::from_str::<Value>(content).ok()? else {
        return None;
    };
    let mut projected = Map::new();
    for key in ["permissions", "hooks"] {
        if let Some(val) = obj.get(key) {
            projected.insert(key.to_owned(), val.clone());
        }
    }
    if projected.is_empty() {
        return None;
    }
    let encoded = serde_json::to_string(&Value::Object(projected)).ok()?;
    Some(estimate_tokens(&encoded))
}

fn classify_claude_rule(content: &str) -> (LoadTiming, usize) {
    match parse_markdown_document(content) {
        Ok(doc) => {
            let has_paths = doc
                .frontmatter
                .get_string_or_list("paths")
                .ok()
                .flatten()
                .is_some_and(|p| !p.is_empty());
            let timing = if has_paths {
                LoadTiming::OnDemand
            } else {
                LoadTiming::AtStart
            };
            (timing, estimate_tokens(content))
        }
        Err(_) => (LoadTiming::AtStart, estimate_tokens(content)),
    }
}

fn classify_agy_rule(content: &str) -> (LoadTiming, usize) {
    match parse_markdown_document(content) {
        Ok(doc) => {
            let trigger = doc
                .frontmatter
                .get_string("trigger")
                .ok()
                .flatten()
                .unwrap_or_default();
            let has_paths = doc
                .frontmatter
                .get_string_or_list("paths")
                .ok()
                .flatten()
                .is_some_and(|p| !p.is_empty())
                || doc
                    .frontmatter
                    .get_string_or_list("globs")
                    .ok()
                    .flatten()
                    .is_some_and(|p| !p.is_empty());
            let timing = if trigger == "model_decision" || (trigger.is_empty() && has_paths) {
                LoadTiming::OnDemand
            } else {
                LoadTiming::AtStart
            };
            (timing, estimate_tokens(content))
        }
        Err(_) => (LoadTiming::AtStart, estimate_tokens(content)),
    }
}

fn parse_skill_tokens(dir_name: &str, content: &str) -> (String, usize, usize) {
    match parse_markdown_document(content) {
        Ok(doc) => {
            let name = doc
                .frontmatter
                .get_string("name")
                .ok()
                .flatten()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| dir_name.to_owned());
            let desc = doc
                .frontmatter
                .get_string("description")
                .ok()
                .flatten()
                .unwrap_or_default();
            let at_start_text = if desc.trim().is_empty() {
                name.clone()
            } else {
                format!("{name}\n{desc}")
            };
            (
                name,
                estimate_tokens(&at_start_text),
                estimate_tokens(&doc.body),
            )
        }
        Err(_) => (
            dir_name.to_owned(),
            estimate_tokens(dir_name),
            estimate_tokens(content),
        ),
    }
}

fn read_optional_string(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(_) => None,
    }
}

fn list_files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().and_then(OsStr::to_str) == Some(ext))
        .collect();
    files.sort();
    files
}

fn list_skill_mds(skills_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(read_dir) = std::fs::read_dir(skills_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read_dir.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if skill_md.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            out.push((name, skill_md));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{MAX_IMPORT_BYTES, resolve_at_imports};

    #[test]
    fn at_import_depth_is_capped() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("root.md");
        std::fs::write(&root, "@l1.md\n").expect("write root");
        for level in 1..=6 {
            let path = tmp.path().join(format!("l{level}.md"));
            let content = if level < 6 {
                format!("@l{}.md\n", level + 1)
            } else {
                "leaf\n".to_owned()
            };
            std::fs::write(path, content).expect("write import level");
        }

        let content = std::fs::read_to_string(&root).expect("read root");
        let mut visited = BTreeSet::new();
        let mut rows = Vec::new();
        resolve_at_imports(&root, &content, &mut visited, &mut rows, 0);

        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        for level in 1..=5 {
            assert!(
                names.contains(&format!("@l{level}.md").as_str()),
                "missing import at depth {level}: {names:?}"
            );
        }
        assert!(
            !names.contains(&"@l6.md"),
            "import depth 6 must be skipped: {names:?}"
        );
    }

    #[test]
    fn oversized_at_import_is_reported_not_read() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("root.md");
        std::fs::write(&root, "@big.md\n").expect("write root");
        let big = tmp.path().join("big.md");
        let big_len = usize::try_from(MAX_IMPORT_BYTES).expect("limit fits in usize") + 1;
        std::fs::write(&big, "x".repeat(big_len)).expect("write big import");

        let content = std::fs::read_to_string(&root).expect("read root");
        let mut visited = BTreeSet::new();
        let mut rows = Vec::new();
        resolve_at_imports(&root, &content, &mut visited, &mut rows, 0);

        let row = rows
            .iter()
            .find(|row| row.name == "@big.md")
            .expect("oversized import row");
        assert!(
            matches!(row.tokens, crate::status::TokenEstimate::Unknown { .. }),
            "oversized import must be Unknown: {:?}",
            row.tokens
        );
    }
}
