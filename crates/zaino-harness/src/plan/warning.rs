use super::{GenerationWarning, HookTool, McpTransport, fmt};
impl fmt::Display for GenerationWarning {
    #[expect(
        clippy::too_many_lines,
        reason = "A single exhaustive match keeps each warning beside its display text."
    )]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlwaysOnBudget {
                harness,
                tokens,
                warn_threshold,
                budget,
            } => {
                if *tokens > *budget {
                    write!(
                        f,
                        "{harness} always-on rules use ≈{tokens} tokens, exceeding the {budget}-token always-on budget"
                    )
                } else {
                    write!(
                        f,
                        "{harness} always-on rules use ≈{tokens} tokens, approaching the {budget}-token always-on budget (warning threshold: {warn_threshold})"
                    )
                }
            }
            Self::UnsupportedMcpTransport {
                harness,
                store_path,
                server_name,
                transport,
            } => {
                let name = match transport {
                    McpTransport::Sse => "sse",
                    McpTransport::Http => "http",
                    McpTransport::Stdio => "stdio",
                };
                write!(
                    f,
                    "skipping MCP server `{server_name}` ({store_path}) for {harness}: legacy `{name}` transport is unsupported"
                )
            }
            Self::UnsupportedHookTool {
                harness,
                store_path,
                hook_name,
                tool,
            } => {
                let tool_name = match tool {
                    HookTool::Subagent => "subagent",
                    HookTool::Shell => "shell",
                    HookTool::Edit => "edit",
                };
                write!(
                    f,
                    "skipping hook `{hook_name}` ({store_path}) for {harness}: abstract tool `{tool_name}` is unsupported"
                )
            }
            Self::SkippedLegacySyncHook { store_path } => {
                write!(
                    f,
                    "skipping legacy git-sync hook `{store_path}`; use `zaino-daemon sync` instead"
                )
            }
            Self::McpDotenvOnlyVar {
                harness,
                store_path,
                server_name,
                var_name,
            } => {
                write!(
                    f,
                    "MCP server `{server_name}` ({store_path}) for {harness} references `${{{var_name}}}` defined only in `.env`; {} does not read Zaino's `.env`",
                    harness.display_name()
                )
            }
            Self::InlineHookVarSubstitution {
                harness,
                store_path,
                hook_name,
                var_name,
            } => {
                write!(
                    f,
                    "inline hook `{hook_name}` ({store_path}) for {harness} substitutes `${{{var_name}}}` into command text; read `${var_name}` from the environment at runtime instead"
                )
            }
            Self::InstructionsOverridden {
                harness,
                ignored_file,
                override_file,
            } => {
                write!(
                    f,
                    "{harness} ignores `{ignored_file}` because `{override_file}` exists; Zaino did not modify `{override_file}`"
                )
            }
            Self::UnsupportedPolicyRule {
                harness,
                store_path,
                rule,
                reason,
            } => {
                write!(
                    f,
                    "refusing policy rule `{rule}` ({store_path}) for {harness}: {reason}"
                )
            }
            Self::SkippedScopedRule {
                harness,
                store_path,
                reason,
            } => {
                write!(
                    f,
                    "skipping scoped rule `{store_path}` for {harness}: {reason}"
                )
            }
            Self::ReservedSettingsKey {
                harness,
                store_path,
                key,
            } => {
                write!(
                    f,
                    "refusing reserved {harness} settings key `{key}` ({store_path})"
                )
            }
            Self::DroppedAllowRule {
                harness,
                store_path,
                rule,
                refused_rule,
            } => {
                write!(
                    f,
                    "dropping allow rule `{rule}` ({store_path}) for {harness}: refused rule `{refused_rule}` could overlap it"
                )
            }
            Self::UnsupportedHook {
                harness,
                store_path,
                hook_name,
                reason,
            } => {
                write!(
                    f,
                    "skipping hook `{hook_name}` ({store_path}) for {harness}: {reason}"
                )
            }
            Self::UnsupportedExistingConfig {
                harness,
                native_file,
                reason,
            } => {
                write!(
                    f,
                    "refusing {harness} config generation because `{native_file}` exists: {reason}"
                )
            }
        }
    }
}
