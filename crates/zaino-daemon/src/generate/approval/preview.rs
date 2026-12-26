use super::{BTreeSet, SecretMap, Value, json, object};
pub(super) fn preview_environment(env: &Value, hidden: &mut bool) -> Value {
    Value::Object(
        object(env)
            .map(|(key, value)| {
                let shown = if value.as_str().is_some_and(zaino_config::is_only_var_refs) {
                    value.clone()
                } else {
                    *hidden = true;
                    json!("[redacted]")
                };
                (key.to_owned(), shown)
            })
            .collect(),
    )
}

pub(super) fn preview_setting(key: &str, value: &Value, secrets: &SecretMap) -> Value {
    if matches!(key, "env" | "headers") {
        let keys: BTreeSet<_> = object(value).map(|(key, _)| key).collect();
        return json!({ "keys": keys, "values": "[redacted]" });
    }
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), preview_setting(key, value, secrets)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| preview_setting(key, value, secrets))
                .collect(),
        ),
        Value::String(text) => preview_value(key, text, secrets),
        _ => value.clone(),
    }
}

pub(super) fn preview_value(key: &str, text: &str, secrets: &SecretMap) -> Value {
    if zaino_config::secret_key_value(key, text, false, false) {
        json!("[redacted]")
    } else {
        json!(secrets.redact_approval(text))
    }
}

pub(super) fn url_preview(url: &str) -> String {
    let Some((scheme, tail)) = url.split_once("://") else {
        return "[redacted]".to_owned();
    };
    let authority = tail.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let path = tail.get(authority.len()..).unwrap_or_default();
    let path = path.split(['?', '#']).next().unwrap_or_default();
    format!("{scheme}://{host}{path}")
}
