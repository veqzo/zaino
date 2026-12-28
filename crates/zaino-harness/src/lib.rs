//! Synchronous Harness adapters and dispatch types for Zaino.

mod agy;
mod claude;
mod codex;
mod harness;
mod hooks;
mod import;
mod json_merge;
mod markdown;
mod mcp;
mod opencode;
mod plan;
mod session;
mod toml_merge;
mod usage;
pub use session::{
    AcpMcp, AcpMcpServer, ConfigRoot, JsonMcp, LoginBinding, LoginError, LoginInputs, LoginMode,
    McpInjection, ResolvedLogin, SessionInputs, SessionPlan, SharedPart,
};

pub use usage::{
    AccountReader, AppServerUsageReader, CommandUsageReader, HttpUsageReader, LimitSignal,
    TurnFailure, UnsupportedReason, UsageErrorKind, UsageSource, UsageWindow,
};

pub use agy::{AGY_ALWAYS_ON_TOKEN_BUDGET, AGY_ALWAYS_ON_WARN_THRESHOLD, AGY_RULE_MAX_BYTES};
pub use claude::ENV_NATIVE_CONFIG_DIR;
pub use claude::{ClaudePaths, parse_claude_policy_mode};
pub use harness::{
    ASKING_MODE_LABEL, AcpLaunchSpec, CredentialLink, Harness, ProgramPurpose, SessionConfigError,
    SessionConfigFile, SessionConfigFiles, acp_models,
};
pub use hooks::HookScriptSnapshot;
pub use import::{
    AncestorProjectLayout, ImportLayout, MarkdownImportOptions, NativeGuards, NativeHook,
    NativeTarget, NativeTargetKind, ProjectLayout, classify_native_path,
    convert_markdown_for_store, is_legacy_sync_command_text, legacy_sync_script_name,
    reverse_map_hook_tool,
};
pub use json_merge::{
    JsonMergeError, JsonMergeResult, PatchCarryover, PlannedJsonPatch, SectionCarryover,
    StaleJsonCleanResult, StandaloneJsonCarryover, apply_json_patch,
    apply_standalone_json_carryover, clean_stale_json_sections,
};
pub use markdown::rule_native_frontmatter;
pub use mcp::mcp_approval_template;
pub use plan::NativeOverridePaths;
pub use plan::{
    CommandKind, EntryGenerationError, GenerationContext, GenerationPlan, GenerationWarning,
    HarnessGenerationError, PlannedCommand, PlannedFile, TargetPlatform,
    allowed_partial_json_targets, native_cleanup_boundaries, native_scan_dirs, native_scan_files,
    passthrough_partial_json_targets, plan_generation, plan_generation_with_command_filter,
    plan_harness_generation, plan_harness_generation_with_command_filter, visible_approval_spaces,
};
pub use toml_merge::{
    apply_toml_updates, is_toml_path, merge_toml, parse_toml_as_json_object, remove_toml_keys,
};
pub use zaino_config::FilePermissions;

/// Loads the Store with all registered Harness settings enabled.
pub fn load_store(
    root: &zaino_config::StoreRoot,
) -> Result<zaino_config::StoreSnapshot, zaino_config::StoreLoadError> {
    zaino_config::load_store(root, &Harness::ALL.map(Harness::as_str))
}
