use super::{DaemonError, DaemonPaths, ServerError, Write};
use crate::server::relay;
use clap::Subcommand;
use zaino_protocol::relay::RelayAction;

#[derive(Debug, Subcommand)]
pub(super) enum RelayCommand {
    Revoke {
        #[arg(allow_hyphen_values = true)]
        client: String,
    },
    List,
    Pair,
}

impl RelayCommand {
    pub(super) fn run(self, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), DaemonError> {
        let paths = DaemonPaths::resolve_from_env()?;
        let dir = paths.data_dir();
        match self {
            Self::Revoke { client } => {
                relay::request(dir, RelayAction::Revoke { client }).map_err(ServerError::Relay)?;
            }
            Self::List => {
                for client in relay::list(dir).map_err(ServerError::Relay)? {
                    writeln!(out, "{}\t{}", client.id, client.name.as_str())?;
                }
            }
            Self::Pair => relay::pair(dir, out, err).map_err(ServerError::Relay)?,
        }
        Ok(())
    }
}
