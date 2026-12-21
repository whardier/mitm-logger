//! The Record enum, its kinds, Batch_Keys, and Record_Identifiers (Requirement 1 criteria 13,
//! 14, and 17, Requirement 4 criteria 1 and 4).

use mitm_ports::NormalizedHost;

use crate::http::HttpExchange;
use crate::ids::{GeneratedId, SpoolTimestamp, render_sequence};
use crate::payload::{Payload, PayloadTag};
use crate::session::{SessionClose, SessionGoaway, SessionOpen, SessionSettings, SessionSwitch};
use crate::sse::{SseClose, SseEvent, SseOpen};
use crate::ws::{WsClose, WsMessage, WsOpen};

/// The `schema_version` that every Element of this schema carries (Element schema, version 1).
pub const SCHEMA_VERSION: u32 = 1;

/// How Session_Records are grouped into Batches (Requirement 4 criterion 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SessionBatching {
    /// One Batch per Normalized_Host. This is the default.
    #[default]
    PerHost,
    /// One Batch per Session.
    PerSession,
}

/// The twelve kinds of Record, each with the fixed `kind` string of its Element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RecordKind {
    HttpExchange,
    WsOpen,
    WsMessage,
    WsClose,
    SseOpen,
    SseEvent,
    SseClose,
    SessionOpen,
    SessionSettings,
    SessionGoaway,
    SessionSwitch,
    SessionClose,
}

impl RecordKind {
    /// Every kind, in the order of the Element schema.
    pub const ALL: [RecordKind; 12] = [
        RecordKind::HttpExchange,
        RecordKind::WsOpen,
        RecordKind::WsMessage,
        RecordKind::WsClose,
        RecordKind::SseOpen,
        RecordKind::SseEvent,
        RecordKind::SseClose,
        RecordKind::SessionOpen,
        RecordKind::SessionSettings,
        RecordKind::SessionGoaway,
        RecordKind::SessionSwitch,
        RecordKind::SessionClose,
    ];

    /// Returns the fixed `kind` string of the Element.
    pub fn as_str(&self) -> &'static str {
        match self {
            RecordKind::HttpExchange => "http_exchange",
            RecordKind::WsOpen => "ws_open",
            RecordKind::WsMessage => "ws_message",
            RecordKind::WsClose => "ws_close",
            RecordKind::SseOpen => "sse_open",
            RecordKind::SseEvent => "sse_event",
            RecordKind::SseClose => "sse_close",
            RecordKind::SessionOpen => "session_open",
            RecordKind::SessionSettings => "session_settings",
            RecordKind::SessionGoaway => "session_goaway",
            RecordKind::SessionSwitch => "session_switch",
            RecordKind::SessionClose => "session_close",
        }
    }

    /// Returns the Kind_Directory name that holds Batch_Files of this kind.
    pub fn directory(&self) -> &'static str {
        match self {
            RecordKind::HttpExchange => "http",
            RecordKind::WsOpen | RecordKind::WsMessage | RecordKind::WsClose => "ws",
            RecordKind::SseOpen | RecordKind::SseEvent | RecordKind::SseClose => "sse",
            RecordKind::SessionOpen
            | RecordKind::SessionSettings
            | RecordKind::SessionGoaway
            | RecordKind::SessionSwitch
            | RecordKind::SessionClose => "session",
        }
    }
}

/// One captured unit that the Spool_Writer writes as one Element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    HttpExchange(HttpExchange),
    WsOpen(WsOpen),
    WsMessage(WsMessage),
    WsClose(WsClose),
    SseOpen(SseOpen),
    SseEvent(SseEvent),
    SseClose(SseClose),
    SessionOpen(SessionOpen),
    SessionSettings(SessionSettings),
    SessionGoaway(SessionGoaway),
    SessionSwitch(SessionSwitch),
    SessionClose(SessionClose),
}

/// The grouping that selects a Record's Batch (Requirement 4 criterion 1).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BatchKey {
    /// HTTP_Records of one host.
    Http(NormalizedHost),
    /// Session_Records of one host (per-host Session batching).
    SessionHost(NormalizedHost),
    /// Session_Records of one Session (per-session Session batching).
    Session(GeneratedId),
    /// WS_Records of one WebSocket connection.
    Ws(GeneratedId),
    /// SSE_Records of one SSE_Stream.
    Sse(GeneratedId),
}

/// Applies one expression to the inner struct of every variant. Every struct has the fields
/// `capture_time`, `session_id`, and `host`.
macro_rules! each_record {
    ($record:expr, $inner:ident => $body:expr) => {
        match $record {
            Record::HttpExchange($inner) => $body,
            Record::WsOpen($inner) => $body,
            Record::WsMessage($inner) => $body,
            Record::WsClose($inner) => $body,
            Record::SseOpen($inner) => $body,
            Record::SseEvent($inner) => $body,
            Record::SseClose($inner) => $body,
            Record::SessionOpen($inner) => $body,
            Record::SessionSettings($inner) => $body,
            Record::SessionGoaway($inner) => $body,
            Record::SessionSwitch($inner) => $body,
            Record::SessionClose($inner) => $body,
        }
    };
}

impl Record {
    /// Returns the kind of this Record.
    pub fn kind(&self) -> RecordKind {
        match self {
            Record::HttpExchange(_) => RecordKind::HttpExchange,
            Record::WsOpen(_) => RecordKind::WsOpen,
            Record::WsMessage(_) => RecordKind::WsMessage,
            Record::WsClose(_) => RecordKind::WsClose,
            Record::SseOpen(_) => RecordKind::SseOpen,
            Record::SseEvent(_) => RecordKind::SseEvent,
            Record::SseClose(_) => RecordKind::SseClose,
            Record::SessionOpen(_) => RecordKind::SessionOpen,
            Record::SessionSettings(_) => RecordKind::SessionSettings,
            Record::SessionGoaway(_) => RecordKind::SessionGoaway,
            Record::SessionSwitch(_) => RecordKind::SessionSwitch,
            Record::SessionClose(_) => RecordKind::SessionClose,
        }
    }

    /// Returns the Normalized_Host of the Record's Session.
    pub fn host(&self) -> &NormalizedHost {
        each_record!(self, r => &r.host)
    }

    /// Returns the Capture_Time.
    pub fn capture_time(&self) -> SpoolTimestamp {
        each_record!(self, r => r.capture_time)
    }

    /// Returns the Session_Identifier.
    pub fn session_id(&self) -> GeneratedId {
        each_record!(self, r => r.session_id)
    }

    /// Returns the sequence number, or `None` for an HTTP_Record, which has none.
    pub fn sequence(&self) -> Option<u64> {
        match self {
            Record::HttpExchange(_) => None,
            Record::WsOpen(r) => Some(r.sequence),
            Record::WsMessage(r) => Some(r.sequence),
            Record::WsClose(r) => Some(r.sequence),
            Record::SseOpen(r) => Some(r.sequence),
            Record::SseEvent(r) => Some(r.sequence),
            Record::SseClose(r) => Some(r.sequence),
            Record::SessionOpen(r) => Some(r.sequence),
            Record::SessionSettings(r) => Some(r.sequence),
            Record::SessionGoaway(r) => Some(r.sequence),
            Record::SessionSwitch(r) => Some(r.sequence),
            Record::SessionClose(r) => Some(r.sequence),
        }
    }

    /// Returns the Connection_Identifier of a WS_Record or SSE_Record.
    pub fn connection_id(&self) -> Option<GeneratedId> {
        match self {
            Record::WsOpen(r) => Some(r.connection_id),
            Record::WsMessage(r) => Some(r.connection_id),
            Record::WsClose(r) => Some(r.connection_id),
            Record::SseOpen(r) => Some(r.connection_id),
            Record::SseEvent(r) => Some(r.connection_id),
            Record::SseClose(r) => Some(r.connection_id),
            _ => None,
        }
    }

    /// Returns true when appending this Record finalizes its Batch (Requirement 4 criterion 4):
    /// the close Record of a WebSocket connection or SSE_Stream, and the close Record of a
    /// Session under per-session Session batching.
    pub fn ends_batch_key(&self, mode: SessionBatching) -> bool {
        match self {
            Record::WsClose(_) | Record::SseClose(_) => true,
            Record::SessionClose(_) => mode == SessionBatching::PerSession,
            _ => false,
        }
    }

    /// Lists the payloads of this Record with the tag of their Payload_File name, in the order
    /// of the Element's keys.
    pub fn payloads(&self) -> Vec<(PayloadTag, &Payload)> {
        match self {
            Record::HttpExchange(r) => {
                let mut out = vec![(PayloadTag::Req, &r.request_body.payload)];
                if let Some(response) = &r.response {
                    out.push((PayloadTag::Res, &response.body.payload));
                }
                out
            }
            Record::WsMessage(r) => {
                let mut out = vec![(PayloadTag::Payload, &r.payload)];
                if let Some((decoded, _)) = &r.decoded {
                    out.push((PayloadTag::Decoded, decoded));
                }
                out
            }
            Record::SseOpen(r) => vec![(PayloadTag::Req, &r.request_body)],
            Record::SseEvent(r) => vec![(PayloadTag::Payload, &r.payload)],
            Record::SseClose(r) => {
                let mut out = vec![
                    (PayloadTag::Trailing, &r.trailing),
                    (PayloadTag::Late, &r.late_request_body),
                ];
                if let Some(undecoded) = &r.undecoded {
                    out.push((PayloadTag::Undecoded, undecoded));
                }
                out
            }
            Record::WsOpen(_)
            | Record::WsClose(_)
            | Record::SessionOpen(_)
            | Record::SessionSettings(_)
            | Record::SessionGoaway(_)
            | Record::SessionSwitch(_)
            | Record::SessionClose(_) => Vec::new(),
        }
    }

    /// Returns the event tag of a WS_Record, SSE_Record, or Session_Record identifier.
    fn event_tag(&self) -> Option<&'static str> {
        match self {
            Record::HttpExchange(_) => None,
            Record::WsOpen(_) | Record::SseOpen(_) | Record::SessionOpen(_) => Some("open"),
            Record::WsMessage(r) => Some(r.direction.as_str()),
            Record::WsClose(_) | Record::SseClose(_) | Record::SessionClose(_) => Some("close"),
            Record::SseEvent(_) => Some("event"),
            Record::SessionSettings(_) => Some("settings"),
            Record::SessionGoaway(_) => Some("goaway"),
            Record::SessionSwitch(_) => Some("switch"),
        }
    }
}

/// Renders the Record_Identifier (Requirement 1 criteria 13, 14, and 17).
///
/// An HTTP_Record is `T_G` with G the exchange id. Every other Record is `T_G_S_tag`, with G the
/// Connection_Identifier for a WS_Record or SSE_Record and the Session_Identifier for a
/// Session_Record, and S the sequence number in 20 digits. Every character is in
/// `[0-9A-Za-z._-]`.
pub fn record_identifier(record: &Record) -> String {
    let time = record.capture_time().render();
    if let Record::HttpExchange(exchange) = record {
        return format!("{time}_{}", exchange.exchange_id);
    }
    let generated = record
        .connection_id()
        .unwrap_or_else(|| record.session_id());
    let sequence = render_sequence(record.sequence().unwrap_or(0));
    let tag = record.event_tag().unwrap_or_default();
    format!("{time}_{generated}_{sequence}_{tag}")
}

/// Selects the Batch_Key of a Record (Requirement 4 criterion 1).
pub fn batch_key(record: &Record, mode: SessionBatching) -> BatchKey {
    match record {
        Record::HttpExchange(r) => BatchKey::Http(r.host.clone()),
        Record::WsOpen(r) => BatchKey::Ws(r.connection_id),
        Record::WsMessage(r) => BatchKey::Ws(r.connection_id),
        Record::WsClose(r) => BatchKey::Ws(r.connection_id),
        Record::SseOpen(r) => BatchKey::Sse(r.connection_id),
        Record::SseEvent(r) => BatchKey::Sse(r.connection_id),
        Record::SseClose(r) => BatchKey::Sse(r.connection_id),
        Record::SessionOpen(_)
        | Record::SessionSettings(_)
        | Record::SessionGoaway(_)
        | Record::SessionSwitch(_)
        | Record::SessionClose(_) => match mode {
            SessionBatching::PerHost => BatchKey::SessionHost(record.host().clone()),
            SessionBatching::PerSession => BatchKey::Session(record.session_id()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{IdGenerator, RunId};
    use crate::session::{Direction, SessionEndReason};
    use crate::ws::WsOpcode;
    use std::time::Duration;

    fn time() -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::new(1_700_000_000, 5)).unwrap()
    }

    fn host() -> NormalizedHost {
        NormalizedHost::from_normalized(b"example.com".to_vec())
    }

    fn ws_message(gen_: &IdGenerator, sequence: u64) -> (Record, GeneratedId, GeneratedId) {
        let session = gen_.next();
        let connection = gen_.next();
        let record = Record::WsMessage(WsMessage {
            capture_time: time(),
            session_id: session,
            host: host(),
            connection_id: connection,
            sequence,
            direction: Direction::ServerToClient,
            opcode: WsOpcode::Text,
            payload: Payload::inline(b"hi"),
            inflated: false,
            inflate_failed: false,
            error: None,
            decoded: None,
        });
        (record, session, connection)
    }

    fn session_close(session: GeneratedId) -> Record {
        Record::SessionClose(SessionClose {
            capture_time: time(),
            session_id: session,
            host: host(),
            sequence: 7,
            exchange_count: 0,
            end_reason: SessionEndReason::Shutdown,
            error: None,
        })
    }

    #[test]
    fn kind_strings_are_twelve_distinct_values() {
        let names: Vec<&str> = RecordKind::ALL.iter().map(RecordKind::as_str).collect();
        assert_eq!(names.len(), 12);
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 12);
        assert_eq!(names[0], "http_exchange");
        assert_eq!(names[11], "session_close");
    }

    #[test]
    fn ws_message_identifier_has_the_components_of_its_row() {
        let generator = IdGenerator::new(RunId::from_u128(1));
        let (record, _, connection) = ws_message(&generator, 42);
        let id = record_identifier(&record);
        let parts: Vec<&str> = id.split('_').collect();
        assert_eq!(
            parts,
            [
                time().render().as_str(),
                connection.to_string().as_str(),
                "00000000000000000042",
                "s2c"
            ]
        );
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        );
        assert_eq!(record.kind(), RecordKind::WsMessage);
        assert_eq!(record.sequence(), Some(42));
    }

    #[test]
    fn session_batching_selects_key_and_close() {
        let generator = IdGenerator::new(RunId::from_u128(1));
        let session = generator.next();
        let close = session_close(session);
        assert_eq!(
            batch_key(&close, SessionBatching::PerHost),
            BatchKey::SessionHost(host())
        );
        assert_eq!(
            batch_key(&close, SessionBatching::PerSession),
            BatchKey::Session(session)
        );
        assert!(!close.ends_batch_key(SessionBatching::PerHost));
        assert!(close.ends_batch_key(SessionBatching::PerSession));
        let id = record_identifier(&close);
        assert!(id.ends_with("_00000000000000000007_close"));
        assert!(id.contains(&session.to_string()));
    }

    #[test]
    fn ws_records_batch_by_connection_and_payloads_are_tagged() {
        let generator = IdGenerator::new(RunId::from_u128(1));
        let (record, _, connection) = ws_message(&generator, 1);
        assert_eq!(
            batch_key(&record, SessionBatching::PerHost),
            BatchKey::Ws(connection)
        );
        assert!(!record.ends_batch_key(SessionBatching::PerSession));
        let payloads = record.payloads();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0].0, PayloadTag::Payload);
    }
}
