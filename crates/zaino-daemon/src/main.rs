//! Zaino Daemon CLI entrypoint.

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let version = zaino_daemon::protocol_version();
    tracing::debug!(protocol_version = version.as_u32(), "zaino-daemon ready");
}
