//! Concrete example tests: fixed bytes in, exact events out.
//!
//! **Validates: Requirements 2.6, 2.7, 2.8, 2.10**

use bytes::Bytes;
use mitm_http1::{
    BodyData, BodyEnd, BodyFraming, BodyStart, Direction, DirectionState, Event, MessageRef, Parser,
};

const C2S: Direction = Direction::ClientToServer;
const S2C: Direction = Direction::ServerToClient;

fn msg(direction: Direction, ordinal: u64) -> MessageRef {
    MessageRef { direction, ordinal }
}

fn push(parser: &mut Parser, direction: Direction, input: &[u8]) -> Vec<Event> {
    let mut out = Vec::new();
    parser.push(direction, input, &mut out);
    out
}

fn finish(parser: &mut Parser, direction: Direction) -> Vec<Event> {
    let mut out = Vec::new();
    parser.end(direction, &mut out);
    out
}

fn body_start(message: MessageRef, framing: BodyFraming) -> Event {
    Event::BodyStart(BodyStart { message, framing })
}

fn body_end(message: MessageRef) -> Event {
    Event::BodyEnd(BodyEnd {
        message,
        trailers: Vec::new(),
    })
}

#[test]
fn interim_response_then_final() {
    let request = b"GET /a HTTP/1.1\r\nHost: example.com\r\n\r\n";
    let interim = b"HTTP/1.1 103 Early Hints\r\nLink: </s.css>; rel=preload\r\n\r\n";
    let final_head = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n";

    let mut parser = Parser::new();
    let req_events = push(&mut parser, C2S, request);
    assert_eq!(req_events.len(), 3, "{req_events:?}");
    assert!(matches!(&req_events[0], Event::RequestHead(h) if h.ordinal == 0));
    assert_eq!(req_events[1], body_start(msg(C2S, 0), BodyFraming::None));
    assert_eq!(req_events[2], body_end(msg(C2S, 0)));
    assert_eq!(
        push(&mut parser, C2S, b""),
        Vec::<Event>::new(),
        "empty push emits nothing"
    );

    let events = push(&mut parser, S2C, interim);
    assert_eq!(events.len(), 1, "{events:?}");
    match &events[0] {
        Event::Interim(head) => {
            assert_eq!(head.ordinal, 0);
            assert_eq!(head.offset, 0);
            assert_eq!(head.status, 103);
            assert_eq!(head.reason, Bytes::from_static(b"Early Hints"));
            assert_eq!(head.raw, Bytes::from_static(interim));
            assert_eq!(head.fields.len(), 1);
            assert_eq!(head.fields[0].name, Bytes::from_static(b"Link"));
            assert_eq!(
                head.fields[0].value,
                Bytes::from_static(b"</s.css>; rel=preload")
            );
        }
        other => panic!("expected Interim, got {other:?}"),
    }

    let mut events = push(&mut parser, S2C, final_head);
    events.extend(push(&mut parser, S2C, b"hi"));
    assert_eq!(events.len(), 4, "{events:?}");
    match &events[0] {
        Event::ResponseHead(head) => {
            assert_eq!(head.ordinal, 0, "final response answers request 0");
            assert_eq!(head.offset, interim.len() as u64);
            assert_eq!(head.status, 200);
            assert_eq!(head.reason, Bytes::from_static(b"OK"));
        }
        other => panic!("expected ResponseHead, got {other:?}"),
    }
    assert_eq!(
        events[1],
        body_start(msg(S2C, 0), BodyFraming::ContentLength(2))
    );
    assert_eq!(
        events[2],
        Event::BodyData(BodyData {
            message: msg(S2C, 0),
            data: Bytes::from_static(b"hi"),
        })
    );
    assert_eq!(events[3], body_end(msg(S2C, 0)));
    assert_eq!(parser.state(S2C), DirectionState::Active);
}

#[test]
fn upgrade_to_websocket() {
    let request = b"GET /chat HTTP/1.1\r\nHost: example.com\r\nUpgrade: websocket\r\n\
Connection: Upgrade\r\n\r\n";
    let response = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
Connection: Upgrade\r\n\r\n";

    let mut parser = Parser::new();
    let req_events = push(&mut parser, C2S, request);
    assert_eq!(req_events.len(), 3, "{req_events:?}");

    let events = push(&mut parser, S2C, response);
    assert_eq!(events.len(), 2, "{events:?}");
    match &events[0] {
        Event::ResponseHead(head) => {
            assert_eq!(head.ordinal, 0);
            assert_eq!(head.status, 101);
        }
        other => panic!("expected ResponseHead, got {other:?}"),
    }
    match &events[1] {
        Event::Upgrade(upgrade) => {
            assert_eq!(upgrade.ordinal, 0);
            assert_eq!(upgrade.protocols, vec![Bytes::from_static(b"websocket")]);
            assert_eq!(upgrade.request_offset, request.len() as u64);
            assert_eq!(upgrade.response_offset, response.len() as u64);
        }
        other => panic!("expected Upgrade, got {other:?}"),
    }
    assert_eq!(parser.state(S2C), DirectionState::Switched);
    assert_eq!(parser.state(C2S), DirectionState::Switched);

    // Parsing HTTP/1.x has stopped in both directions: later bytes are ignored.
    assert!(push(&mut parser, C2S, b"\x81\x80\x00\x00\x00\x00").is_empty());
    assert!(push(&mut parser, S2C, b"GET / HTTP/1.1\r\n\r\n").is_empty());
}

#[test]
fn connect_tunnel() {
    let request = b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n";
    let response = b"HTTP/1.1 200 Connection Established\r\n\r\n";

    let mut parser = Parser::new();
    let req_events = push(&mut parser, C2S, request);
    assert!(matches!(&req_events[0], Event::RequestHead(h) if h.method == b"CONNECT"[..]));

    let events = push(&mut parser, S2C, response);
    assert_eq!(events.len(), 2, "{events:?}");
    match &events[0] {
        Event::ResponseHead(head) => {
            assert_eq!(head.status, 200);
            assert_eq!(head.reason, Bytes::from_static(b"Connection Established"));
        }
        other => panic!("expected ResponseHead, got {other:?}"),
    }
    match &events[1] {
        Event::Tunnel(tunnel) => {
            assert_eq!(tunnel.ordinal, 0);
            assert_eq!(tunnel.request_offset, request.len() as u64);
            assert_eq!(tunnel.response_offset, response.len() as u64);
        }
        other => panic!("expected Tunnel, got {other:?}"),
    }
    assert_eq!(parser.state(S2C), DirectionState::Switched);
    assert_eq!(parser.state(C2S), DirectionState::Switched);

    // TLS bytes after the tunnel opens are not parsed.
    assert!(push(&mut parser, C2S, b"\x16\x03\x01\x02\x00").is_empty());
    assert!(push(&mut parser, S2C, b"\x16\x03\x03\x00\x30").is_empty());
}

#[test]
fn http10_closes_after_one_response() {
    let request = b"GET /old HTTP/1.0\r\n\r\n";
    let response_head = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\n";

    let mut parser = Parser::new();
    let req_events = push(&mut parser, C2S, request);
    assert_eq!(req_events.len(), 3, "{req_events:?}");
    assert!(matches!(
        &req_events[0],
        Event::RequestHead(h) if h.version == mitm_http1::Version::Http10
    ));
    assert_eq!(req_events[1], body_start(msg(C2S, 0), BodyFraming::None));
    assert_eq!(req_events[2], body_end(msg(C2S, 0)));

    // No length header: the body runs until the server closes.
    let mut events = push(&mut parser, S2C, response_head);
    events.extend(push(&mut parser, S2C, b"hello "));
    events.extend(push(&mut parser, S2C, b"world"));
    assert!(matches!(&events[0], Event::ResponseHead(h)
        if h.version == mitm_http1::Version::Http10 && h.status == 200 && h.ordinal == 0));
    assert_eq!(events[1], body_start(msg(S2C, 0), BodyFraming::UntilClose));
    let data: Vec<u8> = events[2..]
        .iter()
        .flat_map(|e| match e {
            Event::BodyData(d) => d.data.to_vec(),
            other => panic!("expected BodyData, got {other:?}"),
        })
        .collect();
    assert_eq!(data, b"hello world");

    // Closing the connection completes the body.
    let closed = finish(&mut parser, S2C);
    assert_eq!(closed, vec![body_end(msg(S2C, 0))]);
    assert_eq!(parser.state(S2C), DirectionState::Ended);

    assert!(finish(&mut parser, C2S).is_empty());
    assert_eq!(parser.state(C2S), DirectionState::Ended);
}

#[test]
fn http10_response_closing_before_any_body_byte_has_empty_body() {
    let mut parser = Parser::new();
    push(&mut parser, C2S, b"GET /old HTTP/1.0\r\n\r\n");
    let events = push(&mut parser, S2C, b"HTTP/1.0 200 OK\r\n\r\n");
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1], body_start(msg(S2C, 0), BodyFraming::UntilClose));
    assert_eq!(finish(&mut parser, S2C), vec![body_end(msg(S2C, 0))]);
}
