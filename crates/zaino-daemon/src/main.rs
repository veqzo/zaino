//! Zaino Daemon CLI entrypoint.

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let mut stdout = std::io::stdout().lock();
    zaino_daemon::run_cli(std::env::args_os(), &mut stdout)?;
    Ok(())
}
