//! Shared wiremock setup for the integration tests.
#![allow(dead_code, clippy::unwrap_used)]

use lodestone_auth::{AccountManager, Endpoints, MemoryStore, SecretStore, Timing};
use lodestone_net::HttpClient;
use lodestone_store::DataDirs;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const CLIENT_ID: &str = "00000000-fixture-client-id";
pub const PROFILE_ID: &str = "069a79f444e94726a5befca90e38aaf5";
pub const MS_ACCESS: &str = "MS-ACCESS-TOKEN-fixture-0001";
pub const MS_REFRESH: &str = "MS-REFRESH-TOKEN-fixture-0001";
pub const MS_REFRESH_2: &str = "MS-REFRESH-TOKEN-fixture-0002";
pub const XBL_TOKEN: &str = "XBL-USER-TOKEN-fixture-0001";
pub const XSTS_TOKEN: &str = "XSTS-TOKEN-fixture-0001";
pub const DEVICE_CODE: &str = "DEVICE-CODE-fixture-0001";
pub const UHS: &str = "1234567890123456789";

pub fn fixture(name: &str) -> serde_json::Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

pub fn mc_token() -> String {
    fixture("mc_login.json")["access_token"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Every token string that must never leak into files, `Debug` output or logs.
pub fn all_tokens() -> Vec<String> {
    [
        MS_ACCESS,
        MS_REFRESH,
        MS_REFRESH_2,
        XBL_TOKEN,
        XSTS_TOKEN,
        DEVICE_CODE,
        "MS-ACCESS-TOKEN-fixture-0002",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([mc_token()])
    .collect()
}

/// Short timings so polling and timeout tests run quickly.
pub fn fast_timing() -> Timing {
    Timing {
        min_poll_interval: Duration::from_millis(1),
        slow_down_step: Duration::from_millis(20),
        browser_timeout: Duration::from_secs(60),
    }
}

pub fn json(status: u16, name: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(fixture(name))
}

pub struct Env {
    pub server: MockServer,
    pub manager: AccountManager,
    pub secrets: Arc<MemoryStore>,
    pub dirs: DataDirs,
    _tmp: TempDir,
}

impl Env {
    pub async fn new() -> Self {
        Self::with_client_id(Some(CLIENT_ID)).await
    }

    pub async fn with_client_id(client_id: Option<&str>) -> Self {
        let server = MockServer::start().await;
        let tmp = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(tmp.path().join("data"));
        let secrets = Arc::new(MemoryStore::new());
        let manager = Self::manager_for(&server, &dirs, secrets.clone(), client_id);
        Self {
            server,
            manager,
            secrets,
            dirs,
            _tmp: tmp,
        }
    }

    pub fn manager_for(
        server: &MockServer,
        dirs: &DataDirs,
        secrets: Arc<dyn SecretStore>,
        client_id: Option<&str>,
    ) -> AccountManager {
        AccountManager::with_parts(
            dirs.clone(),
            HttpClient::new().unwrap(),
            secrets,
            Endpoints::with_base(&server.uri()),
            client_id.map(str::to_owned),
        )
        .with_timing(fast_timing())
    }

    /// A second manager over the same files and secrets but an empty token cache,
    /// like a launcher restart.
    pub fn restarted(&self) -> AccountManager {
        Self::manager_for(
            &self.server,
            &self.dirs,
            self.secrets.clone(),
            Some(CLIENT_ID),
        )
    }

    pub async fn mount_device_code(&self) {
        Mock::given(method("POST"))
            .and(path("/consumers/oauth2/v2.0/devicecode"))
            .and(body_string_contains(format!("client_id={CLIENT_ID}")))
            .and(body_string_contains("scope=XboxLive.signin+offline_access"))
            .respond_with(json(200, "devicecode.json"))
            .expect(1)
            .mount(&self.server)
            .await;
    }

    /// Xbox user → XSTS → login_with_xbox → entitlements → profile, verifying
    /// that each step forwards the previous step's token.
    pub async fn mount_chain(&self, msa_access: &str, entitlements: &str, profile_ok: bool) {
        Mock::given(method("POST"))
            .and(path("/user/authenticate"))
            .and(header("x-xbl-contract-version", "1"))
            .and(body_partial_json(serde_json::json!({
                "Properties": {
                    "AuthMethod": "RPS",
                    "SiteName": "user.auth.xboxlive.com",
                    "RpsTicket": format!("d={msa_access}"),
                },
                "RelyingParty": "http://auth.xboxlive.com",
                "TokenType": "JWT",
            })))
            .respond_with(json(200, "xbox_user.json"))
            .mount(&self.server)
            .await;
        Mock::given(method("POST"))
            .and(path("/xsts/authorize"))
            .and(body_partial_json(serde_json::json!({
                "Properties": { "SandboxId": "RETAIL", "UserTokens": [XBL_TOKEN] },
                "RelyingParty": "rp://api.minecraftservices.com/",
                "TokenType": "JWT",
            })))
            .respond_with(json(200, "xsts.json"))
            .mount(&self.server)
            .await;
        Mock::given(method("POST"))
            .and(path("/authentication/login_with_xbox"))
            .and(body_partial_json(serde_json::json!({
                "identityToken": format!("XBL3.0 x={UHS};{XSTS_TOKEN}"),
            })))
            .respond_with(json(200, "mc_login.json"))
            .mount(&self.server)
            .await;
        let bearer = format!("Bearer {}", mc_token());
        Mock::given(method("GET"))
            .and(path("/entitlements/mcstore"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(json(200, entitlements))
            .mount(&self.server)
            .await;
        let profile = if profile_ok {
            json(200, "profile.json")
        } else {
            json(404, "profile_missing.json")
        };
        Mock::given(method("GET"))
            .and(path("/minecraft/profile"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(profile)
            .mount(&self.server)
            .await;
    }

    pub async fn mount_device_token_success(&self) {
        Mock::given(method("POST"))
            .and(path("/consumers/oauth2/v2.0/token"))
            .and(body_string_contains(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
            ))
            .and(body_string_contains(format!("device_code={DEVICE_CODE}")))
            .respond_with(json(200, "token.json"))
            .expect(1)
            .mount(&self.server)
            .await;
    }

    /// Device-code sign-in with a fast poll interval.
    pub async fn sign_in(&self) -> lodestone_auth::Account {
        let mut prompt = self.manager.begin_device_code().await.unwrap();
        prompt.interval = Duration::from_millis(5);
        self.manager.finish_device_code(prompt).await.unwrap()
    }

    pub fn accounts_toml(&self) -> String {
        std::fs::read_to_string(self.dirs.root.join("accounts.toml")).unwrap()
    }
}
