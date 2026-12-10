//! Minimal external-editor seam for the Phase 1 Client.
//!
//! The shared configurable editor launcher from the Settings work replaces this module. Until
//! then, open Store paths with the operating system handler and treat launcher failures as errors.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Opens `path` in the operating system's default editor handler.
///
/// Non-zero exits and timeouts are errors. Every error path kills and reaps the child process.
pub(crate) fn open_in_editor(path: &Path) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(program)
        .arg(path)
        .spawn()
        .map_err(|err| err.to_string())?;

    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) if cfg!(windows) && status.code() == Some(1) => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!("editor launcher exited with {status}"));
            }
            Ok(None) if Instant::now() >= deadline => {
                drop(child.kill());
                drop(child.wait());
                return Err("editor launcher timed out".to_owned());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(err) => {
                drop(child.kill());
                drop(child.wait());
                return Err(err.to_string());
            }
        }
    }
}
