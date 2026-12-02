//! Microsoft identity platform (OAuth 2.0): device code, auth code + PKCE, refresh.

use crate::config::MSA_SCOPE;
use crate::endpoints::Endpoints;
use crate::http::{Response, post_form};
use lodestone_net::HttpClient;
use lodestone_types::{Error, Result, Secret};
use serde::Deserialize;

const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

#[derive(Debug, Deserialize)]
pub(crate) struct DeviceCodeResponse {
    pub user_code: String,
    pub device_code: Secret,
    pub verification_uri: String,
    pub expires_in: u64,
    #[serde(default)]
    pub interval: Option<u64>,
}

/// Tokens from the `/token` endpoint. Only the refresh token is ever persisted.
#[derive(Debug, Deserialize)]
pub(crate) struct MsaTokens {
    pub access_token: Secret,
    #[serde(default)]
    pub refresh_token: Option<Secret>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OAuthError {
    pub error: String,
    #[serde(default)]
    pub error_description: Option<String>,
}

impl OAuthError {
    /// The first line of the description (AAD appends trace and correlation IDs).
    fn summary(&self) -> String {
        match self
            .error_description
            .as_deref()
            .and_then(|d| d.lines().next())
        {
            Some(d) if !d.trim().is_empty() => format!("{}: {}", self.error, d.trim()),
            _ => self.error.clone(),
        }
    }

    /// Map an OAuth error to a user-facing [`Error::Auth`].
    pub fn into_error(self) -> Error {
        let msg = match self.error.as_str() {
            "expired_token" | "code_expired" => {
                "The sign-in code expired before it was used. Start sign-in again.".to_owned()
            }
            "authorization_declined" | "access_denied" => "Sign-in was declined.".to_owned(),
            "invalid_grant" => {
                "Your Microsoft sign-in has expired or was revoked. Sign in again.".to_owned()
            }
            "invalid_client" | "unauthorized_client" => format!(
                "Microsoft rejected Lodestone's client ID; sign-in is misconfigured ({})",
                self.summary()
            ),
            _ => format!("Microsoft sign-in failed ({})", self.summary()),
        };
        Error::Auth(msg)
    }
}

/// Outcome of one poll of the token endpoint.
pub(crate) enum TokenReply {
    Tokens(MsaTokens),
    Error(OAuthError),
}

fn token_reply(url: &str, resp: Response) -> Result<TokenReply> {
    if resp.is_success() {
        return Ok(TokenReply::Tokens(resp.json("Microsoft token response")?));
    }
    // OAuth errors come back as 400/401 with an `error` field.
    match resp.json::<OAuthError>("Microsoft error response") {
        Ok(e) => Ok(TokenReply::Error(e)),
        Err(_) => Err(resp.status_error(url)),
    }
}

pub(crate) async fn device_code(
    http: &HttpClient,
    ep: &Endpoints,
    client_id: &str,
) -> Result<DeviceCodeResponse> {
    let url = ep.device_code();
    let resp = post_form(
        http,
        &url,
        &[("client_id", client_id), ("scope", MSA_SCOPE)],
    )
    .await?;
    if resp.is_success() {
        return resp.json("Microsoft device code response");
    }
    match resp.json::<OAuthError>("Microsoft error response") {
        Ok(e) => Err(e.into_error()),
        Err(_) => Err(resp.status_error(&url)),
    }
}

pub(crate) async fn poll_device_code(
    http: &HttpClient,
    ep: &Endpoints,
    client_id: &str,
    device_code: &Secret,
) -> Result<TokenReply> {
    let url = ep.token();
    let resp = post_form(
        http,
        &url,
        &[
            ("grant_type", DEVICE_CODE_GRANT),
            ("client_id", client_id),
            ("device_code", device_code.expose()),
        ],
    )
    .await?;
    token_reply(&url, resp)
}

async fn token_or_error(
    http: &HttpClient,
    ep: &Endpoints,
    fields: &[(&str, &str)],
) -> Result<MsaTokens> {
    let url = ep.token();
    let resp = post_form(http, &url, fields).await?;
    match token_reply(&url, resp)? {
        TokenReply::Tokens(t) => Ok(t),
        TokenReply::Error(e) => Err(e.into_error()),
    }
}

pub(crate) async fn refresh(
    http: &HttpClient,
    ep: &Endpoints,
    client_id: &str,
    refresh_token: &Secret,
) -> Result<MsaTokens> {
    token_or_error(
        http,
        ep,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("scope", MSA_SCOPE),
            ("refresh_token", refresh_token.expose()),
        ],
    )
    .await
}

pub(crate) async fn exchange_code(
    http: &HttpClient,
    ep: &Endpoints,
    client_id: &str,
    code: &Secret,
    redirect_uri: &str,
    verifier: &Secret,
) -> Result<MsaTokens> {
    token_or_error(
        http,
        ep,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("scope", MSA_SCOPE),
            ("code", code.expose()),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier.expose()),
        ],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_mapping() {
        let e = OAuthError {
            error: "expired_token".into(),
            error_description: None,
        };
        assert!(matches!(e.into_error(), Error::Auth(m) if m.contains("expired")));
        let e = OAuthError {
            error: "weird".into(),
            error_description: Some("AADSTS1: nope\r\nTrace ID: x".into()),
        };
        let Error::Auth(m) = e.into_error() else {
            panic!()
        };
        assert_eq!(m, "Microsoft sign-in failed (weird: AADSTS1: nope)");
    }
}
