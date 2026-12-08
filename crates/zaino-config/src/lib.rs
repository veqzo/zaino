//! Pure synchronous Store domain crate for Zaino.

mod machine;
mod store;

pub use machine::{
    LocalSettings, LocalSettingsError, MachineName, MachineNameError, MachineSource,
    RemoteUrlError, ResolvedMachine, validate_remote_url,
};
pub use store::{STORE_SUBDIRS, StoreError, StoreInitReport, StoreRoot, init_store};
