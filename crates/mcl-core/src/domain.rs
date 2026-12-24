//! Values and lexical invariants shared by parsing and host services.
use crate::error::{Error, Result};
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
    /// Create the session for a local offline account.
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

/// Validate a metadata identifier before using it as a single directory or file name.
/// Apply portable rules so the same version tree can move between supported hosts.
pub fn validate_path_component(value: &str, label: &str) -> Result<()> {
    let invalid = value.is_empty()
        || value.ends_with(['.', ' '])
        || value.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || value.bytes().any(|b| b < 32)
        || is_device_name(value);
    if invalid {
        return Err(Error::InvalidVersion(format!(
            "invalid {label} path component {value:?}"
        )));
    }
    Ok(())
}

fn is_device_name(value: &str) -> bool {
    let stem = value.split('.').next().unwrap_or_default().trim_end();
    if !matches!(stem.len(), 3 | 4) {
        return false;
    }
    let mut name = [0; 4];
    name[..stem.len()].copy_from_slice(stem.as_bytes());
    name.make_ascii_uppercase();
    matches!(&name, b"CON\0" | b"PRN\0" | b"AUX\0" | b"NUL\0")
        || (matches!(&name[..3], b"COM" | b"LPT") && matches!(name[3], b'1'..=b'9'))
}

/// Validate a file path in metadata. Both slash styles delimit components on every host.
pub fn validate_relative_path(rel: &str) -> Result<()> {
    for part in rel.split(['/', '\\']) {
        validate_path_component(part, "relative")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_artifact_names_reject_aliases_and_traversal() {
        for path in [
            "",
            ".",
            "..",
            "a/./b",
            "a//b",
            "a/",
            "c:/file",
            "..\\a",
            "a\\..\\b",
            "assets/aux.txt",
            "COM1",
            "lpt9.zip",
            "nul .bin",
            "dir./a",
            "a/b ",
            "a:b",
            "a\0b",
        ] {
            assert!(validate_relative_path(path).is_err(), "{path:?}");
        }
        for path in [
            "1.21.11",
            "forge-1.12.2-14.23.5.2860",
            "pack v2/材质.png",
            "org\\example\\lib.jar",
            "assets/com10.ogg",
            ".hidden",
        ] {
            validate_relative_path(path).unwrap();
        }
    }
}
