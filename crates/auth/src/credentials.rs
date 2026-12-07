use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    constants::CLIENT_ID,
    models::{MinecraftAccessToken, TokenWithExpiry, XstsToken},
};

/// Refresh cached tokens slightly before their nominal expiry to absorb clock skew and network latency.
const EXPIRY_SAFETY_MARGIN_SECS: i64 = 60;

#[derive(Default, Deserialize, Serialize)]
pub struct AccountCredentials {
    #[serde(default, skip_serializing_if = "skip_if_none")]
    pub msa_refresh: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "skip_if_none")]
    pub msa_refresh_force_client_id: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "skip_if_none")]
    pub msa_access: Option<TokenWithExpiry>,
    #[serde(default, skip_serializing_if = "skip_if_none")]
    pub xbl: Option<TokenWithExpiry>,
    #[serde(default, skip_serializing_if = "skip_if_none")]
    pub xsts: Option<XstsToken>,
    #[serde(default, skip_serializing_if = "skip_if_none")]
    pub access_token: Option<TokenWithExpiry>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(u8)]
pub enum AuthStage {
    Initial,
    MsaRefresh,
    MsaAccess,
    XboxLive,
    XboxSecure,
    AccessToken,
}
pub const AUTH_STAGE_COUNT: u8 = 6;

pub enum AuthStageWithData {
    Initial,
    MsaRefresh(Arc<str>),
    MsaAccess(Arc<str>),
    XboxLive(Arc<str>),
    XboxSecure {
        xsts: Arc<str>,
        userhash: Arc<str>,
    },
    AccessToken(MinecraftAccessToken),
}

impl AuthStageWithData {
    pub fn stage(&self) -> AuthStage {
        match self {
            AuthStageWithData::Initial => AuthStage::Initial,
            AuthStageWithData::MsaRefresh(..) => AuthStage::MsaRefresh,
            AuthStageWithData::MsaAccess(..) => AuthStage::MsaAccess,
            AuthStageWithData::XboxLive(..) => AuthStage::XboxLive,
            AuthStageWithData::XboxSecure { .. } => AuthStage::XboxSecure,
            AuthStageWithData::AccessToken(..) => AuthStage::AccessToken,
        }
    }
}

fn is_fresh(now: DateTime<Utc>, expiry: DateTime<Utc>) -> bool {
    now + Duration::seconds(EXPIRY_SAFETY_MARGIN_SECS) < expiry
}

impl AccountCredentials {
    pub fn access_token(&self) -> Option<MinecraftAccessToken> {
        let now = Utc::now();
        if self.matches_client_id()
            && let Some(access_token) = &self.access_token
            && is_fresh(now, access_token.expiry)
        {
            Some(MinecraftAccessToken(Arc::clone(&access_token.token)))
        } else {
            None
        }
    }

    pub fn stage(&mut self) -> AuthStageWithData {
        if !self.matches_client_id() {
            // The browser flow can now obtain an independent set of Aurora credentials.
            *self = Self::default();
            return AuthStageWithData::Initial;
        }

        let now = Utc::now();

        // Try returning access token
        if let Some(access_token) = &self.access_token
            && is_fresh(now, access_token.expiry)
        {
            return AuthStageWithData::AccessToken(MinecraftAccessToken(Arc::clone(&access_token.token)));
        }
        self.access_token = None;

        // Try returning XboxSecure
        if let Some(xsts) = &self.xsts
            && is_fresh(now, xsts.expiry)
        {
            return AuthStageWithData::XboxSecure {
                xsts: Arc::clone(&xsts.token),
                userhash: Arc::clone(&xsts.userhash),
            };
        }
        self.xsts = None;

        // Try returning XboxLive
        if let Some(xbl) = &self.xbl
            && is_fresh(now, xbl.expiry)
        {
            return AuthStageWithData::XboxLive(Arc::clone(&xbl.token));
        }
        self.xbl = None;

        // Try returning MsaAccess
        if let Some(msa_access) = &self.msa_access
            && is_fresh(now, msa_access.expiry)
        {
            return AuthStageWithData::MsaAccess(Arc::clone(&msa_access.token));
        }
        self.msa_access = None;

        // Try returning MsaRefresh
        if let Some(msa_refresh) = &self.msa_refresh {
            return AuthStageWithData::MsaRefresh(Arc::clone(msa_refresh));
        }

        // No valid stage, return initial stage
        AuthStageWithData::Initial
    }

    fn matches_client_id(&self) -> bool {
        self.msa_refresh_force_client_id.as_deref().is_none_or(|id| id == CLIENT_ID)
    }
}

fn skip_if_none<T>(value: &Option<T>) -> bool {
    value.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_for_another_client_are_not_used_at_any_stage() {
        let mut creds = AccountCredentials {
            msa_refresh: Some("fixture-refresh".into()),
            msa_refresh_force_client_id: Some(format!("other-{CLIENT_ID}").into()),
            access_token: Some(TokenWithExpiry {
                token: "fixture-access".into(),
                expiry: Utc::now() + Duration::seconds(600),
            }),
            ..Default::default()
        };
        assert!(creds.access_token().is_none());
        assert_eq!(creds.stage().stage(), AuthStage::Initial);
        assert!(creds.msa_refresh.is_none());
        assert!(creds.access_token.is_none());
    }

    #[test]
    fn nearly_expired_tokens_fall_back_to_refresh() {
        let mut creds = AccountCredentials {
            msa_refresh: Some("refresh".into()),
            access_token: Some(TokenWithExpiry {
                token: "almost-dead".into(),
                expiry: Utc::now() + Duration::seconds(10),
            }),
            ..Default::default()
        };
        assert!(creds.access_token().is_none());
        assert_eq!(creds.stage().stage(), AuthStage::MsaRefresh);
        assert!(creds.access_token.is_none());

        creds.access_token = Some(TokenWithExpiry {
            token: "fresh".into(),
            expiry: Utc::now() + Duration::seconds(600),
        });
        assert!(creds.access_token().is_some());
        assert_eq!(creds.stage().stage(), AuthStage::AccessToken);
    }
}
