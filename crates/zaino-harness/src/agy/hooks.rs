use serde_json::Value;
pub(super) fn native_hooks(section: &Value) -> Vec<crate::NativeHook<'_>> {
    let mut hooks = Vec::new();
    for (name, spec) in crate::plan::json_entries(section) {
        for (event, groups) in crate::plan::json_entries(spec) {
            collect_event_hooks(&mut hooks, name, event, groups);
        }
    }
    hooks
}

fn collect_event_hooks<'a>(
    hooks: &mut Vec<crate::NativeHook<'a>>,
    name: &'a str,
    event: &'a str,
    groups: &'a Value,
) {
    let Some(entries) = groups.as_array() else {
        return;
    };
    for (index, group) in entries.iter().enumerate() {
        if let Some(handlers) = group["hooks"].as_array() {
            for (position, handler) in handlers.iter().enumerate() {
                let suffix = if entries.len() == 1 && handlers.len() == 1 {
                    String::new()
                } else {
                    format!("-{}-{}", index + 1, position + 1)
                };
                hooks.push(crate::NativeHook {
                    name: Some((name, suffix)),
                    event,
                    matcher: group["matcher"].as_str(),
                    handler,
                });
            }
        } else {
            let suffix = if entries.len() == 1 {
                String::new()
            } else {
                format!("-{}", index + 1)
            };
            hooks.push(crate::NativeHook {
                name: Some((name, suffix)),
                event,
                matcher: None,
                handler: group,
            });
        }
    }
}
