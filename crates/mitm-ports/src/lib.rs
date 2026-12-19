//! mitm-ports: the Port traits of the Domain_Core.
//!
//! The Domain_Core reaches the clock, the filesystem, and the network only through
//! these traits. Adapter crates implement them, and `mitm-testkit` provides in-memory
//! doubles. The traits use `impl Future` returns and are used through generics, never `dyn`.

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
