use std::io;
use std::os::windows::io::AsHandle as _;
use std::os::windows::process::CommandExt as _;
use std::process::{Child, Command};

use win32job::{Job, JobError};

pub(super) fn spawn(
    cmd: &mut Command,
    job: Job,
    assign: impl FnOnce(&Job, &Child) -> Result<(), JobError>,
) -> io::Result<(Child, Job)> {
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // The probe can launch descendants on its first instruction. Windows
    // must assign the suspended process before any of its code can run.
    let mut child = cmd
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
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
