//! What an app can name with this crate alone. `unnameable_types` finds a
//! missing name only for a type of this crate, and not for one of the protocol's.

use bellhop_sync::{
    Call, CallError, ContentHash, DeviceId, Error, KeyError, NewWords, OpenError, PairingCode,
    RecoveryWords, Refusal, StateError, Token, Transport,
};

type Named = (ContentHash, DeviceId, NewWords, PairingCode, RecoveryWords);

/// A transport of the app's own, for example over the system's HTTP client.
struct Own;

impl Transport for Own {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        let (method, path) = call.route();
        let header = token.map(|token| format!("Bearer {}", token.to_text()));
        assert_eq!((method, path.as_str(), header), ("GET", "/v1/device", None));
        Err(CallError::Refused(Refusal::Unavailable))
    }
}

fn what_the_user_can_do(error: &Error) -> &'static str {
    match error {
        Error::Call(CallError::Refused(Refusal::Unavailable)) => "try again later",
        Error::Call(CallError::Refused(Refusal::Unauthorized)) => "pair this device again",
        Error::State(StateError::OtherVersion) => "update the app",
        Error::Open(OpenError::NoKey(_)) | Error::Keys(KeyError::Forged) => "ask for help",
        _ => "look at the log",
    }
}

#[test]
fn an_app_needs_only_this_crate() {
    assert!(size_of::<Named>() > 0);
    let error = Own.send(None, &Call::DeviceState).unwrap_err();
    assert_eq!(what_the_user_can_do(&error.into()), "try again later");
}
