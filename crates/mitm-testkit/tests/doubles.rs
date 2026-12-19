//! Example tests for the in-memory doubles (foundation spec task 2.4).

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use mitm_ports::{Clock, FileSystem, ProxyTransport, TransportListener, WritableFile};
use mitm_testkit::{FakeClock, MemFs, MemTransport, Op};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn listen_addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8443))
}

#[test]
fn set_wall_backward_leaves_monotonic_non_decreasing() {
    let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_000));
    clock.advance(Duration::from_secs(5));
    let before = clock.monotonic();

    clock.set_wall(UNIX_EPOCH + Duration::from_secs(10));
    assert_eq!(clock.now(), UNIX_EPOCH + Duration::from_secs(10));
    assert!(clock.monotonic() >= before);
    assert_eq!(clock.monotonic(), before);

    clock.advance(Duration::from_secs(1));
    assert_eq!(clock.monotonic(), before + Duration::from_secs(1));
    assert_eq!(clock.now(), UNIX_EPOCH + Duration::from_secs(11));
}

#[tokio::test]
async fn sleep_completes_only_after_advance_reaches_deadline() {
    let clock = FakeClock::default();
    let done = Arc::new(AtomicBool::new(false));
    let task = {
        let clock = clock.clone();
        let done = Arc::clone(&done);
        tokio::spawn(async move {
            clock.sleep(Duration::from_secs(10)).await;
            done.store(true, Ordering::SeqCst);
        })
    };

    tokio::task::yield_now().await;
    assert!(!done.load(Ordering::SeqCst));

    clock.advance(Duration::from_secs(9));
    tokio::task::yield_now().await;
    assert!(!done.load(Ordering::SeqCst));

    // A wall-clock jump must not wake the sleeper.
    clock.set_wall(UNIX_EPOCH + Duration::from_secs(1_000_000));
    tokio::task::yield_now().await;
    assert!(!done.load(Ordering::SeqCst));

    clock.advance(Duration::from_secs(1));
    task.await.expect("sleeper task");
    assert!(done.load(Ordering::SeqCst));
}

#[tokio::test]
async fn sleep_of_zero_completes_immediately() {
    let clock = FakeClock::default();
    clock.sleep(Duration::ZERO).await;
}

#[tokio::test]
async fn memfs_fail_on_fires_on_exactly_the_nth_call() -> io::Result<()> {
    let fs = MemFs::new();
    fs.fail_on(Op::CreateDirAll, 3);
    fs.create_dir_all(Path::new("/a"), 0o755).await?;
    fs.create_dir_all(Path::new("/b"), 0o755).await?;
    let third = fs.create_dir_all(Path::new("/c"), 0o755).await;
    assert!(third.is_err());
    assert!(!fs.exists(Path::new("/c")));
    fs.create_dir_all(Path::new("/c"), 0o755).await?;
    assert!(fs.exists(Path::new("/c")));
    // A different operation's count is independent.
    assert!(fs.sync_dir(Path::new("/a")).await.is_ok());
    Ok(())
}

#[tokio::test]
async fn memfs_link_no_replace_refuses_to_replace() -> io::Result<()> {
    let fs = MemFs::new();
    fs.create_dir_all(Path::new("/d"), 0o700).await?;
    let mut first = fs.create_new(Path::new("/d/one"), 0o600).await?;
    first.write_all(b"one").await?;
    let mut second = fs.create_new(Path::new("/d/two"), 0o600).await?;
    second.write_all(b"two").await?;

    fs.link_no_replace(Path::new("/d/one"), Path::new("/d/final"))
        .await?;
    let refused = fs
        .link_no_replace(Path::new("/d/two"), Path::new("/d/final"))
        .await;
    assert_eq!(
        refused.err().map(|e| e.kind()),
        Some(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(fs.contents(Path::new("/d/final")), Some(b"one".to_vec()));
    Ok(())
}

#[tokio::test]
async fn memtransport_connects_and_echoes_bytes() -> io::Result<()> {
    let transport = MemTransport::new();
    let mut listener = transport.bind(listen_addr()).await?;
    assert_eq!(listener.local_addr()?, listen_addr());

    let server = tokio::spawn(async move {
        let (mut stream, _peer) = listener.accept().await?;
        let mut buffer = [0_u8; 5];
        stream.read_exact(&mut buffer).await?;
        stream.write_all(&buffer).await?;
        io::Result::Ok(())
    });

    let mut client = transport.connect("127.0.0.1", 8443).await?;
    client.write_all(b"hello").await?;
    let mut echoed = [0_u8; 5];
    client.read_exact(&mut echoed).await?;
    assert_eq!(&echoed, b"hello");
    server.await.expect("server task")?;
    Ok(())
}

#[tokio::test]
async fn memtransport_refuses_unbound_and_in_use_addresses() -> io::Result<()> {
    let transport = MemTransport::new();
    let refused = transport.connect("127.0.0.1", 8443).await;
    assert_eq!(
        refused.err().map(|e| e.kind()),
        Some(io::ErrorKind::ConnectionRefused)
    );

    let _listener = transport.bind(listen_addr()).await?;
    let in_use = transport.bind(listen_addr()).await;
    assert_eq!(
        in_use.err().map(|e| e.kind()),
        Some(io::ErrorKind::AddrInUse)
    );
    Ok(())
}

#[tokio::test]
async fn memlistener_address_is_free_to_rebind_after_drop() -> io::Result<()> {
    let transport = MemTransport::new();
    let first = transport.bind(listen_addr()).await?;
    drop(first);

    // Dropping freed the address: connect is refused, and a new bind succeeds.
    assert_eq!(
        transport
            .connect("127.0.0.1", 8443)
            .await
            .err()
            .map(|e| e.kind()),
        Some(io::ErrorKind::ConnectionRefused)
    );
    let mut second = transport.bind(listen_addr()).await?;

    // The new listener serves connections.
    let mut client = transport.connect("127.0.0.1", 8443).await?;
    client.write_all(b"x").await?;
    let (mut accepted, _peer) = second.accept().await?;
    let mut byte = [0_u8; 1];
    accepted.read_exact(&mut byte).await?;
    assert_eq!(&byte, b"x");

    // Rebinding while the second listener lives is still refused, and a repeat
    // drop-and-rebind cycle works too.
    assert!(transport.bind(listen_addr()).await.is_err());
    drop(second);
    let _third = transport.bind(listen_addr()).await?;
    Ok(())
}

#[tokio::test]
async fn memlistener_bind_port_zero_assigns_distinct_ports() -> io::Result<()> {
    let transport = MemTransport::new();
    let one = transport
        .bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await?;
    let two = transport
        .bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await?;
    assert_ne!(one.local_addr()?.port(), 0);
    assert_ne!(one.local_addr()?, two.local_addr()?);
    Ok(())
}
