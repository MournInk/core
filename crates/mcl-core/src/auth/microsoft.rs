//! Microsoft OAuth2 + Xbox Live + Minecraft authentication chain.
//!
//! Flow (all endpoints are the public, documented ones):
//!
//! 1. `POST https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode`
//!    with `client_id` + `scope=XboxLive.signin offline_access` → device code.
//! 2. Poll `…/token` with `grant_type=urn:ietf:params:oauth:grant-type:device_code`
//!    until the user completes the browser step.
//! 3. `POST https://user.auth.xboxlive.com/user/authenticate` (RPS ticket).
//! 4. `POST https://xsts.auth.xboxlive.com/xsts/authorize` → XSTS token.
//! 5. `POST https://api.minecraftservices.com/authentication/login_with_xbox`.
//! 6. `GET https://api.minecraftservices.com/minecraft/profile` → uuid + name.
//!
//! Refresh uses the standard `refresh_token` grant and repeats steps 3–6.

use crate::auth::{Account, AccountKind};
use crate::error::{Error, Result};
use serde::Deserialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Microsoft OAuth endpoints (consumer tenant, as used by Minecraft).
pub const DEVICE_CODE_URL: &str =
    "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
/// Token endpoint.
pub const TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
/// Xbox Live user authentication endpoint.
pub const XBL_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
/// XSTS authorization endpoint.
pub const XSTS_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
/// Minecraft login endpoint.
pub const MC_LOGIN_URL: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
/// Minecraft profile endpoint.
pub const MC_PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";

/// The Xbox Live relying party for Minecraft.
const XBL_RELYING_PARTY: &str = "http://auth.xboxlive.com";
/// The XSTS relying party for Minecraft.
const XSTS_RELYING_PARTY: &str = "rp://api.minecraftservices.com/";
/// OAuth scopes required for Minecraft.
const SCOPE: &str = "XboxLive.signin offline_access";

/// Default public client id used by MCL for the device-code flow.
///
/// Register your own Azure application for production use; the flow is identical.
pub const DEFAULT_CLIENT_ID: &str = "00000000402b5328";

/// Device-code challenge to show to the user.
#[derive(Clone, Deserialize)]
pub struct DeviceCode {
    /// Opaque code the client polls with.
    #[serde(rename = "device_code")]
    pub device_code: String,
    /// Short code the user types in the browser.
    #[serde(rename = "user_code")]
    pub user_code: String,
    /// URL to show the user.
    #[serde(rename = "verification_uri")]
    pub verification_uri: String,
    /// Polling interval in seconds.
    #[serde(default = "default_interval")]
    pub interval: u64,
    /// Lifetime in seconds.
    #[serde(default)]
    pub expires_in: u64,
    /// Human readable instructions.
    #[serde(default)]
    pub message: String,
}

impl std::fmt::Debug for DeviceCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCode")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("interval", &self.interval)
            .field("expires_in", &self.expires_in)
            .field("message", &self.message)
            .finish()
    }
}

fn default_interval() -> u64 {
    5
}

#[derive(Clone, Deserialize)]
struct OAuthTokens {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    expires_in: u64,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

/// Microsoft authenticator bound to one OAuth client id.
#[derive(Debug, Clone)]
pub struct MicrosoftAuth {
    client_id: String,
    http: reqwest::Client,
}

impl Default for MicrosoftAuth {
    fn default() -> Self {
        Self::new(DEFAULT_CLIENT_ID)
    }
}

impl MicrosoftAuth {
    /// Create an authenticator with a custom Azure client id.
    pub fn new(client_id: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(crate::net::http::default_user_agent())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("failed to build auth HTTP client");
        Self {
            client_id: client_id.into(),
            http,
        }
    }

    /// Client id in use.
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Start a device-code login.
    pub async fn begin_device_code(&self) -> Result<DeviceCode> {
        let form = [("client_id", self.client_id.as_str()), ("scope", SCOPE)];
        let resp = self.http.post(DEVICE_CODE_URL).form(&form).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(Error::Auth(format!(
                "device code request failed ({status}): {text}"
            )));
        }
        let code: DeviceCode = resp.json().await?;
        Ok(code)
    }

    /// Poll the token endpoint until the user finishes the browser step.
    ///
    /// This sleeps according to the server-provided interval and honours
    /// `slow_down` / `authorization_pending` responses, exactly like the spec
    /// requires.
    pub async fn wait_for_tokens(&self, code: &DeviceCode) -> Result<OAuthTokensPublic> {
        let deadline = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + code.expires_in.max(300);
        let mut interval = code.interval.max(1);
        loop {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            if now > deadline {
                return Err(Error::Auth("device code login timed out".into()));
            }
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let form = [
                ("client_id", self.client_id.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", code.device_code.as_str()),
            ];
            let resp = self.http.post(TOKEN_URL).form(&form).send().await?;
            let status = resp.status();
            let body: OAuthTokens = match resp.json().await {
                Ok(b) => b,
                Err(_) => continue,
            };
            if status.is_success() && !body.access_token.is_empty() {
                return Ok(OAuthTokensPublic {
                    access_token: body.access_token,
                    refresh_token: body.refresh_token,
                    expires_in: body.expires_in,
                });
            }
            match body.error.as_deref() {
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    interval += 5;
                    continue;
                }
                Some("expired_token") => {
                    return Err(Error::Auth("device code expired; restart the login".into()));
                }
                Some("authorization_declined") => {
                    return Err(Error::Auth("the login was declined".into()));
                }
                Some(other) => {
                    return Err(Error::Auth(format!(
                        "OAuth error {other}: {}",
                        body.error_description.unwrap_or_default()
                    )));
                }
                None => {
                    return Err(Error::Auth(format!(
                        "unexpected token response (HTTP {status})"
                    )));
                }
            }
        }
    }

    /// Refresh an expired Microsoft OAuth token.
    pub async fn refresh(&self, refresh_token: &str) -> Result<OAuthTokensPublic> {
        let form = [
            ("client_id", self.client_id.as_str()),
            ("scope", SCOPE),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let resp = self.http.post(TOKEN_URL).form(&form).send().await?;
        let status = resp.status();
        let body: OAuthTokens = resp.json().await.map_err(|e| {
            Error::Auth(format!("failed to parse refresh response ({status}): {e}"))
        })?;
        if !status.is_success() || body.access_token.is_empty() {
            return Err(Error::Auth(format!(
                "refresh failed ({status}): {}",
                body.error_description
                    .unwrap_or_else(|| body.error.unwrap_or_default())
            )));
        }
        Ok(OAuthTokensPublic {
            access_token: body.access_token,
            refresh_token: if body.refresh_token.is_empty() {
                refresh_token.to_string()
            } else {
                body.refresh_token
            },
            expires_in: body.expires_in,
        })
    }

    /// Complete the chain and return a signed-in account.
    pub async fn login_with_device_code(&self, code: &DeviceCode) -> Result<Account> {
        let tokens = self.wait_for_tokens(code).await?;
        self.finish_login(&tokens).await
    }

    /// Run the Xbox/Minecraft part of the chain for OAuth tokens.
    pub async fn finish_login(&self, tokens: &OAuthTokensPublic) -> Result<Account> {
        let (xbl_token, uhs) = self.xbox_user_token(&tokens.access_token).await?;
        let (xsts_token, xuid) = self.xsts_token(&xbl_token, &uhs).await?;
        let mc = self.minecraft_login(&xsts_token, &uhs).await?;
        let profile = self.minecraft_profile(&mc.access_token).await?;
        let expires_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + tokens.expires_in.max(mc.expires_in);
        let _ = xuid;
        Ok(Account {
            kind: AccountKind::Microsoft,
            name: profile.name,
            uuid: profile.id,
            access_token: mc.access_token,
            refresh_token: Some(tokens.refresh_token.clone()),
            xuid: Some(profile.xuid.unwrap_or_default()),
            expires_at,
            client_id: self.client_id.clone(),
        })
    }

    async fn xbox_user_token(&self, ms_access_token: &str) -> Result<(String, String)> {
        let body = serde_json::json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={ms_access_token}")
            },
            "RelyingParty": XBL_RELYING_PARTY,
            "TokenType": "JWT"
        });
        let resp = self
            .http
            .post(XBL_URL)
            .header("x-xbl-contract-version", "1")
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let v: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            return Err(Error::Auth(format!(
                "Xbox Live auth failed ({status}): {v}"
            )));
        }
        let token = v["Token"]
            .as_str()
            .ok_or_else(|| Error::Auth("Xbox response missing Token".into()))?
            .to_string();
        let uhs = v["DisplayClaims"]["xui"][0]["uhs"]
            .as_str()
            .ok_or_else(|| Error::Auth("Xbox response missing uhs".into()))?
            .to_string();
        Ok((token, uhs))
    }

    async fn xsts_token(&self, xbl_token: &str, _uhs: &str) -> Result<(String, String)> {
        let body = serde_json::json!({
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [xbl_token]
            },
            "RelyingParty": XSTS_RELYING_PARTY,
            "TokenType": "JWT"
        });
        let resp = self
            .http
            .post(XSTS_URL)
            .header("x-xbl-contract-version", "1")
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let v: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            // Map the well-known XErr codes to actionable messages.
            if let Some(xerr) = v["XErr"].as_u64() {
                let msg = match xerr {
                    2_148_916_233 => "no Xbox account is linked to this Microsoft account",
                    2_148_916_235 => "Xbox Live is not available in this country/region",
                    2_148_916_236 => "adult verification is required for this account",
                    2_148_916_237 => "Xbox Live is not available in this country/region",
                    2_148_916_238 => "a child account needs guardian approval",
                    _ => "unknown Xbox Live error",
                };
                return Err(Error::Auth(format!("XSTS failed (XErr {xerr}): {msg}")));
            }
            return Err(Error::Auth(format!("XSTS failed ({status}): {v}")));
        }
        let token = v["Token"]
            .as_str()
            .ok_or_else(|| Error::Auth("XSTS response missing Token".into()))?
            .to_string();
        let xuid = v["DisplayClaims"]["xui"][0]["xid"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        Ok((token, xuid))
    }

    async fn minecraft_login(&self, xsts_token: &str, uhs: &str) -> Result<McToken> {
        let body = serde_json::json!({
            "identityToken": format!("XBL3.0 x={uhs};{xsts_token}")
        });
        let resp = self.http.post(MC_LOGIN_URL).json(&body).send().await?;
        let status = resp.status();
        let v: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            return Err(Error::Auth(format!(
                "Minecraft login failed ({status}): {v}"
            )));
        }
        Ok(McToken {
            access_token: v["access_token"].as_str().unwrap_or_default().to_string(),
            expires_in: v["expires_in"].as_u64().unwrap_or(86_400),
        })
    }

    async fn minecraft_profile(&self, access_token: &str) -> Result<McProfile> {
        let resp = self
            .http
            .get(MC_PROFILE_URL)
            .bearer_auth(access_token)
            .send()
            .await?;
        let status = resp.status();
        let v: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            return Err(Error::Auth(format!(
                "profile request failed ({status}): {v} (does this account own Minecraft?)"
            )));
        }
        Ok(McProfile {
            id: v["id"].as_str().unwrap_or_default().to_string(),
            name: v["name"].as_str().unwrap_or_default().to_string(),
            xuid: v["xuid"].as_str().map(|s| s.to_string()),
        })
    }
}

/// Public view of OAuth tokens (serializable by the account store).
#[derive(Clone, Deserialize)]
pub struct OAuthTokensPublic {
    /// Microsoft access token.
    pub access_token: String,
    /// Refresh token.
    pub refresh_token: String,
    /// Lifetime in seconds.
    pub expires_in: u64,
}

impl std::fmt::Debug for OAuthTokensPublic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokensPublic")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

#[derive(Clone)]
struct McToken {
    access_token: String,
    expires_in: u64,
}

#[derive(Debug, Clone)]
struct McProfile {
    id: String,
    name: String,
    xuid: Option<String>,
}

/// UUID helper: Minecraft returns the profile id without hyphens; normalise it.
pub fn hyphenate_uuid(raw: &str) -> String {
    if raw.len() == 32 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
        let r = raw.to_ascii_lowercase();
        format!(
            "{}-{}-{}-{}-{}",
            &r[0..8],
            &r[8..12],
            &r[12..16],
            &r[16..20],
            &r[20..32]
        )
    } else {
        raw.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_oauth_codes_and_tokens() {
        let device = DeviceCode {
            device_code: "device-secret".into(),
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://example.invalid".into(),
            interval: 5,
            expires_in: 600,
            message: String::new(),
        };
        let debug = format!("{device:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("device-secret"));

        let tokens = OAuthTokensPublic {
            access_token: "access-secret".into(),
            refresh_token: "refresh-secret".into(),
            expires_in: 3600,
        };
        let debug = format!("{tokens:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("access-secret"));
        assert!(!debug.contains("refresh-secret"));
    }

    #[test]
    fn uuid_hyphenation() {
        assert_eq!(
            hyphenate_uuid("069a79f444e94726a5befca90e38aaf5"),
            "069a79f4-44e9-4726-a5be-fca90e38aaf5"
        );
        assert_eq!(hyphenate_uuid("already-hyphenated"), "already-hyphenated");
    }
}
