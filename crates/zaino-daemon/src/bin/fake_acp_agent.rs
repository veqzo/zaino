//! Scripted fake ACP agent binary used by `zaino-daemon` integration tests.

#[path = "fake_acp_agent/bad_behavior.rs"]
mod bad_behavior;

use bad_behavior::BadBehavior;
use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
struct LaunchRecord {
    argv: Vec<String>,
    cwd: String,
    env_names: Vec<String>,
}

fn record_launch() -> Result<(), Box<dyn std::error::Error>> {
    let record_arg = std::env::args_os()
        .skip_while(|arg| arg != "--record-launch")
        .nth(1);
    let Some(record_path) = record_arg.or_else(|| std::env::var_os("ZAINO_FAKE_ACP_RECORD_PATH"))
    else {
        return Ok(());
    };
    let path = PathBuf::from(record_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let argv: Vec<String> = std::env::args().collect();
    let cwd = std::env::current_dir()?.display().to_string();
    let env_names: BTreeSet<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();

    let payload = LaunchRecord {
        argv,
        cwd,
        env_names: env_names.into_iter().collect(),
    };
    std::fs::write(path, serde_json::to_vec_pretty(&payload)?)?;
    Ok(())
}

fn append_rpc_record(
    path: &PathBuf,
    method: &str,
    params: &Value,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let line = json!({
        "method": method,
        "params": params,
    });
    writeln!(file, "{}", serde_json::to_string(&line)?)?;
    Ok(())
}

/// Saves a synthetic refreshed login like the native CLI does: it writes a new
/// file and renames it over the path, which replaces a symlink at that path.
#[expect(
    clippy::disallowed_methods,
    reason = "Fake agent models the native CLI saving a login over the path"
)]
fn replace_login() -> std::io::Result<()> {
    let dir = std::env::args_os()
        .skip_while(|arg| arg != "--gemini-dir")
        .nth(1)
        .ok_or_else(|| std::io::Error::other("missing --gemini-dir"))?;
    let path = PathBuf::from(dir).join("antigravity-cli/antigravity-oauth-token");
    let temp = path.with_file_name(".login-save.tmp");
    std::fs::write(&temp, br#"{"token":"synthetic-refreshed"}"#)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(temp, path)
}

fn send_json(stdout: &mut impl std::io::Write, value: &Value) -> std::io::Result<()> {
    let line = serde_json::to_string(value).map_err(std::io::Error::other)?;
    writeln!(stdout, "{line}")?;
    stdout.flush()
}

fn send_update(
    stdout: &mut impl std::io::Write,
    session_id: &str,
    text: &str,
) -> std::io::Result<()> {
    send_json(
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {
                        "type": "text",
                        "text": text
                    }
                }
            }
        }),
    )
}

fn send_session_update(
    stdout: &mut impl std::io::Write,
    session_id: &str,
    update: &Value,
) -> std::io::Result<()> {
    send_json(
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": session_id, "update": update}
        }),
    )
}

fn write_oversized_line(
    stdout: &mut impl std::io::Write,
    prefix: &str,
    suffix: &str,
) -> std::io::Result<()> {
    let mut line = Vec::with_capacity(8 * 1024 * 1024 + prefix.len() + suffix.len() + 1);
    line.extend_from_slice(prefix.as_bytes());
    line.resize(8 * 1024 * 1024 + 1, b'x');
    line.extend_from_slice(suffix.as_bytes());
    line.push(b'\n');
    stdout.write_all(&line)?;
    stdout.flush()
}

#[cfg(unix)]
fn close_stdout() -> std::io::Result<()> {
    nix::unistd::close(1).map_err(std::io::Error::other)
}

#[cfg(not(unix))]
fn close_stdout() -> std::io::Result<()> {
    Err(std::io::Error::other(
        "close_stdout scenario is only implemented on Unix",
    ))
}

fn extract_prompt_text(params: Option<&Value>) -> String {
    params
        .and_then(|p| p.get("prompt"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn model_config_option(current: &str) -> Value {
    json!({
        "id": "agent-model", "category": "model", "type": "select",
        "name": "Model", "currentValue": current,
        "options": [
            {"value": "fast", "name": "Fast"},
            {"value": "deep", "name": "Deep"}
        ]
    })
}

fn mode_config_option(current: &str, id: &str, options: &[(&str, &str)]) -> Value {
    let options: Vec<Value> = options
        .iter()
        .map(|(value, name)| json!({"value": value, "name": name}))
        .collect();
    json!({
        "id": id, "category": "mode", "type": "select",
        "name": "Mode", "currentValue": current,
        "options": options
    })
}

fn config_options(current: &str) -> Value {
    json!([model_config_option(current)])
}

fn bad_config_options(behavior: BadBehavior, current: &str, mode: &str) -> Value {
    let (mode_id, choices) = match behavior {
        BadBehavior::ModelSwitchInvalidatesOption if current == "deep" => (
            "agent-mode-deep",
            vec![("plan", "Plan"), ("default", "Default")],
        ),
        BadBehavior::ModelSwitchInvalidatesOption => (
            "agent-mode",
            vec![
                ("default", "Default"),
                ("plan", "Plan"),
                ("review", "Review"),
            ],
        ),
        _ => ("agent-mode", vec![("default", "Default"), ("plan", "Plan")]),
    };
    json!([
        model_config_option(current),
        mode_config_option(mode, mode_id, &choices)
    ])
}

fn mode_option_id(behavior: BadBehavior, current_model: &str) -> &'static str {
    match behavior {
        BadBehavior::ModelSwitchInvalidatesOption if current_model == "deep" => "agent-mode-deep",
        _ => "agent-mode",
    }
}

fn is_config_option_behavior(behavior: Option<BadBehavior>) -> bool {
    matches!(
        behavior,
        Some(
            BadBehavior::ModelSwitchInvalidatesOption
                | BadBehavior::RestoresSelectionsBeforePrompt
                | BadBehavior::CommandChangesMode
        )
    )
}

fn model_selection(current: &str, available: &[(&str, &str)]) -> Value {
    let available: Vec<Value> = available
        .iter()
        .map(|(id, name)| json!({"modelId": id, "name": name}))
        .collect();
    json!({"currentModelId": current, "availableModels": available})
}

fn mode_selection(current: &str) -> Value {
    json!({
        "currentModeId": current,
        "availableModes": [
            {"id": "default", "name": "Default"},
            {"id": "plan", "name": "Plan"}
        ]
    })
}

#[expect(
    clippy::disallowed_methods,
    reason = "Fake agent fixture timing and stdin protocol lines"
)]
fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--background-child-sleep")
    {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    record_launch()?;
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--broken-rtk")
    {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "private detail\nversion unavailable")?;
        return Ok(ExitCode::from(7));
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--fake-rtk" || arg == "--path-rtk" || arg == "--namesake")
    {
        use std::io::Write as _;
        if std::env::args_os()
            .nth(2)
            .is_some_and(|arg| arg == "--version")
        {
            writeln!(std::io::stdout(), "rtk 1.3.0")?;
            return Ok(ExitCode::SUCCESS);
        }
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--fake-rtk" || arg == "--path-rtk")
            && std::env::args_os().nth(2).is_some_and(|arg| arg == "gain")
            && std::env::args_os()
                .nth(3)
                .is_some_and(|arg| arg == "--help")
        {
            writeln!(
                std::io::stdout(),
                "Show token savings summary and history\nUsage: {} gain [OPTIONS]\n{}",
                if std::env::args_os()
                    .nth(1)
                    .is_some_and(|arg| arg == "--path-rtk")
                {
                    r"C:\Program Files\rtk.exe"
                } else {
                    "rtk"
                },
                "x".repeat(8192)
            )?;
            return Ok(ExitCode::SUCCESS);
        }
        if let Some(record) = std::env::args_os().nth(3) {
            let hold = PathBuf::from(record).with_extension("hold");
            let start = Instant::now();
            while hold.exists() && start.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        writeln!(std::io::stderr(), "package unavailable")?;
        return Ok(ExitCode::FAILURE);
    }

    let args: Vec<_> = std::env::args_os().collect();
    if let Some(output) = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--usage-response").then_some(&pair[1]))
    {
        return fake_usage_command(&args, output);
    }
    if let Some(output) = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--account-response").then_some(&pair[1]))
    {
        return fake_account_command(&args, output);
    }
    // A slow or failing start: `initialize` and `session/new` wait this long.
    let start_delay = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--start-delay-ms").then(|| pair[1].to_str()?.parse().ok())?)
        .map(Duration::from_millis);
    let fail_start = args.iter().any(|arg| arg == "--fail-start");
    if let Some(path) = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--pid-file").then_some(&pair[1]))
    {
        std::fs::write(path, std::process::id().to_string())?;
    }
    let turn_error = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--turn-error").then_some(&pair[1]));

    let turn_updates = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--turn-updates").then_some(&pair[1]));
    let turn_delay = args
        .windows(2)
        .find_map(|pair| {
            (pair[0] == "--turn-delay-ms")
                .then(|| pair[1].to_str()?.parse().ok())
                .flatten()
        })
        .map(Duration::from_millis);
    let record_rpc_path: Option<PathBuf> = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--record-rpc").then(|| PathBuf::from(&pair[1])))
        .or_else(|| std::env::var_os("ZAINO_FAKE_ACP_RECORD_RPC").map(PathBuf::from));
    let scenario = std::env::args()
        .skip_while(|arg| arg != "--scenario")
        .nth(1)
        .or_else(|| std::env::var("ZAINO_FAKE_ACP_SCENARIO").ok())
        .unwrap_or_else(|| "echo".to_owned());
    let bad_behavior = BadBehavior::from_id(&scenario);
    let ignore_stdin_eof = bad_behavior == Some(BadBehavior::IgnoresStdinEof)
        || args.iter().any(|arg| arg == "--ignore-stdin-eof");
    let ignore_cancel =
        scenario == "ignore_cancel" || args.iter().any(|arg| arg == "--ignore-cancel");
    let (tx, rx) = mpsc::channel::<Option<Value>>();

    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let reader = BufReader::new(stdin.lock());
        for line in reader.lines() {
            match line {
                Ok(raw) if raw.trim().is_empty() => {}
                Ok(raw) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && tx.send(Some(val)).is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if ignore_stdin_eof {
            // Hold the channel open so the agent keeps running without an owner.
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        drop(tx.send(None));
    });

    let stdout_handle = std::io::stdout();
    let mut stdout = stdout_handle.lock();
    let session_id = "fake-session-1".to_owned();
    let mut current_model = "fast".to_owned();
    let mut current_mode = "default".to_owned();
    let mut loaded = false;
    let mut bad_done = false;

    while let Ok(Some(msg)) = rx.recv() {
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = msg.get("id").cloned();
        let params = msg.get("params");
        if matches!(method, "initialize" | "session/new")
            && let Some(delay) = start_delay
        {
            std::thread::sleep(delay);
        }
        if method == "session/new" && fail_start {
            if let Some(req_id) = id {
                send_json(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {"code": -32000, "message": "synthetic start failure"}
                    }),
                )?;
            }
            continue;
        }

        match method {
            "initialize" => {
                if scenario == "require_plan"
                    && !msg["params"]["clientCapabilities"]["plan"].is_object()
                {
                    return Err("missing ACP plan capability".into());
                }
                let supports_load = scenario != "no_load_session";
                if let Some(req_id) = id {
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "protocolVersion": 1,
                                "agentCapabilities": {
                                    "loadSession": supports_load
                                }
                            }
                        }),
                    )?;
                }
            }
            "session/new" => {
                if let Some(path) = &record_rpc_path {
                    append_rpc_record(path, method, params.unwrap_or(&Value::Null))?;
                }
                if scenario == "auth_required" {
                    if let Some(req_id) = id {
                        send_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": {
                                    "code": -32000,
                                    "message": "Authentication required"
                                }
                            }),
                        )?;
                    }
                    continue;
                }
                let hold = PathBuf::from(".fake-acp-hold-new-session");
                if hold.exists() {
                    let waiting = PathBuf::from(".fake-acp-waiting-new-session");
                    std::fs::write(&waiting, b"waiting")?;
                    let deadline = Instant::now() + Duration::from_secs(15);
                    while hold.exists() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    drop(std::fs::remove_file(&waiting));
                }
                if let Some(req_id) = id {
                    let mut result = json!({"sessionId": session_id});
                    if scenario == "config_options" {
                        result["configOptions"] = config_options("fast");
                    }
                    if scenario == "model_mode" {
                        result["models"] = model_selection(
                            &current_model,
                            &[
                                ("fast", "Fast"),
                                ("deep", "Deep"),
                                ("unavailable", "Unavailable"),
                            ],
                        );
                        result["modes"] = mode_selection(&current_mode);
                    }
                    if let Some(behavior) = bad_behavior {
                        match behavior {
                            BadBehavior::ModelSwitchInvalidatesOption
                            | BadBehavior::RestoresSelectionsBeforePrompt
                            | BadBehavior::CommandChangesMode => {
                                result["configOptions"] =
                                    bad_config_options(behavior, &current_model, &current_mode);
                            }
                            BadBehavior::ReportsDifferentSelection => {
                                result["models"] = model_selection(
                                    &current_model,
                                    &[("fast", "Fast"), ("deep", "Deep")],
                                );
                                result["modes"] = mode_selection(&current_mode);
                            }
                            _ => {}
                        }
                    }
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0", "id": req_id, "result": result
                        }),
                    )?;
                }
            }
            "session/set_model" | "session/set_mode"
                if scenario == "model_mode"
                    || bad_behavior == Some(BadBehavior::ReportsDifferentSelection) =>
            {
                if let Some(req_id) = id {
                    let accepted = params.is_some_and(|params| {
                        params["sessionId"] == session_id
                            && match method {
                                "session/set_model" => {
                                    matches!(params["modelId"].as_str(), Some("fast" | "deep"))
                                }
                                _ => matches!(params["modeId"].as_str(), Some("default" | "plan")),
                            }
                    });
                    let mut reply = json!({"jsonrpc": "2.0", "id": req_id});
                    if accepted {
                        if bad_behavior == Some(BadBehavior::ReportsDifferentSelection) {
                            let update = if method == "session/set_model" {
                                json!({
                                    "sessionUpdate": "current_model_update",
                                    "currentModelId": current_model,
                                })
                            } else {
                                json!({
                                    "sessionUpdate": "current_mode_update",
                                    "currentModeId": current_mode,
                                })
                            };
                            send_session_update(&mut stdout, &session_id, &update)?;
                        } else if method == "session/set_model" {
                            if let Some(selected) =
                                params.and_then(|params| params["modelId"].as_str())
                            {
                                selected.clone_into(&mut current_model);
                            }
                        } else if let Some(selected) =
                            params.and_then(|params| params["modeId"].as_str())
                        {
                            selected.clone_into(&mut current_mode);
                        }
                        reply["result"] = json!({});
                    } else {
                        reply["error"] =
                            json!({"code": -32602, "message": "selection rejected by fake agent"});
                    }
                    send_json(&mut stdout, &reply)?;
                }
            }
            "session/set_config_option"
                if scenario == "config_options" || is_config_option_behavior(bad_behavior) =>
            {
                if let Some(req_id) = id {
                    let selected = params.and_then(|params| {
                        if params["sessionId"] != session_id {
                            return None;
                        }
                        let config_id = params["configId"].as_str()?;
                        let value = params["value"].as_str()?;
                        if config_id == "agent-model" && matches!(value, "fast" | "deep") {
                            return Some((true, value.to_owned()));
                        }
                        let behavior = bad_behavior?;
                        if is_config_option_behavior(Some(behavior))
                            && config_id == mode_option_id(behavior, &current_model)
                            && matches!(value, "default" | "plan")
                        {
                            return Some((false, value.to_owned()));
                        }
                        None
                    });
                    let mut reply = json!({"jsonrpc": "2.0", "id": req_id});
                    if let Some((is_model, value)) = selected {
                        if is_model {
                            value.clone_into(&mut current_model);
                            if bad_behavior == Some(BadBehavior::ModelSwitchInvalidatesOption)
                                && value == "deep"
                            {
                                "plan".clone_into(&mut current_mode);
                            }
                        } else {
                            value.clone_into(&mut current_mode);
                        }
                        let options = match bad_behavior {
                            Some(behavior) if is_config_option_behavior(Some(behavior)) => {
                                bad_config_options(behavior, &current_model, &current_mode)
                            }
                            _ => config_options(&current_model),
                        };
                        reply["result"] = json!({"configOptions": options});
                    } else {
                        reply["error"] =
                            json!({"code": -32602, "message": "invalid config option"});
                    }
                    send_json(&mut stdout, &reply)?;
                }
            }
            "session/load" => {
                if let Some(path) = &record_rpc_path {
                    append_rpc_record(path, method, params.unwrap_or(&Value::Null))?;
                }
                if scenario == "refresh_then_fail" {
                    replace_login()?;
                    return Ok(ExitCode::from(18));
                }
                if bad_behavior == Some(BadBehavior::ExitsDuringLoad) && take_once_marker(&args) {
                    return Ok(ExitCode::from(18));
                }
                loaded = true;
                if let Some(req_id) = id {
                    if scenario == "no_load_session" {
                        send_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": {
                                    "code": -32601,
                                    "message": "session/load is not supported"
                                }
                            }),
                        )?;
                    } else {
                        if scenario == "replay_on_load" {
                            send_update(&mut stdout, &session_id, "echo:original")?;
                        }
                        let mut result = json!({});
                        match scenario.as_str() {
                            "config_options" => {
                                result["configOptions"] = config_options(&current_model);
                            }
                            "model_mode" => {
                                result["models"] = model_selection(
                                    &current_model,
                                    &[
                                        ("fast", "Fast"),
                                        ("deep", "Deep"),
                                        ("unavailable", "Unavailable"),
                                    ],
                                );
                                result["modes"] = mode_selection(&current_mode);
                            }
                            "fast_only_resume" => {
                                result["models"] = model_selection("fast", &[("fast", "Fast")]);
                            }
                            _ => {
                                if let Some(behavior) = bad_behavior {
                                    match behavior {
                                        BadBehavior::ModelSwitchInvalidatesOption
                                        | BadBehavior::RestoresSelectionsBeforePrompt
                                        | BadBehavior::CommandChangesMode => {
                                            result["configOptions"] = bad_config_options(
                                                behavior,
                                                &current_model,
                                                &current_mode,
                                            );
                                        }
                                        BadBehavior::ReportsDifferentSelection => {
                                            result["models"] = model_selection(
                                                &current_model,
                                                &[("fast", "Fast"), ("deep", "Deep")],
                                            );
                                            result["modes"] = mode_selection(&current_mode);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        send_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": result
                            }),
                        )?;
                    }
                }
            }
            "session/prompt" => {
                if scenario == "text_only"
                    && params
                        .and_then(|p| p["prompt"].as_array())
                        .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "resource_link"))
                {
                    send_json(
                        &mut stdout,
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"unsupported content"}}),
                    )?;
                    continue;
                }
                if let Some([_, output]) = args.windows(2).find(|pair| pair[0] == "--record-prompt")
                {
                    std::fs::write(output, serde_json::to_vec(&params)?)?;
                }
                let prompt_text = extract_prompt_text(params);
                let Some(req_id) = id else {
                    continue;
                };
                if let Some(behavior) = bad_behavior {
                    let echo = format!("echo:{prompt_text}");
                    let stop_reason = match behavior {
                        BadBehavior::IgnoresCancel if !loaded => {
                            send_update(&mut stdout, &session_id, "holding open")?;
                            // Wait for the Daemon to stop this process. Cancels are ignored.
                            while let Ok(Some(_message)) = rx.recv() {}
                            return Ok(ExitCode::SUCCESS);
                        }
                        BadBehavior::WaitsForPermissionAfterCancel if !bad_done => {
                            bad_done = true;
                            send_update(&mut stdout, &session_id, "requesting permission")?;
                            send_permission_request(
                                &mut stdout,
                                &session_id,
                                9001,
                                "tc-1",
                                "Run shell command",
                            )?;
                            let decision = wait_for_permission_reply(&rx, 9001);
                            send_update(
                                &mut stdout,
                                &session_id,
                                &format!("permission:{decision}"),
                            )?;
                            if decision == "cancelled" {
                                "cancelled"
                            } else {
                                "end_turn"
                            }
                        }
                        BadBehavior::SendsUnknownRequest if !bad_done => {
                            bad_done = true;
                            let update = match check_acp_requests(
                                &mut stdout,
                                &rx,
                                &session_id,
                                "unknown_request",
                            ) {
                                Ok(()) => "acp-check:ok".to_owned(),
                                Err(detail) => format!("acp-check:fail:{detail}"),
                            };
                            send_update(&mut stdout, &session_id, &update)?;
                            "end_turn"
                        }
                        BadBehavior::SendsInvalidUtf8Line => {
                            if !bad_done {
                                bad_done = true;
                                std::io::Write::write_all(
                                    &mut stdout,
                                    b"\xff\xfe invalid-utf8-line-marker\n",
                                )?;
                                std::io::Write::flush(&mut stdout)?;
                            }
                            send_update(&mut stdout, &session_id, &echo)?;
                            "end_turn"
                        }
                        BadBehavior::SendsLineAboveLimit => {
                            if bad_done {
                                send_update(&mut stdout, &session_id, &echo)?;
                            } else {
                                bad_done = true;
                                let prefix = format!(
                                    r#"{{"jsonrpc":"2.0","id":7701,"method":"session/request_permission","params":{{"sessionId":"{session_id}","options":[{{"optionId":"allow_once","name":"Allow once"}}],"padding":""#
                                );
                                write_oversized_line(&mut stdout, &prefix, r#""}}"#)?;
                                let reply = next_check_reply(&rx, Duration::from_secs(5)).and_then(
                                    |reply| expect_error_reply(&reply, &json!(7701), -32600),
                                );
                                let update = match reply {
                                    Ok(()) => "oversized-reply:-32600".to_owned(),
                                    Err(detail) => format!("oversized-reply:fail:{detail}"),
                                };
                                send_update(&mut stdout, &session_id, &update)?;
                            }
                            "end_turn"
                        }
                        BadBehavior::ClosesStdoutAndLives => {
                            if !bad_done && !loaded {
                                close_stdout()?;
                                loop {
                                    std::thread::sleep(Duration::from_secs(60));
                                }
                            }
                            send_update(&mut stdout, &session_id, &echo)?;
                            "end_turn"
                        }
                        BadBehavior::ExitsDuringTurn => {
                            if !bad_done && !loaded {
                                return Ok(ExitCode::from(17));
                            }
                            send_update(&mut stdout, &session_id, &echo)?;
                            "end_turn"
                        }
                        BadBehavior::SendsUpdateAfterTurnEnd if !bad_done => {
                            bad_done = true;
                            send_update(&mut stdout, &session_id, "before end")?;
                            send_json(
                                &mut stdout,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": {"stopReason": "end_turn"}
                                }),
                            )?;
                            send_update(&mut stdout, &session_id, "after end")?;
                            continue;
                        }
                        BadBehavior::RestoresSelectionsBeforePrompt => {
                            send_update(&mut stdout, &session_id, &echo)?;
                            send_update(
                                &mut stdout,
                                &session_id,
                                &format!("state:model={current_model} mode={current_mode}"),
                            )?;
                            "end_turn"
                        }
                        BadBehavior::CommandChangesMode => {
                            "plan".clone_into(&mut current_mode);
                            send_session_update(
                                &mut stdout,
                                &session_id,
                                &json!({
                                    "sessionUpdate": "current_mode_update",
                                    "currentModeId": current_mode,
                                }),
                            )?;
                            send_update(&mut stdout, &session_id, &echo)?;
                            "end_turn"
                        }
                        BadBehavior::IgnoresCancel
                        | BadBehavior::WaitsForPermissionAfterCancel
                        | BadBehavior::SendsUnknownRequest
                        | BadBehavior::ExitsDuringLoad
                        | BadBehavior::SendsUpdateAfterTurnEnd
                        | BadBehavior::IgnoresStdinEof
                        | BadBehavior::ModelSwitchInvalidatesOption
                        | BadBehavior::ReportsDifferentSelection => {
                            send_update(&mut stdout, &session_id, &echo)?;
                            "end_turn"
                        }
                    };
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {"stopReason": stop_reason}
                        }),
                    )?;
                    continue;
                }
                match scenario.as_str() {
                    "invalid_utf8_line" => {
                        use std::io::Write as _;
                        stdout.write_all(b"\xff\xfe invalid-utf8-line-marker\n")?;
                        stdout.flush()?;
                    }
                    "oversized_line" => {
                        write_oversized_line(
                            &mut stdout,
                            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-session-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"oversized-marker"#,
                            r#""}}}}"#,
                        )?;
                    }
                    "oversized_request" => {
                        let prefix = format!(
                            r#"{{"jsonrpc":"2.0","id":7701,"method":"session/request_permission","params":{{"sessionId":"{session_id}","options":[{{"optionId":"allow_once","name":"Allow once"}}],"padding":""#
                        );
                        write_oversized_line(&mut stdout, &prefix, r#""}}"#)?;
                        let reply = next_check_reply(&rx, Duration::from_secs(5))?;
                        expect_error_reply(&reply, &json!(7701), -32600)?;
                        send_update(&mut stdout, &session_id, "oversized-reply:-32600")?;
                        send_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {"stopReason": "end_turn"}
                            }),
                        )?;
                        continue;
                    }
                    "oversized_response" => {
                        let prefix = format!(
                            r#"{{"jsonrpc":"2.0","id":{req_id},"result":{{"stopReason":"end_turn","padding":""#
                        );
                        write_oversized_line(&mut stdout, &prefix, r#""}}"#)?;
                        // Keep running so only the dropped response settles the prompt.
                        while let Ok(Some(_message)) = rx.recv() {}
                        return Ok(ExitCode::SUCCESS);
                    }
                    "oversized_response_unknown" => {
                        let prefix = format!(
                            r#"{{"jsonrpc":"2.0","id":"unknown-{req_id}","result":{{"stopReason":"end_turn","padding":""#
                        );
                        write_oversized_line(&mut stdout, &prefix, r#""}}"#)?;
                        // Keep running so only the closed connection ends the Session.
                        while let Ok(Some(_message)) = rx.recv() {}
                        return Ok(ExitCode::SUCCESS);
                    }
                    _ => {}
                }
                if ignore_cancel && !loaded {
                    send_update(&mut stdout, &session_id, "holding open")?;
                    // Wait for the Daemon to stop this process. Cancels are ignored.
                    while let Ok(Some(_message)) = rx.recv() {}
                    return Ok(ExitCode::SUCCESS);
                }
                if scenario == "background_child" {
                    spawn_background_child(&args)?;
                }
                if let Some(delay) = turn_delay {
                    std::thread::sleep(delay);
                }
                if let Some(path) = turn_error {
                    let error: Value = serde_json::from_slice(&std::fs::read(path)?)?;
                    send_json(
                        &mut stdout,
                        &json!({"jsonrpc":"2.0", "id":req_id, "error":error}),
                    )?;
                    continue;
                }

                if let Some(path) = turn_updates {
                    let updates: Vec<Value> = serde_json::from_slice(&std::fs::read(path)?)?;
                    for update in updates {
                        send_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {"sessionId": session_id, "update": update}
                            }),
                        )?;
                    }
                }

                let stop_reason = match scenario.as_str() {
                    _ if prompt_text == "replace_login" => {
                        replace_login()?;
                        send_update(&mut stdout, &session_id, "login replaced")?;
                        "end_turn"
                    }
                    "clean_exit" => {
                        use std::io::Write as _;
                        writeln!(std::io::stderr(), "clean diagnostic")?;
                        return Ok(ExitCode::SUCCESS);
                    }
                    "close_stdout" => {
                        close_stdout()?;
                        loop {
                            std::thread::sleep(Duration::from_secs(60));
                        }
                    }
                    "crash" => {
                        use std::io::Write as _;
                        let mut stderr = std::io::stderr().lock();
                        for _ in 0..256 {
                            stderr.write_all(&[b'x'; 4096])?;
                        }
                        writeln!(stderr, "discarded suffix")?;
                        writeln!(stderr, "{}", std::env::var("ZAINO_FAKE_TEST_ENV_KEY")?)?;
                        writeln!(stderr, "Bearer synthetic123456789")?;
                        writeln!(stderr, "connection refused\x1b")?;
                        send_update(&mut stdout, &session_id, "about to crash")?;
                        return Ok(ExitCode::from(42));
                    }
                    "slow_reply" => {
                        let cancelled_early = wait_or_cancel(&rx, Duration::from_millis(250));
                        if cancelled_early {
                            "cancelled"
                        } else {
                            send_update(&mut stdout, &session_id, "working...")?;
                            if wait_or_cancel(&rx, Duration::from_millis(250)) {
                                "cancelled"
                            } else {
                                "end_turn"
                            }
                        }
                    }
                    "hold_open" | "orchestration"
                        if (scenario == "hold_open" && !(ignore_cancel && loaded))
                            || matches!(
                                prompt_text.as_str(),
                                "wait for child" | "fail after child"
                            ) =>
                    {
                        send_update(&mut stdout, &session_id, "holding open")?;
                        while let Ok(Some(next_msg)) = rx.recv() {
                            if next_msg.get("method").and_then(Value::as_str)
                                == Some("session/cancel")
                            {
                                break;
                            }
                        }
                        if prompt_text == "fail after child" {
                            send_json(
                                &mut stdout,
                                &json!({"jsonrpc":"2.0","id":req_id,"error":{"code":-32603,"message":"turn failed"}}),
                            )?;
                            continue;
                        }
                        "cancelled"
                    }
                    "permission_allow_deny" => {
                        send_update(&mut stdout, &session_id, "requesting permission")?;
                        let perm_id = 9001;
                        send_permission_request(
                            &mut stdout,
                            &session_id,
                            perm_id,
                            "tc-1",
                            "Run shell command",
                        )?;

                        let decision = wait_for_permission_reply(&rx, perm_id);
                        if decision == "cancelled" {
                            "cancelled"
                        } else {
                            send_update(
                                &mut stdout,
                                &session_id,
                                &format!("permission:{decision}"),
                            )?;
                            "end_turn"
                        }
                    }
                    "permission_answer" => {
                        send_update(&mut stdout, &session_id, "requesting permission")?;
                        let perm_id = 9001;
                        send_permission_request(
                            &mut stdout,
                            &session_id,
                            perm_id,
                            "tc-1",
                            "Run shell command",
                        )?;
                        let (decision, replies, order) =
                            wait_for_permission_and_cancel(&rx, perm_id);
                        send_update(
                            &mut stdout,
                            &session_id,
                            &format!("permission:{decision} replies:{replies} order:{order}"),
                        )?;
                        if decision == "cancelled" {
                            "cancelled"
                        } else {
                            "end_turn"
                        }
                    }
                    "permission_after_cancel" => {
                        send_update(&mut stdout, &session_id, "holding open")?;
                        while let Ok(Some(next_msg)) = rx.recv() {
                            if next_msg.get("method").and_then(Value::as_str)
                                == Some("session/cancel")
                            {
                                break;
                            }
                        }
                        send_permission_request(
                            &mut stdout,
                            &session_id,
                            9001,
                            "tc-1",
                            "Run shell command",
                        )?;
                        let decision = wait_for_permission_reply(&rx, 9001);
                        send_update(&mut stdout, &session_id, &format!("permission:{decision}"))?;
                        "cancelled"
                    }
                    "permission_then_end_turn" | "permission_then_fail_turn" => {
                        send_update(&mut stdout, &session_id, "requesting permission")?;
                        send_permission_request(
                            &mut stdout,
                            &session_id,
                            9001,
                            "tc-1",
                            "Run shell command",
                        )?;
                        "end_turn"
                    }
                    "flood" => {
                        for idx in 1..=1000 {
                            send_update(&mut stdout, &session_id, &format!("chunk-{idx}"))?;
                        }
                        // `hold` keeps the turn open for a test that stops the Daemon.
                        if prompt_text.ends_with("hold") {
                            while let Ok(Some(next_msg)) = rx.recv() {
                                if next_msg.get("method").and_then(Value::as_str)
                                    == Some("session/cancel")
                                {
                                    break;
                                }
                            }
                        }
                        "end_turn"
                    }
                    scenario @ ("unknown_request"
                    | "unknown_notification"
                    | "invalid_permission") => {
                        let update =
                            match check_acp_requests(&mut stdout, &rx, &session_id, scenario) {
                                Ok(()) => "acp-check:ok".to_owned(),
                                Err(detail) => format!("acp-check:fail:{detail}"),
                            };
                        send_update(&mut stdout, &session_id, &update)?;
                        "end_turn"
                    }
                    "multi_chunk" => {
                        for idx in 1..=5 {
                            send_update(&mut stdout, &session_id, &format!("chunk-{idx}"))?;
                            if wait_or_cancel(&rx, Duration::from_millis(30)) {
                                send_json(
                                    &mut stdout,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req_id,
                                        "result": { "stopReason": "cancelled" }
                                    }),
                                )?;
                                return Ok(ExitCode::SUCCESS);
                            }
                        }
                        "end_turn"
                    }
                    _ => {
                        let reply = match scenario.as_str() {
                            "model_mode" => format!(
                                "echo:{prompt_text} model={current_model} mode={current_mode}"
                            ),
                            "config_options" | "fast_only_resume" => {
                                format!("echo:{prompt_text} model={current_model}")
                            }
                            _ => format!("echo:{prompt_text}"),
                        };
                        send_update(&mut stdout, &session_id, &reply)?;
                        "end_turn"
                    }
                };

                if scenario == "permission_then_fail_turn" {
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {"code": -32603, "message": "turn failed"}
                        }),
                    )?;
                } else {
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "stopReason": stop_reason
                            }
                        }),
                    )?;
                }
                if matches!(
                    scenario.as_str(),
                    "permission_then_end_turn" | "permission_then_fail_turn"
                ) {
                    let decision = wait_for_permission_reply(&rx, 9001);
                    send_update(&mut stdout, &session_id, &format!("permission:{decision}"))?;
                }
                if scenario == "permission_after_turn" {
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0", "id": 9002, "method": "session/request_permission",
                            "params": {"sessionId":session_id, "options":[
                                {"optionId":"allow_once","name":"Allow once","kind":"allow_once"}
                            ]}
                        }),
                    )?;
                    let decision = wait_for_permission_reply(&rx, 9002);
                    send_update(&mut stdout, &session_id, &format!("permission:{decision}"))?;
                }
            }
            "session/cancel" => {}
            _ => {
                if let Some(req_id) = id {
                    send_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32601,
                                "message": format!("unknown method: {method}")
                            }
                        }),
                    )?;
                }
            }
        }
    }

    Ok(ExitCode::SUCCESS)
}

/// Spawns a detached background grandchild and records its PID for a containment test.
#[expect(
    clippy::disallowed_methods,
    reason = "Fake agent publishes the background child PID through a temporary file"
)]
fn spawn_background_child(args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    use std::process::{Command, Stdio};

    let pid_path = match args
        .windows(2)
        .find_map(|pair| (pair[0] == "--background-pid").then_some(pair[1].clone()))
        .or_else(|| std::env::var_os("ZAINO_FAKE_ACP_BACKGROUND_PID"))
    {
        Some(path) => PathBuf::from(path),
        None => return Err(std::io::Error::other("missing --background-pid").into()),
    };
    let child = Command::new(std::env::current_exe()?)
        .arg("--background-child-sleep")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = child.id().to_string();
    if let Some(parent) = pid_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = pid_path.with_extension("tmp");
    std::fs::write(&temp, pid)?;
    std::fs::rename(&temp, &pid_path)?;
    drop(child);
    Ok(())
}

fn fake_usage_command(
    args: &[std::ffi::OsString],
    path: &std::ffi::OsStr,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    use std::io::Write as _;

    if !args.ends_with(&["-p", "/usage", "--output-format", "json"].map(std::ffi::OsString::from)) {
        return Ok(ExitCode::FAILURE);
    }
    let payload = std::fs::read(path)?;
    std::io::stdout().write_all(&payload)?;
    Ok(ExitCode::SUCCESS)
}

fn fake_account_command(
    args: &[std::ffi::OsString],
    path: &std::ffi::OsStr,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    use std::io::Write as _;

    if !args.ends_with(&["auth", "status", "--json"].map(std::ffi::OsString::from)) {
        return Ok(ExitCode::FAILURE);
    }
    if let Some(var) = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--forbid-env").then_some(&pair[1]))
        && std::env::var_os(var).is_some()
    {
        return Ok(ExitCode::FAILURE);
    }
    let payload = std::fs::read(path)?;
    std::io::stdout().write_all(&payload)?;
    Ok(ExitCode::SUCCESS)
}

fn send_check(stdout: &mut impl std::io::Write, value: &Value) -> Result<(), String> {
    send_json(stdout, value).map_err(|err| err.to_string())
}

#[expect(clippy::disallowed_methods, reason = "Fake agent process timing")]
fn next_check_reply(
    rx: &mpsc::Receiver<Option<Value>>,
    timeout: Duration,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err("timed out waiting for daemon reply".to_owned());
        };
        match rx.recv_timeout(remaining) {
            Ok(Some(msg)) if msg.get("method").is_none() => return Ok(msg),
            Ok(Some(_)) => {}
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("connection closed before reply".to_owned());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err("timed out waiting for daemon reply".to_owned());
            }
        }
    }
}

fn expect_error_reply(
    reply: &Value,
    expected_id: &Value,
    expected_code: i64,
) -> Result<(), String> {
    if reply.get("id") != Some(expected_id) {
        return Err(format!("expected reply id {expected_id}, got {reply}"));
    }
    let code = reply.pointer("/error/code").and_then(Value::as_i64);
    if code != Some(expected_code) {
        return Err(format!("expected error code {expected_code}, got {reply}"));
    }
    Ok(())
}

fn check_acp_requests(
    stdout: &mut impl std::io::Write,
    rx: &mpsc::Receiver<Option<Value>>,
    session_id: &str,
    scenario: &str,
) -> Result<(), String> {
    let timeout = Duration::from_secs(5);
    match scenario {
        "unknown_request" => {
            send_check(
                stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 7001,
                    "method": "fs/read_text_file",
                    "params": {
                        "sessionId": session_id,
                        "path": "/do-not-log-params-marker"
                    }
                }),
            )?;
            let reply = next_check_reply(rx, timeout)?;
            expect_error_reply(&reply, &json!(7001), -32601)?;

            send_check(
                stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": "string-request-id",
                    "method": "terminal/create",
                    "params": {"sessionId": session_id}
                }),
            )?;
            let reply = next_check_reply(rx, timeout)?;
            expect_error_reply(&reply, &json!("string-request-id"), -32601)?;
        }
        "unknown_notification" => {
            send_check(
                stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "fs/did_change",
                    "params": {
                        "sessionId": session_id,
                        "marker": "notification-param"
                    }
                }),
            )?;
            send_check(
                stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 7101,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": session_id,
                        "options": "not-an-array"
                    }
                }),
            )?;
            let reply = next_check_reply(rx, timeout)?;
            expect_error_reply(&reply, &json!(7101), -32602)?;
        }
        "invalid_permission" => {
            send_check(
                stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 7201,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": session_id,
                        "options": "not-an-array"
                    }
                }),
            )?;
            let reply = next_check_reply(rx, timeout)?;
            expect_error_reply(&reply, &json!(7201), -32602)?;
        }
        other => return Err(format!("unknown ACP check scenario: {other}")),
    }
    Ok(())
}

#[expect(clippy::disallowed_methods, reason = "Fake agent process timing")]
fn wait_or_cancel(rx: &mpsc::Receiver<Option<Value>>, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        match rx.recv_timeout(remaining) {
            Ok(Some(msg)) => {
                if msg.get("method").and_then(Value::as_str) == Some("session/cancel") {
                    return true;
                }
            }
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            Err(mpsc::RecvTimeoutError::Timeout) => return false,
        }
    }
}

fn send_permission_request(
    stdout: &mut impl std::io::Write,
    session_id: &str,
    request_id: i64,
    tool_call_id: &str,
    title: &str,
) -> std::io::Result<()> {
    send_json(
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {
                    "toolCallId": tool_call_id,
                    "title": title
                },
                "options": [
                    {
                        "optionId": "allow_once",
                        "name": "Allow once",
                        "kind": "allow_once"
                    },
                    {
                        "optionId": "reject_once",
                        "name": "Deny",
                        "kind": "reject_once"
                    }
                ]
            }
        }),
    )
}

fn permission_outcome(msg: &Value, expected_id: i64) -> Option<String> {
    if msg.get("id").and_then(Value::as_i64) != Some(expected_id) {
        return None;
    }
    let outcome = msg.get("result").and_then(|r| r.get("outcome"));
    if let Some(option_id) = outcome
        .and_then(|o| o.get("optionId"))
        .and_then(Value::as_str)
    {
        return Some(option_id.to_owned());
    }
    Some(
        outcome
            .and_then(|o| o.get("outcome"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
    )
}

#[expect(clippy::disallowed_methods, reason = "Fake agent process timing")]
fn wait_for_permission_and_cancel(
    rx: &mpsc::Receiver<Option<Value>>,
    expected_id: i64,
) -> (String, usize, &'static str) {
    let mut decision = None;
    let mut replies = 0_usize;
    let mut cancelled = false;
    let mut first = None;
    while let Ok(Some(msg)) = rx.recv() {
        if msg.get("method").and_then(Value::as_str) == Some("session/cancel") {
            cancelled = true;
            if first.is_none() {
                first = Some("cancel_before_permission");
            }
            if decision.is_some() {
                break;
            }
            continue;
        }
        if let Some(outcome) = permission_outcome(&msg, expected_id) {
            replies += 1;
            if decision.is_none() {
                decision = Some(outcome);
                if first.is_none() {
                    first = Some("permission_before_cancel");
                }
            }
            if cancelled {
                break;
            }
        }
    }
    // Give a duplicate answer a chance to arrive after both messages.
    let deadline = Instant::now() + Duration::from_millis(100);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(remaining) {
            Ok(Some(msg)) => {
                if permission_outcome(&msg, expected_id).is_some() {
                    replies += 1;
                }
            }
            Ok(None)
            | Err(mpsc::RecvTimeoutError::Disconnected | mpsc::RecvTimeoutError::Timeout) => {
                break;
            }
        }
    }
    let order = if cancelled && decision.is_some() {
        first.unwrap_or("unknown")
    } else {
        "missing"
    };
    (
        decision.unwrap_or_else(|| "disconnected".to_owned()),
        replies,
        order,
    )
}

fn wait_for_permission_reply(rx: &mpsc::Receiver<Option<Value>>, expected_id: i64) -> String {
    while let Ok(Some(msg)) = rx.recv() {
        if let Some(outcome) = permission_outcome(&msg, expected_id) {
            return outcome;
        }
    }
    "disconnected".to_owned()
}

fn take_once_marker(args: &[std::ffi::OsString]) -> bool {
    let Some(path) = args
        .windows(2)
        .find_map(|pair| (pair[0] == "--once-marker").then_some(&pair[1]))
    else {
        return true;
    };
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .is_ok()
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(_) => ExitCode::FAILURE,
    }
}
