#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

//! The Record model: every Record type that the Spool_Writer writes and the capture
//! specs fill. Pure data, with no network, filesystem, or clock access.

pub mod http;
pub mod ids;
pub mod payload;
pub mod record;
pub mod session;
pub mod sse;
pub mod text;
pub mod ws;

pub use mitm_ports::NormalizedHost;

/// Deterministic byte strings for unit tests: every single byte, and short mixes of valid and
/// invalid UTF-8. Unit tests inside the crate use fixed samples; the property tests are in
/// `tests/` and use `proptest`, which the `record-dependencies` check of `xtask` allows in
/// `[dev-dependencies]` only.
#[cfg(test)]
mod test_samples {
    pub fn samples() -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = vec![Vec::new()];
        out.extend((0..=255u8).map(|byte| vec![byte]));
        out.extend((0..=255u8).map(|byte| vec![b'a', byte, b'z']));
        out.push("h\u{e9}\u{1f600}".as_bytes().to_vec());
        out.push(vec![0xe2, 0x82]);
        out
    }
}
