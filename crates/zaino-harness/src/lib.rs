//! Synchronous Harness adapters and dispatch types for Zaino.

mod agy;
mod claude;
mod hooks;
mod import;
mod json_merge;
mod markdown;
mod mcp;
mod plan;

pub use agy::{AGY_ALWAYS_ON_TOKEN_BUDGET, AGY_ALWAYS_ON_WARN_THRESHOLD, AGY_RULE_MAX_BYTES};
pub use claude::{ClaudePaths, claude_setting_requires_approval};
pub use hooks::HookScriptSnapshot;
pub use import::{
    MarkdownImportOptions, NativeTargetKind, classify_native_path, convert_markdown_for_store,
    is_legacy_sync_command_text, legacy_sync_script_name, parse_claude_policy_mode,
    reverse_map_hook_tool,
};
pub use json_merge::{
    JsonMergeError, JsonMergeResult, PatchCarryover, PlannedJsonPatch, SectionCarryover,
    StaleJsonCleanResult, StandaloneJsonCarryover, apply_json_patch,
    apply_standalone_json_carryover, clean_stale_json_sections,
};
pub use markdown::rule_native_frontmatter;
pub use mcp::mcp_approval_template;
pub use plan::{
    CommandKind, EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan,
    GenerationWarning, Harness, HarnessGenerationError, PlannedCommand, PlannedFile,
    TargetPlatform, allowed_partial_json_targets, native_cleanup_boundaries, native_scan_dirs,
    native_scan_files, passthrough_partial_json_targets, plan_generation,
    plan_generation_with_command_filter, plan_harness_generation,
};
