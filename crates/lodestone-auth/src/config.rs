//! Static configuration: Azure client ID, OAuth scope and secret-store names.

/// Environment variable that supplies the Azure (Microsoft identity platform) client ID
/// at runtime. It is also read at build time via `option_env!`.
pub const MSA_CLIENT_ID_ENV: &str = "LODESTONE_MSA_CLIENT_ID";

/// The committed Azure client ID. `None` until Lodestone's Azure app is approved for
/// Minecraft API access; the value is public once set (it is not a secret).
pub const MSA_CLIENT_ID: Option<&str> = None;

/// Scope requested from Microsoft: Xbox Live sign-in plus a refresh token.
pub const MSA_SCOPE: &str = "XboxLive.signin offline_access";

/// Service name for entries in the OS credential store.
pub const SECRET_SERVICE: &str = "Lodestone";

/// Error message when no client ID is configured.
pub const NOT_CONFIGURED: &str = "Microsoft sign-in is not configured";

/// Azure client ID: `LODESTONE_MSA_CLIENT_ID` env at runtime, else `option_env!` at
/// build time, else the committed [`MSA_CLIENT_ID`] (None until approved).
pub fn msa_client_id() -> Option<String> {
    resolve_client_id(
        std::env::var(MSA_CLIENT_ID_ENV).ok(),
        option_env!("LODESTONE_MSA_CLIENT_ID"),
        MSA_CLIENT_ID,
    )
}

/// [`msa_client_id`] with every source passed explicitly. Blank values are ignored.
pub fn resolve_client_id(
    runtime: Option<String>,
    build_time: Option<&str>,
    committed: Option<&str>,
) -> Option<String> {
    fn clean(s: &str) -> Option<String> {
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_owned())
    }
    runtime
        .as_deref()
        .and_then(clean)
        .or_else(|| build_time.and_then(clean))
        .or_else(|| committed.and_then(clean))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_blanks() {
        assert_eq!(
            resolve_client_id(Some("rt".into()), Some("bt"), Some("c")).as_deref(),
            Some("rt")
        );
        assert_eq!(
            resolve_client_id(Some("  ".into()), Some("bt"), Some("c")).as_deref(),
            Some("bt")
        );
        assert_eq!(
            resolve_client_id(None, Some(""), Some("c")).as_deref(),
            Some("c")
        );
        assert_eq!(resolve_client_id(None, None, None), None);
    }
}
