//! Pure synchronous Store domain crate for Zaino.

mod conditionals;
mod frontmatter;
mod machine;
mod manifest;
mod markdown_store;
mod store;

pub use conditionals::{ConditionContext, ConditionKind, ConditionalError, evaluate_conditionals};
pub use frontmatter::{
    Frontmatter, FrontmatterError, MarkdownDocument, ROUTING_KEYS, RoutingFilter, estimate_tokens,
    extract_first_h1, parse_markdown_document,
};
pub use machine::{
    LocalSettings, LocalSettingsError, MachineName, MachineNameError, MachineSource,
    RemoteUrlError, ResolvedMachine, validate_remote_url,
};
pub use manifest::{
    ManifestEntry, ManifestError, STATE_MANIFEST_VERSION, StateManifest, sha256_hex,
};
pub use markdown_store::{
    AgentEntry, CommandEntry, MarkdownStore, RuleEntry, SkillEntry, StoreLoadError, SupportingFile,
    load_markdown_store,
};
pub use store::{STORE_SUBDIRS, StoreError, StoreInitReport, StoreRoot, init_store};
