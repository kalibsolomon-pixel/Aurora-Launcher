use std::{borrow::Cow, cell::OnceCell, sync::Arc, time::Duration};

use chrono::Utc;
use oauth2::{
    AuthUrl, AuthorizationCode, Client, ClientId, CsrfToken, EndpointNotSet, EndpointSet, HttpClientError,
    PkceCodeChallenge, RedirectUrl, RefreshToken, RequestTokenError, Scope, StandardErrorResponse,
    StandardRevocableToken, TokenResponse, TokenUrl,
    basic::{
        BasicErrorResponse, BasicErrorResponseType, BasicRevocationErrorResponse, BasicTokenIntrospectionResponse,
        BasicTokenResponse,
    },
};
use schema::minecraft_profile::MinecraftProfileResponse;
use serde::Deserialize;

use crate::{
    constants,
    models::{
        FinishedAuthorization, MinecraftAccessToken, MinecraftLoginWithXboxRequest, MinecraftLoginWithXboxResponse,
        MsaTokens, PendingAuthorization, TokenWithExpiry, XboxLiveAuthenticateRequest,
        XboxLiveAuthenticateRequestProperties, XboxLiveAuthenticateResponse, XboxLiveSecurityTokenRequest,
        XboxLiveSecurityTokenRequestProperties, XboxLiveSecurityTokenResponse, XstsToken,
    },
};

const XBOX_SIGN_IN_SCOPE: &str = "XboxLive.signin";
const OFFLINE_ACCESS_SCOPE: &str = "offline_access";
const OAUTH_SCOPES: &str = "XboxLive.signin offline_access";

type OAuthClient = oauth2::Client<
    BasicErrorResponse,
    BasicTokenResponse,
    BasicTokenIntrospectionResponse,
    StandardRevocableToken,
    BasicRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointSet,
>;

pub struct Authenticator {
    oauth2_client: OnceCell<OAuthClient>,
    client: reqwest::Client,
}

#[derive(thiserror::Error, Debug)]
pub enum MsaAuthorizationError {
    #[error("Could not connect to Microsoft sign-in")]
    ConnectionError,
    #[error("Microsoft session expired or was revoked. Please sign in again.")]
    InvalidGrant,
    #[error("Microsoft rejected this sign-in attempt. Please try again.")]
    AuthorizationCodeRejected,
    #[error("Microsoft rejected the sign-in request ({0:?})")]
    ExternalError(Option<BasicErrorResponseType>),
    #[error("Unexpected response from Microsoft sign-in")]
    InternalError,
    #[error("Microsoft sign-in did not return a refresh credential. Please sign in again.")]
    MissingRefreshToken,
}

impl MsaAuthorizationError {
    pub fn is_connection_error(&self) -> bool {
        matches!(self, Self::ConnectionError)
    }

    pub fn is_invalid_grant(&self) -> bool {
        matches!(self, Self::InvalidGrant)
    }
}

impl From<RequestTokenError<HttpClientError<reqwest::Error>, StandardErrorResponse<BasicErrorResponseType>>>
    for MsaAuthorizationError
{
    fn from(
        value: RequestTokenError<HttpClientError<reqwest::Error>, StandardErrorResponse<BasicErrorResponseType>>,
    ) -> Self {
        match value {
            RequestTokenError::ServerResponse(server_response) => match server_response.error() {
                BasicErrorResponseType::InvalidClient => {
                    Self::ExternalError(Some(BasicErrorResponseType::InvalidClient))
                },
                BasicErrorResponseType::InvalidGrant => Self::InvalidGrant,
                BasicErrorResponseType::InvalidRequest => {
                    Self::ExternalError(Some(BasicErrorResponseType::InvalidRequest))
                },
                BasicErrorResponseType::InvalidScope => Self::ExternalError(Some(BasicErrorResponseType::InvalidScope)),
                BasicErrorResponseType::UnauthorizedClient => {
                    Self::ExternalError(Some(BasicErrorResponseType::UnauthorizedClient))
                },
                BasicErrorResponseType::UnsupportedGrantType => {
                    Self::ExternalError(Some(BasicErrorResponseType::UnsupportedGrantType))
                },
                BasicErrorResponseType::Extension(_) => Self::ExternalError(None),
            },
            RequestTokenError::Request(_) => Self::ConnectionError,
            RequestTokenError::Parse(..) => Self::InternalError,
            RequestTokenError::Other(_) => Self::InternalError,
        }
    }
}

#[derive(thiserror::Error, Debug)]
pub enum XboxAuthenticateError {
    #[error("Could not connect to Xbox or Minecraft authentication")]
    ConnectionError,
    #[error("Unexpected response from Xbox/Minecraft authentication")]
    SerializationError,
    #[error("Authentication service returned HTTP {0}")]
    NonOkHttpStatus(reqwest::StatusCode),
    #[error("{message}")]
    XstsDenied {
        xerr: u64,
        message: &'static str,
    },
    #[error("Xbox Live rejected sign-in (code {0})")]
    XstsUnknown(u64),
    #[error("This Microsoft account does not own Minecraft: Java Edition (or has not set up a Minecraft profile yet).")]
    NoMinecraftProfile,
    #[error("Missing Xbox user identity")]
    MissingXui,
    #[error("Missing Xbox userhash")]
    MissingUhs,
}

impl XboxAuthenticateError {
    pub fn is_connection_error(&self) -> bool {
        matches!(self, Self::ConnectionError)
    }

    pub fn is_account_condition(&self) -> bool {
        matches!(self, Self::XstsDenied { .. } | Self::XstsUnknown(_) | Self::NoMinecraftProfile)
    }
}

impl From<reqwest::Error> for XboxAuthenticateError {
    fn from(_: reqwest::Error) -> Self {
        Self::ConnectionError
    }
}

#[derive(Deserialize)]
struct XstsErrorBody {
    #[serde(rename = "XErr")]
    xerr: Option<u64>,
}

/// Maps only evidence-backed Xbox XSTS `XErr` codes; unknown codes remain generic.
pub fn map_xsts_error(xerr: u64) -> XboxAuthenticateError {
    let message = match xerr {
        2148916233 => {
            "This Microsoft account does not have an Xbox profile. Sign in at xbox.com once to create one, then try again."
        },
        2148916235 => "Xbox Live is not available in this account's country or region.",
        2148916236 | 2148916237 => "This Microsoft account requires adult verification on xbox.com before signing in.",
        2148916238 => {
            "This is a child Microsoft account and must be added to a Microsoft family group before signing in."
        },
        _ => return XboxAuthenticateError::XstsUnknown(xerr),
    };
    XboxAuthenticateError::XstsDenied { xerr, message }
}

impl Authenticator {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            oauth2_client: OnceCell::new(),
        }
    }

    fn oauth2_client(&self) -> &OAuthClient {
        self.oauth2_client.get_or_init(|| {
            Client::new(ClientId::new(constants::CLIENT_ID.to_string()))
                .set_auth_type(oauth2::AuthType::RequestBody)
                .set_auth_uri(AuthUrl::new(constants::AUTH_URL.to_string()).unwrap())
                .set_token_uri(TokenUrl::new(constants::TOKEN_URL.to_string()).unwrap())
        })
    }

    pub fn create_authorization(&mut self, redirect_uri: &str) -> PendingAuthorization {
        let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
        let redirect = RedirectUrl::new(redirect_uri.to_owned()).expect("valid loopback redirect URI");

        let (url, csrf_token) = self
            .oauth2_client()
            .authorize_url(CsrfToken::new_random)
            .set_redirect_uri(Cow::Owned(redirect))
            .add_extra_param("response_mode", "query")
            .add_extra_param("prompt", "select_account")
            .add_scope(Scope::new(XBOX_SIGN_IN_SCOPE.to_owned()))
            .add_scope(Scope::new(OFFLINE_ACCESS_SCOPE.to_owned()))
            .set_pkce_challenge(pkce_challenge)
            .url();

        PendingAuthorization {
            url,
            redirect_uri: redirect_uri.to_owned(),
            csrf_token,
            pkce_verifier,
        }
    }

    pub async fn finish_authorization(
        &mut self,
        finished: FinishedAuthorization,
    ) -> Result<MsaTokens, MsaAuthorizationError> {
        let redirect =
            RedirectUrl::new(finished.pending.redirect_uri).map_err(|_| MsaAuthorizationError::InternalError)?;
        let token_response = self
            .oauth2_client()
            .exchange_code(AuthorizationCode::new(finished.code))
            .set_redirect_uri(Cow::Owned(redirect))
            .set_pkce_verifier(finished.pending.pkce_verifier)
            .add_extra_param("scope", OAUTH_SCOPES)
            .request_async(&self.client)
            .await;

        let token_response = token_response.map_err(|error| match MsaAuthorizationError::from(error) {
            MsaAuthorizationError::InvalidGrant => MsaAuthorizationError::AuthorizationCodeRejected,
            error => error,
        })?;
        let refresh = token_response
            .refresh_token()
            .filter(|token| !token.secret().is_empty())
            .ok_or(MsaAuthorizationError::MissingRefreshToken)?;

        let expires_in = token_response.expires_in().unwrap_or(Duration::from_secs(3600));
        let expires_at = Utc::now() + expires_in;
        Ok(MsaTokens {
            access: TokenWithExpiry {
                token: token_response.access_token().secret().as_str().into(),
                expiry: expires_at,
            },
            refresh: Some(refresh.secret().as_str().into()),
        })
    }

    pub async fn refresh_msa(
        &mut self,
        refresh: &str,
        force_client_id: &Option<Arc<str>>,
    ) -> Result<Option<MsaTokens>, MsaAuthorizationError> {
        // A refresh token issued to another application's client ID is never used; the user signs in again.
        if let Some(force_client_id) = force_client_id
            && &**force_client_id != constants::CLIENT_ID
        {
            return Ok(None);
        }
        let client = self.oauth2_client();

        let token_response = client
            .exchange_refresh_token(&RefreshToken::new(refresh.to_string()))
            .add_scope(Scope::new(XBOX_SIGN_IN_SCOPE.to_owned()))
            .add_scope(Scope::new(OFFLINE_ACCESS_SCOPE.to_owned()))
            .request_async(&self.client)
            .await;

        let token_response = token_response?;

        let expires_in = token_response.expires_in().unwrap_or(Duration::from_secs(3600));
        let expires_at = Utc::now() + expires_in;
        Ok(Some(MsaTokens {
            access: TokenWithExpiry {
                token: token_response.access_token().secret().as_str().into(),
                expiry: expires_at,
            },
            refresh: token_response
                .refresh_token()
                .filter(|v| !v.secret().is_empty())
                .map(|v| v.secret().as_str().into()),
        }))
    }

    pub async fn authenticate_xbox(&mut self, msa_access: &str) -> Result<TokenWithExpiry, XboxAuthenticateError> {
        let request = XboxLiveAuthenticateRequest {
            properties: XboxLiveAuthenticateRequestProperties {
                auth_method: "RPS",
                site_name: "user.auth.xboxlive.com",
                rps_ticket: &format!("d={}", msa_access),
            },
            relying_party: "http://auth.xboxlive.com",
            token_type: "JWT",
        };

        let response = self.client.post(constants::XBOX_AUTHENTICATE_URL).json(&request).send().await?;

        if response.status() != reqwest::StatusCode::OK {
            return Err(XboxAuthenticateError::NonOkHttpStatus(response.status()));
        }

        let bytes = response.bytes().await?;

        let response: XboxLiveAuthenticateResponse =
            serde_json::from_slice(&bytes).map_err(|_| XboxAuthenticateError::SerializationError)?;

        let skew = Utc::now() - response.issue_instant;
        Ok(TokenWithExpiry {
            token: response.token,
            expiry: response.not_after + skew,
        })
    }

    pub async fn obtain_xsts(&mut self, xbl: &str) -> Result<XstsToken, XboxAuthenticateError> {
        let request = XboxLiveSecurityTokenRequest {
            properties: XboxLiveSecurityTokenRequestProperties {
                sandbox_id: "RETAIL",
                user_tokens: &[xbl],
            },
            relying_party: "rp://api.minecraftservices.com/",
            token_type: "JWT",
        };

        let response = self.client.post(constants::XSTS_AUTHORIZE_URL).json(&request).send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;

        if status != reqwest::StatusCode::OK {
            if status == reqwest::StatusCode::UNAUTHORIZED
                && let Ok(body) = serde_json::from_slice::<XstsErrorBody>(&bytes)
                && let Some(xerr) = body.xerr
            {
                return Err(map_xsts_error(xerr));
            }
            return Err(XboxAuthenticateError::NonOkHttpStatus(status));
        }

        let response: XboxLiveSecurityTokenResponse =
            serde_json::from_slice(&bytes).map_err(|_| XboxAuthenticateError::SerializationError)?;

        let skew = Utc::now() - response.issue_instant;
        Ok(XstsToken {
            token: response.token,
            expiry: response.not_after + skew,
            userhash: response
                .display_claims
                .xui
                .first()
                .ok_or(XboxAuthenticateError::MissingXui)?
                .get("uhs")
                .ok_or(XboxAuthenticateError::MissingUhs)?
                .as_str()
                .into(),
        })
    }

    pub async fn authenticate_minecraft(
        &mut self,
        xsts: &str,
        userhash: &str,
    ) -> Result<TokenWithExpiry, XboxAuthenticateError> {
        let request = MinecraftLoginWithXboxRequest {
            identity_token: &format!("XBL3.0 x={};{}", userhash, xsts),
        };

        let response = self.client.post(constants::MINECRAFT_LOGIN_WITH_XBOX_URL).json(&request).send().await?;

        if response.status() != reqwest::StatusCode::OK {
            return Err(XboxAuthenticateError::NonOkHttpStatus(response.status()));
        }

        let bytes = response.bytes().await?;

        let response: MinecraftLoginWithXboxResponse =
            serde_json::from_slice(&bytes).map_err(|_| XboxAuthenticateError::SerializationError)?;

        Ok(TokenWithExpiry {
            token: response.access_token,
            expiry: Utc::now() + Duration::from_secs(response.expires_in as u64),
        })
    }

    pub async fn get_minecraft_profile(
        &mut self,
        access_token: &MinecraftAccessToken,
    ) -> Result<MinecraftProfileResponse, XboxAuthenticateError> {
        let response = self
            .client
            .get(constants::MINECRAFT_PROFILE_URL)
            .bearer_auth(access_token.secret())
            .send()
            .await?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(XboxAuthenticateError::NoMinecraftProfile);
        }
        if response.status() != reqwest::StatusCode::OK {
            return Err(XboxAuthenticateError::NonOkHttpStatus(response.status()));
        }

        let bytes = response.bytes().await?;

        serde_json::from_slice(&bytes).map_err(|_| XboxAuthenticateError::SerializationError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[test]
    fn authorization_url_requests_xbox_signin_and_offline_access_with_dynamic_redirect() {
        let mut auth = Authenticator::new(reqwest::Client::new());
        let pending = auth.create_authorization("http://localhost:54321/");
        let pairs: std::collections::HashMap<_, _> = pending.url.query_pairs().collect();
        assert_eq!(pairs.get("client_id").map(AsRef::as_ref), Some(constants::CLIENT_ID));
        assert_eq!(pairs.get("redirect_uri").map(AsRef::as_ref), Some("http://localhost:54321/"));
        assert_eq!(pairs.get("scope").map(AsRef::as_ref), Some("XboxLive.signin offline_access"));
        assert_eq!(pairs.get("response_mode").map(AsRef::as_ref), Some("query"));
        assert_eq!(pairs.get("prompt").map(AsRef::as_ref), Some("select_account"));
        assert_eq!(pairs.get("code_challenge_method").map(AsRef::as_ref), Some("S256"));
    }

    #[tokio::test]
    async fn authorization_code_exchange_reuses_the_exact_redirect_and_public_client_parameters() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let token_url = TokenUrl::new(format!("http://{}/token", listener.local_addr().unwrap())).unwrap();
        let mut auth =
            Authenticator::new(reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap());
        auth.oauth2_client = OnceCell::from(auth.oauth2_client().clone().set_token_uri(token_url));
        let pending = auth.create_authorization("http://localhost:54321/");
        let advertised_redirect =
            pending.url.query_pairs().find(|(key, _)| key == "redirect_uri").unwrap().1.into_owned();
        let verifier = pending.pkce_verifier.secret().clone();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line.to_ascii_lowercase());
            }
            assert!(!headers.lines().any(|line| line.starts_with("authorization:")));
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let response_body = r#"{"access_token":"fixture-access","refresh_token":"fixture-refresh","token_type":"Bearer","expires_in":3600}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                response_body.len()
            );
            stream.get_mut().write_all(response.as_bytes()).await.unwrap();
            body
        });

        auth.finish_authorization(FinishedAuthorization {
            pending,
            code: "fixture-code".into(),
        })
        .await
        .unwrap();
        let body = server.await.unwrap();
        let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(&body).collect();
        assert!(form["redirect_uri"] == advertised_redirect);
        assert!(form["code_verifier"] == verifier);
        assert!(form["scope"] == OAUTH_SCOPES);
        assert!(form["client_id"] == constants::CLIENT_ID);
        assert!(!form.contains_key("client_secret"));
    }

    #[test]
    fn xsts_error_mapping_covers_documented_codes_and_keeps_unknown_generic() {
        assert!(matches!(
            map_xsts_error(2148916233),
            XboxAuthenticateError::XstsDenied { xerr: 2148916233, .. }
        ));
        assert!(matches!(
            map_xsts_error(2148916235),
            XboxAuthenticateError::XstsDenied { xerr: 2148916235, .. }
        ));
        assert!(matches!(
            map_xsts_error(2148916236),
            XboxAuthenticateError::XstsDenied { xerr: 2148916236, .. }
        ));
        assert!(matches!(
            map_xsts_error(2148916237),
            XboxAuthenticateError::XstsDenied { xerr: 2148916237, .. }
        ));
        assert!(matches!(
            map_xsts_error(2148916238),
            XboxAuthenticateError::XstsDenied { xerr: 2148916238, .. }
        ));
        assert!(matches!(map_xsts_error(9999999999), XboxAuthenticateError::XstsUnknown(9999999999)));
    }
}
