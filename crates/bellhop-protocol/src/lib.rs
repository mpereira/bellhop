//! The parts of Bellhop that a client and a server must agree on: the wire
//! types, the encryption format, and the rules for accepting a write.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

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
