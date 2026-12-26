//! Pure synchronous Store domain crate for Zaino.

mod atomic_write;
mod conditionals;
mod dotenv;
mod frontmatter;
mod machine;
mod manifest;
mod markdown_store;
mod packages;
mod rtk;
mod secrets;
mod store;
pub use rtk::rtk_hook;
mod structured_store;
mod workspace_scripts;

#[cfg(all(windows, feature = "test-support"))]
pub use atomic_write::probe_windows_staging_file;
pub use atomic_write::{
    FilePermissions, RetryClock, write_bytes_atomic, write_bytes_atomic_nofollow,
    write_bytes_atomic_replacing,
};
pub use conditionals::{
    ConditionContext, ConditionKind, ConditionalError, MergeConditionalError,
    convert_legacy_conditionals, evaluate_conditionals, has_conditional_directives,
    merge_conditional_body,
};
pub use dotenv::{DotenvError, parse_dotenv};
pub use frontmatter::{
    Frontmatter, FrontmatterError, MarkdownDocument, ROUTING_KEYS, RoutingFilter, estimate_tokens,
    extract_first_h1, parse_markdown_document, splice_markdown_body,
};
pub use machine::{
    LocalSettings, LocalSettingsError, MachineName, MachineNameError, MachineSource,
    RemoteUrlError, ResolvedMachine, validate_remote_url,
};
pub use manifest::{
    ManifestEntry, ManifestError, ManifestSubEntry, STATE_MANIFEST_VERSION, StateManifest,
    canonical_json_hash, sha256_hex,
};
pub use markdown_store::{
    AgentEntry, CommandEntry, MarkdownStore, RuleEntry, SkillEntry, StoreLoadError, SupportingFile,
    load_markdown_routing, load_markdown_store,
};
pub use packages::{
    PackageManifest, PackageManifestError, PackageName, PackageNameError, PackageSkill,
    ThirdPartyNoticeEntry, detect_license_name, has_embedded_repo_credentials,
    is_safe_single_segment, load_package_manifest_file, load_package_manifests,
    render_third_party_notices,
};
pub use secrets::{
    DetectedSecret, ExpandedText, ExpansionMode, SecretError, SecretMap, SecretSource,
    detect_secret_value, expand_json_value, expand_str, is_exempt_secret_value, is_only_var_refs,
    is_secret_key_name, is_secret_value_pattern, is_valid_var_name, private_key_marker,
    push_unique_var_names, redact_secret_preview, replace_secret_with_var, scan_secret_patterns,
    scan_var_names, secret_key_value, secret_pattern_spans, suggest_var_name,
};
pub use store::{
    NativeSkills, STORE_GITIGNORE, STORE_SUBDIRS, StoreError, StoreInitReport, StoreRoot,
    init_store, read_bounded,
};
pub use structured_store::{
    HookCommand, HookEntry, HookEvent, HookMatcher, HookTool, LineupEntry, LineupRoleAssignment,
    MachineSettingsOverride, McpServerConfig, McpServerEntry, McpTransport, PolicyEntry,
    PolicyMode, ResolvedPolicy, ResolvedSettings, RoleEntry, ScriptHookCommand, SkillsMode,
    StoreSettings, StoreSnapshot, StructuredStore, StructuredStoreError, builtin_policies,
    load_command_file, load_lineups, load_store, load_structured_store,
};
pub use workspace_scripts::WorkspaceScripts;
