//! Keeps the memory of a long Session history from staying resident.
//!
//! glibc gives each thread its own malloc arena and keeps what a request freed
//! there. With one arena, the memory goes back to the OS. glibc reads the limit
//! only at process start, so `serve` runs its own program again with it.

use std::process::Command;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LIMIT: &str = "MALLOC_ARENA_MAX";
/// Set when the Daemon set [`LIMIT`], not the user.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const OWN: &str = "ZAINO_ARENA_LIMITED";

/// Replaces this process with one that has one arena. Call it before any other
/// work. A limit that the user set stays. On failure the Daemon runs without it.
pub(crate) fn limit() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::os::unix::process::CommandExt as _;

        if std::env::var_os(LIMIT).is_some() {
            return;
        }
        let error = match std::env::current_exe() {
            Ok(program) => {
                let mut args = std::env::args_os();
                let mut command = Command::new(program);
                if let Some(name) = args.next() {
                    command.arg0(name);
                }
                command.args(args).env(LIMIT, "1").env(OWN, "1").exec()
            }
            Err(error) => error,
        };
        tracing::warn!(%error, "cannot limit malloc arenas; freed memory can stay resident");
    }
}

/// Keeps the Daemon's own limit away from a Harness and the tools it runs.
pub(crate) fn restore(command: &mut Command) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os(OWN).is_some() {
        command.env_remove(LIMIT).env_remove(OWN);
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = command;
}

pub(crate) fn child(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_remove("ZAINO_RELAY_TOKEN");
    command
}

pub(crate) fn async_child(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    child(program).into()
}
