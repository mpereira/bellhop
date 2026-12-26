//! The transport for a real server.

use std::time::Duration;

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::{Call, Refusal};
use serde::Deserialize;
use ureq::http::{Request, Uri};

use crate::transport::{CallError, Transport};

#[derive(Clone, Debug)]
pub struct HttpConfig {
    /// For one request with its answer.
    pub timeout: Duration,
    /// Larger answers are an error. A page of changes must fit.
    pub answer_bytes: u64,
}

impl HttpConfig {
    /// What [`Bellhop::open`](crate::Bellhop::open) takes. A server's address is such as
    /// `https://sync.example.com`. Plain HTTP works only for this computer, because
    /// the token would be readable on the way.
    pub fn connect(self) -> impl Fn(&str) -> Result<HttpTransport, CallError> + Send + Sync {
        move |server| HttpTransport::new(server, &self)
    }
}

pub struct HttpTransport {
    agent: ureq::Agent,
    server: String,
    answer_bytes: u64,
}

/// Whether this is an address with plain HTTP on this computer.
#[must_use]
pub fn is_this_computer(address: &str) -> bool {
    let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"];
    // Without an at sign, or http://localhost:x@example.com would pass.
    !address.contains('@')
        && local.iter().any(|start| {
            let rest = address.strip_prefix(start);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        })
}

impl HttpTransport {
    pub fn new(server: &str, config: &HttpConfig) -> Result<Self, CallError> {
        let is_safe = server.starts_with("https://") || is_this_computer(server);
        let address = server.parse::<Uri>().ok();
        let is_whole = address.as_ref().and_then(Uri::authority).is_some_and(|it| {
            !it.host().is_empty() && (it.port_u16().is_some() || it.as_str() == it.host())
        });
        if !is_safe || !is_whole || server.contains(['@', '?', '#']) {
            return Err(CallError::Address);
        }
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(config.timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Ok(Self {
            agent,
            server: server.trim_end_matches('/').to_owned(),
            answer_bytes: config.answer_bytes,
        })
    }
}

impl Transport for HttpTransport {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        let network = |error: &dyn std::fmt::Display| CallError::Network(error.to_string());
        let (method, path) = call.route();
        let server = &self.server;
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{server}{path}"))
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {}", token.to_text()));
        }
        let body = call.body().map_err(|error| network(&error))?;
        let request = request
            .body(body.unwrap_or_default())
            .map_err(|_| CallError::Address)?;
        let mut answer = self.agent.run(request).map_err(|error| network(&error))?;
        let status = answer.status();
        let body = answer
            .body_mut()
            .with_config()
            .limit(self.answer_bytes)
            .read_to_vec()
            .map_err(|error| match error {
                ureq::Error::BodyExceedsLimit(most) => CallError::TooLarge(most),
                error => network(&error),
            })?;
        if status.is_success() {
            return Ok(body);
        }
        // Something between here and the server can answer too.
        let said = error_of(&body);
        let known = said
            .clone()
            .map(|it| serde_json::from_value::<Refusal>(it.into()));
        if let Some(Ok(refusal)) = known {
            return Err(refusal.into());
        }
        let new = said.filter(|it| status.is_client_error() && is_name(it));
        Err(new.map_or_else(
            || network(&format_args!("status {status}")),
            CallError::OtherRefusal,
        ))
    }
}

/// What `{"error": "…"}` says. Any other body is not from the server.
fn error_of(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        error: String,
    }
    // It would take a list with one text too.
    let is_object = body.trim_ascii_start().starts_with(b"{");
    let body: Body = is_object.then(|| serde_json::from_slice(body).ok())??;
    Some(body.error)
}

/// Whether it looks like the name of a refusal of a newer server, and not like a
/// sentence.
fn is_name(error: &str) -> bool {
    let is_letter = |it: u8| it.is_ascii_lowercase() || it == b'_';
    (1..=64).contains(&error.len()) && error.bytes().all(is_letter)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a call says when the server answers with this.
    fn error(status: &str, body: &'static str, answer_bytes: u64) -> crate::Error {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        let length = body.len();
        let answer = format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\n\r\n{body}");
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut device, _) = server.accept().unwrap();
            assert!(device.read(&mut [0; 4096]).unwrap() > 0);
            device.write_all(answer.as_bytes()).unwrap();
        });
        let connect = HttpConfig {
            timeout: Duration::from_secs(10),
            answer_bytes,
        }
        .connect();
        let result = connect(&address).unwrap().send(None, &Call::OpenPairing);
        result.unwrap_err().into()
    }

    #[test]
    fn a_larger_answer_than_allowed_is_no_reason_to_try_again() {
        let error = error("200 OK", "[1,2,3,4,5]", 10);
        let is_too_large = matches!(error, crate::Error::Call(CallError::TooLarge(10)));
        assert!(is_too_large && !error.can_retry(), "{error:?}");
    }

    /// A newer server can refuse for a reason that this version does not know. What
    /// something on the way says is no answer of the server.
    #[test]
    fn a_new_refusal_is_an_answer() {
        for (status, body, is_refusal) in [
            ("400 Bad Request", r#"{"error":"not_known_yet"}"#, true),
            ("409 Conflict", r#"{"error":"not_known_yet"}"#, true),
            (
                "500 Internal Server Error",
                r#"{"error":"not_known_yet"}"#,
                false,
            ),
            (
                "403 Forbidden",
                r#"{"error":"Blocked by the proxy"}"#,
                false,
            ),
            ("403 Forbidden", r#"{"error":"blocked","id":1}"#, false),
            ("403 Forbidden", r#"{"error":"unauthorized","id":1}"#, false),
            ("403 Forbidden", r#"{"error":""}"#, false),
            ("404 Not Found", "<html>", false),
            ("403 Forbidden", r#"["blocked"]"#, false),
            (
                "403 Forbidden",
                r#"{"error":"blocked","error":"unauthorized"}"#,
                false,
            ),
            ("403 Forbidden", r#"["unauthorized"]"#, false),
        ] {
            let error = error(status, body, 1000);
            let is_new = matches!(&error, crate::Error::Call(CallError::OtherRefusal(name)) if name == "not_known_yet");
            assert_eq!(is_new, is_refusal, "{status} {body}: {error:?}");
            assert_eq!(error.can_retry(), !is_refusal);
        }
    }

    #[test]
    fn plain_http_works_only_for_this_computer() {
        let connect = HttpConfig {
            timeout: Duration::from_secs(1),
            answer_bytes: 1,
        }
        .connect();
        let open = |server: &str| connect(server).is_ok();
        for server in [
            "https://example.com",
            "https://example.com:8443/bellhop/",
            "http://localhost:80",
            "http://127.0.0.1",
        ] {
            assert!(open(server), "{server}");
        }
        for server in [
            "http://example.com",
            "http://localhost.example.com",
            "http://localhost:1@example.com",
            "ftp://example.com",
            "https://example.com@other.com",
            // These would fail only at the first request.
            "https://",
            "https://bad host",
            "https://example.com:port",
            "https://example.com?to=other",
            "https://example.com#top",
            "",
        ] {
            assert!(!open(server), "{server}");
        }
    }
}
