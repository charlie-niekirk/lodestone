//! Accounts as stored in `<data>/accounts.toml` (no secrets), and the launch policy.

use lodestone_types::{AccountId, AccountKind, Error, PlayerProfile, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use time::OffsetDateTime;

/// A signed-in (or dev-offline) account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub kind: AccountKind,
    pub profile: PlayerProfile,
    /// Result of the most recent entitlement check, **for display only**. The file is
    /// user-editable, so [`launch_policy`] never trusts it; see [`Ownership`].
    #[serde(default)]
    pub owns_game: bool,
    /// When the account last completed the full sign-in chain.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_verified: Option<OffsetDateTime>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct AccountsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<AccountId>,
    #[serde(default)]
    pub accounts: Vec<Account>,
}

impl AccountsFile {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|e| Error::parse(path.display().to_string(), e))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self)
            .map_err(|e| Error::other(format!("could not serialize accounts: {e}")))?;
        lodestone_store::atomic_write(path, text.as_bytes())
    }

    pub fn get(&self, id: &AccountId) -> Option<&Account> {
        self.accounts.iter().find(|a| &a.id == id)
    }

    /// Insert or replace by id.
    pub fn upsert(&mut self, account: Account) {
        match self.accounts.iter_mut().find(|a| a.id == account.id) {
            Some(slot) => *slot = account,
            None => self.accounts.push(account),
        }
    }
}

/// True in release builds, where the stricter policy applies.
pub const RELEASE_BUILD: bool = !cfg!(debug_assertions);

/// Evidence that a Microsoft account owns Minecraft: Java Edition. Never derived
/// from `accounts.toml`, which the user can edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    /// This process ran the entitlement check; its result decides.
    Fresh(bool),
    /// No check in this process (offline), but an earlier verified sign-in left an
    /// attestation in the secret store next to the refresh token.
    Attested,
    /// No check in this process and no attestation.
    Unknown,
}

impl Ownership {
    fn verified(self) -> bool {
        matches!(self, Ownership::Fresh(true) | Ownership::Attested)
    }
}

/// Whether `account` may launch the game. In release builds dev-offline accounts are
/// rejected and Microsoft accounts need `ownership` to be verified: a fresh check
/// that found the game, or (offline only) a stored attestation. A fresh "not owned"
/// always denies. `account.owns_game` is ignored.
pub fn launch_policy(account: &Account, ownership: Ownership, release: bool) -> Result<()> {
    match account.kind {
        AccountKind::DevOffline if release => Err(Error::Auth(
            "Offline development accounts are not available in release builds.".into(),
        )),
        AccountKind::DevOffline => Ok(()),
        AccountKind::Microsoft if release && !ownership.verified() => Err(Error::Auth(format!(
            "{} does not own Minecraft: Java Edition (or ownership has not been \
             verified yet). Sign in again after buying the game.",
            account.profile.name
        ))),
        AccountKind::Microsoft => Ok(()),
        _ => Err(Error::Unsupported("unknown account kind".into())),
    }
}

/// Whether `account` is visible in this build (dev-offline accounts are hidden in release).
pub(crate) fn visible(account: &Account, release: bool) -> bool {
    !(release && account.kind == AccountKind::DevOffline)
}

/// The offline-mode UUID Minecraft derives for `name`: Java's
/// `UUID.nameUUIDFromBytes("OfflinePlayer:<name>")` (MD5, version 3, no namespace).
pub fn offline_uuid(name: &str) -> uuid::Uuid {
    use md5::{Digest, Md5};
    let digest: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    uuid::Builder::from_md5_bytes(digest).into_uuid()
}

/// Minecraft player names: 3–16 characters of `[A-Za-z0-9_]`.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub(crate) fn validate_player_name(name: &str) -> Result<()> {
    let ok = (3..=16).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(Error::Auth(
            "Player names are 3 to 16 letters, digits or underscores.".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(kind: AccountKind, owns: bool, verified: bool) -> Account {
        Account {
            id: AccountId::new("id"),
            kind,
            profile: PlayerProfile {
                id: AccountId::new("id"),
                uuid: "u".into(),
                name: "Steve".into(),
                skin_url: None,
            },
            owns_game: owns,
            last_verified: verified.then_some(OffsetDateTime::UNIX_EPOCH),
        }
    }

    #[test]
    fn release_policy() {
        use Ownership::*;
        let ms = account(AccountKind::Microsoft, true, true);
        let dev = account(AccountKind::DevOffline, false, false);

        assert!(launch_policy(&ms, Fresh(true), true).is_ok());
        assert!(launch_policy(&ms, Attested, true).is_ok());
        assert!(matches!(
            launch_policy(&ms, Fresh(false), true),
            Err(Error::Auth(_))
        ));
        assert!(matches!(
            launch_policy(&ms, Unknown, true),
            Err(Error::Auth(_))
        ));
        assert!(matches!(
            launch_policy(&dev, Fresh(true), true),
            Err(Error::Auth(_))
        ));
        assert!(!visible(&dev, true));

        // Debug builds are permissive.
        assert!(launch_policy(&ms, Fresh(false), false).is_ok());
        assert!(launch_policy(&ms, Unknown, false).is_ok());
        assert!(launch_policy(&dev, Unknown, false).is_ok());
        assert!(visible(&dev, false));
    }

    #[test]
    fn tampered_owns_game_is_ignored() {
        // Someone set `owns_game = true` (and a timestamp) in accounts.toml.
        let tampered = account(AccountKind::Microsoft, true, true);
        assert!(launch_policy(&tampered, Ownership::Fresh(false), true).is_err());
        assert!(launch_policy(&tampered, Ownership::Unknown, true).is_err());
        // And a genuine owner whose file says otherwise is still allowed.
        let stale = account(AccountKind::Microsoft, false, false);
        assert!(launch_policy(&stale, Ownership::Fresh(true), true).is_ok());
    }

    #[test]
    fn offline_uuid_matches_java() {
        // Known value of UUID.nameUUIDFromBytes("OfflinePlayer:Notch".getBytes(UTF_8)).
        assert_eq!(
            offline_uuid("Notch").hyphenated().to_string(),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
        assert_eq!(offline_uuid("Notch").get_version_num(), 3);
    }

    #[test]
    fn player_names() {
        assert!(validate_player_name("Dev_01").is_ok());
        assert!(validate_player_name("ab").is_err());
        assert!(validate_player_name("has space").is_err());
        assert!(validate_player_name("seventeen_chars_x").is_err());
    }

    #[test]
    fn accounts_file_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("accounts.toml");
        assert!(AccountsFile::load(&path).unwrap().accounts.is_empty());
        let mut f = AccountsFile::default();
        f.upsert(account(AccountKind::Microsoft, true, true));
        f.active = Some(AccountId::new("id"));
        f.save(&path).unwrap();
        let g = AccountsFile::load(&path).unwrap();
        assert_eq!(g.accounts, f.accounts);
        assert_eq!(g.active, f.active);
    }
}
