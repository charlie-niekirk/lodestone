//! Thin wrapper over `reqwest` that sets our User-Agent and maps errors.

use bytes::Bytes;
use lodestone_types::{Error, Result, user_agent};
use serde::de::DeserializeOwned;
use std::error::Error as _;
use std::time::Duration;

/// Timeout for whole small requests ([`HttpClient::get_json`] / [`get_bytes`](HttpClient::get_bytes)).
const SMALL_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct HttpClient {
    client: reqwest::Client,
}

/// An error plus whether retrying the same request could plausibly help.
///
/// `lodestone_types::Error::is_transient` treats every status-less network error as
/// transient; downloads need the finer split (TLS, redirect and builder errors are
/// permanent), so the decision is carried alongside the error here.
#[derive(Debug)]
pub(crate) struct Failure {
    pub error: Error,
    pub retry: bool,
}

impl From<Error> for Failure {
    /// Only integrity failures (hash or size mismatch) are worth retrying among
    /// non-network errors; I/O and parse errors will fail the same way again.
    fn from(error: Error) -> Self {
        let retry = matches!(error, Error::HashMismatch { .. });
        Self { error, retry }
    }
}

/// TLS handshake/certificate problems surface as connect errors; they are permanent.
fn looks_like_tls_failure(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "certificate",
        "invalid peer",
        "unknownissuer",
        "handshake",
        "tls",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

/// Convert a transport error, including its cause chain, without leaking
/// the URL twice.
pub(crate) fn network_failure(url: &str, err: reqwest::Error) -> Failure {
    let err = err.without_url();
    let status = err.status().map(|s| s.as_u16());
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(s) = source {
        message.push_str(": ");
        message.push_str(&s.to_string());
        source = s.source();
    }
    let retry = match status {
        Some(code) => is_retryable_status(code),
        None => {
            (err.is_connect() || err.is_timeout() || err.is_body() || err.is_decode())
                && !err.is_builder()
                && !err.is_redirect()
                && !looks_like_tls_failure(&message)
        }
    };
    Failure {
        error: Error::Network {
            url: url.to_owned(),
            status,
            message,
        },
        retry,
    }
}

pub(crate) fn is_retryable_status(code: u16) -> bool {
    code == 408 || code == 429 || (500..600).contains(&code)
}

pub(crate) fn status_failure(url: &str, status: reqwest::StatusCode) -> Failure {
    Failure {
        error: Error::Network {
            url: url.to_owned(),
            status: Some(status.as_u16()),
            message: format!("server answered {status}"),
        },
        retry: is_retryable_status(status.as_u16()),
    }
}

impl HttpClient {
    /// rustls, `lodestone-types::user_agent()`, 15 s connect timeout and a 30 s
    /// stall (read) timeout. There is deliberately no overall timeout so big
    /// downloads work; small requests set their own.
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| Error::other(format!("could not build HTTP client: {e}")))?;
        Ok(Self { client })
    }

    /// The underlying client, for providers that need custom requests.
    /// Requests built from it already carry our User-Agent.
    pub fn inner(&self) -> &reqwest::Client {
        &self.client
    }

    async fn send(
        &self,
        url: &str,
        timeout: Option<Duration>,
    ) -> std::result::Result<reqwest::Response, Failure> {
        let mut req = self.client.get(url);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        let resp = req.send().await.map_err(|e| network_failure(url, e))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(status_failure(url, status));
        }
        Ok(resp)
    }

    /// Start a GET and return the response if the status is 2xx (used by downloads).
    pub(crate) async fn get_stream(
        &self,
        url: &str,
    ) -> std::result::Result<reqwest::Response, Failure> {
        self.send(url, None).await
    }

    pub async fn get_bytes(&self, url: &str) -> Result<Bytes> {
        let resp = self
            .send(url, Some(SMALL_REQUEST_TIMEOUT))
            .await
            .map_err(|f| f.error)?;
        resp.bytes()
            .await
            .map_err(|e| network_failure(url, e).error)
    }

    pub async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let bytes = self.get_bytes(url).await?;
        serde_json::from_slice(&bytes).map_err(|e| Error::parse(url, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[derive(serde::Deserialize, Debug, PartialEq)]
    struct Thing {
        name: String,
    }

    #[tokio::test]
    async fn sends_user_agent_and_parses_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/thing"))
            .and(header("user-agent", user_agent().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"name":"x"}"#))
            .expect(1)
            .mount(&server)
            .await;
        let c = HttpClient::new().unwrap();
        let t: Thing = c
            .get_json(&format!("{}/thing", server.uri()))
            .await
            .unwrap();
        assert_eq!(t, Thing { name: "x".into() });
    }

    #[tokio::test]
    async fn maps_errors() {
        let server = MockServer::start().await;
        Mock::given(path("/missing"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(path("/bad"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;
        let c = HttpClient::new().unwrap();
        let err = c
            .get_bytes(&format!("{}/missing", server.uri()))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            Error::Network {
                status: Some(404),
                ..
            }
        ));
        assert!(!err.is_transient());
        let err = c
            .get_json::<Thing>(&format!("{}/bad", server.uri()))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Parse { .. }));
        // Nothing is listening on port 1: transport failure, no status, transient.
        let err = c.get_bytes("http://127.0.0.1:1/").await.unwrap_err();
        assert!(matches!(err, Error::Network { status: None, .. }));
        assert!(err.is_transient());
    }

    #[test]
    fn builder_errors_are_not_retryable() {
        let err = reqwest::Client::new().get("not a url").build().unwrap_err();
        let f = network_failure("not a url", err);
        assert!(!f.retry);
        assert!(!looks_like_tls_failure("connection refused"));
        assert!(looks_like_tls_failure(
            "invalid peer certificate: UnknownIssuer"
        ));
    }
}
