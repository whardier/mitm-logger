//! Log capture for the writer tests.
//!
//! The binary's `CaptureWriter` is private to `mitm-logger`, so this file holds its own: a
//! `tracing-subscriber` fmt subscriber that writes to a shared buffer. [`run_captured`]
//! installs it with `tracing::subscriber::with_default` around a `current_thread` runtime, so
//! the tasks that the writer spawns log on the same thread and reach the buffer.

use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use tracing::Level;
use tracing_subscriber::fmt::MakeWriter;

/// A buffer that the subscriber appends to. Clones share one buffer.
#[derive(Debug, Clone, Default)]
pub struct LogBuffer {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl LogBuffer {
    /// Everything written so far, as text.
    pub fn text(&self) -> String {
        let bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Runs `future` on a `current_thread` runtime with a capturing subscriber at TRACE level and
/// returns its output with the captured log text.
pub fn run_captured<T>(future: impl Future<Output = T>) -> (T, String) {
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_max_level(Level::TRACE)
        .finish();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a current_thread runtime");
    let output = tracing::subscriber::with_default(subscriber, || runtime.block_on(future));
    (output, buffer.text())
}
