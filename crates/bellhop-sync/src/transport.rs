//! How requests leave the device, and what their answers mean.

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::{Call, Refusal};
use http::uri::Uri;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, request};
use serde::Deserialize;

use crate::store::BoxError;

/// The HTTP client of your app, for [`Bellhop::open_with`](crate::Bellhop::open_with). Each
/// request has its whole address, which need not always be the server's.
pub trait Transport: Send + Sync {
    /// Sends one request and returns the answer. Bellhop reads the body itself, and stops at
    /// its own limit.
    ///
    /// - Every status is an answer, also 404 and 503. An error means that no answer came, so
    ///   Bellhop tries again later.
    /// - Never follow a redirect. The request can hold the device's token.
    /// - `timeout` is for all of it, with the body.
    /// - A cancelled call stops between two requests, so this one may finish.
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Box<dyn Read + Send>>, BoxError>;

    /// Whether this client may use this address. It asks no network.
    ///
    /// - A server that your user typed, also for a setup that is not finished: after a no, the
    ///   call fails with [`PromptReason::Address`](crate::PromptReason::Address). A new setup
    ///   at another address takes the place of that one.
    /// - The server of a finished account, after an update of your app: the calls fail with
    ///   [`ErrorAction::Fatal`](crate::ErrorAction::Fatal), and what was saved stays until your
    ///   app takes the address again.
    /// - The link to a part of a file: the transfer fails.
    ///
    /// Without your own answer it is always yes, also for an address with `http://`, where
    /// everybody on the way can read the device's token.
    fn accepts(&self, address: &str) -> bool {
        let _ = address;
        true
    }
}

impl<T: Transport + ?Sized> Transport for Arc<T> {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Box<dyn Read + Send>>, BoxError> {
        (**self).send(request, timeout)
    }

    fn accepts(&self, address: &str) -> bool {
        (**self).accepts(address)
    }
}

/// Why a call to the server did not work.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The server said no, for this reason.
    #[error(transparent)]
    Refused(Refusal),
    /// And how long the server wants the device to wait, when it says that.
    #[error("{}", Refusal::RateLimited)]
    RateLimited(Option<Duration>),
    /// A newer server can have reasons that this version does not know. It did not do
    /// what it was asked.
    #[error("the server refused the request: {0}")]
    OtherRefusal(String),
    /// The server may or may not have acted on the request.
    #[error("no answer from the server: {0}")]
    Network(#[source] BoxError),
    /// Trying again brings the same answer, so the limit has to be higher.
    #[error("the server's answer is larger than {0} bytes, the most that the app allows")]
    TooLarge(usize),
    /// The address has no `http://` or `https://`, or [`Transport::accepts`] refuses it.
    #[error("the server's address must be a whole one, and one that the app may use")]
    Address,
}

impl From<Refusal> for CallError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::RateLimited => Self::RateLimited(None),
            refusal => Self::Refused(refusal),
        }
    }
}

/// One server, and the way to it.
#[derive(Clone)]
pub struct Way {
    transport: Arc<dyn Transport>,
    /// The server's address, as the user typed it.
    pub server: Arc<str>,
    timeout: Duration,
    max_answer_bytes: usize,
}

impl Way {
    /// A server's address is such as `https://sync.example.com`. One that could never work
    /// fails here, and not at the first request.
    pub(crate) fn new(
        transport: Arc<dyn Transport>,
        server: &str,
        timeout: Duration,
        max_answer_bytes: usize,
    ) -> Result<Self, CallError> {
        let address = server.parse::<Uri>().ok();
        let is_whole = address.is_some_and(|address| {
            let is_http = matches!(address.scheme_str(), Some("http" | "https"));
            let host = address.authority().filter(|it| !it.host().is_empty());
            is_http && host.is_some_and(|it| it.port_u16().is_some() || it.as_str() == it.host())
        });
        if !is_whole || server.contains(['@', '?', '#']) || !transport.accepts(server) {
            return Err(CallError::Address);
        }
        Ok(Self {
            transport,
            server: server.into(),
            timeout,
            max_answer_bytes,
        })
    }

    /// Sends one call and returns the JSON of the answer.
    pub(crate) fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        let (method, path) = call.route();
        let server = self.server.trim_end_matches('/');
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{server}{path}"))
            .header("content-type", "application/json");
        if let Some(token) = token {
            let token = HeaderValue::from_str(&format!("Bearer {}", token.to_text()));
            let mut token = token.map_err(|_| CallError::Address)?;
            token.set_sensitive(true); // An app that logs its requests does not log this.
            request = request.header("authorization", token);
        }
        let body = call
            .body()
            .map_err(|error| CallError::Network(error.into()))?;
        let request = (request.body(body.unwrap_or_default())).map_err(|_| CallError::Address)?;
        let answer = self.transport.send(request, self.timeout);
        let (head, answer) = answer.map_err(CallError::Network)?.into_parts();
        let (status, mut body) = (head.status, Vec::new());
        let most = self.max_answer_bytes;
        let read = answer
            .take((most as u64).saturating_add(1))
            .read_to_end(&mut body);
        read.map_err(|error| CallError::Network(error.into()))?;
        if body.len() > most {
            return Err(CallError::TooLarge(most));
        }
        if status.is_success() {
            return Ok(body);
        }
        // Something between here and the server can answer too.
        let said = error_of(&body);
        let known = said
            .clone()
            .map(|it| serde_json::from_value::<Refusal>(it.into()));
        if let Some(Ok(refusal)) = known {
            // The server never says one with the status of another. Who believed it could take
            // an account for deleted.
            if refusal.status() != status.as_u16() {
                return Err(CallError::Network(format!("status {status}").into()));
            }
            return Err(match refusal {
                Refusal::RateLimited => CallError::RateLimited(wait(&head.headers)),
                refusal => refusal.into(),
            });
        }
        let new = said.filter(|it| status.is_client_error() && is_name(it));
        Err(match new {
            Some(new) => CallError::OtherRefusal(new),
            None if status == StatusCode::PAYLOAD_TOO_LARGE => Refusal::TooLarge.into(),
            None => CallError::Network(format!("status {status}").into()),
        })
    }

    /// Sends one part of a file to the file store. Returns whether none was there already.
    pub fn put_part(
        &self,
        link: &str,
        headers: &[(&str, String)],
        part: Vec<u8>,
    ) -> Result<bool, BoxError> {
        let request = Request::put(link);
        let request = (headers.iter()).fold(request, |it, (name, value)| it.header(*name, value));
        match self.part(link, request, part, 0)? {
            (200..=299, _) => Ok(true),
            (412, _) => Ok(false),
            (status, _) => Err(format!("status {status}").into()),
        }
    }

    /// Gets one part, or nothing when the file store does not have it. Reads no more than one
    /// byte above `size`, which is enough to see that it is wrong.
    pub fn get_part(&self, link: &str, size: usize) -> Result<Option<Vec<u8>>, BoxError> {
        match self.part(link, Request::get(link), Vec::new(), size + 1)? {
            (200, part) => Ok(Some(part)),
            (404, _) => Ok(None),
            (status, _) => Err(format!("status {status}").into()),
        }
    }

    /// The server names the link, and can name any address. So the device's token never goes
    /// there, and plain HTTP works only when the server has it too.
    fn part(
        &self,
        link: &str,
        request: request::Builder,
        body: Vec<u8>,
        most: usize,
    ) -> Result<(u16, Vec<u8>), BoxError> {
        let is_plain = self.server.starts_with("http://") && link.starts_with("http://");
        if !link.starts_with("https://") && !is_plain {
            return Err("its link does not start with https://".into());
        }
        if !self.transport.accepts(link) {
            return Err("your app does not use the address of its link".into());
        }
        let answer = self.transport.send(request.body(body)?, self.timeout)?;
        let (head, body) = answer.into_parts();
        let mut part = Vec::new();
        body.take(most as u64).read_to_end(&mut part)?;
        Ok((head.status.as_u16(), part))
    }
}

/// Only seconds count. A date would need the right time on the device.
fn wait(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers.get("retry-after")?.to_str().ok()?.parse().ok()?;
    Some(Duration::from_secs(seconds))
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
