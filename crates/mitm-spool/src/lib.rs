#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

//! mitm-spool: the Spool_Writer. It groups Records into Batches, serializes each Batch as
//! YAML, optionally compresses it, and lands it in the Spool through the filesystem Port.

pub mod batch;
pub mod compress;
pub mod config;
pub mod element;
pub mod error;
pub mod journal;
pub mod landing;
pub mod layout;
pub mod spill;
pub mod startup;
pub mod task;
pub mod yaml;

pub use layout::{LayoutError, ReadyPath, host_dir_name, host_dir_name_bytes, parse_ready_path};

pub use config::{RawSpoolSettings, SessionBatching, SpoolConfig, SpoolSettingError};
pub use spill::SpillFile;
pub use task::{SpoolHandle, SpoolWriter};
