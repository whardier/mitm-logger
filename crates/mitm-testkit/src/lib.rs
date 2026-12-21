//! mitm-testkit: in-memory doubles for the Ports. Dev-only; no production crate depends on it.

mod fake_clock;
mod mem_fs;
mod mem_transport;

pub use fake_clock::FakeClock;
pub use mem_fs::{Call, CrashKind, MemFile, MemFs, MemLock, Op};
pub use mem_transport::{MemListener, MemTransport};
