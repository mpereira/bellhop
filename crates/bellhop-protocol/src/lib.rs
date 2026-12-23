//! The parts of Bellhop that a client and a server must agree on: the wire
//! types, the encryption format, and the rules for accepting a write.
//!
//! `FORMAT.md` in the repository describes the format for other
//! implementations and names what it does not protect against.

pub mod accept;
mod devices;
pub mod envelope;
pub mod history;
pub mod ids;
pub mod keys;
pub mod wire;
