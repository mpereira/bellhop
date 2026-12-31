//! HTTP in front of the store.

use std::future::poll_fn;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::{Body, HttpBody};
use axum::extract::connect_info::IntoMakeServiceWithConnectInfo;
use axum::extract::{ConnectInfo, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::routing::get;
use bellhop_protocol::ids::{AccountId, Token};
use bellhop_protocol::wire::{Call, ErrorBody, Refusal};

use crate::config::Config;
use crate::counter::{Counter, Wait};
use crate::store::{Failure, Store};

/// Each call by the first part of its path after the protocol's name, with its methods. The log has only
/// these words. The rest of a path can hold a pairing's id, and a client can
/// write anything there.
const CALLS: [(&str, &[&str]); 9] = [
    ("accounts", &["POST"]),
    ("account", &["DELETE"]),
    ("device", &["GET"]),
    ("devices", &["GET"]),
    ("epochs", &["POST"]),
    ("changes", &["GET"]),
    ("records", &["POST"]),
    ("pairings", &["GET", "POST", "PUT"]),
    ("files", &["POST"]),
];

/// Whose requests count together.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Client {
    Account(AccountId),
    /// Somebody that the server does not know, or all of them whose address the
    /// web server in front left out.
    Stranger(Option<IpAddr>),
    AllStrangers,
}

/// What the log says about a request that the server has understood.
#[derive(Default)]
struct Seen {
    account: Option<AccountId>,
    /// How many records came or went.
    records: Option<usize>,
}

struct App {
    store: Arc<Store>,
    requests: Counter<Client>,
    account_limit: u32,
    address_limit: u32,
    anonymous_limit: u32,
    address_header: Option<HeaderName>,
    log_clients: bool,
    request_bytes: usize,
    refused_request_bytes: usize,
}

pub fn router(
    store: Arc<Store>,
    config: &Config,
) -> anyhow::Result<IntoMakeServiceWithConnectInfo<Router, SocketAddr>> {
    let app = App {
        store,
        requests: Counter::new(60),
        account_limit: config.account_requests_per_minute,
        address_limit: config.address_requests_per_minute,
        anonymous_limit: config.anonymous_requests_per_minute,
        address_header: config.address_header()?,
        log_clients: config.log_clients,
        request_bytes: config.body_bytes(),
        refused_request_bytes: config.refused_request_bytes,
    };
    let router = Router::new()
        .route("/health", get(health))
        .fallback(call)
        .with_state(Arc::new(app));
    Ok(router.into_make_service_with_connect_info())
}

async fn health(State(app): State<Arc<App>>) -> StatusCode {
    match app.store.generation().await {
        Ok(_) => StatusCode::OK,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn call(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = app.read(body).await;
    let started = Instant::now();
    let path = uri.path_and_query().map_or("", |path| path.as_str());
    let address = app.address(peer.ip(), &headers);
    let bytes_in = body.as_ref().ok().map(Vec::len);
    let mut seen = Seen::default();
    let result = app
        .answer(address, &method, path, &headers, body, &mut seen)
        .await;
    let kind = uri.path().split('/').nth(3).unwrap_or_default();
    let known = CALLS.iter().find(|(name, _)| *name == kind);
    let method = known.and_then(|(_, all)| all.iter().find(|it| **it == method.as_str()));
    let mut wait = None;
    let (status, refusal, body) = match result {
        Ok(body) => (StatusCode::OK, None, body),
        Err(failure) => {
            if let Failure::Wait(Wait(seconds)) = failure {
                wait = Some([(RETRY_AFTER, seconds)]);
            }
            let refusal = refuse(failure);
            let status = StatusCode::from_u16(refusal.status());
            let body = serde_json::to_vec(&ErrorBody { error: refusal });
            let name = match (refusal, known, method) {
                (Refusal::BadRequest, None, _) => "no_such_call".to_owned(),
                (Refusal::BadRequest, _, None) => "wrong_method".to_owned(),
                _ => serde_json::to_string(&refusal).unwrap_or_default(),
            };
            (
                status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Some(name),
                body.unwrap_or_default(),
            )
        }
    };
    tracing::info!(
        method,
        call = known.map(|(name, _)| name),
        status = status.as_u16(),
        refusal = refusal.as_deref().map(|name| name.trim_matches('"')),
        microseconds = started.elapsed().as_micros(),
        bytes_in,
        bytes_out = body.len(),
        records = seen.records,
        account = app.store.log_name(seen.account),
        address = address
            .filter(|_| app.log_clients)
            .map(tracing::field::display),
    );
    let kind = [(CONTENT_TYPE, "application/json")];
    (status, kind, wait.map(AppendHeaders), body).into_response()
}

impl App {
    /// The whole request. One that is too large is read and dropped before the
    /// answer: when the server closes the connection while a device still sends,
    /// the device sees a broken connection, and tries again.
    async fn read(&self, mut body: Body) -> Result<Vec<u8>, Refusal> {
        let mut kept = Vec::new();
        let mut length = 0;
        while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            let frame = frame.map_err(|_| Refusal::BadRequest)?;
            let data = frame.into_data().unwrap_or_default();
            length += data.len();
            if length <= self.request_bytes {
                kept.extend_from_slice(&data);
            } else {
                drop(std::mem::take(&mut kept)); // `clear` would keep the memory.
                if length >= self.refused_request_bytes {
                    break;
                }
            }
        }
        if length > self.request_bytes {
            return Err(Refusal::TooLarge);
        }
        Ok(kept)
    }

    async fn answer(
        &self,
        address: Option<IpAddr>,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        body: Result<Vec<u8>, Refusal>,
        seen: &mut Seen,
    ) -> Result<Vec<u8>, Failure> {
        let token = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
            .and_then(Token::from_text);
        let account = match &token {
            Some(token) => self.store.account(token).await?,
            None => None,
        };
        seen.account = account;
        self.requests.count(&match account {
            Some(account) => vec![(Client::Account(account), self.account_limit)],
            None => {
                let all = (Client::AllStrangers, self.anonymous_limit);
                vec![all, (Client::Stranger(address), self.address_limit)]
            }
        })?;
        let body = body?;
        let call = Call::parse(method.as_str(), path, &body)?;
        let (answer, records) = self.store.answer(token.as_ref(), call).await?;
        seen.records = records;
        Ok(answer)
    }

    /// The last address in the header, because the web server put it there. The
    /// client can send others before it.
    fn address(&self, peer: IpAddr, headers: &HeaderMap) -> Option<IpAddr> {
        let address = match &self.address_header {
            Some(name) => {
                let last = headers.get_all(name).iter().next_back()?.to_str().ok()?;
                last.rsplit(',').next()?.trim().parse().ok()?
            }
            None => peer,
        };
        Some(match address.to_canonical() {
            // With IPv6, one home often has all addresses with the same 56 bits.
            IpAddr::V6(it) => Ipv6Addr::from_bits(it.to_bits() >> 72 << 72).into(),
            it @ IpAddr::V4(_) => it,
        })
    }
}

fn refuse(failure: Failure) -> Refusal {
    match failure {
        Failure::Refused(refusal) => refusal,
        Failure::Wait(_) => Refusal::RateLimited,
        other => {
            tracing::error!("{other}");
            Refusal::Unavailable
        }
    }
}
