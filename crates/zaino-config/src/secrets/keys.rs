use super::{is_only_var_refs, is_valid_var_name, strip_auth_scheme_prefix};

/// Returns whether a field name can hold a secret.
pub fn is_secret_key_name(key: &str) -> bool {
    secret_key_name(&split_key_tokens(key), false)
}

fn secret_key_name(tokens: &[String], prose: bool) -> bool {
    const STRONG: &[&str] = &[
        "PASSWORD",
        "PASSWORDS",
        "PASSWD",
        "PASSPHRASE",
        "TOKEN",
        "TOKENS",
        "SECRET",
        "SECRETS",
        "CREDENTIAL",
        "CREDENTIALS",
        "APIKEY",
    ];
    const WEAK: &[&str] = &[
        "PASS",
        "PWD",
        "PAT",
        "AUTH",
        "AUTHORIZATION",
        "BEARER",
        "COOKIE",
        "SESSION",
        "DSN",
    ];
    const QUALIFIERS: &[&str] = &[
        "API",
        "ACCESS",
        "SECRET",
        "PRIVATE",
        "CLIENT",
        "SIGNING",
        "ENCRYPTION",
        "MASTER",
        "LICENSE",
        "SERVICE",
        "DEPLOY",
        "SSH",
        "HMAC",
        "WEBHOOK",
        "PRIMARY",
        "SECONDARY",
    ];
    const METADATA: &[&str] = &[
        "TYPE",
        "KIND",
        "MODE",
        "NAME",
        "ID",
        "FIELD",
        "HEADER",
        "FILE",
        "PATH",
        "DIR",
        "URL",
        "URI",
        "ENDPOINT",
        "HELPER",
        "COMMAND",
        "CMD",
        "PREFIX",
        "SUFFIX",
        "FORMAT",
        "PATTERN",
        "REGEX",
        "HINT",
        "LABEL",
        "ENV",
        "VAR",
        "TTL",
        "TIMEOUT",
        "EXPIRY",
        "EXPIRES",
        "EXPIRATION",
        "AT",
        "IN",
        "REFRESH",
        "EXPORT",
        "LENGTH",
        "LEN",
        "SIZE",
        "STATUS",
        "STATE",
        "REQUIRED",
        "ENABLED",
        "PROVIDER",
        "METHOD",
        "SCOPE",
        "SCOPES",
        "USER",
        "USERNAME",
    ];
    let Some(last) = tokens.last().map(String::as_str) else {
        return false;
    };
    if METADATA.contains(&last)
        || (prose && matches!(last, "PASSWORDS" | "TOKENS" | "SECRETS" | "CREDENTIALS"))
        || tokens
            .iter()
            .any(|token| matches!(token.as_str(), "MAX" | "MIN" | "NUM" | "COUNT" | "LIMIT"))
    {
        return false;
    }
    last == "PIN"
        || tokens.iter().any(|token| {
            STRONG.contains(&token.as_str())
                || (!prose && WEAK.contains(&token.as_str()))
                || ["PASSWORD", "TOKEN", "SECRET"]
                    .iter()
                    .any(|suffix| token.ends_with(suffix))
                || token
                    .strip_suffix("KEY")
                    .is_some_and(|qualifier| QUALIFIERS.contains(&qualifier))
        })
        || tokens
            .windows(2)
            .any(|pair| pair[1] == "KEY" && QUALIFIERS.contains(&pair[0].as_str()))
}

/// Returns whether a key and literal value match the common assignment rules.
pub fn secret_key_value(key: &str, value: &str, prose: bool, shell_refs: bool) -> bool {
    let tokens = split_key_tokens(key);
    if !secret_key_name(&tokens, prose) {
        return false;
    }
    let raw = value.trim();
    let value = trim_value_wrappers(raw);
    if tokens.last().is_some_and(|token| token == "PIN") {
        return (4..=12).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit());
    }
    if (tokens
        .windows(2)
        .any(|pair| matches!(pair[0].as_str(), "PRIMARY" | "SECONDARY") && pair[1] == "KEY")
        || tokens
            .iter()
            .any(|token| matches!(token.as_str(), "PRIMARYKEY" | "SECONDARYKEY")))
        && is_valid_var_name(value)
    {
        return false;
    }
    let body = strip_auth_scheme_prefix(value, "Bearer ")
        .or_else(|| strip_auth_scheme_prefix(value, "Basic "))
        .unwrap_or(value);
    !is_exempt_secret_value(body, shell_refs && !raw.starts_with('\''))
}

/// Returns whether a value is a placeholder, reference, documentation word, or path.
pub fn is_exempt_secret_value(raw: &str, shell_refs: bool) -> bool {
    let raw = raw.trim();
    let shell_refs = shell_refs && !raw.starts_with('\'');
    if shell_refs && raw.starts_with('\x60') && raw.ends_with('\x60') {
        return true;
    }
    let value = trim_value_wrappers(raw);
    let bracketed = (value.starts_with('<') && value.ends_with('>'))
        || is_wrapped(value.strip_prefix('$').unwrap_or(value), b'{', b'}')
        || is_only_var_refs(value);
    let percent_var = value
        .strip_prefix('%')
        .and_then(|v| v.strip_suffix('%'))
        .is_some_and(is_valid_var_name);
    let shell_var = shell_refs
        && value.strip_prefix('$').is_some_and(|rest| {
            is_valid_var_name(rest.strip_prefix("env:").unwrap_or(rest))
                || (rest.starts_with('(') && rest.ends_with(')'))
        });
    let windows_path =
        matches!(value.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic());
    value.chars().take(6).count() < 6
        || bracketed
        || percent_var
        || shell_var
        || value.ends_with("...")
        || value.ends_with('…')
        || value
            .chars()
            .all(|ch| matches!(ch, 'x' | 'X' | '*' | '.' | '-' | '_' | '•'))
        || value.get(..5).is_some_and(|head| {
            head.eq_ignore_ascii_case("your_") || head.eq_ignore_ascii_case("your-")
        })
        || value
            .strip_prefix("your")
            .and_then(|rest| rest.as_bytes().first())
            .is_some_and(u8::is_ascii_uppercase)
        || ["/", "~/", "./", "../", "file://"]
            .iter()
            .any(|start| value.starts_with(start))
        || windows_path
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "required"
                | "optional"
                | "none"
                | "null"
                | "nil"
                | "undefined"
                | "unset"
                | "empty"
                | "true"
                | "false"
                | "yes"
                | "no"
                | "on"
                | "off"
                | "enabled"
                | "disabled"
                | "auto"
                | "default"
                | "string"
                | "str"
                | "number"
                | "int"
                | "integer"
                | "float"
                | "bool"
                | "boolean"
                | "object"
                | "array"
                | "any"
                | "unknown"
                | "bytes"
                | "list"
                | "map"
                | "dict"
                | "persistent"
                | "temporary"
                | "ephemeral"
                | "permanent"
                | "hidden"
                | "masked"
                | "redacted"
                | "sensitive"
                | "secret"
                | "password"
                | "token"
                | "changeme"
                | "change-me"
                | "change_me"
                | "replaceme"
                | "replace-me"
                | "placeholder"
                | "example"
                | "sample"
                | "dummy"
                | "fake"
                | "test"
                | "todo"
                | "tbd"
                | "n/a"
                | "bearer"
                | "basic"
        )
}

fn trim_value_wrappers(mut value: &str) -> &str {
    loop {
        let trimmed = value.trim().trim_end_matches([',', ';', ':']);
        let trimmed = if trimmed.ends_with("...") {
            trimmed
        } else {
            trimmed.trim_end_matches('.')
        };
        let trimmed = if trimmed.starts_with("$(") {
            trimmed
        } else {
            trimmed.trim_end_matches(')')
        };
        let inner = ["\"", "'", "\x60", "**"]
            .iter()
            .find_map(|wrapper| trimmed.strip_prefix(wrapper)?.strip_suffix(wrapper))
            .unwrap_or(trimmed);
        if inner.len() == value.len() {
            return inner;
        }
        value = inner;
    }
}

fn split_key_tokens(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();

    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }

        let prev = idx.checked_sub(1).and_then(|i| chars.get(i).copied());
        let next = chars.get(idx + 1).copied();
        let camel_boundary = !current.is_empty()
            && ch.is_ascii_uppercase()
            && (prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(|p| p.is_ascii_uppercase())
                    && next.is_some_and(|n| n.is_ascii_lowercase())));

        if camel_boundary {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch.to_ascii_uppercase());
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_wrapped(value: &str, open: u8, close: u8) -> bool {
    if value.as_bytes().first() != Some(&open) || value.as_bytes().last() != Some(&close) {
        return false;
    }
    let mut depth = 0usize;
    for (index, byte) in value.bytes().enumerate() {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return index + 1 == value.len();
            }
        }
    }
    false
}
