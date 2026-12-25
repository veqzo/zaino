//! Kill-on-close Windows Job Object helpers shared by `git` and Harness subprocesses.
//!
//! Windows has no process-group kill for process trees. A Job Object with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` terminates every process in the job when its last
//! handle closes, including when the owning Daemon process is killed. The child is created
//! suspended, assigned to the job, and only then resumed so it cannot start descendants
//! outside the job.

use std::io;
use std::os::windows::io::AsHandle as _;
use std::os::windows::process::CommandExt as _;
use std::process::{Child, Command};

use win32job::{Job, JobError};

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Creates a Job Object whose last handle close terminates every process in the job.
pub(crate) fn create_kill_on_close() -> io::Result<Job> {
    let mut info = win32job::ExtendedLimitInfo::new();
    info.limit_kill_on_job_close();
    Job::create_with_limit_info(&info).map_err(|err| {
        io::Error::other(format!(
            "failed to create Windows Job Object: {}",
            io::Error::from(err)
        ))
    })
}

/// Spawns `cmd` suspended, assigns it to `job`, then resumes it.
pub(crate) fn spawn(
    cmd: &mut Command,
    job: Job,
    assign: impl FnOnce(&Job, &Child) -> Result<(), JobError>,
) -> io::Result<(Child, Job)> {
    spawn_with_flags(cmd, job, 0, assign)
}

/// Like [`spawn`], keeping `extra_creation_flags` on the child process.
pub(crate) fn spawn_with_flags(
    cmd: &mut Command,
    job: Job,
    extra_creation_flags: u32,
    assign: impl FnOnce(&Job, &Child) -> Result<(), JobError>,
) -> io::Result<(Child, Job)> {
    // The child can launch descendants on its first instruction. Windows
    // must assign the suspended process before any of its code can run.
    let mut child = cmd
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW | extra_creation_flags)
        .spawn()?;
    let started = assign(&job, &child)
        .map_err(|err| {
            io::Error::other(format!(
                "failed to assign child to Windows Job Object: {}",
                io::Error::from(err)
            ))
        })
        .and_then(|()| process_wrap::std::resume_process(child.as_handle()));
    if let Err(err) = started {
        // A failed assignment leaves the child outside the job. Terminate it
        // directly as well as closing the job, then wait for its exit.
        drop(job);
        if let Err(cleanup_err) = child.kill() {
            tracing::debug!(?cleanup_err, "failed to kill suspended child");
        }
        if let Err(cleanup_err) = child.wait() {
            tracing::debug!(?cleanup_err, "failed to reap suspended child");
        }
        return Err(err);
    }

    Ok((child, job))
}
