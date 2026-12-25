//! HTTP in front of the store.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Bytes;
use axum::extract::connect_info::IntoMakeServiceWithConnectInfo;
use axum::extract::rejection::BytesRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bellhop_protocol::ids::{AccountId, Token};
use bellhop_protocol::wire::{Call, ErrorBody, Refusal};

use crate::config::Config;
use crate::counter::Counter;
use crate::store::{Failure, Store};

/// Whose requests count together.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Client {
    Account(AccountId),
    /// Somebody that the server does not know, or all of them whose address the
    /// web server in front left out.
    Stranger(Option<IpAddr>),
    AllStrangers,
}

struct App {
    store: Arc<Store>,
    requests: Counter<Client>,
    account_limit: u32,
    address_limit: u32,
    anonymous_limit: u32,
    address_header: Option<HeaderName>,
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
    };
    let router = Router::new()
        .route("/health", get(health))
        .fallback(call)
        .layer(DefaultBodyLimit::max(config.body_bytes()))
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
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    let path = uri.path_and_query().map_or("", |path| path.as_str());
    let result = app.answer(peer.ip(), &method, path, &headers, body).await;
    let (status, body) = match result {
        Ok(body) => (StatusCode::OK, body),
        Err(refusal) => {
            let status = StatusCode::from_u16(refusal.status());
            let body = serde_json::to_vec(&ErrorBody { error: refusal });
            (
                status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                body.unwrap_or_default(),
            )
        }
    };
    // The kind of the call only. The rest of the path can hold a pairing's id.
    let kind = uri.path().split('/').nth(2).unwrap_or_default();
    let kind = if status == StatusCode::BAD_REQUEST {
        "?"
    } else {
        kind
    };
    let milliseconds = started.elapsed().as_millis();
    tracing::info!(%method, kind, status = status.as_u16(), milliseconds);
    (status, [(CONTENT_TYPE, "application/json")], body).into_response()
}

impl App {
    async fn answer(
        &self,
        peer: IpAddr,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        body: Result<Bytes, BytesRejection>,
    ) -> Result<Vec<u8>, Refusal> {
        let token = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
            .and_then(Token::from_text);
        let account = match &token {
            Some(token) => self.store.account(token).await.map_err(refuse)?,
            None => None,
        };
        self.requests.count(&match account {
            Some(account) => vec![(Client::Account(account), self.account_limit)],
            None => {
                let address = Client::Stranger(self.address(peer, headers));
                let all = (Client::AllStrangers, self.anonymous_limit);
                vec![all, (address, self.address_limit)]
            }
        })?;
        let body = body.map_err(|_| Refusal::TooLarge)?;
        let call = Call::parse(method.as_str(), path, &body)?;
        self.store
            .answer(token.as_ref(), call)
            .await
            .map_err(refuse)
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
        other => {
            tracing::error!("{other}");
            Refusal::Unavailable
        }
    }
}
