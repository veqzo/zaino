//! Portable Store templates for RTK's native `PreToolUse` processors.
//! Verified with `rtk hook --help` (1.3.0) and
//! <https://github.com/rtk-ai/rtk/blob/master/src/hooks/hook_cmd.rs>

/// Render a portable Store hook from the adapter's RTK processor.
pub fn rtk_hook(harness: &str, processor: &str) -> String {
    let id = toml::Value::String(harness.to_owned());
    let command = toml::Value::String(format!("rtk hook {processor}"));
    format!(
        r#"harnesses = [{id}]
enabled = true
event = "PreToolUse"
tool = "shell"
command = {command}
"#
    )
}
