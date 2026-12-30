//! Standalone Relay process.
use anyhow::{Context, Result};
use std::{env, net::SocketAddr};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let address: SocketAddr = env::var("ZAINO_RELAY_BIND")
        .context("missing ZAINO_RELAY_BIND")?
        .parse()?;
    let token = env::var_os("ZAINO_RELAY_TOKEN")
        .map(|s| {
            s.into_string()
                .map_err(|_| anyhow::anyhow!("invalid token encoding"))
        })
        .transpose()?
        .filter(|s| !s.is_empty());
    let public = env::var("ZAINO_RELAY_PUBLIC_URL").context("missing ZAINO_RELAY_PUBLIC_URL")?;
    zaino_relay::serve_at(zaino_relay::bind(address)?, token, &public).await?;
    Ok(())
}
