//! A fake Microsoft/Xbox/Minecraft backend (wiremock) for tests of sign-in, in the core and in
//! the UI (feature `test-support`). Nothing here talks to the network or a real account.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use lodestone_auth::{AccountManager, Endpoints, FileStore, MemoryStore, SecretStore, Timing};
use lodestone_net::HttpClient;
use lodestone_store::DataDirs;
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The client ID the fake manager is configured with.
pub const FAKE_CLIENT_ID: &str = "00000000-fixture-client-id";
/// The user code the fake device-code endpoint hands out.
pub const FAKE_USER_CODE: &str = "ABCD1234";
/// The Minecraft name the fake profile endpoint returns.
pub const FAKE_PLAYER_NAME: &str = "FixturePlayer";
/// XSTS `XErr` of a child account (an adult has to add it to a family).
pub const XERR_CHILD_ACCOUNT: u64 = 2_148_916_238;

const DEVICE_CODE: &str = include_str!("../../tests/fixtures/auth/devicecode.json");
const TOKEN: &str = include_str!("../../tests/fixtures/auth/token.json");
const XBOX_USER: &str = include_str!("../../tests/fixtures/auth/xbox_user.json");
const XSTS: &str = include_str!("../../tests/fixtures/auth/xsts.json");
const XSTS_ERROR: &str = include_str!("../../tests/fixtures/auth/xsts_error.json");
const MC_LOGIN: &str = include_str!("../../tests/fixtures/auth/mc_login.json");
const ENTITLEMENTS: &str = include_str!("../../tests/fixtures/auth/entitlements.json");
const PROFILE: &str = include_str!("../../tests/fixtures/auth/profile.json");

/// A mock server playing every service of the sign-in chain.
pub struct FakeAuth {
    server: MockServer,
    file_secrets: bool,
}

fn json(status: u16, body: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json")
}

impl FakeAuth {
    /// Start the server (no routes yet).
    pub fn start() -> Self {
        Self {
            server: futures::executor::block_on(MockServer::start()),
            file_secrets: false,
        }
    }

    /// Keep secrets in a plain file (the fallback store) instead of in memory, so the UI shows
    /// its warning.
    #[must_use]
    pub fn with_file_secrets(mut self) -> Self {
        self.file_secrets = true;
        self
    }

    /// Base URL of the server.
    pub fn uri(&self) -> String {
        self.server.uri()
    }

    /// A manager over `dirs` that talks to this server, keeps secrets in memory and polls
    /// quickly.
    pub fn manager(&self, dirs: DataDirs, client_id: Option<&str>) -> AccountManager {
        let secrets: Arc<dyn SecretStore> = if self.file_secrets {
            Arc::new(FileStore::new(dirs.root.join("secrets.toml")))
        } else {
            Arc::new(MemoryStore::new())
        };
        AccountManager::with_parts(
            dirs,
            HttpClient::new().unwrap(),
            secrets,
            Endpoints::with_base(&self.uri()),
            client_id.map(str::to_owned),
        )
        .with_timing(Timing {
            min_poll_interval: Duration::from_millis(1),
            slow_down_step: Duration::from_millis(20),
            browser_timeout: Duration::from_secs(60),
        })
    }

    async fn mount(&self, verb: &str, route: &str, response: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    /// The device-code endpoint ([`FAKE_USER_CODE`], valid for 15 minutes).
    pub fn mount_device_code(&self) {
        futures::executor::block_on(self.mount(
            "POST",
            "/consumers/oauth2/v2.0/devicecode",
            json(200, DEVICE_CODE),
        ));
    }

    /// The token endpoint says the user signed in.
    pub fn mount_token(&self) {
        futures::executor::block_on(self.mount(
            "POST",
            "/consumers/oauth2/v2.0/token",
            json(200, TOKEN),
        ));
    }

    /// Xbox → XSTS → Minecraft login → entitlements (the game is owned) → profile
    /// ([`FAKE_PLAYER_NAME`]).
    pub fn mount_chain(&self) {
        futures::executor::block_on(async {
            self.mount("POST", "/user/authenticate", json(200, XBOX_USER))
                .await;
            self.mount("POST", "/xsts/authorize", json(200, XSTS)).await;
            self.mount(
                "POST",
                "/authentication/login_with_xbox",
                json(200, MC_LOGIN),
            )
            .await;
            self.mount("GET", "/entitlements/mcstore", json(200, ENTITLEMENTS))
                .await;
            self.mount("GET", "/minecraft/profile", json(200, PROFILE))
                .await;
        });
    }

    /// Everything a successful device-code sign-in needs.
    pub fn mount_sign_in(&self) {
        self.mount_device_code();
        self.mount_token();
        self.mount_chain();
    }

    /// Sign-in gets as far as Xbox, whose XSTS service refuses with `xerr`
    /// (for example [`XERR_CHILD_ACCOUNT`]).
    pub fn mount_xsts_error(&self, xerr: u64) {
        let body = XSTS_ERROR.replace("2148916233", &xerr.to_string());
        futures::executor::block_on(async {
            self.mount("POST", "/user/authenticate", json(200, XBOX_USER))
                .await;
            self.mount("POST", "/xsts/authorize", json(401, &body))
                .await;
        });
    }
}
