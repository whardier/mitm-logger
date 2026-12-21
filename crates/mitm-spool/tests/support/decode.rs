//! The common tree that both YAML 1.2 readers return, and the decoder from that tree back to a
//! `Record` (task 6.4). The decoder is the inverse of `mitm_spool::element::to_node`, written
//! from the Element schema of the design, not from the emitter's code:
//!
//! - every key is read by name, and a key that the kind does not use is an error, as is a
//!   missing required key or a duplicate key;
//! - `schema_version` must be 1, and the `record_id` must equal the identifier that the decoded
//!   Record forms (`record_identifier`);
//! - a `text` is a string, or `{encoding: "base64", data}` that holds bytes that are not UTF-8;
//! - a `payload` is `utf8` or `base64` inline data, or a `file` whose path must be the
//!   Payload_File path of the Record, read through a [`SpillReader`], and whose length must equal
//!   the `length` key;
//! - the `host` is read as a `text` and built with `NormalizedHost::from_normalized`.
//!
//! A `GeneratedId` has no public constructor, so the decoder rebuilds one by advancing an
//! `IdGenerator` of the same run to the counter; counters above [`MAX_ID_COUNTER`] are refused.
//! The identifier of a spilled payload's `SpillId` is not in the Element, so a [`SpillFile`]
//! carries it from the reader.

use std::fmt;

use mitm_ports::NormalizedHost;
use mitm_record::http::{
    BodyState, Coding, HttpExchange, HttpProtocol, HttpResponse, InterimResponse,
};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::{Payload, PayloadTag, SpillId};
use mitm_record::record::{Record, SCHEMA_VERSION, record_identifier};
use mitm_record::session::{
    Direction, ListenerKind, Scheme, SessionClose, SessionEndReason, SessionGoaway, SessionOpen,
    SessionProtocol, SessionSettings, SessionSwitch, Setting, SwitchTarget,
};
use mitm_record::sse::{SseClose, SseEndReason, SseEvent, SseOpen};
use mitm_record::text::{Field, Text};
use mitm_record::ws::{
    CloseFrame, DecodedFormat, Peer, WsClose, WsEndReason, WsMessage, WsOpcode, WsOpen,
};

/// A parsed YAML value in the subset the Spool_Writer emits (Requirement 5). Mapping entries
/// keep the order in which they appear in the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YamlTree {
    /// A double-quoted string value, after unescaping.
    Str(String),
    /// A plain decimal integer from 0 to 9,007,199,254,740,991.
    Int(u64),
    /// The plain scalar `true` or `false`.
    Bool(bool),
    /// A block sequence.
    Seq(Vec<YamlTree>),
    /// A block mapping, with its key order kept.
    Map(Vec<(String, YamlTree)>),
}

impl YamlTree {
    /// Returns the value of `key` in a mapping, or `None` for another node or a missing key.
    pub fn get(&self, key: &str) -> Option<&YamlTree> {
        match self {
            YamlTree::Map(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

/// The largest counter of a `GeneratedId` that the decoder rebuilds.
pub const MAX_ID_COUNTER: u64 = 1 << 20;

/// Why an Element tree is not a valid Record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "decode: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

type Res<T> = Result<T, DecodeError>;

fn fail<T>(message: impl Into<String>) -> Res<T> {
    Err(DecodeError(message.into()))
}

/// The contents of one Payload_File and the identifier that the Record's payload names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillFile {
    /// The `SpillId` to put in the decoded `Payload::Spilled`.
    pub id: SpillId,
    /// The bytes of the Payload_File.
    pub bytes: Vec<u8>,
}

impl SpillFile {
    /// A file whose `SpillId` is not known: every such file gets the same placeholder id.
    pub fn anonymous(bytes: Vec<u8>) -> Self {
        SpillFile {
            id: SpillId::new(IdGenerator::new(RunId::from_u128(0)).next()),
            bytes,
        }
    }
}

/// Returns the bytes of the Payload_File at a path relative to the Spool path, such as
/// `ready/<host>/payload/<record_id>_req.bin`.
pub trait SpillReader {
    /// Reads the Payload_File at `path`.
    fn read(&self, path: &str) -> Result<SpillFile, String>;
}

impl<F> SpillReader for F
where
    F: Fn(&str) -> Result<SpillFile, String>,
{
    fn read(&self, path: &str) -> Result<SpillFile, String> {
        self(path)
    }
}

/// A reader for Records that have no `file` payload: any read is an error.
pub struct NoSpills;

impl SpillReader for NoSpills {
    fn read(&self, path: &str) -> Result<SpillFile, String> {
        Err(format!("no Payload_File expected, asked for {path}"))
    }
}

// ---------------------------------------------------------------------------------------
// Base64 (RFC 4648 section 4), written here so the decoder does not use the emitter's own
// ---------------------------------------------------------------------------------------

fn b64_value(byte: u8) -> Option<u32> {
    Some(u32::from(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    }))
}

/// Decodes canonical padded base64: length a multiple of 4, `=` only at the end, and zero
/// bits in the unused low bits of the last symbol.
fn base64_decode(text: &str) -> Res<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return fail("base64 length is not a multiple of 4");
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let groups = bytes.len() / 4;
    for (index, group) in bytes.chunks(4).enumerate() {
        let last = index + 1 == groups;
        let pad = group.iter().rev().take_while(|b| **b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return fail("base64 padding in the wrong place");
        }
        let mut acc: u32 = 0;
        for byte in group.iter().take(4 - pad) {
            let Some(value) = b64_value(*byte) else {
                return fail("base64 symbol outside the alphabet");
            };
            acc = (acc << 6) | value;
        }
        acc <<= 6 * u32::try_from(pad).unwrap_or(0);
        let triple = acc.to_be_bytes();
        let keep = 3 - pad;
        // The bits dropped by padding must be zero.
        let dropped = triple.get(1 + keep..4).unwrap_or(&[]);
        if dropped.iter().any(|b| *b != 0) {
            return fail("base64 padding bits are not zero");
        }
        out.extend(triple.iter().skip(1).take(keep));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Typed access to a mapping
// ---------------------------------------------------------------------------------------

/// A mapping whose keys are consumed by name; `finish` rejects any key left over.
struct Obj<'a> {
    what: String,
    entries: &'a [(String, YamlTree)],
    used: Vec<bool>,
}

fn as_str<'a>(what: &str, tree: &'a YamlTree) -> Res<&'a str> {
    match tree {
        YamlTree::Str(text) => Ok(text),
        other => fail(format!("{what}: expected a string, found {other:?}")),
    }
}

fn as_u64(what: &str, tree: &YamlTree) -> Res<u64> {
    match tree {
        YamlTree::Int(value) => Ok(*value),
        other => fail(format!("{what}: expected an integer, found {other:?}")),
    }
}

fn as_bool(what: &str, tree: &YamlTree) -> Res<bool> {
    match tree {
        YamlTree::Bool(value) => Ok(*value),
        other => fail(format!("{what}: expected a boolean, found {other:?}")),
    }
}

fn as_seq<'a>(what: &str, tree: &'a YamlTree) -> Res<&'a [YamlTree]> {
    match tree {
        YamlTree::Seq(items) => Ok(items),
        other => fail(format!("{what}: expected a sequence, found {other:?}")),
    }
}

fn pick<T: Copy>(what: &str, value: &str, all: &[T], name: fn(&T) -> &'static str) -> Res<T> {
    match all.iter().find(|candidate| name(candidate) == value) {
        Some(found) => Ok(*found),
        None => fail(format!("{what}: unknown value {value:?}")),
    }
}

impl<'a> Obj<'a> {
    fn new(what: &str, tree: &'a YamlTree) -> Res<Self> {
        let YamlTree::Map(entries) = tree else {
            return fail(format!("{what}: expected a mapping, found {tree:?}"));
        };
        for (index, (name, _)) in entries.iter().enumerate() {
            if entries
                .iter()
                .skip(index + 1)
                .any(|(other, _)| other == name)
            {
                return fail(format!("{what}: duplicate key {name:?}"));
            }
        }
        Ok(Obj {
            what: what.to_owned(),
            entries,
            used: vec![false; entries.len()],
        })
    }

    fn label(&self, key: &str) -> String {
        format!("{}.{key}", self.what)
    }

    fn take(&mut self, key: &str) -> Option<&'a YamlTree> {
        let index = self.entries.iter().position(|(name, _)| name == key)?;
        if let Some(flag) = self.used.get_mut(index) {
            *flag = true;
        }
        self.entries.get(index).map(|(_, value)| value)
    }

    fn req(&mut self, key: &str) -> Res<&'a YamlTree> {
        match self.take(key) {
            Some(value) => Ok(value),
            None => fail(format!("{}: missing key {key:?}", self.what)),
        }
    }

    fn has(&self, key: &str) -> bool {
        self.entries.iter().any(|(name, _)| name == key)
    }

    fn finish(self) -> Res<()> {
        let left: Vec<&str> = self
            .entries
            .iter()
            .zip(&self.used)
            .filter(|(_, used)| !**used)
            .map(|(entry, _)| entry.0.as_str())
            .collect();
        if left.is_empty() {
            Ok(())
        } else {
            fail(format!("{}: unexpected keys {left:?}", self.what))
        }
    }

    fn str(&mut self, key: &str) -> Res<&'a str> {
        let value = self.req(key)?;
        as_str(&self.label(key), value)
    }

    fn opt_str(&mut self, key: &str) -> Res<Option<&'a str>> {
        let label = self.label(key);
        self.take(key).map(|v| as_str(&label, v)).transpose()
    }

    fn string(&mut self, key: &str) -> Res<String> {
        self.str(key).map(str::to_owned)
    }

    fn opt_string(&mut self, key: &str) -> Res<Option<String>> {
        Ok(self.opt_str(key)?.map(str::to_owned))
    }

    fn int(&mut self, key: &str) -> Res<u64> {
        let value = self.req(key)?;
        as_u64(&self.label(key), value)
    }

    fn opt_int(&mut self, key: &str) -> Res<Option<u64>> {
        let label = self.label(key);
        self.take(key).map(|v| as_u64(&label, v)).transpose()
    }

    fn small<T: TryFrom<u64>>(&mut self, key: &str) -> Res<T> {
        let value = self.int(key)?;
        T::try_from(value)
            .or_else(|_| fail(format!("{}: {value} is out of range", self.label(key))))
    }

    fn opt_small<T: TryFrom<u64>>(&mut self, key: &str) -> Res<Option<T>> {
        match self.opt_int(key)? {
            None => Ok(None),
            Some(value) => T::try_from(value)
                .map(Some)
                .or_else(|_| fail(format!("{}: {value} is out of range", self.label(key)))),
        }
    }

    fn bool(&mut self, key: &str) -> Res<bool> {
        let value = self.req(key)?;
        as_bool(&self.label(key), value)
    }

    /// A flag that the emitter writes only as `true`: absent means false, and `false` written
    /// out is an error.
    fn flag(&mut self, key: &str) -> Res<bool> {
        match self.take(key) {
            None => Ok(false),
            Some(value) => {
                if as_bool(&self.label(key), value)? {
                    Ok(true)
                } else {
                    fail(format!(
                        "{}: a flag is written only as true",
                        self.label(key)
                    ))
                }
            }
        }
    }

    fn text(&mut self, key: &str) -> Res<Text> {
        let value = self.req(key)?;
        decode_text(&self.label(key), value)
    }

    fn opt_text(&mut self, key: &str) -> Res<Option<Text>> {
        let label = self.label(key);
        self.take(key).map(|v| decode_text(&label, v)).transpose()
    }

    fn fields(&mut self, key: &str) -> Res<Vec<Field>> {
        let value = self.req(key)?;
        decode_fields(&self.label(key), value)
    }

    fn opt_fields(&mut self, key: &str) -> Res<Option<Vec<Field>>> {
        let label = self.label(key);
        self.take(key).map(|v| decode_fields(&label, v)).transpose()
    }

    fn pick<T: Copy>(&mut self, key: &str, all: &[T], name: fn(&T) -> &'static str) -> Res<T> {
        let value = self.str(key)?;
        pick(&self.label(key), value, all, name)
    }

    fn codings(&mut self, key: &str) -> Res<Vec<Coding>> {
        let value = self.req(key)?;
        decode_codings(&self.label(key), value)
    }

    fn id(&mut self, key: &str) -> Res<GeneratedId> {
        let value = self.str(key)?;
        parse_id(&self.label(key), value)
    }
}

// ---------------------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------------------

fn decode_text(what: &str, tree: &YamlTree) -> Res<Text> {
    match tree {
        YamlTree::Str(text) => Ok(Text::Utf8(text.clone())),
        YamlTree::Map(_) => {
            let mut obj = Obj::new(what, tree)?;
            let encoding = obj.str("encoding")?;
            if encoding != "base64" {
                return fail(format!("{what}: unknown text encoding {encoding:?}"));
            }
            let bytes = base64_decode(obj.str("data")?)?;
            obj.finish()?;
            match Text::from_bytes(&bytes) {
                text @ Text::Bytes(_) => Ok(text),
                Text::Utf8(_) => fail(format!("{what}: labelled base64 holds valid UTF-8")),
            }
        }
        other => fail(format!("{what}: expected a text, found {other:?}")),
    }
}

fn decode_fields(what: &str, tree: &YamlTree) -> Res<Vec<Field>> {
    as_seq(what, tree)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let label = format!("{what}[{index}]");
            let mut obj = Obj::new(&label, item)?;
            let name = obj.text("name")?;
            let value = obj.text("value")?;
            obj.finish()?;
            Ok(Field { name, value })
        })
        .collect()
}

fn decode_codings(what: &str, tree: &YamlTree) -> Res<Vec<Coding>> {
    const ALL: [Coding; 4] = [Coding::Gzip, Coding::Deflate, Coding::Br, Coding::Zstd];
    as_seq(what, tree)?
        .iter()
        .map(|item| pick(what, as_str(what, item)?, &ALL, Coding::as_str))
        .collect()
}

fn parse_hex(what: &str, text: &str) -> Res<u128> {
    if text.is_empty()
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return fail(format!("{what}: not lowercase hexadecimal"));
    }
    u128::from_str_radix(text, 16).or_else(|_| fail(format!("{what}: bad hexadecimal")))
}

/// Parses `<32 hex>-<16 hex>` into a `GeneratedId`.
fn parse_id(what: &str, text: &str) -> Res<GeneratedId> {
    let Some((run, counter)) = text.split_once('-') else {
        return fail(format!("{what}: identifier {text:?} has no hyphen"));
    };
    if run.len() != 32 || counter.len() != 16 {
        return fail(format!("{what}: identifier {text:?} has the wrong shape"));
    }
    let run = parse_hex(what, run)?;
    let counter = u64::try_from(parse_hex(what, counter)?)
        .or_else(|_| fail(format!("{what}: counter too large")))?;
    if counter > MAX_ID_COUNTER {
        return fail(format!(
            "{what}: counter {counter} is above {MAX_ID_COUNTER}"
        ));
    }
    let generator = IdGenerator::new(RunId::from_u128(run));
    for _ in 0..counter {
        generator.next();
    }
    Ok(generator.next())
}

/// What a `file` payload needs to check its path and read its bytes.
struct Ctx<'a> {
    record_id: &'a str,
    host_dir: &'a str,
    spills: &'a dyn SpillReader,
}

fn decode_payload(ctx: &Ctx<'_>, what: &str, tag: PayloadTag, tree: &YamlTree) -> Res<Payload> {
    let mut obj = Obj::new(what, tree)?;
    let encoding = obj.str("encoding")?;
    let length = obj.int("length")?;
    let check = |actual: usize| -> Res<()> {
        if u64::try_from(actual).ok() == Some(length) {
            Ok(())
        } else {
            fail(format!(
                "{what}: length {length} but the data holds {actual} bytes"
            ))
        }
    };
    let payload = match encoding {
        "utf8" => {
            let data = obj.str("data")?;
            check(data.len())?;
            Payload::Utf8(data.to_owned())
        }
        "base64" => {
            let bytes = base64_decode(obj.str("data")?)?;
            check(bytes.len())?;
            Payload::Base64(bytes.into())
        }
        "file" => {
            let path = obj.str("path")?;
            let expected = format!(
                "ready/{}/payload/{}_{}.bin",
                ctx.host_dir,
                ctx.record_id,
                tag.as_str()
            );
            if path != expected {
                return fail(format!("{what}: path {path:?} is not {expected:?}"));
            }
            let file = ctx
                .spills
                .read(path)
                .or_else(|error| fail(format!("{what}: reading {path}: {error}")))?;
            check(file.bytes.len())?;
            Payload::Spilled {
                spill: file.id,
                len: length,
            }
        }
        other => return fail(format!("{what}: unknown payload encoding {other:?}")),
    };
    obj.finish()?;
    Ok(payload)
}

fn payload(ctx: &Ctx<'_>, obj: &mut Obj<'_>, key: &str, tag: PayloadTag) -> Res<Payload> {
    let value = obj.req(key)?;
    decode_payload(ctx, &obj.label(key), tag, value)
}

fn opt_payload(
    ctx: &Ctx<'_>,
    obj: &mut Obj<'_>,
    key: &str,
    tag: PayloadTag,
) -> Res<Option<Payload>> {
    let label = obj.label(key);
    obj.take(key)
        .map(|value| decode_payload(ctx, &label, tag, value))
        .transpose()
}

fn interim(obj: &mut Obj<'_>) -> Res<Option<Vec<InterimResponse>>> {
    let label = obj.label("interim_responses");
    let Some(tree) = obj.take("interim_responses") else {
        return Ok(None);
    };
    as_seq(&label, tree)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut inner = Obj::new(&format!("{label}[{index}]"), item)?;
            let status = inner.small("status")?;
            let headers = inner.fields("headers")?;
            inner.finish()?;
            Ok(InterimResponse { status, headers })
        })
        .collect::<Res<Vec<_>>>()
        .map(Some)
}

/// Reads `pushed` and `pushed_by_stream_id`, which are written together or not at all.
fn pushed(obj: &mut Obj<'_>) -> Res<Option<u32>> {
    let pushed = obj.flag("pushed")?;
    let by = obj.opt_small::<u32>("pushed_by_stream_id")?;
    if pushed != by.is_some() {
        return fail(format!(
            "{}: pushed and pushed_by_stream_id must appear together",
            obj.what
        ));
    }
    Ok(by)
}

const DIRECTIONS: [Direction; 2] = [Direction::ClientToServer, Direction::ServerToClient];
const HTTP_PROTOCOLS: [HttpProtocol; 3] = [
    HttpProtocol::Http10,
    HttpProtocol::Http11,
    HttpProtocol::Http2,
];
const SESSION_PROTOCOLS: [SessionProtocol; 2] = [SessionProtocol::Http1x, SessionProtocol::Http2];

// ---------------------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------------------

/// The envelope keys that every Element holds.
struct Common {
    record_id: String,
    capture_time: SpoolTimestamp,
    session_id: GeneratedId,
    host: NormalizedHost,
    host_dir: String,
}

/// Decodes the Element tree of one document into a Record. Every `file` payload is read through
/// `spills`.
pub fn decode_record(tree: &YamlTree, spills: &dyn SpillReader) -> Result<Record, DecodeError> {
    let mut obj = Obj::new("element", tree)?;
    let kind = obj.string("kind")?;
    let version = obj.int("schema_version")?;
    if version != u64::from(SCHEMA_VERSION) {
        return fail(format!("schema_version {version} is not {SCHEMA_VERSION}"));
    }
    let record_id = obj.string("record_id")?;
    let capture_time = SpoolTimestamp::parse(obj.str("capture_time")?)
        .or_else(|error| fail(format!("capture_time: {error}")))?;
    let session_id = obj.id("session_id")?;
    let host_text = obj.text("host")?;
    let host = NormalizedHost::from_normalized(host_text.as_bytes().to_vec());
    let host_dir =
        mitm_spool::layout::host_dir_name(&host).or_else(|error| fail(format!("host: {error}")))?;
    let common = Common {
        record_id,
        capture_time,
        session_id,
        host,
        host_dir,
    };
    let ctx = Ctx {
        record_id: &common.record_id,
        host_dir: &common.host_dir,
        spills,
    };
    let record = match kind.as_str() {
        "http_exchange" => http_exchange(&ctx, &common, &mut obj)?,
        "ws_open" => ws_open(&common, &mut obj)?,
        "ws_message" => ws_message(&ctx, &common, &mut obj)?,
        "ws_close" => ws_close(&common, &mut obj)?,
        "sse_open" => sse_open(&ctx, &common, &mut obj)?,
        "sse_event" => sse_event(&ctx, &common, &mut obj)?,
        "sse_close" => sse_close(&ctx, &common, &mut obj)?,
        "session_open" => session_open(&common, &mut obj)?,
        "session_settings" => session_settings(&common, &mut obj)?,
        "session_goaway" => session_goaway(&common, &mut obj)?,
        "session_switch" => session_switch(&common, &mut obj)?,
        "session_close" => session_close(&common, &mut obj)?,
        other => return fail(format!("unknown kind {other:?}")),
    };
    obj.finish()?;
    if record.kind().as_str() != kind {
        return fail("kind does not match the decoded Record");
    }
    let expected = record_identifier(&record);
    if expected != common.record_id {
        return fail(format!(
            "record_id {:?} is not the identifier {expected:?} of the Record",
            common.record_id
        ));
    }
    Ok(record)
}

/// Reads the `sequence` key that every kind except `http_exchange` holds.
fn sequence(obj: &mut Obj<'_>) -> Res<u64> {
    obj.int("sequence")
}

fn body_state(
    ctx: &Ctx<'_>,
    obj: &mut Obj<'_>,
    keys: [&str; 4],
    tag: PayloadTag,
) -> Res<BodyState> {
    let [body, incomplete, decoded, codings] = keys;
    let payload = payload(ctx, obj, body, tag)?;
    let incomplete = obj.flag(incomplete)?;
    let was_decoded = obj.bool(decoded)?;
    let codings_present = obj.has(codings);
    if was_decoded != codings_present {
        return fail(format!(
            "{}: {codings} must be present exactly when {decoded} is true",
            obj.what
        ));
    }
    let decoded = if was_decoded {
        Some(obj.codings(codings)?)
    } else {
        None
    };
    Ok(BodyState {
        payload,
        incomplete,
        decoded,
    })
}

fn http_exchange(ctx: &Ctx<'_>, c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    let exchange_id = {
        let prefix = format!("{}_", c.capture_time.render());
        match c.record_id.strip_prefix(&prefix) {
            Some(rest) => parse_id("record_id", rest)?,
            None => return fail("record_id of an http_exchange does not start with the time"),
        }
    };
    let exchange = obj.int("exchange")?;
    let protocol = obj.pick("protocol", &HTTP_PROTOCOLS, HttpProtocol::as_str)?;
    let method = obj.text("method")?;
    let url = obj.text("url")?;
    let request_headers = obj.fields("request_headers")?;
    let request_body = body_state(
        ctx,
        obj,
        [
            "request_body",
            "request_body_incomplete",
            "request_body_decoded",
            "request_body_codings",
        ],
        PayloadTag::Req,
    )?;
    let request_trailers = obj.opt_fields("request_trailers")?;
    let interim_responses = interim(obj)?;
    let response = if obj.has("status") {
        let status = obj.small("status")?;
        let reason = obj.opt_text("reason")?;
        let headers = obj.fields("response_headers")?;
        let body = body_state(
            ctx,
            obj,
            [
                "response_body",
                "response_body_incomplete",
                "response_body_decoded",
                "response_body_codings",
            ],
            PayloadTag::Res,
        )?;
        let trailers = obj.opt_fields("response_trailers")?;
        Some(HttpResponse {
            status,
            reason,
            headers,
            body,
            trailers,
        })
    } else {
        None
    };
    let elapsed_ms = obj.int("elapsed_ms")?;
    let error = obj.opt_string("error")?;
    let stream_id = obj.opt_small("stream_id")?;
    let pushed_by_stream_id = pushed(obj)?;
    Ok(Record::HttpExchange(HttpExchange {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        exchange,
        exchange_id,
        protocol,
        method,
        url,
        request_headers,
        request_body,
        request_trailers,
        interim_responses,
        response,
        elapsed_ms,
        error,
        stream_id,
        pushed_by_stream_id,
    }))
}

fn ws_open(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    let connection_id = obj.id("connection_id")?;
    let sequence = sequence(obj)?;
    Ok(Record::WsOpen(WsOpen {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        connection_id,
        sequence,
        exchange: obj.int("exchange")?,
        url: obj.text("url")?,
        request_headers: obj.fields("request_headers")?,
        status: obj.small("status")?,
        response_headers: obj.fields("response_headers")?,
    }))
}

fn ws_message(ctx: &Ctx<'_>, c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    const OPCODES: [WsOpcode; 2] = [WsOpcode::Text, WsOpcode::Binary];
    const FORMATS: [DecodedFormat; 2] = [DecodedFormat::Gzip, DecodedFormat::Zlib];
    let connection_id = obj.id("connection_id")?;
    let sequence = sequence(obj)?;
    let direction = obj.pick("direction", &DIRECTIONS, Direction::as_str)?;
    let opcode = obj.pick("opcode", &OPCODES, WsOpcode::as_str)?;
    let message = payload(ctx, obj, "payload", PayloadTag::Payload)?;
    let inflated = obj.bool("inflated")?;
    let inflate_failed = obj.bool("inflate_failed")?;
    let error = obj.opt_string("error")?;
    let decoded = opt_payload(ctx, obj, "decoded", PayloadTag::Decoded)?;
    let format = obj
        .opt_str("decoded_format")?
        .map(|text| pick("decoded_format", text, &FORMATS, DecodedFormat::as_str))
        .transpose()?;
    let decoded = match (decoded, format) {
        (Some(decoded), Some(format)) => Some((decoded, format)),
        (None, None) => None,
        _ => return fail("decoded and decoded_format must appear together"),
    };
    Ok(Record::WsMessage(WsMessage {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        connection_id,
        sequence,
        direction,
        opcode,
        payload: message,
        inflated,
        inflate_failed,
        error,
        decoded,
    }))
}

fn ws_close(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    const PEERS: [Peer; 2] = [Peer::Client, Peer::Server];
    const REASONS: [WsEndReason; 8] = [
        WsEndReason::CloseFrame,
        WsEndReason::ClientClosed,
        WsEndReason::UpstreamClosed,
        WsEndReason::StreamReset,
        WsEndReason::HalfClosedTimeout,
        WsEndReason::Error,
        WsEndReason::CaptureStopped,
        WsEndReason::Shutdown,
    ];
    let connection_id = obj.id("connection_id")?;
    let sequence = sequence(obj)?;
    let message_count = obj.int("message_count")?;
    let close_frames = match obj.take("close_frames") {
        None => None,
        Some(tree) => Some(
            as_seq("close_frames", tree)?
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let mut frame = Obj::new(&format!("close_frames[{index}]"), item)?;
                    let peer = frame.pick("peer", &PEERS, Peer::as_str)?;
                    let code = frame.opt_small("code")?;
                    let reason = frame.opt_text("reason")?;
                    frame.finish()?;
                    Ok(CloseFrame { peer, code, reason })
                })
                .collect::<Res<Vec<_>>>()?,
        ),
    };
    let end_reason = obj.pick("end_reason", &REASONS, WsEndReason::as_str)?;
    let error = obj.opt_string("error")?;
    Ok(Record::WsClose(WsClose {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        connection_id,
        sequence,
        message_count,
        close_frames,
        end_reason,
        error,
    }))
}

fn sse_open(ctx: &Ctx<'_>, c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    let connection_id = obj.id("connection_id")?;
    let sequence = sequence(obj)?;
    let exchange = obj.int("exchange")?;
    let protocol = obj.pick("protocol", &HTTP_PROTOCOLS, HttpProtocol::as_str)?;
    let method = obj.text("method")?;
    let url = obj.text("url")?;
    let request_headers = obj.fields("request_headers")?;
    let request_body = payload(ctx, obj, "request_body", PayloadTag::Req)?;
    let request_body_incomplete = obj.flag("request_body_incomplete")?;
    let interim_responses = interim(obj)?;
    let status = obj.small("status")?;
    let reason = obj.opt_text("reason")?;
    let response_headers = obj.fields("response_headers")?;
    let body_codings = obj.codings("body_codings")?;
    let stream_id = obj.opt_small("stream_id")?;
    let pushed_by_stream_id = pushed(obj)?;
    Ok(Record::SseOpen(SseOpen {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        connection_id,
        sequence,
        exchange,
        protocol,
        method,
        url,
        request_headers,
        request_body,
        request_body_incomplete,
        interim_responses,
        status,
        reason,
        response_headers,
        body_codings,
        stream_id,
        pushed_by_stream_id,
    }))
}

fn sse_event(ctx: &Ctx<'_>, c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    let connection_id = obj.id("connection_id")?;
    let sequence = sequence(obj)?;
    Ok(Record::SseEvent(SseEvent {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        connection_id,
        sequence,
        payload: payload(ctx, obj, "payload", PayloadTag::Payload)?,
    }))
}

fn sse_close(ctx: &Ctx<'_>, c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    const REASONS: [SseEndReason; 5] = [
        SseEndReason::NormalEnd,
        SseEndReason::ClientDisconnect,
        SseEndReason::UpstreamError,
        SseEndReason::DecodeError,
        SseEndReason::CaptureError,
    ];
    let connection_id = obj.id("connection_id")?;
    let sequence = sequence(obj)?;
    let event_count = obj.int("event_count")?;
    let trailing = payload(ctx, obj, "trailing", PayloadTag::Trailing)?;
    let response_trailers = obj.opt_fields("response_trailers")?;
    let late_request_body = payload(ctx, obj, "late_request_body", PayloadTag::Late)?;
    let late_request_body_incomplete = obj.flag("late_request_body_incomplete")?;
    let end_reason = obj.pick("end_reason", &REASONS, SseEndReason::as_str)?;
    let error = obj.opt_string("error")?;
    let undecoded = opt_payload(ctx, obj, "undecoded", PayloadTag::Undecoded)?;
    Ok(Record::SseClose(SseClose {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        connection_id,
        sequence,
        event_count,
        trailing,
        response_trailers,
        late_request_body,
        late_request_body_incomplete,
        end_reason,
        error,
        undecoded,
    }))
}

fn session_open(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    const SCHEMES: [Scheme; 2] = [Scheme::Http, Scheme::Https];
    const LISTENERS: [ListenerKind; 2] = [ListenerKind::Proxy, ListenerKind::Transparent];
    let sequence = sequence(obj)?;
    let scheme = obj.pick("scheme", &SCHEMES, Scheme::as_str)?;
    let authority = obj.text("authority")?;
    let server_name = obj.opt_text("server_name")?;
    let client_alpn = match obj.take("client_alpn") {
        None => None,
        Some(tree) => Some(
            as_seq("client_alpn", tree)?
                .iter()
                .enumerate()
                .map(|(index, item)| decode_text(&format!("client_alpn[{index}]"), item))
                .collect::<Res<Vec<_>>>()?,
        ),
    };
    let server_alpn = obj.opt_text("server_alpn")?;
    let listener_kind = obj.pick("listener_kind", &LISTENERS, ListenerKind::as_str)?;
    let listener_address = obj.string("listener_address")?;
    let protocol = obj.pick("protocol", &SESSION_PROTOCOLS, SessionProtocol::as_str)?;
    Ok(Record::SessionOpen(SessionOpen {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        sequence,
        scheme,
        authority,
        server_name,
        client_alpn,
        server_alpn,
        listener_kind,
        listener_address,
        protocol,
    }))
}

fn session_settings(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    let sequence = sequence(obj)?;
    let direction = obj.pick("direction", &DIRECTIONS, Direction::as_str)?;
    let tree = obj.req("settings")?;
    let settings = as_seq("settings", tree)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut setting = Obj::new(&format!("settings[{index}]"), item)?;
            let id = setting.small("id")?;
            let value = setting.small("value")?;
            setting.finish()?;
            Ok(Setting { id, value })
        })
        .collect::<Res<Vec<_>>>()?;
    Ok(Record::SessionSettings(SessionSettings {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        sequence,
        direction,
        settings,
    }))
}

fn session_goaway(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    Ok(Record::SessionGoaway(SessionGoaway {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        sequence: sequence(obj)?,
        direction: obj.pick("direction", &DIRECTIONS, Direction::as_str)?,
        last_stream_id: obj.small("last_stream_id")?,
        error_code: obj.small("error_code")?,
        debug_data: obj.text("debug_data")?,
    }))
}

fn session_switch(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    const TARGETS: [SwitchTarget; 2] = [SwitchTarget::Http2, SwitchTarget::WebSocket];
    let sequence = sequence(obj)?;
    let from_protocol = obj.pick("from_protocol", &SESSION_PROTOCOLS, SessionProtocol::as_str)?;
    let to_protocol = obj.pick("to_protocol", &TARGETS, SwitchTarget::as_str)?;
    let connection_id = match obj.opt_str("connection_id")? {
        None => None,
        Some(text) => Some(parse_id("session_switch.connection_id", text)?),
    };
    Ok(Record::SessionSwitch(SessionSwitch {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        sequence,
        from_protocol,
        to_protocol,
        connection_id,
    }))
}

fn session_close(c: &Common, obj: &mut Obj<'_>) -> Res<Record> {
    const REASONS: [SessionEndReason; 6] = [
        SessionEndReason::ClientClosed,
        SessionEndReason::UpstreamClosed,
        SessionEndReason::TargetChanged,
        SessionEndReason::Error,
        SessionEndReason::CaptureStopped,
        SessionEndReason::Shutdown,
    ];
    Ok(Record::SessionClose(SessionClose {
        capture_time: c.capture_time,
        session_id: c.session_id,
        host: c.host.clone(),
        sequence: sequence(obj)?,
        exchange_count: obj.int("exchange_count")?,
        end_reason: obj.pick("end_reason", &REASONS, SessionEndReason::as_str)?,
        error: obj.opt_string("error")?,
    }))
}
