//! HTTP in front of the store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bellhop_protocol::ids::{AccountId, Token};
use bellhop_protocol::wire::{Call, ErrorBody, Refusal};

use crate::config::Config;
use crate::store::{Failure, Store};

struct App {
    store: Store,
    /// The requests of each account in the current minute. `None` stands for
    /// everybody that the server does not know.
    requests: Mutex<(u64, HashMap<Option<AccountId>, u32>)>,
    started: Instant,
    account_limit: u32,
    anonymous_limit: u32,
}

pub fn router(store: Store, config: &Config) -> Router {
    let app = App {
        store,
        requests: Mutex::default(),
        started: Instant::now(),
        account_limit: config.account_requests_per_minute,
        anonymous_limit: config.anonymous_requests_per_minute,
    };
    Router::new()
        .route("/health", get(health))
        .fallback(call)
        .layer(DefaultBodyLimit::max(config.body_bytes()))
        .with_state(Arc::new(app))
}

async fn health(State(app): State<Arc<App>>) -> StatusCode {
    match app.store.generation().await {
        Ok(_) => StatusCode::OK,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn call(
    State(app): State<Arc<App>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    let path = uri.path_and_query().map_or("", |path| path.as_str());
    let result = app.answer(&method, path, &headers, body).await;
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
        self.count(account)?;
        let body = body.map_err(|_| Refusal::TooLarge)?;
        let call = Call::parse(method.as_str(), path, &body)?;
        self.store
            .answer(token.as_ref(), call)
            .await
            .map_err(refuse)
    }

    fn count(&self, account: Option<AccountId>) -> Result<(), Refusal> {
        let minute = self.started.elapsed().as_secs() / 60;
        let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        if requests.0 != minute {
            *requests = (minute, HashMap::new());
        }
        let count = requests.1.entry(account).or_default();
        *count = count.saturating_add(1);
        let limit = if account.is_some() {
            self.account_limit
        } else {
            self.anonymous_limit
        };
        if *count > limit {
            Err(Refusal::RateLimited)
        } else {
            Ok(())
        }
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
