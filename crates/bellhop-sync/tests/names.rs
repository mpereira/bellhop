//! What an app can name with this crate alone. `unnameable_types` finds a
//! missing name only for a type of this crate, and not for one of the protocol's.

use std::io::Read;
use std::time::Duration;

use bellhop_protocol::wire::Refusal;
use bellhop_sync::internal::{CallError, Cause};
use bellhop_sync::{
    Bellhop, BoxError, CancelToken, Config, ContentHash, CurrentAccount, DeviceId, Error,
    ErrorAction, MemorySecretStore, PendingRecoveryWords, PromptReason, RecoveryWords,
    SetupProgress, Transport, http,
};

type Named = (
    ContentHash,
    CurrentAccount,
    DeviceId,
    PendingRecoveryWords,
    RecoveryWords,
);

/// A transport of the app's own, for example over the system's HTTP client.
struct Own;

impl Transport for Own {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        assert_eq!(request.method(), "POST");
        assert_eq!(request.uri(), "https://sync.example/api/v1alpha1/accounts");
        assert_eq!(request.headers()["content-type"], "application/json");
        assert!(!request.body().is_empty() && timeout == Duration::from_mins(1));
        Err("no way there".into())
    }

    fn accepts(&self, server: &str) -> bool {
        server.starts_with("https://")
    }
}

/// Without a branch for others: a new action breaks the build of an app, on purpose.
fn what_the_user_can_do(error: &Error) -> &'static str {
    match error.action() {
        ErrorAction::RetryLater(_) => "try again later",
        ErrorAction::UpdateApp => "update the app",
        ErrorAction::UpdateServer => "update the server",
        ErrorAction::ResetSync => "set sync up again",
        ErrorAction::RefreshAndRetry => "look at the devices again",
        ErrorAction::PromptUser(PromptReason::Removed) => "pair this device again",
        ErrorAction::PromptUser(_) => "do something",
        ErrorAction::Ignore => "",
        ErrorAction::Fatal => "look at the log",
    }
}

#[test]
fn an_app_needs_only_this_crate() {
    assert!(size_of::<Named>() > 0);
    let folder = tempfile::tempdir().unwrap();
    let config = Config::new(folder.path());
    let bellhop = Bellhop::open_with(config, Own, MemorySecretStore::default()).unwrap();
    let (words, cancel) = (
        bellhop.prepare_first_recovery_words().unwrap(),
        CancelToken::new(),
    );
    let text = words.words().to_text();
    let typed = words.asked().map(|at| text.split(' ').nth(at - 1).unwrap());
    let create = |server| bellhop.create_account(server, "invite", &typed, &cancel);
    // The transport says which addresses it takes.
    let action = create("http://sync.example").unwrap_err().action();
    assert_eq!(action, ErrorAction::PromptUser(PromptReason::Address));
    let error = create("https://sync.example").unwrap_err();
    assert_eq!(what_the_user_can_do(&error), "try again later");
    let source = std::error::Error::source(&error).unwrap();
    assert_eq!(source.to_string(), "no way there");
    assert_eq!(bellhop.poll_setup(&cancel).ok(), None::<SetupProgress>);
}

#[test]
fn only_a_missing_answer_or_a_busy_server_is_worth_a_retry() {
    let refused = |refusal: Refusal| Cause::from(refusal);
    let network = CallError::Network("no way there".into());
    for error in [
        network.into(),
        refused(Refusal::RateLimited),
        refused(Refusal::Unavailable),
    ] {
        assert!(error.can_retry(), "{error}");
    }
    for error in [
        CallError::Address.into(),
        refused(Refusal::Unauthorized),
        refused(Refusal::PairingClosed),
        refused(Refusal::BadInvite),
        Cause::Behind,
        Cause::BadAnswer,
        Cause::Cancelled,
    ] {
        assert!(!error.can_retry(), "{error}");
    }
}

/// A transport of your app can say anything.
#[test]
fn a_time_to_wait_has_a_start_and_an_end() {
    for (said, expected) in [(0, 1), (7, 7), (u64::MAX, 86_400)] {
        let error: Error = CallError::RateLimited(Some(Duration::from_secs(said))).into();
        assert_eq!(error.retry_after(), Some(Duration::from_secs(expected)));
    }
}
