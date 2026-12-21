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

// MemFs additions of the spool spec (task 2.5). The unit tests in `src/mem_fs.rs` cover
// the happy paths together; these tests check each method's error kinds, injected
// failures, and call-log entries, plus the helpers.

use std::path::PathBuf;
use std::sync::Mutex;

use mitm_ports::{FileKind, FileMeta};
use mitm_testkit::CrashKind;

fn kind_of<T>(result: io::Result<T>) -> Option<io::ErrorKind> {
    result.err().map(|error| error.kind())
}

#[tokio::test]
async fn new_methods_honor_fail_on_and_log_every_call() -> io::Result<()> {
    let fs = MemFs::new();
    fs.create_dir(Path::new("/d"), 0o700).await?;
    let mut file = fs.create_new(Path::new("/d/a"), 0o600).await?;
    file.write_all(b"a").await?;

    fs.fail_on(Op::CreateDir, 2);
    fs.fail_on(Op::RenameNoReplace, 1);
    fs.fail_on(Op::ReadDir, 1);
    fs.fail_on(Op::TryLockExclusive, 1);

    assert_eq!(
        kind_of(fs.create_dir(Path::new("/d/sub"), 0o700).await),
        Some(io::ErrorKind::Other)
    );
    assert!(!fs.exists(Path::new("/d/sub")));
    assert_eq!(
        kind_of(
            fs.rename_no_replace(Path::new("/d/a"), Path::new("/d/b"))
                .await
        ),
        Some(io::ErrorKind::Other)
    );
    assert!(fs.exists(Path::new("/d/a")) && !fs.exists(Path::new("/d/b")));
    assert_eq!(
        kind_of(fs.read_dir(Path::new("/d")).await),
        Some(io::ErrorKind::Other)
    );
    assert_eq!(
        kind_of(fs.try_lock_exclusive(Path::new("/d/lock"), 0o600).await),
        Some(io::ErrorKind::Other)
    );
    // A failed lock call creates nothing, and each failure fires once.
    assert!(!fs.exists(Path::new("/d/lock")));
    fs.create_dir(Path::new("/d/sub"), 0o700).await?;
    fs.rename_no_replace(Path::new("/d/a"), Path::new("/d/b"))
        .await?;
    assert!(fs.read_dir(Path::new("/d")).await?.is_some());
    assert!(
        fs.try_lock_exclusive(Path::new("/d/lock"), 0o600)
            .await?
            .is_some()
    );

    let calls = fs.calls();
    let rename_calls: Vec<_> = calls
        .iter()
        .filter(|call| call.op == Op::RenameNoReplace)
        .collect();
    assert_eq!(rename_calls.len(), 2);
    for call in rename_calls {
        assert_eq!(call.path, PathBuf::from("/d/a"));
        assert_eq!(call.to, Some(PathBuf::from("/d/b")));
    }
    let create_dir = calls.iter().find(|call| call.op == Op::CreateDir);
    assert_eq!(create_dir.map(|call| call.to.clone()), Some(None));
    for op in [Op::ReadDir, Op::TryLockExclusive] {
        assert_eq!(calls.iter().filter(|call| call.op == op).count(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn create_dir_and_rename_report_adapter_error_kinds() -> io::Result<()> {
    let fs = MemFs::new();
    fs.create_dir(Path::new("/d"), 0o750).await?;
    assert_eq!(fs.mode(Path::new("/d")), Some(0o750));
    assert_eq!(
        kind_of(fs.create_dir(Path::new("/d"), 0o700).await),
        Some(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(
        kind_of(fs.create_dir(Path::new("/missing/child"), 0o700).await),
        Some(io::ErrorKind::NotFound)
    );

    let mut one = fs.create_new(Path::new("/d/one"), 0o600).await?;
    one.write_all(b"one").await?;
    let mut two = fs.create_new(Path::new("/d/two"), 0o600).await?;
    two.write_all(b"two").await?;

    assert_eq!(
        kind_of(
            fs.rename_no_replace(Path::new("/d/one"), Path::new("/d/two"))
                .await
        ),
        Some(io::ErrorKind::AlreadyExists)
    );
    // Both files are unchanged by the refused rename.
    assert_eq!(fs.contents(Path::new("/d/one")), Some(b"one".to_vec()));
    assert_eq!(fs.contents(Path::new("/d/two")), Some(b"two".to_vec()));
    assert_eq!(
        kind_of(
            fs.rename_no_replace(Path::new("/d/none"), Path::new("/d/x"))
                .await
        ),
        Some(io::ErrorKind::NotFound)
    );
    assert_eq!(
        kind_of(
            fs.rename_no_replace(Path::new("/d/one"), Path::new("/nodir/x"))
                .await
        ),
        Some(io::ErrorKind::NotFound)
    );
    fs.rename_no_replace(Path::new("/d/one"), Path::new("/d/moved"))
        .await?;
    assert!(!fs.exists(Path::new("/d/one")));
    assert_eq!(fs.contents(Path::new("/d/moved")), Some(b"one".to_vec()));
    Ok(())
}

#[tokio::test]
async fn read_dir_lists_names_and_kinds() -> io::Result<()> {
    let fs = MemFs::new();
    assert_eq!(fs.read_dir(Path::new("/absent")).await?, None);
    fs.create_dir_all(Path::new("/d/sub/deep"), 0o700).await?;
    fs.create_new(Path::new("/d/file"), 0o600).await?;
    fs.create_new(Path::new("/d/sub/deep/hidden"), 0o600)
        .await?;

    let mut listing: Vec<_> = fs
        .read_dir(Path::new("/d"))
        .await?
        .unwrap_or_default()
        .into_iter()
        .map(|entry| (entry.name.to_string_lossy().into_owned(), entry.kind))
        .collect();
    listing.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        listing,
        vec![
            ("file".to_owned(), FileKind::File),
            ("sub".to_owned(), FileKind::Directory),
        ]
    );
    assert_eq!(
        kind_of(fs.read_dir(Path::new("/d/file")).await),
        Some(io::ErrorKind::NotADirectory)
    );
    // `entries` lists everything strictly under the prefix and logs no call.
    let before = fs.calls().len();
    assert_eq!(
        fs.entries(Path::new("/d")),
        vec![
            PathBuf::from("/d/file"),
            PathBuf::from("/d/sub"),
            PathBuf::from("/d/sub/deep"),
            PathBuf::from("/d/sub/deep/hidden"),
        ]
    );
    assert_eq!(fs.calls().len(), before);
    Ok(())
}

#[tokio::test]
async fn try_lock_exclusive_is_exclusive_creates_the_file_and_honors_elsewhere() -> io::Result<()> {
    let fs = MemFs::new();
    fs.create_dir(Path::new("/s"), 0o700).await?;
    let lock_path = Path::new("/s/lock");

    let first = fs.try_lock_exclusive(lock_path, 0o600).await?;
    assert!(first.is_some());
    assert_eq!(fs.mode(lock_path), Some(0o600));
    assert!(fs.try_lock_exclusive(lock_path, 0o600).await?.is_none());
    drop(first);
    let again = fs.try_lock_exclusive(lock_path, 0o600).await?;
    assert!(again.is_some());
    drop(again);

    fs.lock_held_elsewhere(lock_path);
    assert!(fs.try_lock_exclusive(lock_path, 0o600).await?.is_none());

    assert_eq!(
        kind_of(fs.try_lock_exclusive(Path::new("/s"), 0o600).await),
        Some(io::ErrorKind::IsADirectory)
    );
    assert_eq!(
        kind_of(fs.try_lock_exclusive(Path::new("/nodir/lock"), 0o600).await),
        Some(io::ErrorKind::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn set_device_reports_dev_by_longest_prefix_and_gates_rename() -> io::Result<()> {
    let fs = MemFs::new();
    fs.create_dir_all(Path::new("/a/inner"), 0o700).await?;
    fs.create_dir(Path::new("/b"), 0o700).await?;
    fs.create_new(Path::new("/a/inner/f"), 0o600).await?;

    let dev = |meta: Option<FileMeta>| meta.map(|m| m.dev);
    assert_eq!(dev(fs.metadata(Path::new("/a")).await?), Some(1));
    fs.set_device(Path::new("/a"), 5);
    fs.set_device(Path::new("/a/inner"), 6);
    assert_eq!(dev(fs.metadata(Path::new("/a")).await?), Some(5));
    assert_eq!(dev(fs.metadata(Path::new("/a/inner")).await?), Some(6));
    assert_eq!(dev(fs.metadata(Path::new("/a/inner/f")).await?), Some(6));
    assert_eq!(dev(fs.metadata(Path::new("/b")).await?), Some(1));

    assert_eq!(
        kind_of(
            fs.rename_no_replace(Path::new("/a/inner/f"), Path::new("/b/f"))
                .await
        ),
        Some(io::ErrorKind::CrossesDevices)
    );
    // Same device: allowed.
    fs.rename_no_replace(Path::new("/a/inner/f"), Path::new("/a/inner/g"))
        .await?;
    Ok(())
}

#[tokio::test]
async fn freeze_after_fails_later_calls_without_logging_counting_or_changing() -> io::Result<()> {
    let fs = MemFs::new();
    fs.freeze_after(2);
    fs.create_dir(Path::new("/d"), 0o700).await?;
    fs.create_dir(Path::new("/e"), 0o700).await?;
    // A planned failure does not fire on a frozen call: the call is not counted.
    fs.fail_on(Op::CreateDir, 3);

    assert_eq!(
        kind_of(fs.create_dir(Path::new("/f"), 0o700).await),
        Some(io::ErrorKind::Other)
    );
    assert_eq!(
        kind_of(fs.rename_no_replace(Path::new("/d"), Path::new("/g")).await),
        Some(io::ErrorKind::Other)
    );
    assert_eq!(
        kind_of(fs.read_dir(Path::new("/d")).await),
        Some(io::ErrorKind::Other)
    );
    assert_eq!(
        kind_of(fs.try_lock_exclusive(Path::new("/d/l"), 0o600).await),
        Some(io::ErrorKind::Other)
    );
    assert_eq!(fs.ops(), vec![Op::CreateDir, Op::CreateDir]);
    assert!(fs.exists(Path::new("/d")) && !fs.exists(Path::new("/g")));
    assert!(!fs.exists(Path::new("/f")) && !fs.exists(Path::new("/d/l")));
    Ok(())
}

#[tokio::test]
async fn on_call_runs_before_the_call_is_logged_or_applied() -> io::Result<()> {
    let fs = MemFs::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let probe = fs.clone();
    fs.on_call(move |call| {
        if let Ok(mut seen) = sink.lock() {
            seen.push((
                call.op,
                call.path.clone(),
                probe.calls().len(),
                probe.exists(&call.path),
            ));
        }
    });

    fs.create_dir(Path::new("/d"), 0o700).await?;
    fs.fail_on(Op::CreateDir, 2);
    // The hook also runs for a call that an injected failure then fails.
    assert!(fs.create_dir(Path::new("/e"), 0o700).await.is_err());

    let seen = seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    assert_eq!(
        seen,
        vec![
            (Op::CreateDir, PathBuf::from("/d"), 0, false),
            (Op::CreateDir, PathBuf::from("/e"), 1, false),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn crash_images_differ_on_unsynced_files_and_renames() -> io::Result<()> {
    let fs = MemFs::new();
    fs.create_dir(Path::new("/d"), 0o700).await?;
    let mut kept = fs.create_new(Path::new("/d/kept"), 0o600).await?;
    kept.write_all(b"durable").await?;
    kept.sync_all().await?;
    let mut unsynced = fs.create_new(Path::new("/d/unsynced"), 0o600).await?;
    unsynced.write_all(b"volatile").await?;
    fs.sync_dir(Path::new("/d")).await?;

    // Neither the rename nor the new file's entry is followed by a `sync_dir`.
    fs.rename_no_replace(Path::new("/d/kept"), Path::new("/d/renamed"))
        .await?;
    let mut fresh = fs.create_new(Path::new("/d/fresh"), 0o600).await?;
    fresh.write_all(b"f").await?;
    fresh.sync_all().await?;

    let process = fs.crash_image(CrashKind::Process);
    assert_eq!(
        process.contents(Path::new("/d/renamed")),
        Some(b"durable".to_vec())
    );
    assert_eq!(
        process.contents(Path::new("/d/unsynced")),
        Some(b"volatile".to_vec())
    );
    assert_eq!(process.contents(Path::new("/d/fresh")), Some(b"f".to_vec()));
    assert!(process.calls().is_empty());

    let power = fs.crash_image(CrashKind::PowerLoss);
    // The unsynced rename is lost: the old name returns with its synced bytes.
    assert!(!power.exists(Path::new("/d/renamed")));
    assert_eq!(
        power.contents(Path::new("/d/kept")),
        Some(b"durable".to_vec())
    );
    // The unsynced file keeps its entry (synced dir) but only its synced length: none.
    assert_eq!(power.contents(Path::new("/d/unsynced")), Some(Vec::new()));
    // A synced file whose directory entry was never synced is gone.
    assert!(!power.exists(Path::new("/d/fresh")));

    // Syncing the directory makes the rename and the new entry durable.
    fs.sync_dir(Path::new("/d")).await?;
    let power = fs.crash_image(CrashKind::PowerLoss);
    assert_eq!(
        power.contents(Path::new("/d/renamed")),
        Some(b"durable".to_vec())
    );
    assert!(!power.exists(Path::new("/d/kept")));
    assert_eq!(power.contents(Path::new("/d/fresh")), Some(b"f".to_vec()));
    Ok(())
}
