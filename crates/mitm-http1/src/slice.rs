//! Checked slicing helpers for Bytes, BytesMut, and slices.
//!
//! `Bytes::slice` and `BytesMut::split_to` panic on a bad range, and the crate
//! denies indexing, so every range access goes through these helpers. Each one
//! returns `None` for a range that does not lie inside the input, and never
//! panics. A range with `start == end` inside the input is valid and empty.

// Some helpers (`split_at_checked`, `slice_bytes_from`, `split_to_checked`,
// `split_to_frozen`, `advance_checked`) have no caller outside tests; remove this
// allow once each has one or is deleted.
#![allow(dead_code)]

use bytes::{Bytes, BytesMut};

/// Whether `start..end` lies inside a buffer of `len` bytes.
fn range_ok(len: usize, start: usize, end: usize) -> bool {
    start <= end && end <= len
}

/// The sub-slice `start..end` of `data`, or `None` if the range is invalid.
pub(crate) fn get_range(data: &[u8], start: usize, end: usize) -> Option<&[u8]> {
    data.get(start..end)
}

/// The tail `start..` of `data`, or `None` if `start > data.len()`.
pub(crate) fn get_from(data: &[u8], start: usize) -> Option<&[u8]> {
    data.get(start..)
}

/// The head `..end` of `data`, or `None` if `end > data.len()`.
pub(crate) fn get_to(data: &[u8], end: usize) -> Option<&[u8]> {
    data.get(..end)
}

/// The byte at `index`, or `None` if out of range.
pub(crate) fn byte_at(data: &[u8], index: usize) -> Option<u8> {
    data.get(index).copied()
}

/// Split `data` at `mid` into `(..mid, mid..)`, or `None` if `mid > data.len()`.
pub(crate) fn split_at_checked(data: &[u8], mid: usize) -> Option<(&[u8], &[u8])> {
    data.split_at_checked(mid)
}

/// A shared `Bytes` view of `start..end`, or `None` if the range is invalid.
pub(crate) fn slice_bytes(data: &Bytes, start: usize, end: usize) -> Option<Bytes> {
    if range_ok(data.len(), start, end) {
        Some(data.slice(start..end))
    } else {
        None
    }
}

/// A shared `Bytes` view of `start..`, or `None` if `start > data.len()`.
pub(crate) fn slice_bytes_from(data: &Bytes, start: usize) -> Option<Bytes> {
    slice_bytes(data, start, data.len())
}

/// Remove and return the first `at` bytes of `buf`, or `None` (leaving `buf`
/// unchanged) if `at > buf.len()`.
pub(crate) fn split_to_checked(buf: &mut BytesMut, at: usize) -> Option<BytesMut> {
    if at <= buf.len() {
        Some(buf.split_to(at))
    } else {
        None
    }
}

/// Remove the first `at` bytes of `buf`, freeze them, and return them, or
/// `None` (leaving `buf` unchanged) if `at > buf.len()`.
pub(crate) fn split_to_frozen(buf: &mut BytesMut, at: usize) -> Option<Bytes> {
    split_to_checked(buf, at).map(BytesMut::freeze)
}

/// Discard the first `at` bytes of `buf`. Returns `false` and leaves `buf`
/// unchanged if `at > buf.len()`.
pub(crate) fn advance_checked(buf: &mut BytesMut, at: usize) -> bool {
    split_to_checked(buf, at).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_helpers_accept_valid_ranges() {
        let data = b"hello";
        assert_eq!(get_range(data, 1, 3), Some(&b"el"[..]));
        assert_eq!(get_range(data, 5, 5), Some(&b""[..]));
        assert_eq!(get_range(&[], 0, 0), Some(&b""[..]));
        assert_eq!(get_from(data, 5), Some(&b""[..]));
        assert_eq!(get_to(data, 2), Some(&b"he"[..]));
        assert_eq!(byte_at(data, 4), Some(b'o'));
        assert_eq!(split_at_checked(data, 2), Some((&b"he"[..], &b"llo"[..])));
    }

    #[test]
    fn slice_helpers_reject_invalid_ranges() {
        let data = b"hello";
        assert_eq!(get_range(data, 3, 2), None);
        assert_eq!(get_range(data, 0, 6), None);
        assert_eq!(get_range(data, usize::MAX, usize::MAX), None);
        assert_eq!(get_from(data, 6), None);
        assert_eq!(get_to(data, 6), None);
        assert_eq!(byte_at(data, 5), None);
        assert_eq!(byte_at(&[], 0), None);
        assert_eq!(split_at_checked(data, 6), None);
    }

    #[test]
    fn bytes_helpers_check_ranges() {
        let data = Bytes::from_static(b"hello");
        assert_eq!(slice_bytes(&data, 1, 4), Some(Bytes::from_static(b"ell")));
        assert_eq!(slice_bytes(&data, 5, 5), Some(Bytes::new()));
        assert_eq!(slice_bytes(&data, 4, 3), None);
        assert_eq!(slice_bytes(&data, 0, 6), None);
        assert_eq!(slice_bytes_from(&data, 3), Some(Bytes::from_static(b"lo")));
        assert_eq!(slice_bytes_from(&data, 6), None);
    }

    #[test]
    fn bytes_mut_helpers_leave_buffer_unchanged_on_failure() {
        let mut buf = BytesMut::from(&b"hello"[..]);
        assert!(split_to_checked(&mut buf, 6).is_none());
        assert!(split_to_frozen(&mut buf, 6).is_none());
        assert!(!advance_checked(&mut buf, 6));
        assert_eq!(&buf[..], b"hello");

        assert_eq!(
            split_to_frozen(&mut buf, 2),
            Some(Bytes::from_static(b"he"))
        );
        assert!(advance_checked(&mut buf, 1));
        assert_eq!(&buf[..], b"lo");
        assert_eq!(split_to_checked(&mut buf, 2).map(|b| b.len()), Some(2));
        assert!(buf.is_empty());
        assert!(advance_checked(&mut buf, 0));
    }

    #[test]
    fn slice_helpers_handle_boundaries_and_extreme_indexes() {
        let data = b"hello";
        assert_eq!(get_range(data, 0, 5), Some(&data[..]));
        assert_eq!(get_range(data, 0, 0), Some(&b""[..]));
        assert_eq!(get_range(data, 6, 6), None);
        assert_eq!(get_range(data, 0, usize::MAX), None);
        assert_eq!(get_from(data, 0), Some(&data[..]));
        assert_eq!(get_from(&[], 0), Some(&b""[..]));
        assert_eq!(get_from(data, usize::MAX), None);
        assert_eq!(get_to(data, 0), Some(&b""[..]));
        assert_eq!(get_to(data, 5), Some(&data[..]));
        assert_eq!(get_to(data, usize::MAX), None);
        assert_eq!(byte_at(data, 0), Some(b'h'));
        assert_eq!(byte_at(data, usize::MAX), None);
        assert_eq!(split_at_checked(data, 0), Some((&b""[..], &data[..])));
        assert_eq!(split_at_checked(data, 5), Some((&data[..], &b""[..])));
        assert_eq!(split_at_checked(&[], 0), Some((&b""[..], &b""[..])));
        assert_eq!(split_at_checked(data, usize::MAX), None);
    }

    #[test]
    fn bytes_helpers_handle_empty_input_and_share_storage() {
        let empty = Bytes::new();
        assert_eq!(slice_bytes(&empty, 0, 0), Some(Bytes::new()));
        assert_eq!(slice_bytes(&empty, 0, 1), None);
        assert_eq!(slice_bytes_from(&empty, 0), Some(Bytes::new()));
        assert_eq!(slice_bytes_from(&empty, 1), None);

        let data = Bytes::from_static(b"hello");
        assert_eq!(slice_bytes(&data, 0, 5), Some(data.clone()));
        assert_eq!(slice_bytes(&data, 0, usize::MAX), None);
        assert_eq!(slice_bytes(&data, usize::MAX, usize::MAX), None);
        assert_eq!(slice_bytes_from(&data, 5), Some(Bytes::new()));
        assert_eq!(slice_bytes_from(&data, usize::MAX), None);

        let owned = Bytes::copy_from_slice(b"hello");
        let view = slice_bytes(&owned, 1, 4);
        assert_eq!(
            view.as_ref().map(|b| b.as_ptr()),
            Some(owned.as_ptr().wrapping_add(1))
        );
    }

    #[test]
    fn bytes_mut_helpers_handle_empty_and_exact_lengths() {
        let mut empty = BytesMut::new();
        assert!(split_to_checked(&mut empty, 1).is_none());
        assert!(!advance_checked(&mut empty, usize::MAX));
        assert_eq!(split_to_frozen(&mut empty, 0), Some(Bytes::new()));

        let mut buf = BytesMut::from(&b"abc"[..]);
        assert!(split_to_checked(&mut buf, usize::MAX).is_none());
        assert_eq!(&buf[..], b"abc");
        assert_eq!(
            split_to_frozen(&mut buf, 3),
            Some(Bytes::from_static(b"abc"))
        );
        assert!(buf.is_empty());
    }
}
