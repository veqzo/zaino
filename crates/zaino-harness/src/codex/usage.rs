//! Pure Codex `app-server` Usage limit reader, sparse update merger, and parser.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::usage::{
    AppServerUsageReader, UnsupportedReason, UsageErrorKind, UsageSource, UsageWindow,
};
use crate::{LoginBinding, ResolvedLogin};

const FIVE_HOUR_SECONDS: u32 = 5 * 3600;
const WEEKLY_SECONDS: u32 = 7 * 86400;
const AUTH_FILE_NAME: &str = "auth.json";

/// Persistent `codex app-server --stdio` Usage reader.
pub(super) const READER: AppServerUsageReader = AppServerUsageReader {
    program: "codex",
    args: &[
        "-c",
        "chatgpt_base_url=\"https://chatgpt.com/backend-api/\"",
        "-c",
        "model_provider=\"openai\"",
        "-c",
        "openai_base_url=\"https://chatgpt.com/backend-api/codex\"",
        "app-server",
        "--stdio",
    ],
    checked_home,
    read_method: "account/rateLimits/read",
    read_params,
    update_method: "account/rateLimits/updated",
    merge,
    parse,
    classify_error,
    login_path,
    refusal_limit: 3,
};

pub(super) fn source(login: &ResolvedLogin<'_>) -> UsageSource {
    match login.binding() {
        LoginBinding::NativeHome => UsageSource::AppServer(READER),
        LoginBinding::SecretEnv(_) | LoginBinding::LinkedFiles(_) => {
            UsageSource::Unsupported(UnsupportedReason::LoginMode)
        }
    }
}

fn checked_home(home: &Path) -> Result<(&'static str, PathBuf), &'static str> {
    let root = std::path::absolute(super::root_dir(home)).map_err(|_| "CODEX_HOME")?;
    match std::fs::read(root.join(super::CONFIG_FILE_NAME)) {
        Ok(bytes) => {
            let config = super::config::parse_toml_object(&bytes).map_err(|_| "config.toml")?;
            if config.contains_key("chatgpt_base_url") {
                return Err("chatgpt_base_url");
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("config.toml"),
    }
    Ok(("CODEX_HOME", root))
}

fn read_params() -> Value {
    json!({ "excludeResetCreditDetails": true })
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "matches AppServerUsageReader::login_path signature"
)]
fn login_path(home: &Path) -> Option<PathBuf> {
    Some(super::root_dir(home).join(AUTH_FILE_NAME))
}

fn classify_error(error: &Value) -> UsageErrorKind {
    match error["code"].as_i64() {
        Some(-32600)
            if error["message"].as_str().is_some_and(|msg| {
                msg.to_ascii_lowercase().contains("authentication required")
            }) =>
        {
            UsageErrorKind::Refused
        }
        Some(429) => UsageErrorKind::RateLimited,
        _ => UsageErrorKind::Failed,
    }
}

fn merge(target: &mut Value, patch: &Value) {
    if !target.is_object() {
        *target = json!({});
    }
    let Some(patch_obj) = patch.as_object() else {
        return;
    };
    let Some(patch_limits) = patch_obj
        .get("rateLimits")
        .filter(|value| value.is_object())
    else {
        return;
    };

    let patch_id = patch_limits["limitId"].as_str().filter(|id| !id.is_empty());
    let current_id = target["rateLimits"]["limitId"]
        .as_str()
        .filter(|id| !id.is_empty());
    let merge_into_current = current_id.is_none() || patch_id.is_none() || current_id == patch_id;

    if let Some(id) = patch_id
        && let Some(bucket) = target
            .get_mut("rateLimitsByLimitId")
            .and_then(Value::as_object_mut)
            .and_then(|buckets| buckets.get_mut(id))
    {
        merge_objects(bucket, patch_limits);
    }

    if merge_into_current && let Some(target_obj) = target.as_object_mut() {
        let slot = target_obj
            .entry("rateLimits".to_owned())
            .or_insert_with(|| json!({}));
        merge_objects(slot, patch_limits);
    }
}

fn merge_objects(dst: &mut Value, src: &Value) {
    if !dst.is_object() {
        *dst = Value::Object(Map::new());
    }
    let (Some(dst_map), Some(src_map)) = (dst.as_object_mut(), src.as_object()) else {
        return;
    };
    for (key, value) in src_map {
        // Sparse updates omit or null out unchanged fields; never erase prior observations.
        if value.is_null() {
            continue;
        }
        if value.is_object() {
            let entry = dst_map
                .entry(key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            merge_objects(entry, value);
        } else {
            dst_map.insert(key.clone(), value.clone());
        }
    }
}

fn parse(body: &Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    let primary = &body["rateLimits"];
    if primary.is_object() {
        parse_snapshot(primary, None, &mut windows);
    }
    let primary_limit_id = primary["limitId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .or_else(|| (!windows.is_empty()).then_some("codex"));
    if let Some(by_id) = body["rateLimitsByLimitId"].as_object() {
        for (limit_id, snapshot) in by_id {
            if primary_limit_id == Some(limit_id.as_str()) {
                continue;
            }
            parse_snapshot(snapshot, Some(limit_id.as_str()), &mut windows);
        }
    }
    windows
}

fn parse_snapshot(snapshot: &Value, prefix: Option<&str>, out: &mut Vec<UsageWindow>) {
    let snapshot_name = snapshot["limitName"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or(prefix);
    for (slot_name, fallback_label) in [("primary", "Primary"), ("secondary", "Secondary")] {
        if let Some(window) = parse_rate_limit_window(
            &snapshot[slot_name],
            slot_name,
            fallback_label,
            prefix,
            snapshot_name,
        ) {
            out.push(window);
        }
    }
    if let Some(window) =
        parse_individual_limit(&snapshot["individualLimit"], prefix, snapshot_name)
    {
        out.push(window);
    }
}

fn parse_rate_limit_window(
    value: &Value,
    slot_name: &str,
    fallback_label: &str,
    prefix: Option<&str>,
    snapshot_name: Option<&str>,
) -> Option<UsageWindow> {
    let used_percent = value["usedPercent"]
        .as_f64()
        .filter(|pct| pct.is_finite() && *pct >= 0.0)?
        .min(100.0);
    let resets_at_epoch_seconds = value["resetsAt"].as_u64().filter(|n| *n > 0);
    let (base_id, base_label, duration_seconds) = classify_duration(
        value["windowDurationMins"].as_i64(),
        slot_name,
        fallback_label,
    );
    let (id, label) = if let Some(id_prefix) = prefix {
        (
            format!("{id_prefix}_{base_id}"),
            format!("{} \u{b7} {base_label}", snapshot_name.unwrap_or(id_prefix)),
        )
    } else {
        (base_id.to_owned(), base_label.to_owned())
    };
    Some(UsageWindow {
        id,
        label,
        duration_seconds,
        used_percent: Some(used_percent),
        resets_at_epoch_seconds,
    })
}

fn classify_duration<'a>(
    minutes: Option<i64>,
    slot_name: &'a str,
    fallback_label: &'a str,
) -> (&'a str, &'a str, Option<u32>) {
    match minutes {
        Some(299..=301) => ("five_hour", "5-hour", Some(FIVE_HOUR_SECONDS)),
        Some(10_079..=10_081) => ("seven_day", "Weekly", Some(WEEKLY_SECONDS)),
        _ => (slot_name, fallback_label, None),
    }
}

fn parse_individual_limit(
    value: &Value,
    prefix: Option<&str>,
    snapshot_name: Option<&str>,
) -> Option<UsageWindow> {
    let limit = value["limit"].as_str()?.trim();
    if limit.is_empty() || limit.eq_ignore_ascii_case("unlimited") {
        return None;
    }
    let remaining = value["remainingPercent"]
        .as_f64()
        .filter(|pct| pct.is_finite())?;
    let used_percent = (100.0 - remaining).clamp(0.0, 100.0);
    let resets_at_epoch_seconds = value["resetsAt"].as_u64().filter(|n| *n > 0);
    let (id, label) = if let Some(id_prefix) = prefix {
        (
            format!("{id_prefix}_individual"),
            format!("{} \u{b7} Individual", snapshot_name.unwrap_or(id_prefix)),
        )
    } else {
        ("individual".to_owned(), "Individual".to_owned())
    };
    Some(UsageWindow {
        id,
        label,
        duration_seconds: None,
        used_percent: Some(used_percent),
        resets_at_epoch_seconds,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::{UsageErrorKind, UsageSource};

    fn reader() -> crate::AppServerUsageReader {
        match UsageSource::AppServer(super::READER) {
            UsageSource::AppServer(reader) => reader,
            _ => unreachable!("codex usage source is AppServer"),
        }
    }

    #[test]
    fn probe_refuses_a_configured_login_endpoint() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path().join(".codex");
        std::fs::create_dir(&root)?;
        let check = reader().checked_home;
        assert_eq!(check(home.path()), Ok(("CODEX_HOME", root.clone())));
        let config = root.join("config.toml");
        std::fs::write(&config, "chatgpt_base_url = 'https://probe.invalid'")?;
        assert_eq!(check(home.path()), Err("chatgpt_base_url"));
        std::fs::write(&config, "chatgpt_base_url =")?;
        assert_eq!(check(home.path()), Err("config.toml"));
        std::fs::write(&config, [0xff])?;
        assert_eq!(check(home.path()), Err("config.toml"));
        std::fs::remove_file(&config)?;
        std::fs::create_dir(&config)?;
        assert_eq!(check(home.path()), Err("config.toml"));
        std::fs::remove_dir(&config)?;
        std::fs::write(&config, "model = 'synthetic'")?;
        assert_eq!(check(home.path()), Ok(("CODEX_HOME", root)));
        Ok(())
    }

    #[test]
    fn codex_usage_source_contract() {
        let reader = reader();
        assert_eq!(reader.program, "codex");
        assert_eq!(
            reader.args,
            &[
                "-c",
                "chatgpt_base_url=\"https://chatgpt.com/backend-api/\"",
                "-c",
                "model_provider=\"openai\"",
                "-c",
                "openai_base_url=\"https://chatgpt.com/backend-api/codex\"",
                "app-server",
                "--stdio"
            ]
        );
        assert_eq!(reader.read_method, "account/rateLimits/read");
        assert_eq!(
            (reader.read_params)(),
            json!({ "excludeResetCreditDetails": true })
        );
        assert_eq!(reader.update_method, "account/rateLimits/updated");
        assert_eq!(reader.refusal_limit, 3);
        assert_eq!(
            (reader.login_path)(std::path::Path::new("/synthetic/home")),
            Some(std::path::PathBuf::from("/synthetic/home/.codex/auth.json"))
        );
    }

    #[test]
    fn usage_reset_missing_limit_id_uses_codex_once() {
        let limits = json!({"primary":{"usedPercent":42}});
        let payload =
            json!({"rateLimits":limits,"rateLimitsByLimitId":{"codex":limits,"extra":limits}});
        let windows = (reader().parse)(&payload);
        assert_eq!(
            windows.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
            ["primary", "extra_primary"]
        );
        let only_by_id = json!({"rateLimits":{}, "rateLimitsByLimitId":{"codex":limits}});
        assert_eq!((reader().parse)(&only_by_id).len(), 1);
    }

    #[test]
    fn codex_usage_window_duration_table() {
        let reader = reader();
        let cases = [
            (Some(299), "five_hour", Some(5 * 3600)),
            (Some(300), "five_hour", Some(5 * 3600)),
            (Some(301), "five_hour", Some(5 * 3600)),
            (Some(302), "primary", None),
            (None, "primary", None),
            (Some(10_079), "seven_day", Some(7 * 86400)),
            (Some(10_080), "seven_day", Some(7 * 86400)),
            (Some(10_081), "seven_day", Some(7 * 86400)),
            (Some(10_082), "primary", None),
        ];
        for (mins, expected_id, expected_duration) in cases {
            let mut primary = json!({
                "usedPercent": 42,
                "resetsAt": 1_900_000_000_u64,
            });
            if let Some(m) = mins {
                primary["windowDurationMins"] = json!(m);
            }
            let payload = json!({
                "rateLimits": {
                    "primary": primary,
                }
            });
            let windows = (reader.parse)(&payload);
            assert_eq!(windows.len(), 1, "mins={mins:?}");
            assert_eq!(windows[0].id, expected_id, "mins={mins:?}");
            assert_eq!(
                windows[0].duration_seconds, expected_duration,
                "mins={mins:?}"
            );
            assert_eq!(windows[0].used_percent, Some(42.0), "mins={mins:?}");
            assert_eq!(
                windows[0].resets_at_epoch_seconds,
                Some(1_900_000_000),
                "mins={mins:?}"
            );
        }
    }

    #[test]
    fn codex_usage_individual_limit_and_unlimited() {
        let reader = reader();
        let only_individual = json!({
            "rateLimits": {
                "primary": null,
                "secondary": null,
                "individualLimit": {
                    "limit": "50.00",
                    "used": "12.50",
                    "remainingPercent": 75,
                    "resetsAt": 1_900_000_123_u64,
                    "unit": "usd"
                }
            }
        });
        let windows = (reader.parse)(&only_individual);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, "individual");
        assert_eq!(windows[0].label, "Individual");
        assert_eq!(windows[0].duration_seconds, None);
        assert_eq!(windows[0].used_percent, Some(25.0));
        assert_eq!(windows[0].resets_at_epoch_seconds, Some(1_900_000_123));

        let unlimited = json!({
            "rateLimits": {
                "individualLimit": {
                    "limit": "unlimited",
                    "used": "0.00",
                    "remainingPercent": 100,
                    "resetsAt": 1_900_000_123_u64
                }
            }
        });
        assert!((reader.parse)(&unlimited).is_empty());
    }

    #[test]
    fn codex_usage_sparse_update_preserves_existing_values_and_merges_by_limit_id() {
        let reader = reader();
        let mut last = json!({
            "rateLimits": {
                "limitId": "default",
                "primary": {
                    "usedPercent": 20,
                    "resetsAt": 1_900_000_000_u64,
                    "windowDurationMins": 300
                },
                "secondary": {
                    "usedPercent": 45,
                    "resetsAt": 1_900_500_000_u64,
                    "windowDurationMins": 10_080
                }
            },
            "rateLimitsByLimitId": {
                "default": {
                    "limitId": "default",
                    "primary": {
                        "usedPercent": 20,
                        "resetsAt": 1_900_000_000_u64,
                        "windowDurationMins": 300
                    }
                },
                "extra": {
                    "limitId": "extra",
                    "limitName": "Extra Bucket",
                    "primary": {
                        "usedPercent": 10,
                        "resetsAt": 1_900_000_999_u64,
                        "windowDurationMins": 300
                    }
                }
            }
        });

        let sparse_primary = json!({
            "rateLimits": {
                "limitId": "default",
                "primary": {
                    "usedPercent": 55,
                    "resetsAt": null
                },
                "secondary": null
            }
        });
        (reader.merge)(&mut last, &sparse_primary);

        let sparse_extra = json!({
            "rateLimits": {
                "limitId": "extra",
                "primary": {
                    "usedPercent": 80
                }
            }
        });
        (reader.merge)(&mut last, &sparse_extra);

        let windows = (reader.parse)(&last);
        assert_eq!(windows.len(), 3);
        let five_hour = windows.iter().find(|w| w.id == "five_hour").unwrap();
        assert_eq!(five_hour.used_percent, Some(55.0));
        assert_eq!(five_hour.resets_at_epoch_seconds, Some(1_900_000_000));
        assert_eq!(five_hour.duration_seconds, Some(5 * 3600));

        let weekly = windows.iter().find(|w| w.id == "seven_day").unwrap();
        assert_eq!(weekly.used_percent, Some(45.0));
        assert_eq!(weekly.resets_at_epoch_seconds, Some(1_900_500_000));

        let extra = windows.iter().find(|w| w.id == "extra_five_hour").unwrap();
        assert_eq!(extra.label, "Extra Bucket \u{b7} 5-hour");
        assert_eq!(extra.used_percent, Some(80.0));
        assert_eq!(extra.resets_at_epoch_seconds, Some(1_900_000_999));
    }

    #[test]
    fn codex_usage_error_classification_table() {
        let reader = reader();
        let cases = [
            (
                json!({
                    "code": -32600,
                    "message": "codex account authentication required to read rate limits"
                }),
                UsageErrorKind::Refused,
            ),
            (
                json!({
                    "code": -32600,
                    "message": "Invalid request: unknown variant `probe/unknown`, expected one of ..."
                }),
                UsageErrorKind::Failed,
            ),
            (
                json!({
                    "code": 429,
                    "message": "Too many requests"
                }),
                UsageErrorKind::RateLimited,
            ),
            (
                json!({
                    "code": -32603,
                    "message": "Internal error"
                }),
                UsageErrorKind::Failed,
            ),
        ];
        for (error, expected) in cases {
            assert_eq!((reader.classify_error)(&error), expected, "{error}");
        }
    }
}
