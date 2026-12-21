//! Shared test support for the `mitm-spool` tests.
//!
//! Include it from a test file with `mod support;`. Each test crate uses only part of it, so
//! dead code is allowed here, as in `crates/mitm-http1/tests/support/mod.rs`.
//!
//! - [`records`]: `proptest` strategies that build valid synthetic Records of all twelve
//!   kinds, with the payload bytes of every spilled payload kept beside the Record.
//! - [`decode`]: the common [`decode::YamlTree`] type that both YAML 1.2 readers return.
//! - [`yaml12_strict`], [`yaml12_saphyr`], [`crash`], [`log_capture`], and [`workload`] are
//!   stubs that later tasks fill.

#![allow(dead_code)]

pub mod crash;
pub mod decode;
pub mod log_capture;
pub mod records;
pub mod workload;
pub mod yaml12_saphyr;
pub mod yaml12_strict;
