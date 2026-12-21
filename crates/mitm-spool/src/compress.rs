//! compress: one bounded zstd frame per Batch_File (Requirement 6).
//!
//! `FrameWriter` wraps `zstd::stream::raw::Encoder` at level 3 with `WindowLog` 23 (an 8 MiB
//! window), the checksum on, and no dictionary. The content size is not pledged, so the frame
//! header omits it. The encoder is flushed after every Element, so every input byte so far is
//! in the bytes returned and no written Element stays in memory (Requirement 4 criterion 14).

use std::io;

use zstd::stream::raw::{CParameter, Encoder, InBuffer, Operation, OutBuffer};

/// The compression level.
pub const COMPRESSION_LEVEL: i32 = 3;
/// The base-2 logarithm of the window size: 2^23 bytes, 8 MiB (Requirement 6 criterion 1).
pub const WINDOW_LOG: u32 = 23;

/// The size of the scratch buffer that each encoder step writes into.
const CHUNK_SIZE: usize = 64 * 1024;

/// Writes one zstd frame, one Element at a time.
pub struct FrameWriter {
    encoder: Encoder<'static>,
    chunk: Vec<u8>,
    buf: Vec<u8>,
}

impl FrameWriter {
    /// Start a frame: level 3, `WindowLog` 23, checksum on, no dictionary.
    pub fn new() -> io::Result<Self> {
        let mut encoder = Encoder::new(COMPRESSION_LEVEL)?;
        encoder.set_parameter(CParameter::WindowLog(WINDOW_LOG))?;
        encoder.set_parameter(CParameter::ChecksumFlag(true))?;
        Ok(FrameWriter {
            encoder,
            chunk: vec![0; CHUNK_SIZE],
            buf: Vec::new(),
        })
    }

    /// Compress `element` and flush, returning the bytes to append to the file. The returned
    /// bytes, together with those returned earlier, hold every input byte so far. The slice
    /// is valid until the next call.
    pub fn element(&mut self, element: &[u8]) -> io::Result<&[u8]> {
        self.buf.clear();
        let mut input = InBuffer::around(element);
        while input.pos() < element.len() {
            let before = input.pos();
            let written = {
                let mut output = OutBuffer::around(self.chunk.as_mut_slice());
                self.encoder.run(&mut input, &mut output)?;
                output.pos()
            };
            self.buf
                .extend_from_slice(self.chunk.get(..written).unwrap_or_default());
            if written == 0 && input.pos() == before {
                return Err(io::Error::other("zstd encoder made no progress"));
            }
        }
        loop {
            let (remaining, written) = {
                let mut output = OutBuffer::around(self.chunk.as_mut_slice());
                let remaining = self.encoder.flush(&mut output)?;
                (remaining, output.pos())
            };
            self.buf
                .extend_from_slice(self.chunk.get(..written).unwrap_or_default());
            if remaining == 0 {
                break;
            }
            if written == 0 {
                return Err(io::Error::other("zstd flush made no progress"));
            }
        }
        Ok(&self.buf)
    }

    /// End the frame, returning the final bytes. Call it once, after the last Element.
    pub fn finish(&mut self) -> io::Result<&[u8]> {
        self.buf.clear();
        loop {
            let (remaining, written) = {
                let mut output = OutBuffer::around(self.chunk.as_mut_slice());
                let remaining = self.encoder.finish(&mut output, true)?;
                (remaining, output.pos())
            };
            self.buf
                .extend_from_slice(self.chunk.get(..written).unwrap_or_default());
            if remaining == 0 {
                break;
            }
            if written == 0 {
                return Err(io::Error::other("zstd finish made no progress"));
            }
        }
        Ok(&self.buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The magic number of a zstd frame, little-endian.
    const MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

    fn sample(n: usize) -> Vec<u8> {
        (0..n).map(|i| b"abcdefgh"[i % 8] ^ (i / 7) as u8).collect()
    }

    /// Build a frame of the given Elements and return the output after each call.
    fn build(elements: &[Vec<u8>]) -> (Vec<Vec<u8>>, Vec<u8>) {
        let mut writer = FrameWriter::new().unwrap();
        let mut steps = Vec::new();
        for element in elements {
            steps.push(writer.element(element).unwrap().to_vec());
        }
        let tail = writer.finish().unwrap().to_vec();
        (steps, tail)
    }

    #[test]
    fn frame_decodes_to_the_input() {
        let elements = vec![sample(10), Vec::new(), sample(300_000), b"x".to_vec()];
        let (steps, tail) = build(&elements);
        let mut frame: Vec<u8> = steps.concat();
        frame.extend_from_slice(&tail);
        let expected: Vec<u8> = elements.concat();
        assert_eq!(
            zstd::stream::decode_all(frame.as_slice()).unwrap(),
            expected
        );
    }

    #[test]
    fn output_after_each_element_holds_every_byte_so_far() {
        let elements = vec![sample(1_000), sample(5), sample(70_000)];
        let (steps, _tail) = build(&elements);
        let mut so_far: Vec<u8> = Vec::new();
        let mut expected: Vec<u8> = Vec::new();
        for (step, element) in steps.iter().zip(&elements) {
            so_far.extend_from_slice(step);
            expected.extend_from_slice(element);
            // The frame is not finished, so the stream decoder reads the flushed prefix.
            let mut decoder = zstd::stream::read::Decoder::new(so_far.as_slice()).unwrap();
            let mut out = Vec::new();
            let mut part = [0u8; 4096];
            loop {
                match std::io::Read::read(&mut decoder, &mut part) {
                    Ok(0) => break,
                    Ok(n) => out.extend_from_slice(&part[..n]),
                    // The unfinished frame ends without its last block marker.
                    Err(_) => break,
                }
            }
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn header_has_a_window_of_at_most_8_mib_and_no_content_size() {
        let (steps, tail) = build(&[sample(2_000)]);
        let mut frame: Vec<u8> = steps.concat();
        frame.extend_from_slice(&tail);
        assert_eq!(frame[..4], MAGIC);
        let descriptor = frame[4];
        // Bits 7 and 6 are the content size flag: 0 and not a single segment means omitted.
        assert_eq!(descriptor >> 6, 0, "content size field present");
        let single_segment = descriptor & 0x20 != 0;
        assert!(
            !single_segment,
            "single segment frames carry no window byte"
        );
        // Bit 2 is the content checksum flag, and bits 1..0 the dictionary id size.
        assert_eq!(descriptor & 0x04, 0x04, "checksum off");
        assert_eq!(descriptor & 0x03, 0, "dictionary id present");
        // Window_Descriptor: exponent in the high 5 bits, mantissa in the low 3 (RFC 8878).
        let window = frame[5];
        let exponent = u32::from(window >> 3);
        let mantissa = u64::from(window & 7);
        let base = 1u64 << (10 + exponent);
        let size = base + (base / 8) * mantissa;
        assert!(size <= 8 * 1024 * 1024, "window {size} exceeds 8 MiB");
    }

    #[test]
    fn empty_frame_with_no_elements_decodes_to_nothing() {
        let (steps, tail) = build(&[]);
        assert!(steps.is_empty());
        assert_eq!(zstd::stream::decode_all(tail.as_slice()).unwrap(), b"");
    }
}
