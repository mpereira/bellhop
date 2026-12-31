//! The parts of Bellhop that a client and a server must agree on: the wire
//! types, the encryption format, and the rules for accepting a write.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

// CI makes an error of it.
#![warn(missing_docs)]

/// The name of the format. It is in each label, so a key or an id of one format is
/// never one of another.
macro_rules! format_name {
    () => {
        "v1alpha1"
    };
}

/// A label of the format, such as `bellhop/v1alpha1/record-key`.
macro_rules! label {
    ($name:literal) => {
        concat!("bellhop/", format_name!(), "/", $name)
    };
}

/// The name of the format: the bytes that only the devices of an account can read.
/// `docs/releasing.md` says when it changes.
pub const FORMAT: &str = format_name!();

/// The formats from before [`FORMAT`]. A device with one of these sets sync up again,
/// and one with any other name needs a newer app.
pub const OLD_FORMATS: [&str; 0] = [];

/// The name of the protocol: the calls between a device and the server, and their
/// answers. It is in each path, and changes apart from the format.
pub const PROTOCOL: &str = "v1alpha1";

/// The protocols from before [`PROTOCOL`]. A device with one of these has to be
/// updated, and one with any other name has a server that has to be.
const OLD_PROTOCOLS: [&str; 0] = [];

pub mod accept;
pub mod bundle;
mod devices;
pub mod envelope;
pub mod file;
pub mod history;
pub mod ids;
pub mod keys;
pub mod pairing;
pub mod recovery;
#[cfg(test)]
mod vectors;
pub mod wire;
