//! Regression replay (task 10.3).
//!
//! Replays every `tests/regressions/*.bin` file into the parser and asserts that
//! `push` and `end` return, that `buffered_bytes()` never exceeds the bytes pushed,
//! and that the event sequence is well formed: every `BodyStart` is closed by a
//! `BodyEnd` or an `IncompleteBody`, or its direction ends in an `Error`, and no
//! event of a direction follows that direction's `Error`.
//!
//! File naming: `<name>.c2s.bin` and `<name>.s2c.bin` are named for the direction
//! that they were found in or written for, and a bare `<name>.bin` has no
//! direction. Every file is replayed into each direction alone (so a seed also
//! exercises the other direction's grammar), once whole and once one byte at a
//! time. When both `<name>.c2s.bin` and `<name>.s2c.bin` exist, the two are also
//! replayed together as one conversation, request direction first and then
//! response direction, and in the reverse order.
//!
//! Fuzz findings (task 11.2) are added here as `.bin` files and need no code.
//!
//! **Validates: Requirements 1.8, 3.2**

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use mitm_http1::{Direction, Event, Parser};

const C2S: Direction = Direction::ClientToServer;
const S2C: Direction = Direction::ServerToClient;

/// One replay step: push these bytes into this direction, in this chunking.
struct Seed {
    name: String,
    c2s: Option<Vec<u8>>,
    s2c: Option<Vec<u8>>,
    bare: Option<Vec<u8>>,
}

fn seed_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("regressions")
}

fn load_seeds() -> Result<Vec<Seed>, String> {
    let dir = seed_dir();
    let entries = fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    let mut seeds: BTreeMap<String, Seed> = BTreeMap::new();
    for entry in entries {
        let path = entry.map_err(|e| format!("read entry: {e}"))?.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = file_name.strip_suffix(".bin") else {
            continue;
        };
        let bytes = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let (name, slot) = if let Some(name) = stem.strip_suffix(".c2s") {
            (name, 0)
        } else if let Some(name) = stem.strip_suffix(".s2c") {
            (name, 1)
        } else {
            (stem, 2)
        };
        let seed = seeds.entry(name.to_string()).or_insert_with(|| Seed {
            name: name.to_string(),
            c2s: None,
            s2c: None,
            bare: None,
        });
        match slot {
            0 => seed.c2s = Some(bytes),
            1 => seed.s2c = Some(bytes),
            _ => seed.bare = Some(bytes),
        }
    }
    Ok(seeds.into_values().collect())
}

/// A replay: ordered `(direction, bytes)` pushes, then `end` for both directions.
type Script = Vec<(Direction, Vec<u8>)>;

fn chunked(direction: Direction, bytes: &[u8], one_byte: bool) -> Script {
    if one_byte {
        bytes.iter().map(|b| (direction, vec![*b])).collect()
    } else {
        vec![(direction, bytes.to_vec())]
    }
}

fn scripts(seed: &Seed) -> Vec<(String, Script)> {
    let mut out = Vec::new();
    let singles = [&seed.c2s, &seed.s2c, &seed.bare];
    for bytes in singles.into_iter().flatten() {
        for direction in [C2S, S2C] {
            for one_byte in [false, true] {
                out.push((
                    format!(
                        "{} alone into {direction:?}, one_byte={one_byte}",
                        seed.name
                    ),
                    chunked(direction, bytes, one_byte),
                ));
            }
        }
    }
    if let (Some(c2s), Some(s2c)) = (&seed.c2s, &seed.s2c) {
        for one_byte in [false, true] {
            let mut forward = chunked(C2S, c2s, one_byte);
            forward.extend(chunked(S2C, s2c, one_byte));
            out.push((
                format!("{} paired, one_byte={one_byte}", seed.name),
                forward,
            ));
            let mut reverse = chunked(S2C, s2c, one_byte);
            reverse.extend(chunked(C2S, c2s, one_byte));
            out.push((
                format!("{} paired reversed, one_byte={one_byte}", seed.name),
                reverse,
            ));
        }
    }
    out
}

fn is_error_of(event: &Event, direction: Direction) -> bool {
    matches!(event, Event::Error(e) if e.direction == direction)
}

/// Checks the well-formedness rules over the events of one replay.
fn check_events(events: &[Event]) -> Result<(), String> {
    for direction in [C2S, S2C] {
        let error_at = events.iter().position(|e| is_error_of(e, direction));
        if let Some(index) = error_at {
            if events
                .iter()
                .skip(index + 1)
                .any(|e| e.direction() == direction)
            {
                return Err(format!("event of {direction:?} follows its Error"));
            }
        }
        let mut open: Vec<u64> = Vec::new();
        for event in events.iter().filter(|e| e.direction() == direction) {
            match event {
                Event::BodyStart(s) => open.push(s.message.ordinal),
                Event::BodyEnd(e) => open.retain(|o| *o != e.message.ordinal),
                Event::IncompleteBody(e) => open.retain(|o| *o != e.message.ordinal),
                _ => {}
            }
        }
        if !open.is_empty() && error_at.is_none() {
            return Err(format!(
                "{direction:?}: BodyStart of ordinals {open:?} never closed and no Error"
            ));
        }
    }
    Ok(())
}

fn replay(script: &Script) -> Result<(), String> {
    let mut parser = Parser::new();
    let mut events = Vec::new();
    let mut pushed = 0usize;
    for (direction, data) in script {
        parser.push(*direction, data, &mut events);
        pushed += data.len();
        if parser.buffered_bytes() > pushed {
            return Err(format!(
                "buffered {} bytes after {pushed} pushed",
                parser.buffered_bytes()
            ));
        }
    }
    parser.end(C2S, &mut events);
    parser.end(S2C, &mut events);
    if parser.buffered_bytes() > pushed {
        return Err(format!(
            "buffered {} bytes after end, {pushed} pushed",
            parser.buffered_bytes()
        ));
    }
    check_events(&events).map_err(|e| format!("{e}; events: {events:?}"))
}

#[test]
fn every_regression_seed_replays_cleanly() -> Result<(), String> {
    let seeds = load_seeds()?;
    if seeds.is_empty() {
        return Err("tests/regressions/ holds no .bin seed".to_string());
    }
    let mut failures = Vec::new();
    for seed in &seeds {
        for (label, script) in scripts(seed) {
            if let Err(reason) = replay(&script) {
                failures.push(format!("{label}: {reason}"));
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

/// Guards the hand-written seeds that the task names, so that deleting one is a
/// test failure instead of a silent loss of coverage.
#[test]
fn hand_written_seeds_are_present() -> Result<(), String> {
    let dir = seed_dir();
    for name in [
        "tls-client-hello.c2s.bin",
        "lone-cr.bin",
        "chunk-size-overflow.c2s.bin",
        "chunk-size-overflow.s2c.bin",
        "connect-2xx.c2s.bin",
        "connect-2xx.s2c.bin",
        "unsolicited-101.s2c.bin",
        "truncated-chunked.c2s.bin",
        "bodyless-ws-before-colon.s2c.bin",
    ] {
        if !dir.join(name).is_file() {
            return Err(format!("missing seed {name}"));
        }
    }
    Ok(())
}
