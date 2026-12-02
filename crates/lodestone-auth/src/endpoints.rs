//! Service base URLs, overridable so tests can point everything at `wiremock`.

/// Base URLs of every service in the sign-in chain. Paths are appended by the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// Microsoft identity platform authority, e.g. `https://login.microsoftonline.com/consumers`.
    /// `/oauth2/v2.0/{devicecode,token,authorize}` are appended.
    pub msa_authority: String,
    /// Xbox Live user authentication, e.g. `https://user.auth.xboxlive.com`.
    pub xbox_user: String,
    /// Xbox Secure Token Service, e.g. `https://xsts.auth.xboxlive.com`.
    pub xsts: String,
    /// Minecraft services, e.g. `https://api.minecraftservices.com`.
    pub minecraft: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self::production()
    }
}

impl Endpoints {
    pub fn production() -> Self {
        Self {
            msa_authority: "https://login.microsoftonline.com/consumers".into(),
            xbox_user: "https://user.auth.xboxlive.com".into(),
            xsts: "https://xsts.auth.xboxlive.com".into(),
            minecraft: "https://api.minecraftservices.com".into(),
        }
    }

    /// Every service under one base URL (a mock server): the authority becomes
    /// `<base>/consumers`, the rest are `<base>` itself.
    pub fn with_base(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            msa_authority: format!("{base}/consumers"),
            xbox_user: base.to_owned(),
            xsts: base.to_owned(),
            minecraft: base.to_owned(),
        }
    }

    fn join(base: &str, path: &str) -> String {
        format!("{}{path}", base.trim_end_matches('/'))
    }

    pub(crate) fn device_code(&self) -> String {
        Self::join(&self.msa_authority, "/oauth2/v2.0/devicecode")
    }
    pub(crate) fn token(&self) -> String {
        Self::join(&self.msa_authority, "/oauth2/v2.0/token")
    }
    pub(crate) fn authorize(&self) -> String {
        Self::join(&self.msa_authority, "/oauth2/v2.0/authorize")
    }
    pub(crate) fn xbox_authenticate(&self) -> String {
        Self::join(&self.xbox_user, "/user/authenticate")
    }
    pub(crate) fn xsts_authorize(&self) -> String {
        Self::join(&self.xsts, "/xsts/authorize")
    }
    pub(crate) fn login_with_xbox(&self) -> String {
        Self::join(&self.minecraft, "/authentication/login_with_xbox")
    }
    pub(crate) fn entitlements(&self) -> String {
        Self::join(&self.minecraft, "/entitlements/mcstore")
    }
    pub(crate) fn profile(&self) -> String {
        Self::join(&self.minecraft, "/minecraft/profile")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let e = Endpoints::production();
        assert_eq!(
            e.token(),
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/token"
        );
        assert_eq!(
            e.xsts_authorize(),
            "https://xsts.auth.xboxlive.com/xsts/authorize"
        );
        let m = Endpoints::with_base("http://127.0.0.1:9/");
        assert_eq!(
            m.device_code(),
            "http://127.0.0.1:9/consumers/oauth2/v2.0/devicecode"
        );
        assert_eq!(m.profile(), "http://127.0.0.1:9/minecraft/profile");
    }
}
