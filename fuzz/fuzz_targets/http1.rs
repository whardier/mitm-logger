#![no_main]
//! Fuzz target for `mitm-http1`.
//!
//! The input carries its own schedule. Byte 0 picks the cut point that splits the
//! rest of the input into a client-to-server stream and a server-to-client stream.
//! Byte 1 picks which direction ends first. Each step of the schedule is then read
//! from the payload itself: bit 7 of the byte selects the direction, and the low
//! seven bits plus one give the size of the next `push`. The corpus therefore
//! explores content, splitting, and interleaving together.
//!
//! Invariants asserted (design.md, Property 9 and Property 12, Requirement 1.4):
//!
//! - `push` and `end` return, whatever the bytes.
//! - `buffered_bytes()` never exceeds the number of bytes pushed so far.
//! - No event of a direction follows an `Error` event of that direction, and the
//!   direction's state is `Terminal` once its `Error` has been emitted.

use libfuzzer_sys::fuzz_target;
use mitm_http1::{Direction, DirectionState, Event, Parser};

const MIN_INPUT_LEN: usize = 3;
const CUT_SCALE: usize = 255;
const DIRECTION_BIT: u8 = 0x80;
const SIZE_MASK: u8 = 0x7f;

/// Tracks which directions have emitted an `Error`, and checks each new event.
struct ErrorWatch {
    client_failed: bool,
    server_failed: bool,
    seen: usize,
}

impl ErrorWatch {
    fn new() -> Self {
        ErrorWatch {
            client_failed: false,
            server_failed: false,
            seen: 0,
        }
    }

    fn failed(&mut self, direction: Direction) -> &mut bool {
        match direction {
            Direction::ClientToServer => &mut self.client_failed,
            Direction::ServerToClient => &mut self.server_failed,
        }
    }

    fn check(&mut self, parser: &Parser, events: &[Event]) {
        for event in events.iter().skip(self.seen) {
            let direction = event.direction();
            let failed = self.failed(direction);
            assert!(!*failed, "event after an Error of its direction: {event:?}");
            if matches!(event, Event::Error(_)) {
                *failed = true;
                assert_eq!(
                    parser.state(direction),
                    DirectionState::Terminal,
                    "direction is not Terminal after its Error"
                );
            }
        }
        self.seen = events.len();
    }
}

fn run(data: &[u8]) {
    let Some((header, payload)) = data.split_first_chunk::<2>() else {
        return;
    };
    if data.len() < MIN_INPUT_LEN || payload.is_empty() {
        return;
    }
    let [cut_byte, end_byte] = *header;
    let cut = usize::from(cut_byte)
        .saturating_mul(payload.len())
        .checked_div(CUT_SCALE)
        .unwrap_or(0)
        .min(payload.len());
    let (client_bytes, server_bytes) = payload.split_at(cut);

    let mut parser = Parser::new();
    let mut events: Vec<Event> = Vec::new();
    let mut watch = ErrorWatch::new();
    let mut client_rest = client_bytes;
    let mut server_rest = server_bytes;
    let mut pushed: usize = 0;
    let mut step: usize = 0;

    while !client_rest.is_empty() || !server_rest.is_empty() {
        let control = payload.get(step % payload.len()).copied().unwrap_or(0);
        step = step.wrapping_add(1);
        let want_client = control & DIRECTION_BIT != 0;
        let use_client = if client_rest.is_empty() {
            false
        } else if server_rest.is_empty() {
            true
        } else {
            want_client
        };
        let size = usize::from(control & SIZE_MASK) + 1;
        let (direction, rest) = if use_client {
            (Direction::ClientToServer, &mut client_rest)
        } else {
            (Direction::ServerToClient, &mut server_rest)
        };
        let take = size.min(rest.len());
        let (chunk, remaining) = rest.split_at(take);
        *rest = remaining;

        parser.push(direction, chunk, &mut events);
        pushed = pushed.saturating_add(chunk.len());
        assert!(
            parser.buffered_bytes() <= pushed,
            "buffered {} bytes after pushing {}",
            parser.buffered_bytes(),
            pushed
        );
        watch.check(&parser, &events);
    }

    let order = if end_byte & 1 == 0 {
        [Direction::ClientToServer, Direction::ServerToClient]
    } else {
        [Direction::ServerToClient, Direction::ClientToServer]
    };
    for direction in order {
        parser.end(direction, &mut events);
        assert!(
            parser.buffered_bytes() <= pushed,
            "buffered {} bytes after end, pushed {}",
            parser.buffered_bytes(),
            pushed
        );
        watch.check(&parser, &events);
    }
}

fuzz_target!(|data: &[u8]| run(data));
