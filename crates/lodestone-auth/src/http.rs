//! Small request helpers. Bodies of these requests carry tokens, so errors never
//! include request or response bodies.

use lodestone_net::HttpClient;
use lodestone_types::{Error, Result, Secret};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json<T: DeserializeOwned>(&self, what: &str) -> Result<T> {
        parse_json(what, &self.body)
    }

    /// Error for an unexpected status, without the body.
    pub fn status_error(&self, url: &str) -> Error {
        Error::Network {
            url: url.to_owned(),
            status: Some(self.status),
            message: format!("server answered HTTP {}", self.status),
        }
    }
}

/// Parse JSON without echoing input in the error: serde_json messages can quote
/// unexpected string values, which here may be tokens.
pub(crate) fn parse_json<T: DeserializeOwned>(what: &str, body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| {
        Error::parse(
            what,
            format!(
                "{:?} error at line {} column {}",
                e.classify(),
                e.line(),
                e.column()
            ),
        )
    })
}

fn transport(url: &str, err: reqwest::Error) -> Error {
    let status = err.status().map(|s| s.as_u16());
    Error::Network {
        url: url.to_owned(),
        status,
        message: err.without_url().to_string(),
    }
}

async fn finish(url: &str, req: reqwest::RequestBuilder) -> Result<Response> {
    let resp = req
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| transport(url, e))?;
    let status = resp.status().as_u16();
    let body = resp.bytes().await.map_err(|e| transport(url, e))?.to_vec();
    Ok(Response { status, body })
}

/// `POST` an `application/x-www-form-urlencoded` body.
pub(crate) async fn post_form(
    http: &HttpClient,
    url: &str,
    fields: &[(&str, &str)],
) -> Result<Response> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    let req = http
        .inner()
        .post(url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .body(body);
    finish(url, req).await
}

/// `POST` a JSON body, with extra headers.
pub(crate) async fn post_json<T: Serialize + ?Sized>(
    http: &HttpClient,
    url: &str,
    body: &T,
    headers: &[(&str, &str)],
) -> Result<Response> {
    let mut req = http
        .inner()
        .post(url)
        .header(ACCEPT, "application/json")
        .json(body);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    finish(url, req).await
}

/// `GET` with a bearer token.
pub(crate) async fn get_bearer(http: &HttpClient, url: &str, token: &Secret) -> Result<Response> {
    let req = http
        .inner()
        .get(url)
        .header(ACCEPT, "application/json")
        .bearer_auth(token.expose());
    finish(url, req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize, Debug)]
    #[allow(dead_code)]
    struct T {
        n: u32,
    }

    #[test]
    fn parse_errors_do_not_echo_input() {
        let err = parse_json::<T>("thing", br#"{"n":"super-secret-token"}"#).unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("super-secret-token"), "{msg}");
        assert!(msg.contains("thing"));
    }
}
