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

//! HTTP/1.0 and HTTP/1.1 Passive_Parser.
//!
//! A pure library: it turns a copy of the bytes of both directions of one
//! connection into typed events and never produces bytes for a peer.

mod body;
pub mod event;
mod framing;
mod head;
pub mod parser;
pub use event::{
    Anomaly, AnomalyKind, BodyData, BodyEnd, BodyFraming, BodyStart, Direction, DirectionState,
    ErrorKind, Event, Field, IncompleteBody, IncompleteHead, MessageRef, ParseError, RequestHead,
    ResponseHead, Tunnel, Upgrade, Version,
};
pub use parser::Parser;
pub mod print;
pub use print::{HeadView, print_chunk, print_head, print_trailer};
mod slice;
mod token;
