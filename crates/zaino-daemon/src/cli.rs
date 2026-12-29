//! CLI argument parsing and command dispatch for `zaino-daemon`.

use std::ffi::OsString;
use std::io::{BufRead, IsTerminal as _, Write};
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand, ValueEnum};
use thiserror::Error;
use zaino_config::{
    LocalSettings, MachineName, MachineNameError, RemoteUrlError, StoreError, init_store,
    validate_remote_url,
};
use zaino_harness::Harness;
use zaino_protocol::escape_terminal_text;

use crate::generate::approval::{ApproveOutcome, approve_with_details, is_workspace_script};
use crate::generate::{
    GenerateError, GenerateOptions, GenerateReport, run_generate_with_options,
    run_generate_with_prompt,
};
use crate::identity::{
    MachineIdentityError, load_local_settings, normalize_machine_role, read_env_machine,
    read_env_role, resolve_machine_identity, resolve_machine_role, save_local_settings,
};
use crate::import::{
    ImportError, NonInteractiveSecretPrompter, TerminalSecretPrompter, adopt_into_source,
    import_path, run_import_with_options,
};
use crate::package::{
    PackageAddOptions, PackageError, PackageUpdateOptions, UpstreamStatus, add_package,
    list_packages, remove_package, update_packages,
};
use crate::paths::{DaemonPathError, DaemonPaths, display_path};
use crate::server::{ServerError, resolve_bind_addr, run_serve};
use crate::status::{
    EffectiveConfigRequest, LiveMcpProber, StatusError, evaluate_effective_config,
    format_effective_config,
};
use crate::sync::{SyncError, run_sync};

#[derive(Debug, Parser)]
#[command(name = "zaino-daemon", version, about = "Zaino Daemon CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum RelayCommand {
    Revoke {
        #[arg(allow_hyphen_values = true)]
        client: String,
    },
    List,
    Pair,
}

#[derive(Debug, Subcommand)]
enum Command {
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
    /// Forward WebSocket frames over SSH stdio to the loopback Daemon.
    Bridge,
    /// Initialize the Store and Machine-local Daemon configuration.
    Init {
        /// Unique name for this Machine.
        #[arg(long)]
        machine: String,
        /// Optional git remote URL for Store synchronization.
        #[arg(long)]
        remote: Option<String>,
        /// Optional Machine Role used by `generate`; empty or `Default` clears it
        /// (overridden by `ZAINO_ROLE`).
        #[arg(long)]
        role: Option<String>,
    },
    /// Generate native Harness Agent config from the Store.
    Generate {
        /// Overwrite drifted or unmanaged native target file(s) with the Store version.
        #[arg(long = "overwrite", value_name = "PATH")]
        overwrite: Vec<PathBuf>,
    },
    /// List or approve pending native commands on this Machine.
    Approve {
        /// List all pending commands except Workspace scripts, then approve the listed
        /// commands after confirmation.
        #[arg(long, conflicts_with = "ids")]
        all: bool,
        /// Skip the confirmation of `--all`. Required without a terminal.
        #[arg(long, requires = "all")]
        yes: bool,
        /// Approve the given pending command IDs.
        #[arg(value_name = "ID")]
        ids: Vec<String>,
    },
    #[command(about = format!("Import existing native {} Agent config into the Store", Harness::ALL.map(import_help_name).join(" and ")))]
    Import {
        /// Optional path to a single native file to import into the Store.
        path: Option<PathBuf>,
        /// Skip interactive secret confirmation prompts (omits detected secrets safely).
        #[arg(long)]
        non_interactive: bool,
        /// Overwrite existing Store files that differ from imported native configs.
        #[arg(long)]
        force: bool,
        /// Write a drifted native file back to its sole recorded Store source.
        #[arg(long, requires = "path", conflicts_with = "force")]
        into_source: bool,
    },
    /// Manage vendored Skill packages in the Store.
    Package {
        /// Skill package subcommand.
        #[command(subcommand)]
        command: PackageCommand,
    },
    /// Inspect Effective config for a directory and Harness.
    Status {
        /// Target directory to inspect.
        dir: PathBuf,
        #[arg(long, value_enum, help = format!("Target Harness ({})", Harness::ALL.map(|harness| format!("`{harness}`")).join(" or ")))]
        harness: HarnessArg,
        /// Optional Role to inspect. Defaults to the Machine Role; `Default` previews the shared
        /// Default config.
        #[arg(long)]
        role: Option<String>,
        /// Probe MCP servers from untrusted Project/ancestor `.mcp.json` files.
        #[arg(long)]
        probe_project_mcp: bool,
    },
    /// Start the long-running WebSocket JSON-RPC 2.0 server.
    Serve {
        /// Optional bind address (`<ip>` or `<ip>:<port>`, defaults to `ZAINO_BIND` or `127.0.0.1:7432`).
        #[arg(long)]
        bind: Option<String>,
        /// Allow binding plaintext `ws://` to a non-loopback IP (requires an SSH tunnel or TLS proxy).
        #[arg(long)]
        allow_remote_bind: bool,
    },
    /// Commit, pull --rebase, push, and generate native Harness Agent config.
    Sync,
}

fn import_help_name(harness: Harness) -> String {
    let name = harness.display_name();
    if name == harness.as_str() {
        format!("`{name}`")
    } else {
        name.to_owned()
    }
}

mod harness_arg;
use harness_arg::HarnessArg;

#[derive(Debug, Subcommand)]
enum PackageCommand {
    /// Install a Skill package from a git repository into the Store.
    Add {
        /// Git repository URL or local path. UNC paths are refused.
        repo: String,
        /// Optional branch, tag, or commit ref to pin.
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Optional skill path(s) or name(s) to vendor (defaults to all skills).
        #[arg(long = "skill")]
        skills: Vec<String>,
    },
    /// List installed Skill packages, local patch stats, and upstream update status.
    List,
    /// Update one or all installed Skill packages via three-way merge.
    Update {
        /// Optional package name to update (defaults to all installed packages).
        name: Option<String>,
        /// Optional new ref to switch to (requires specifying package name).
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Write conflict markers into Store files instead of aborting on conflict.
        #[arg(long)]
        write_conflicts: bool,
    },
    /// Remove an installed Skill package, its patches, vendored skills, and notice entry.
    Remove {
        /// Installed package name to remove.
        name: String,
        /// Remove modified or unverified skills anyway.
        #[arg(long)]
        force: bool,
    },
}

/// Errors returned by `zaino-daemon` CLI commands.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// CLI argument parsing failed.
    #[error(transparent)]
    Args(#[from] clap::Error),
    /// Resolving Store or OS directories failed.
    #[error(transparent)]
    Paths(#[from] DaemonPathError),
    /// Resolving or persisting Machine identity failed.
    #[error(transparent)]
    Identity(#[from] MachineIdentityError),
    /// Initializing the plain-text Store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Validating the `--machine` argument failed.
    #[error(transparent)]
    InvalidMachine(#[from] MachineNameError),
    /// Validating the `--remote` argument failed.
    #[error(transparent)]
    InvalidRemote(#[from] RemoteUrlError),
    /// `approve --all` ran without a terminal and without `--yes`.
    #[error(
        "`approve --all` needs a terminal to confirm the commands; review them with `zaino-daemon approve`, then pass their IDs or `--all --yes`"
    )]
    ApproveNeedsConfirmation,
    /// Writing CLI output failed.
    #[error("failed to write CLI output: {0}")]
    Output(#[from] std::io::Error),
    /// Generating native Agent config failed.
    #[error(transparent)]
    Generate(#[from] GenerateError),
    /// Importing native Agent config failed.
    #[error(transparent)]
    Import(#[from] ImportError),
    /// Skill package operation failed.
    #[error(transparent)]
    Package(#[from] PackageError),
    /// Evaluating Effective config failed.
    #[error(transparent)]
    Status(#[from] StatusError),
    /// The SSH Bridge failed.
    #[error("bridge failed: {0}")]
    Bridge(anyhow::Error),
    /// WebSocket server failed to start or run.
    #[error(transparent)]
    Serve(#[from] ServerError),
    /// Synchronizing the Store across Machines failed.
    #[error(transparent)]
    Sync(#[from] SyncError),
    /// One or more structured entries failed due to missing `${VAR}` environment variables.
    #[error("generation failed for {count} entry/entries due to missing environment variables")]
    GenerateEntryFailures {
        /// Number of failed entries.
        count: usize,
    },
}

/// Parses CLI arguments and executes the requested `zaino-daemon` command.
pub fn run_cli<I>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), DaemonError>
where
    I: IntoIterator<Item = OsString>,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(clap_err)
            if matches!(
                clap_err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            write!(out, "{clap_err}")?;
            return Ok(());
        }
        Err(clap_err) => return Err(DaemonError::Args(clap_err)),
    };

    match cli.command {
        Command::Init {
            machine,
            remote,
            role,
        } => run_init(&machine, remote.as_deref(), role.as_deref(), out),
        Command::Generate { overwrite } => run_generate_command(overwrite, out, err),
        Command::Approve { all, yes, ids } => {
            let paths = DaemonPaths::resolve_from_env()?;
            if all {
                if yes {
                    return run_approve_all(&paths, None, out, err);
                }
                let stdin = std::io::stdin();
                if !stdin.is_terminal() {
                    return Err(DaemonError::ApproveNeedsConfirmation);
                }
                return run_approve_all(&paths, Some(&mut stdin.lock()), out, err);
            }
            let outcome = approve_with_details(&paths, &ids)?;
            if !ids.is_empty() {
                write_approved(out, &outcome)?;
            }
            write_still_pending(out, &outcome)
        }
        Command::Import {
            path: Some(path),
            into_source: true,
            ..
        } => {
            let paths = DaemonPaths::resolve_from_env()?;
            let role = read_env_role()?;
            let (store_path, bytes) =
                adopt_into_source(&paths, &path, None, role.as_deref(), || false)?;
            writeln!(
                out,
                "Adopted into {} ({bytes} bytes)",
                escape_terminal_text(&store_path)
            )?;
            Ok(())
        }
        Command::Import {
            path,
            non_interactive,
            force,
            ..
        } => run_import_command(path.as_deref(), non_interactive, force, out, err),
        Command::Package { command } => run_package_command(command, out),
        Command::Status {
            dir,
            harness,
            role,
            probe_project_mcp,
        } => run_status_command(&dir, harness.0, role.as_deref(), probe_project_mcp, out),
        Command::Relay {
            command: RelayCommand::Revoke { client },
        } => {
            let paths = DaemonPaths::resolve_from_env()?;
            crate::server::relay::request(
                paths.data_dir(),
                zaino_protocol::relay::RelayAction::Revoke { client },
            )
            .map_err(ServerError::Relay)?;
            Ok(())
        }
        Command::Relay {
            command: RelayCommand::List,
        } => {
            let paths = DaemonPaths::resolve_from_env()?;
            for client in
                crate::server::relay::list(paths.data_dir()).map_err(ServerError::Relay)?
            {
                writeln!(out, "{}\t{}", client.id, client.name.as_str())?;
            }
            Ok(())
        }
        Command::Relay {
            command: RelayCommand::Pair,
        } => {
            let paths = DaemonPaths::resolve_from_env()?;
            crate::server::relay::pair(paths.data_dir(), out, err).map_err(ServerError::Relay)?;
            Ok(())
        }
        Command::Bridge => {
            let paths = DaemonPaths::resolve_from_env()?;
            crate::bridge::run(resolve_bind_addr(None, false)?, &paths.auth_token_path())
                .map_err(DaemonError::Bridge)
        }
        Command::Serve {
            bind,
            allow_remote_bind,
        } => {
            let paths = DaemonPaths::resolve_from_env()?;
            let bind_addr = resolve_bind_addr(bind.as_deref(), allow_remote_bind)?;
            run_serve(paths, bind_addr)?;
            Ok(())
        }
        Command::Sync => run_sync_command(out, err),
    }
}

fn run_init(
    machine: &str,
    remote: Option<&str>,
    role: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), DaemonError> {
    let machine = MachineName::new(machine)?;
    let validated_remote = remote.map(validate_remote_url).transpose()?;
    let paths = DaemonPaths::resolve_from_env()?;

    let existing = load_local_settings(&paths)?;
    let effective_remote = validated_remote.or_else(|| {
        existing
            .as_ref()
            .and_then(|settings| settings.remote.clone())
    });
    let effective_role = match role {
        Some(raw) => normalize_machine_role(raw),
        None => existing
            .and_then(|settings| settings.role)
            .and_then(|role| normalize_machine_role(&role)),
    };

    init_store(paths.store_root())?;

    let settings = LocalSettings {
        machine,
        remote: effective_remote,
        role: effective_role,
    };
    save_local_settings(&paths, &settings)?;

    writeln!(
        out,
        "Initialized store at {} (machine: {})",
        display_path(paths.store_root().as_path()),
        settings.machine
    )?;
    Ok(())
}

fn run_generate_command(
    overwrite: Vec<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), DaemonError> {
    let paths = DaemonPaths::resolve_from_env()?;
    let env_machine = read_env_machine()?;
    let resolved = resolve_machine_identity(&paths, env_machine.as_deref())?;
    let env_role = read_env_role()?;
    let options = GenerateOptions {
        overwrite,
        role: resolve_machine_role(&paths, env_role.as_deref())?,
    };
    let stdin = std::io::stdin();
    let report = if stdin.is_terminal() {
        let mut input = stdin.lock();
        let mut eof = false;
        run_generate_with_prompt(&paths, &resolved.name, &options, &mut |entry| {
            if eof {
                return Ok(false);
            }
            write_pending_approval(err, entry)?;
            write!(err, "Approve this command on this Machine? [y/N] ")?;
            err.flush()?;
            let mut answer = String::new();
            eof = input.read_line(&mut answer)? == 0;
            Ok(matches!(
                answer.trim().to_ascii_lowercase().as_str(),
                "y" | "yes"
            ))
        })?
    } else {
        run_generate_with_options(&paths, &resolved.name, &options)?
    };
    write_generate_report(&report, out, err)
}

/// Approve only the entries listed here. A Session or sync can add more at any time.
/// `confirm` is `None` when the caller passed `--yes`.
fn run_approve_all(
    paths: &DaemonPaths,
    confirm: Option<&mut dyn BufRead>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), DaemonError> {
    let outcome = approve_with_details(paths, &[])?;
    let mut listed = outcome.result.pending_approvals;
    listed.retain(|entry| !is_workspace_script(entry) && !outcome.blocked.contains(&entry.id));
    // The list and the question share one stream, so a redirect cannot hide only the list.
    for entry in &listed {
        write_pending_approval(err, entry)?;
    }
    if let Some(input) = confirm
        && !listed.is_empty()
    {
        write!(
            err,
            "Approve these {} command(s) on this Machine? [y/N] ",
            listed.len()
        )?;
        err.flush()?;
        if !read_yes(input)? {
            writeln!(out, "Approved 0 command(s).")?;
            return Ok(());
        }
    }
    let ids: Vec<_> = listed.into_iter().map(|entry| entry.id).collect();
    let outcome = approve_with_details(paths, &ids)?;
    write_approved(out, &outcome)?;
    let scripts = outcome
        .result
        .pending_approvals
        .iter()
        .filter(|entry| is_workspace_script(entry))
        .count();
    if scripts > 0 {
        writeln!(
            out,
            "Left {scripts} workspace script(s) pending; pass explicit IDs to approve them."
        )?;
    }
    write_still_pending(out, &outcome)
}

/// Read one answer. End of input counts as no.
fn read_yes(input: &mut dyn BufRead) -> std::io::Result<bool> {
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn write_approved(out: &mut dyn Write, outcome: &ApproveOutcome) -> std::io::Result<()> {
    writeln!(out, "Approved {} command(s).", outcome.result.approved)?;
    for entry in &outcome.approved_entries {
        writeln!(out, "  {} {}", entry.id, escape_terminal_text(&entry.new))?;
    }
    Ok(())
}

fn write_still_pending(out: &mut dyn Write, outcome: &ApproveOutcome) -> Result<(), DaemonError> {
    if outcome.result.pending_approvals.is_empty() {
        writeln!(out, "No pending command approvals.")?;
    }
    for entry in &outcome.result.pending_approvals {
        write_pending_approval(out, entry)?;
    }
    Ok(())
}

fn write_pending_approval(
    out: &mut dyn Write,
    entry: &zaino_protocol::PendingApproval,
) -> std::io::Result<()> {
    writeln!(
        out,
        "Pending approval {} for {} {:?}",
        entry.id, entry.harness, entry.store_path,
    )?;
    let old_text = match &entry.old {
        Some(old) => escape_terminal_text(old),
        None if entry.old_not_compared => {
            "(not compared: this command can replace an older version)".to_owned()
        }
        None => "(none identified)".to_owned(),
    };
    writeln!(out, "  Old: {old_text}")?;
    writeln!(out, "  New: {}", escape_terminal_text(&entry.new))?;
    if !entry.has_complete_preview() {
        writeln!(
            out,
            "  Incomplete preview: parts of this command are redacted or not shown."
        )?;
    }
    Ok(())
}

fn run_sync_command(out: &mut dyn Write, err: &mut dyn Write) -> Result<(), DaemonError> {
    let paths = DaemonPaths::resolve_from_env()?;
    let env_machine = read_env_machine()?;
    let resolved = resolve_machine_identity(&paths, env_machine.as_deref())?;
    let env_role = read_env_role()?;
    let report = run_sync(&paths, &resolved.name, env_role.as_deref())?;

    if let Some(sha) = &report.commit_sha {
        writeln!(
            out,
            "Committed {} Store change(s) ({}) for machine `{}`:",
            report.committed_paths.len(),
            short_commit(sha),
            report.machine
        )?;
        for path in &report.committed_paths {
            writeln!(out, "  {}", display_path(path))?;
        }
    }
    if report.pulled_rebased {
        writeln!(
            out,
            "Pulled and rebased `{}` from `{}`.",
            report.branch, report.remote
        )?;
    }
    if report.pushed {
        writeln!(out, "Pushed `{}` to `{}`.", report.branch, report.remote)?;
    }

    write_generate_report(&report.generate, out, err)
}

fn write_generate_report(
    report: &GenerateReport,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), DaemonError> {
    for warning in &report.warnings {
        writeln!(err, "warning: {warning}")?;
    }
    for entry_err in &report.entry_errors {
        writeln!(err, "error: {entry_err}")?;
    }
    for entry in &report.pending_approvals {
        write_pending_approval(err, entry)?;
    }

    for path in &report.skipped_drifted {
        writeln!(out, "Skipped drifted file: {}", display_path(path))?;
    }
    for path in &report.skipped_unmanaged {
        writeln!(out, "Skipped unmanaged file: {}", display_path(path))?;
    }

    let mut summary_parts = vec![format!("Generated {} file(s)", report.written_files.len())];
    if !report.removed_files.is_empty() {
        summary_parts.push(format!(
            "removed {} stale file(s)",
            report.removed_files.len()
        ));
    }
    if !report.skipped_drifted.is_empty() {
        summary_parts.push(format!(
            "skipped {} drifted file(s)",
            report.skipped_drifted.len()
        ));
    }
    if !report.skipped_unmanaged.is_empty() {
        summary_parts.push(format!(
            "skipped {} unmanaged file(s)",
            report.skipped_unmanaged.len()
        ));
    }
    writeln!(
        out,
        "{} for machine `{}`.",
        summary_parts.join(", "),
        report.machine
    )?;
    if !report.entry_errors.is_empty() {
        return Err(DaemonError::GenerateEntryFailures {
            count: report.entry_errors.len(),
        });
    }
    Ok(())
}

fn run_import_command(
    path: Option<&Path>,
    non_interactive: bool,
    force: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), DaemonError> {
    let paths = DaemonPaths::resolve_from_env()?;
    // Only a TTY can answer secret prompts. A piped or redirected stdin must never turn a
    // scripted `y` into a credential replacement, so it uses the same safe default as
    // `--non-interactive`.
    let (report, eof_skipped) = if non_interactive || !std::io::stdin().is_terminal() {
        let mut prompter = NonInteractiveSecretPrompter;
        let report = match path {
            Some(target) => import_path(&paths, target, &mut prompter)?,
            None => run_import_with_options(&paths, force, &mut prompter)?,
        };
        (report, 0)
    } else {
        let stdin = std::io::stdin();
        let mut stdin_lock = stdin.lock();
        let mut prompter = TerminalSecretPrompter::new(&mut stdin_lock, err);
        let report = match path {
            Some(target) => import_path(&paths, target, &mut prompter)?,
            None => run_import_with_options(&paths, force, &mut prompter)?,
        };
        (report, prompter.eof_skipped_count())
    };

    if eof_skipped > 0 {
        writeln!(
            err,
            "warning: stdin reached EOF; skipped {eof_skipped} remaining secret prompt(s)"
        )?;
    }

    for warning in &report.warnings {
        writeln!(err, "warning: {warning}")?;
    }
    for conflict in &report.conflicts {
        writeln!(
            err,
            "conflict: skipped existing Store file {} (pass --force to overwrite)",
            escape_terminal_text(&display_path(conflict))
        )?;
    }
    let mut seen_skipped_files = std::collections::HashSet::new();
    let mut partial_skips = std::collections::BTreeMap::new();
    for skipped in &report.skipped_secrets {
        if report.skipped_files.contains(&skipped.source_path) {
            if seen_skipped_files.insert(&skipped.source_path) {
                writeln!(
                    err,
                    "skipped file {} (contains skipped secret; never written to Store)",
                    display_path(&skipped.source_path)
                )?;
            }
        } else {
            *partial_skips.entry(&skipped.source_path).or_insert(0usize) += 1;
        }
    }
    for (source_path, count) in partial_skips {
        writeln!(
            err,
            "omitted {count} secret(s) from {} (secret values not written to Store)",
            display_path(source_path)
        )?;
    }

    let mut summary = vec![format!(
        "Imported {} file(s) into {}",
        report.imported_files.len(),
        display_path(paths.store_root().as_path())
    )];
    if !report.skipped_legacy_hooks.is_empty() {
        summary.push(format!(
            "skipped {} legacy sync hook(s)",
            report.skipped_legacy_hooks.len()
        ));
    }
    if !report.replaced_secrets.is_empty() {
        summary.push(format!(
            "replaced {} secret(s) with ${{VAR}}",
            report.replaced_secrets.len()
        ));
    }
    if !report.skipped_secrets.is_empty() {
        summary.push(format!(
            "omitted {} secret(s)",
            report.skipped_secrets.len()
        ));
    }
    if !report.conflicts.is_empty() {
        summary.push(format!("skipped {} conflict(s)", report.conflicts.len()));
    }
    writeln!(out, "{}", summary.join(", "))?;
    Ok(())
}

fn run_package_command(command: PackageCommand, out: &mut dyn Write) -> Result<(), DaemonError> {
    let paths = DaemonPaths::resolve_from_env()?;
    match command {
        PackageCommand::Add {
            repo,
            git_ref,
            skills,
        } => {
            let report = add_package(
                &paths,
                &PackageAddOptions {
                    repo,
                    git_ref,
                    skills,
                },
            )?;
            let short_sha = short_commit(&report.manifest.commit);
            writeln!(
                out,
                "Added package `{}` ({short_sha}, {} skill(s)).",
                report.manifest.name,
                report.manifest.skills.len()
            )?;
            for path in &report.skipped_symlinks {
                writeln!(out, "Skipped symlink: {}", escape_terminal_text(path))?;
            }
            Ok(())
        }
        PackageCommand::List => {
            let entries = list_packages(&paths)?;
            if entries.is_empty() {
                writeln!(out, "No skill packages installed.")?;
                return Ok(());
            }
            for entry in entries {
                let m = &entry.manifest;
                let short_sha = short_commit(&m.commit);
                let ref_label = m.git_ref.as_deref().unwrap_or("HEAD");
                let license_label = m.license.as_deref().unwrap_or("none");
                let upstream_label = match &entry.upstream {
                    UpstreamStatus::UpToDate => "up to date".to_owned(),
                    UpstreamStatus::UpdateAvailable { commit } => {
                        format!("update available ({})", short_commit(commit))
                    }
                    UpstreamStatus::PinnedToCommit => {
                        "pinned to commit, no upstream ref to compare".to_owned()
                    }
                    UpstreamStatus::CheckFailed(reason) => {
                        format!("upstream check failed: {reason}")
                    }
                };
                writeln!(
                    out,
                    "{} ({ref_label} @ {short_sha}, license: {license_label}) - {upstream_label}",
                    m.name
                )?;
                for patch in &entry.patches {
                    if let Some(path) = &patch.patch_path {
                        writeln!(
                            out,
                            "  skill `{}`: patched (+{} -{}, {})",
                            patch.skill, patch.added, patch.removed, path
                        )?;
                    } else {
                        writeln!(out, "  skill `{}`: clean", patch.skill)?;
                    }
                }
            }
            Ok(())
        }
        PackageCommand::Update {
            name,
            git_ref,
            write_conflicts,
        } => {
            let report = update_packages(
                &paths,
                &PackageUpdateOptions {
                    name,
                    git_ref,
                    write_conflicts,
                },
            )?;
            if report.outcomes.is_empty() {
                writeln!(out, "No skill packages installed.")?;
                return Ok(());
            }
            for outcome in report.outcomes {
                let old_short = short_commit(&outcome.old_commit);
                let new_short = short_commit(&outcome.new_commit);
                if !outcome.updated {
                    writeln!(
                        out,
                        "Package `{}` is already up to date ({new_short}).",
                        outcome.name
                    )?;
                } else if outcome.conflicts.is_empty() {
                    writeln!(
                        out,
                        "Updated package `{}` ({old_short} -> {new_short}).",
                        outcome.name
                    )?;
                } else {
                    writeln!(
                        out,
                        "Updated package `{}` ({old_short} -> {new_short}) with {} conflict(s) written:",
                        outcome.name,
                        outcome.conflicts.len()
                    )?;
                    for conflict in outcome.conflicts {
                        writeln!(out, "  conflict: {}", escape_terminal_text(&conflict))?;
                    }
                }
                for path in &outcome.skipped_symlinks {
                    writeln!(out, "Skipped symlink: {}", escape_terminal_text(path))?;
                }
            }
            Ok(())
        }
        PackageCommand::Remove { name, force } => {
            let report = remove_package(&paths, &name, force)?;
            writeln!(
                out,
                "Removed package `{}` ({} skill(s)).",
                report.name,
                report.removed_skills.len()
            )?;
            Ok(())
        }
    }
}

fn run_status_command(
    dir: &Path,
    harness: Harness,
    role: Option<&str>,
    probe_project_mcp: bool,
    out: &mut dyn Write,
) -> Result<(), DaemonError> {
    let paths = DaemonPaths::resolve_from_env()?;
    let env_machine = read_env_machine()?;
    let resolved = resolve_machine_identity(&paths, env_machine.as_deref())?;
    let env_role = read_env_role()?;
    let machine_role = resolve_machine_role(&paths, env_role.as_deref())?;
    let prober = LiveMcpProber;
    let report = evaluate_effective_config(
        &paths,
        &resolved.name,
        &EffectiveConfigRequest {
            dir,
            harness,
            role,
            machine_role: machine_role.as_ref(),
            probe_project_mcp,
        },
        &prober,
    )?;
    format_effective_config(&report, out)?;
    Ok(())
}

fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, Read};

    use zaino_protocol::PendingApproval;

    use super::run_approve_all;
    use crate::generate::approval::record_refusals;
    use crate::paths::{DaemonPaths, PathOverrides};

    fn entry(id: &str) -> PendingApproval {
        PendingApproval {
            kind: zaino_protocol::ApprovalKind::Hook,
            redacted: Some(false),
            id: id.to_owned(),
            harness: "fixture".to_owned(),
            store_path: format!("hooks/{id}.toml"),
            old: None,
            old_not_compared: true,
            new: format!("echo {id}"),
        }
    }

    /// Records another refusal while the user reads the list, then answers.
    struct LateRefusal<'a> {
        paths: &'a DaemonPaths,
        answer: &'a [u8],
    }

    impl Read for LateRefusal<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.answer.read(buf)
        }
    }

    impl BufRead for LateRefusal<'_> {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            record_refusals(self.paths, vec![entry("late")]).map_err(std::io::Error::other)?;
            Ok(self.answer)
        }

        fn consume(&mut self, amount: usize) {
            self.answer.consume(amount);
        }
    }

    #[test]
    fn approve_all_approves_only_the_listed_entries() -> anyhow::Result<()> {
        for (answer, approved) in [("y\n", 1), ("n\n", 0), ("", 0)] {
            let tmp = tempfile::TempDir::new()?;
            let paths = DaemonPaths::resolve(&PathOverrides {
                home_dir: Some(tmp.path().to_path_buf()),
                store_dir: Some(tmp.path().join("store")),
                config_dir: Some(tmp.path().join("config")),
                data_dir: Some(tmp.path().join("data")),
                ..PathOverrides::default()
            })?;
            std::fs::create_dir_all(paths.data_dir())?;
            record_refusals(&paths, vec![entry("listed")])?;

            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut input = LateRefusal {
                paths: &paths,
                answer: answer.as_bytes(),
            };
            run_approve_all(&paths, Some(&mut input), &mut out, &mut err)?;

            let question = String::from_utf8(err)?;
            assert!(question.contains("echo listed"), "{question}");
            assert!(question.contains("these 1 command(s)"), "{question}");
            assert!(!question.contains("late"), "{question}");
            let out = String::from_utf8(out)?;
            assert!(
                out.starts_with(&format!("Approved {approved} command(s).")),
                "{out}"
            );
            let record: serde_json::Value = serde_json::from_slice(&std::fs::read(
                paths.data_dir().join("command-approvals.json"),
            )?)?;
            let ids = if approved == 1 {
                vec!["listed"]
            } else {
                vec![]
            };
            assert_eq!(record["approved"], serde_json::json!(ids));
            assert!(record["pending"].to_string().contains("late"), "{record}");
        }
        Ok(())
    }
}
