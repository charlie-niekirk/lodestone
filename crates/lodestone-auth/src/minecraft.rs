//! Minecraft services: Xbox login, entitlements and profile.

use crate::endpoints::Endpoints;
use crate::http::{get_bearer, parse_json, post_json};
use base64::Engine as _;
use lodestone_net::HttpClient;
use lodestone_types::{AccountId, Error, PlayerProfile, Result, Secret};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoginRequest {
    identity_token: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct MinecraftToken {
    pub access_token: Secret,
    pub expires_in: u64,
}

#[derive(Deserialize)]
struct Entitlements {
    #[serde(default)]
    items: Vec<Entitlement>,
}

#[derive(Deserialize)]
struct Entitlement {
    name: String,
}

#[derive(Deserialize)]
struct ProfileResponse {
    id: String,
    name: String,
    #[serde(default)]
    skins: Vec<Skin>,
}

#[derive(Deserialize)]
struct Skin {
    #[serde(default)]
    state: String,
    url: String,
}

pub(crate) async fn login_with_xbox(
    http: &HttpClient,
    ep: &Endpoints,
    uhs: &str,
    xsts: &Secret,
) -> Result<MinecraftToken> {
    let url = ep.login_with_xbox();
    let body = LoginRequest {
        identity_token: format!("XBL3.0 x={uhs};{}", xsts.expose()),
    };
    let resp = post_json(http, &url, &body, &[]).await?;
    if resp.is_success() {
        return resp.json("Minecraft login response");
    }
    match resp.status {
        401 | 403 => Err(Error::Auth(
            "Minecraft services refused the Xbox sign-in.".into(),
        )),
        _ => Err(resp.status_error(&url)),
    }
}

/// Whether the account owns Minecraft (Java Edition) according to `/entitlements/mcstore`.
pub(crate) async fn owns_game(http: &HttpClient, ep: &Endpoints, token: &Secret) -> Result<bool> {
    let url = ep.entitlements();
    let resp = get_bearer(http, &url, token).await?;
    if !resp.is_success() {
        return Err(resp.status_error(&url));
    }
    let e: Entitlements = resp.json("Minecraft entitlements")?;
    Ok(e.items
        .iter()
        .any(|i| i.name == "game_minecraft" || i.name == "product_minecraft"))
}

/// The Minecraft profile, or `None` when the account has no profile (404).
pub(crate) async fn profile(
    http: &HttpClient,
    ep: &Endpoints,
    token: &Secret,
) -> Result<Option<PlayerProfile>> {
    let url = ep.profile();
    let resp = get_bearer(http, &url, token).await?;
    if resp.status == 404 {
        return Ok(None);
    }
    if !resp.is_success() {
        return Err(resp.status_error(&url));
    }
    let p: ProfileResponse = resp.json("Minecraft profile")?;
    let uuid = uuid::Uuid::parse_str(&p.id).map_err(|e| Error::parse("Minecraft profile id", e))?;
    let skin_url = p
        .skins
        .iter()
        .find(|s| s.state.eq_ignore_ascii_case("ACTIVE"))
        .or(p.skins.first())
        .map(|s| s.url.clone());
    Ok(Some(PlayerProfile {
        id: AccountId::new(uuid.simple().to_string()),
        uuid: uuid.hyphenated().to_string(),
        name: p.name,
        skin_url,
    }))
}

/// Best-effort `xuid` claim from the Minecraft access token (a JWT). Never fails.
pub(crate) fn xuid_from_jwt(token: &Secret) -> Option<String> {
    #[derive(Deserialize)]
    struct Claims {
        xuid: Option<serde_json::Value>,
    }
    let payload = token.expose().split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Claims = parse_json("token claims", &bytes).ok()?;
    match claims.xuid? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xuid_claim() {
        let enc = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        let t = Secret::new(format!("{}.{}.sig", enc("{}"), enc(r#"{"xuid":"2535"}"#)));
        assert_eq!(xuid_from_jwt(&t).as_deref(), Some("2535"));
        assert_eq!(xuid_from_jwt(&Secret::new("opaque")), None);
        let t = Secret::new(format!("a.{}.b", enc(r#"{"sub":"x"}"#)));
        assert_eq!(xuid_from_jwt(&t), None);
    }
}
