//! Account and launch-identity types shared by auth, launch and UI.

use crate::{AccountId, Secret};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AccountKind {
    Microsoft,
    /// Debug builds only; never available in release builds.
    DevOffline,
}

/// The public Minecraft profile of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerProfile {
    pub id: AccountId,
    /// Profile UUID with dashes, as passed to `--uuid`.
    pub uuid: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_url: Option<String>,
}

/// What the launcher passes to the game. Built by `lodestone-auth`,
/// consumed by `lodestone-launch`.
#[derive(Debug, Clone)]
pub struct LaunchIdentity {
    pub kind: AccountKind,
    pub profile: PlayerProfile,
    pub access_token: Secret,
    /// `msa` for Microsoft accounts, `legacy` for offline.
    pub user_type: String,
    pub xuid: Option<String>,
    pub client_id: Option<String>,
}
