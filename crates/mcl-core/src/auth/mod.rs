//! Accounts and authentication.
//!
//! Two flows are supported:
//!
//! * **Offline**: the classic `OfflinePlayer:<name>` UUID derivation, no network.
//! * **Microsoft**: OAuth2 device-code login → Xbox Live user token → XSTS →
//!   Minecraft `login_with_xbox` → profile. The token chain is refreshed silently
//!   when expired.
//!
//! Credentials are persisted by [`auth::store::AccountStore`] with `0600`
//! permissions.

pub mod microsoft;
pub mod store;

use crate::error::Result;
use serde::{Deserialize, Serialize};

/// The session values substituted into launch arguments.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct GameSession {
    /// Player name shown in-game.
    pub username: String,
    /// Player UUID (hyphenated lowercase).
    pub uuid: String,
    /// Minecraft access token (offline: empty).
    #[serde(default)]
    pub access_token: String,
    /// `msa` or `legacy` (vanilla launcher user type).
    #[serde(default = "default_user_type")]
    pub user_type: String,
    /// Xbox user id (XUID) when signed in with Microsoft.
    #[serde(default)]
    pub xuid: Option<String>,
    /// OAuth client id used for the login (needed by newer arguments).
    #[serde(default)]
    pub client_id: String,
}

impl std::fmt::Debug for GameSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameSession")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"[REDACTED]")
            .field("user_type", &self.user_type)
            .field("xuid", &self.xuid.as_ref().map(|_| "[REDACTED]"))
            .field("client_id", &self.client_id)
            .finish()
    }
}

fn default_user_type() -> String {
    "msa".to_string()
}

impl GameSession {
    /// Create the session for a crack/offline account.
    pub fn offline(username: &str) -> Self {
        Self {
            username: username.to_string(),
            uuid: crate::util::md5::offline_uuid(username),
            access_token: "0".to_string(),
            user_type: "legacy".to_string(),
            xuid: Some(String::new()),
            client_id: String::new(),
        }
    }

    /// Access token placeholder value; offline sessions use a dummy token that
    /// the game accepts (online-mode=false servers ignore it).
    pub fn token_for_launch(&self) -> &str {
        if self.access_token.is_empty() {
            "0"
        } else {
            &self.access_token
        }
    }
}

/// A persisted account (token + profile).
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    /// Account kind.
    pub kind: AccountKind,
    /// Player name.
    pub name: String,
    /// Player UUID (hyphenated).
    pub uuid: String,
    /// Minecraft access token.
    #[serde(default)]
    pub access_token: String,
    /// OAuth refresh token (Microsoft accounts only).
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Xbox user id.
    #[serde(default)]
    pub xuid: Option<String>,
    /// Unix time at which `access_token` expires.
    #[serde(default)]
    pub expires_at: u64,
    /// Client id used for the OAuth flow.
    #[serde(default)]
    pub client_id: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("uuid", &self.uuid)
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("xuid", &self.xuid.as_ref().map(|_| "[REDACTED]"))
            .field("expires_at", &self.expires_at)
            .field("client_id", &self.client_id)
            .finish()
    }
}

/// Which login flow produced an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountKind {
    /// Offline / cracked account.
    Offline,
    /// Microsoft account.
    Microsoft,
}

impl Account {
    /// Offline account.
    pub fn offline(name: &str) -> Self {
        Self {
            kind: AccountKind::Offline,
            name: name.to_string(),
            uuid: crate::util::md5::offline_uuid(name),
            access_token: String::new(),
            refresh_token: None,
            xuid: None,
            expires_at: 0,
            client_id: String::new(),
        }
    }

    /// Convert into a launch session.
    pub fn session(&self) -> GameSession {
        GameSession {
            username: self.name.clone(),
            uuid: self.uuid.clone(),
            access_token: self.access_token.clone(),
            user_type: if self.kind == AccountKind::Microsoft {
                "msa".into()
            } else {
                "legacy".into()
            },
            xuid: self.xuid.clone(),
            client_id: self.client_id.clone(),
        }
    }

    /// True when the access token is expired (with a 2-minute safety margin).
    pub fn is_expired(&self, now: u64) -> bool {
        self.kind == AccountKind::Microsoft
            && (self.access_token.is_empty() || self.expires_at <= now + 120)
    }
}

/// Validate a player name for offline use (Mojang allows 3–16 `[A-Za-z0-9_]`).
pub fn validate_username(name: &str) -> Result<()> {
    let len = name.chars().count();
    if !(3..=16).contains(&len) {
        return Err(crate::error::Error::Auth(format!(
            "username must be 3-16 characters, got {len}"
        )));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(crate::error::Error::Auth(
            "username may only contain letters, digits and underscore".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_session_uuid() {
        let s = GameSession::offline("Notch");
        assert_eq!(s.username, "Notch");
        assert_eq!(s.uuid.len(), 36);
        assert_eq!(s.token_for_launch(), "0");
        assert_eq!(s.user_type, "legacy");
    }

    #[test]
    fn username_validation() {
        assert!(validate_username("Steve").is_ok());
        assert!(validate_username("ab").is_err());
        assert!(validate_username("bad name").is_err());
        assert!(validate_username("a".repeat(17).as_str()).is_err());
    }

    #[test]
    fn debug_redacts_credentials() {
        let mut session = GameSession::offline("Steve");
        session.access_token = "game-secret".into();
        let session_debug = format!("{session:?}");
        assert!(session_debug.contains("[REDACTED]"));
        assert!(!session_debug.contains("game-secret"));

        let mut account = Account::offline("Steve");
        account.access_token = "access-secret".into();
        account.refresh_token = Some("refresh-secret".into());
        let account_debug = format!("{account:?}");
        assert!(account_debug.contains("[REDACTED]"));
        assert!(!account_debug.contains("access-secret"));
        assert!(!account_debug.contains("refresh-secret"));
    }

    #[test]
    fn expiry() {
        let mut a = Account::offline("Steve");
        assert!(!a.is_expired(1000));
        a.kind = AccountKind::Microsoft;
        a.access_token = "tok".into();
        a.expires_at = 2000;
        assert!(!a.is_expired(1000));
        assert!(a.is_expired(1900));
        assert!(a.is_expired(5000));
    }
}
