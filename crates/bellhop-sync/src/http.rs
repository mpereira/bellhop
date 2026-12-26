//! The transport for a real server.

use std::time::Duration;

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::{Call, ErrorBody};
use ureq::http::Request;

use crate::transport::{CallError, Transport};

#[derive(Clone, Debug)]
pub struct HttpConfig {
    /// Such as `https://sync.example.com`. Plain HTTP works only for this
    /// computer, because the token would be readable on the way.
    pub server: String,
    /// For one request with its answer.
    pub timeout: Duration,
    /// Larger answers are an error. A page of changes must fit.
    pub answer_bytes: u64,
}

pub struct HttpTransport {
    agent: ureq::Agent,
    config: HttpConfig,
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
    pub fn new(config: HttpConfig) -> Result<Self, CallError> {
        let safe = config.server.starts_with("https://") && !config.server.contains('@');
        if !(safe || is_this_computer(&config.server)) {
            return Err(CallError::Address);
        }
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(config.timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Ok(Self { agent, config })
    }
}

impl Transport for HttpTransport {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        let network = |error: &dyn std::fmt::Display| CallError::Network(error.to_string());
        let (method, path) = call.route();
        let server = self.config.server.trim_end_matches('/');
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
            .limit(self.config.answer_bytes)
            .read_to_vec()
            .map_err(|error| match error {
                ureq::Error::BodyExceedsLimit(most) => CallError::TooLarge(most),
                error => network(&error),
            })?;
        if status.is_success() {
            return Ok(body);
        }
        // Something between here and the server can answer too.
        match serde_json::from_slice::<ErrorBody>(&body) {
            Ok(body) => Err(body.error.into()),
            Err(_) => Err(network(&format_args!("status {status}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_larger_answer_than_allowed_is_no_reason_to_try_again() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut device, _) = server.accept().unwrap();
            assert!(device.read(&mut [0; 4096]).unwrap() > 0);
            let answer = "HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n[1,2,3,4,5]";
            device.write_all(answer.as_bytes()).unwrap();
        });
        let transport = HttpTransport::new(HttpConfig {
            server: address,
            timeout: Duration::from_secs(10),
            answer_bytes: 10,
        });
        let error = transport.unwrap().send(None, &Call::OpenPairing);
        assert!(matches!(error, Err(CallError::TooLarge(10))), "{error:?}");
        assert!(!crate::Error::from(error.unwrap_err()).can_retry());
    }

    #[test]
    fn plain_http_works_only_for_this_computer() {
        let open = |server: &str| {
            HttpTransport::new(HttpConfig {
                server: server.into(),
                timeout: Duration::from_secs(1),
                answer_bytes: 1,
            })
            .is_ok()
        };
        for server in [
            "https://example.com",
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
            "",
        ] {
            assert!(!open(server), "{server}");
        }
    }
}
