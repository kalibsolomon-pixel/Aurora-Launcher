use std::{collections::HashMap, fmt, sync::Arc};

use chrono::{DateTime, Utc};
use oauth2::{CsrfToken, PkceCodeVerifier};
use serde::{Deserialize, Serialize};
use url::Url;

pub struct MinecraftAccessToken(pub(crate) Arc<str>);

impl MinecraftAccessToken {
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MinecraftAccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MinecraftAccessToken([redacted])")
    }
}

#[derive(Deserialize, Serialize)]
pub struct TokenWithExpiry {
    pub token: Arc<str>,
    pub expiry: DateTime<Utc>,
}

impl fmt::Debug for TokenWithExpiry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenWithExpiry")
            .field("token", &"[redacted]")
            .field("expiry", &self.expiry)
            .finish()
    }
}

#[derive(Deserialize, Serialize)]
pub struct XstsToken {
    pub token: Arc<str>,
    pub expiry: DateTime<Utc>,
    pub userhash: Arc<str>,
}

impl fmt::Debug for XstsToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XstsToken")
            .field("token", &"[redacted]")
            .field("expiry", &self.expiry)
            .field("userhash", &"[redacted]")
            .finish()
    }
}

pub struct PendingAuthorization {
    pub url: Url,
    pub redirect_uri: String,
    pub csrf_token: CsrfToken,
    pub pkce_verifier: PkceCodeVerifier,
}

impl fmt::Debug for PendingAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAuthorization")
            .field("redirect_uri", &self.redirect_uri)
            .field("csrf_token", &"[redacted]")
            .field("pkce_verifier", &"[redacted]")
            .finish()
    }
}

pub struct FinishedAuthorization {
    pub pending: PendingAuthorization,
    pub code: String,
}

impl fmt::Debug for FinishedAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FinishedAuthorization")
            .field("pending", &self.pending)
            .field("code", &"[redacted]")
            .finish()
    }
}

pub struct MsaTokens {
    pub access: TokenWithExpiry,
    pub refresh: Option<Arc<str>>,
}

impl fmt::Debug for MsaTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MsaTokens")
            .field("access", &self.access)
            .field("refresh", &self.refresh.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveAuthenticateRequest<'a> {
    pub properties: XboxLiveAuthenticateRequestProperties<'a>,
    pub relying_party: &'a str,
    pub token_type: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveAuthenticateRequestProperties<'a> {
    pub auth_method: &'a str,
    pub site_name: &'a str,
    pub rps_ticket: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveAuthenticateResponse {
    pub issue_instant: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
    pub token: Arc<str>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveSecurityTokenRequest<'a> {
    pub properties: XboxLiveSecurityTokenRequestProperties<'a>,
    pub relying_party: &'a str,
    pub token_type: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveSecurityTokenRequestProperties<'a> {
    pub sandbox_id: &'a str,
    pub user_tokens: &'a [&'a str],
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveSecurityTokenResponse {
    pub issue_instant: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
    pub token: Arc<str>,
    pub display_claims: XboxUserIdentityDisplayClaims,
}

#[derive(Deserialize)]
pub struct XboxUserIdentityDisplayClaims {
    pub xui: Vec<HashMap<String, String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MinecraftLoginWithXboxRequest<'a> {
    pub identity_token: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MinecraftLoginWithXboxResponse {
    pub username: Arc<str>,
    pub access_token: Arc<str>,
    pub expires_in: usize,
}
