//! Xbox Live user token and XSTS token for the Minecraft relying party.

use crate::endpoints::Endpoints;
use crate::http::post_json;
use lodestone_net::HttpClient;
use lodestone_types::{Error, Result, Secret};
use serde::{Deserialize, Serialize};

const XBL_HEADERS: &[(&str, &str)] = &[("x-xbl-contract-version", "1")];

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct UserAuthRequest<'a> {
    properties: UserAuthProperties<'a>,
    relying_party: &'a str,
    token_type: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct UserAuthProperties<'a> {
    auth_method: &'a str,
    site_name: &'a str,
    rps_ticket: String,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct XstsRequest<'a> {
    properties: XstsProperties<'a>,
    relying_party: &'a str,
    token_type: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct XstsProperties<'a> {
    sandbox_id: &'a str,
    user_tokens: [&'a str; 1],
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct XboxToken {
    pub token: Secret,
    pub display_claims: DisplayClaims,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DisplayClaims {
    #[serde(default)]
    pub xui: Vec<XboxUserClaims>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct XboxUserClaims {
    /// User hash, paired with the XSTS token in `XBL3.0 x=<uhs>;<token>`.
    pub uhs: String,
    /// Xbox user ID, when the relying party includes it.
    #[serde(default)]
    pub xid: Option<String>,
}

impl XboxToken {
    pub fn uhs(&self) -> Result<&str> {
        self.display_claims
            .xui
            .first()
            .map(|c| c.uhs.as_str())
            .ok_or_else(|| Error::Auth("Xbox Live returned no user hash".into()))
    }

    pub fn xid(&self) -> Option<&str> {
        self.display_claims.xui.first()?.xid.as_deref()
    }
}

#[derive(Debug, Deserialize)]
struct XstsError {
    #[serde(rename = "XErr")]
    xerr: u64,
}

/// Friendly message for an XSTS `XErr` code.
pub fn xsts_error_message(xerr: u64) -> String {
    match xerr {
        2148916233 => "This Microsoft account has no Xbox profile. Sign in once at xbox.com to \
                       create one, then try again."
            .into(),
        2148916235 => "Xbox Live is not available in your country or region.".into(),
        2148916236 | 2148916237 => "This account needs adult verification on the Xbox website \
                                    before it can sign in."
            .into(),
        2148916238 => "This is a child account. An adult must add it to a Microsoft family \
                       group before it can play."
            .into(),
        2148916227 => "This Xbox account has been banned.".into(),
        2148916229 => "Parental controls on this account block online play.".into(),
        other => format!("Xbox Live refused sign-in (XErr {other})."),
    }
}

pub(crate) async fn user_token(
    http: &HttpClient,
    ep: &Endpoints,
    msa_access: &Secret,
) -> Result<XboxToken> {
    let url = ep.xbox_authenticate();
    let body = UserAuthRequest {
        properties: UserAuthProperties {
            auth_method: "RPS",
            site_name: "user.auth.xboxlive.com",
            rps_ticket: format!("d={}", msa_access.expose()),
        },
        relying_party: "http://auth.xboxlive.com",
        token_type: "JWT",
    };
    let resp = post_json(http, &url, &body, XBL_HEADERS).await?;
    if !resp.is_success() {
        if resp.status == 401 {
            return Err(Error::Auth(
                "Xbox Live rejected the Microsoft sign-in. Sign in again.".into(),
            ));
        }
        return Err(resp.status_error(&url));
    }
    resp.json("Xbox Live user token response")
}

pub(crate) async fn xsts_token(
    http: &HttpClient,
    ep: &Endpoints,
    user_token: &XboxToken,
) -> Result<XboxToken> {
    let url = ep.xsts_authorize();
    let body = XstsRequest {
        properties: XstsProperties {
            sandbox_id: "RETAIL",
            user_tokens: [user_token.token.expose()],
        },
        relying_party: "rp://api.minecraftservices.com/",
        token_type: "JWT",
    };
    let resp = post_json(http, &url, &body, XBL_HEADERS).await?;
    if !resp.is_success() {
        if let Ok(e) = resp.json::<XstsError>("XSTS error") {
            return Err(Error::Auth(xsts_error_message(e.xerr)));
        }
        return Err(resp.status_error(&url));
    }
    resp.json("XSTS token response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert!(xsts_error_message(2148916233).contains("no Xbox profile"));
        assert!(xsts_error_message(2148916235).contains("region"));
        assert_eq!(
            xsts_error_message(2148916236),
            xsts_error_message(2148916237)
        );
        assert!(xsts_error_message(2148916238).contains("child"));
        assert!(xsts_error_message(1).contains("XErr 1"));
    }
}
