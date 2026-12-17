use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_daemon::{
    ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR, ENV_ROLE,
    ENV_STORE_DIR,
};

mod approval;
mod atomic_write;
mod env_vars;
mod links;
#[cfg(any(unix, windows))]
pub(super) mod permissions;
mod targets;

pub(super) fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
        .env(ENV_HOME, tmp.path())
        .env(ENV_CONFIG_DIR, tmp.path().join("config"))
        .env(ENV_DATA_DIR, tmp.path().join("data"));
    cmd
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

#[cfg(windows)]
pub(crate) fn decode_ps_encoded_command(wrapped: &str) -> Result<String, String> {
    use base64::Engine as _;

    let b64 = wrapped
        .strip_prefix("powershell.exe -NoProfile -NonInteractive -EncodedCommand ")
        .ok_or_else(|| format!("missing PowerShell -EncodedCommand prefix: {wrapped}"))?;
    let utf16_le = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|err| format!("invalid base64: {err}"))?;
    let (chunks, rem) = utf16_le.as_chunks::<2>();
    if !rem.is_empty() {
        return Err(format!("odd UTF-16LE byte count: {}", utf16_le.len()));
    }
    let units: Vec<u16> = chunks
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    String::from_utf16(&units).map_err(|err| format!("invalid UTF-16LE: {err}"))
}
