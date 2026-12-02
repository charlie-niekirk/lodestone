//! Microsoft → Xbox Live → XSTS → Minecraft authentication, multi-account storage,
//! secure refresh-token storage and the debug-only dev-offline profile.
//!
//! Without an Azure client ID (see [`msa_client_id`]) the `begin_*` sign-in calls
//! return `Error::Auth("Microsoft sign-in is not configured")`; listing accounts and
//! (in debug builds) dev-offline accounts keep working.

mod account;
mod config;
mod endpoints;
mod http;
mod loopback;
mod manager;
mod minecraft;
mod msa;
mod secret;
mod xbox;

pub use account::{Account, Ownership, RELEASE_BUILD, launch_policy, offline_uuid};
pub use config::{MSA_CLIENT_ID, MSA_CLIENT_ID_ENV, MSA_SCOPE, msa_client_id, resolve_client_id};
pub use endpoints::Endpoints;
pub use lodestone_types as types;
pub use manager::{AccountManager, BrowserSignIn, DeviceCodePrompt, Timing};
pub use secret::{AutoStore, FileStore, KeyringStore, MemoryStore, SecretStore};
pub use xbox::xsts_error_message;
