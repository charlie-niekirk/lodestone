//! Browser sign-in: OAuth authorization code + PKCE with a loopback redirect.

use base64::Engine as _;
use lodestone_types::{Error, Result, Secret};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const RESPONSE_OK: &str = "<!doctype html><meta charset=utf-8><title>Lodestone</title>\
<body style=\"font-family:sans-serif;text-align:center;margin-top:4em\">\
<h2>Signed in</h2><p>You can close this window and return to Lodestone.</p>";
const RESPONSE_ERR: &str = "<!doctype html><meta charset=utf-8><title>Lodestone</title>\
<body style=\"font-family:sans-serif;text-align:center;margin-top:4em\">\
<h2>Sign-in did not complete</h2><p>Return to Lodestone and try again.</p>";

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_b64(len: usize) -> Result<String> {
    let mut buf = vec![0u8; len];
    getrandom::fill(&mut buf).map_err(|e| Error::other(format!("no system randomness: {e}")))?;
    Ok(b64url(&buf))
}

/// PKCE verifier and S256 challenge.
pub(crate) struct Pkce {
    pub verifier: Secret,
    pub challenge: String,
}

impl Pkce {
    pub fn generate() -> Result<Self> {
        let verifier = random_b64(32)?;
        Ok(Self::from_verifier(verifier))
    }

    pub fn from_verifier(verifier: String) -> Self {
        let challenge = b64url(Sha256::digest(verifier.as_bytes()).as_slice());
        Self {
            verifier: Secret::new(verifier),
            challenge,
        }
    }
}

pub(crate) fn random_state() -> Result<String> {
    random_b64(16)
}

/// Listens on `127.0.0.1:<port>` (and `[::1]:<port>` when possible, since browsers may
/// resolve `localhost` to either).
pub(crate) struct Loopback {
    v4: TcpListener,
    v6: Option<TcpListener>,
    port: u16,
}

/// What the redirect carried.
pub(crate) enum Redirect {
    Code(Secret),
    Error(String),
}

impl Loopback {
    pub async fn bind() -> Result<Self> {
        let v4 = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .map_err(|e| Error::other(format!("could not open a local port for sign-in: {e}")))?;
        let port = v4
            .local_addr()
            .map_err(|e| Error::other(format!("local port: {e}")))?
            .port();
        let v6 = TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port)))
            .await
            .ok();
        Ok(Self { v4, v6, port })
    }

    /// `http://localhost:<port>`, exactly as registered with Azure (any port is allowed).
    pub fn redirect_uri(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    async fn accept(&self) -> std::io::Result<TcpStream> {
        match &self.v6 {
            Some(v6) => tokio::select! {
                r = self.v4.accept() => r.map(|(s, _)| s),
                r = v6.accept() => r.map(|(s, _)| s),
            },
            None => self.v4.accept().await.map(|(s, _)| s),
        }
    }

    /// Wait for the redirect whose `state` matches. Other requests (favicon, stray
    /// connections) get a 404 and are ignored.
    pub async fn wait(&self, expected_state: &str) -> Result<Redirect> {
        loop {
            let mut stream = self
                .accept()
                .await
                .map_err(|e| Error::other(format!("sign-in listener failed: {e}")))?;
            let Some(target) = read_request_target(&mut stream).await else {
                continue;
            };
            let Some(query) = parse_redirect(&target) else {
                let _ = respond(&mut stream, "404 Not Found", "").await;
                continue;
            };
            if query.state.as_deref() != Some(expected_state) {
                let _ = respond(&mut stream, "400 Bad Request", RESPONSE_ERR).await;
                continue;
            }
            if let Some(code) = query.code {
                let _ = respond(&mut stream, "200 OK", RESPONSE_OK).await;
                return Ok(Redirect::Code(Secret::new(code)));
            }
            let _ = respond(&mut stream, "200 OK", RESPONSE_ERR).await;
            let msg = match (query.error, query.error_description) {
                (Some(e), Some(d)) => format!("{e}: {d}"),
                (Some(e), None) => e,
                _ => "no authorization code in redirect".to_owned(),
            };
            return Ok(Redirect::Error(msg));
        }
    }
}

/// Read the request line (`GET <target> HTTP/1.1`) and return the target.
async fn read_request_target(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read = async {
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
                return Some(());
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .ok()??;
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    (method == "GET").then(|| target.to_owned())
}

async fn respond(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.shutdown().await
}

#[derive(Default)]
pub(crate) struct RedirectQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

/// Parse `/?code=..&state=..` (the root path only).
pub(crate) fn parse_redirect(target: &str) -> Option<RedirectQuery> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/" {
        return None;
    }
    let mut q = RedirectQuery::default();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let v = Some(v.into_owned());
        match k.as_ref() {
            "code" => q.code = v,
            "state" => q.state = v,
            "error" => q.error = v,
            "error_description" => q.error_description = v,
            _ => {}
        }
    }
    Some(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_s256() {
        // Cross-checked with Python: base64url(sha256(verifier)) without padding.
        let p = Pkce::from_verifier("dBjftJeZ4CVP-mJ0hgOq1tIo8EQhdA4wYgzLu0w".into());
        assert_eq!(p.challenge, "YBtNQ7brPH7y1XJROKROKy9zZRdq5O72GEwemjBTqAc");
        let p = Pkce::generate().unwrap();
        assert_eq!(p.verifier.expose().len(), 43);
        assert!(!p.challenge.contains('='));
        assert_ne!(random_state().unwrap(), random_state().unwrap());
    }

    #[test]
    fn redirect_parsing() {
        let q = parse_redirect("/?code=M.abc&state=xyz").unwrap();
        assert_eq!(q.code.as_deref(), Some("M.abc"));
        assert_eq!(q.state.as_deref(), Some("xyz"));
        let q =
            parse_redirect("/?error=access_denied&error_description=no%20thanks&state=s").unwrap();
        assert_eq!(q.error.as_deref(), Some("access_denied"));
        assert_eq!(q.error_description.as_deref(), Some("no thanks"));
        assert!(parse_redirect("/favicon.ico").is_none());
    }
}
