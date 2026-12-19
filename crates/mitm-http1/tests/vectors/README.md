# Conformance vectors for mitm-http1

These files are the wire bytes that `tests/conformance.rs` replays. They are written by hand from the text of RFC 9112; no third-party HTTP library produced or checks them.

## File format

- `*.http`: text where every line ends in LF in the file, and the test sends each LF as CRLF. A line is exactly the bytes shown, so a trailing space on a line is significant.
- `*.raw`: bytes sent exactly as stored. Used where the vector needs bare LF line endings.

## Index

| File | Source | Direction |
|---|---|---|
| `req-3.2.1-origin-form.http` | RFC 9112 section 3.2.1 | request |
| `req-3.2.2-absolute-form.http` | RFC 9112 section 3.2.2 | request |
| `req-3.2.3-connect.http` | RFC 9112 section 3.2.3 | request |
| `req-3.2.4-options-asterisk.http` | RFC 9112 section 3.2.4 | request |
| `req-3.3-example-1.http` | RFC 9112 section 3.3, example 1 | request |
| `req-3.3-example-2.http` | RFC 9112 section 3.3, example 2 | request |
| `req-2.2-bare-lf.raw` | RFC 9112 section 2.2, a recipient MAY accept a single LF | request |
| `req-5.2-obs-fold.http` | RFC 9112 section 5.2, obs-fold | request |
| `req-6.2-content-length.http` | RFC 9112 section 6.2, with a body | request |
| `req-7.1-chunked-trailer.http` | RFC 9112 section 7.1 and 7.1.3 | request |
| `req-upgrade.http` | RFC 9110 section 7.8 | request |
| `res-4-status-line.http` | RFC 9112 section 4, status-line | response |
| `res-4-empty-reason.http` | RFC 9112 section 4, reason-phrase is optional | response |
| `res-6.2-content-length.http` | RFC 9112 section 6.2 | response |
| `res-6.3-http10-until-close.http` | RFC 9112 section 6.3 rule 8 | response |
| `res-6.3-204.http` | RFC 9112 section 6.3 rule 1 | response |
| `res-6.3-304.http` | RFC 9112 section 6.3 rule 1 | response |
| `res-6.3-head.http` | RFC 9112 section 6.3 rule 1 | response |
| `res-7.1-chunked.http` | RFC 9112 section 7.1 and 7.1.3 | response |
| `res-7.1.1-chunk-ext.http` | RFC 9112 section 7.1.1 | response |
| `res-7.1.2-trailers.http` | RFC 9112 section 7.1.2 | response |
| `res-interim-100.http` | RFC 9110 section 15.2.1 | response |
| `res-101.http` | RFC 9110 section 15.2.2 | response |
| `res-connect-200.http` | RFC 9110 section 9.3.6 | response |

RFC 9112 gives no complete chunked message as bytes. Section 7.1 gives the `chunked-body` grammar and section 7.1.3 the decoding procedure, and the chunked vectors are built from those two.
