//! mitm-ports: the Port traits of the Domain_Core.
//!
//! The Domain_Core reaches the clock, the filesystem, and the network only through
//! these traits. Adapter crates implement them, and `mitm-testkit` provides in-memory
//! doubles. The traits use `impl Future` returns and are used through generics, never `dyn`.

mod target;

pub use target::{HostError, NormalizedHost, is_plain_dns_name};

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, SystemTime};

use tokio::io::{AsyncRead, AsyncWrite};

/// Wall clock and timed waits. The only way Domain_Core code reads time or sleeps.
pub trait Clock: Send + Sync {
    /// UTC wall-clock reading. It may jump when the system clock is changed.
    fn now(&self) -> SystemTime;

    /// Time elapsed since a fixed, arbitrary origin of this clock instance.
    /// Never decreases and is unaffected by wall-clock changes. Use it for ages and intervals.
    fn monotonic(&self) -> Duration;

    /// Wait for `duration` of monotonic time.
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
}

/// The kind of a filesystem entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Directory,
    Other,
}

/// Metadata of one filesystem entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub kind: FileKind,
    /// Unix permission bits, for example 0o600.
    pub mode: u32,
    pub len: u64,
    /// Device id of the filesystem that holds the entry (`st_dev`).
    pub dev: u64,
}

/// One name in a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: OsString,
    pub kind: FileKind,
}

/// A file opened for writing.
pub trait WritableFile: Send {
    fn write_all(&mut self, bytes: &[u8]) -> impl Future<Output = io::Result<()>> + Send;

    /// Flush file contents and metadata to stable storage.
    fn sync_all(&mut self) -> impl Future<Output = io::Result<()>> + Send;
}

/// Every file and directory operation of the Domain_Core and of mitm-ca.
pub trait FileSystem: Send + Sync {
    type File: WritableFile;
    /// A held advisory lock. Dropping it releases the lock.
    type Lock: Send + 'static;

    fn create_dir_all(&self, path: &Path, mode: u32)
    -> impl Future<Output = io::Result<()>> + Send;

    /// Exclusive create: fails with `AlreadyExists` when the path exists.
    fn create_new(
        &self,
        path: &Path,
        mode: u32,
    ) -> impl Future<Output = io::Result<Self::File>> + Send;

    fn read(&self, path: &Path) -> impl Future<Output = io::Result<Vec<u8>>> + Send;

    /// `Ok(None)` when the path does not exist.
    fn metadata(&self, path: &Path) -> impl Future<Output = io::Result<Option<FileMeta>>> + Send;

    /// Give `from` the additional name `to`. Fails with `AlreadyExists` instead of replacing.
    fn link_no_replace(
        &self,
        from: &Path,
        to: &Path,
    ) -> impl Future<Output = io::Result<()>> + Send;

    fn remove_file(&self, path: &Path) -> impl Future<Output = io::Result<()>> + Send;

    fn sync_dir(&self, path: &Path) -> impl Future<Output = io::Result<()>> + Send;

    /// Create one directory with `mode`. Fails with `AlreadyExists` when the path exists
    /// (of any kind) and with `NotFound` when the parent is missing. The mode is set
    /// explicitly after creation, so the umask does not clear bits.
    fn create_dir(&self, path: &Path, mode: u32) -> impl Future<Output = io::Result<()>> + Send;

    /// Atomically give `from` the name `to` and remove the name `from`. Fails with
    /// `AlreadyExists` when `to` exists, which is left unchanged, with `NotFound` when
    /// `from` or the parent of `to` is missing, and with `CrossesDevices` when the two
    /// are on different filesystems.
    fn rename_no_replace(
        &self,
        from: &Path,
        to: &Path,
    ) -> impl Future<Output = io::Result<()>> + Send;

    /// The names in one directory, in no particular order. `Ok(None)` when the path does
    /// not exist.
    fn read_dir(
        &self,
        path: &Path,
    ) -> impl Future<Output = io::Result<Option<Vec<DirEntry>>>> + Send;

    /// Open or create `path` with `mode` and try to take an exclusive advisory lock on it
    /// without waiting. `Ok(None)` when another holder has it. Creating the file is the
    /// only change made, and only when it is missing.
    fn try_lock_exclusive(
        &self,
        path: &Path,
        mode: u32,
    ) -> impl Future<Output = io::Result<Option<Self::Lock>>> + Send;
}

/// A bound listen socket.
pub trait TransportListener: Send {
    type Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static;

    fn accept(&mut self) -> impl Future<Output = io::Result<(Self::Stream, SocketAddr)>> + Send;

    fn local_addr(&self) -> io::Result<SocketAddr>;
}

/// Every socket the Interceptor opens or accepts.
pub trait ProxyTransport: Send + Sync {
    type Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static;
    type Listener: TransportListener<Stream = Self::Stream>;

    fn bind(&self, addr: SocketAddr) -> impl Future<Output = io::Result<Self::Listener>> + Send;

    fn connect(
        &self,
        host: &str,
        port: u16,
    ) -> impl Future<Output = io::Result<Self::Stream>> + Send;
}
