//! Adapter tests for the spool additions to the `FileSystem` Port, on a real directory.

use std::io;
use std::os::unix::fs::PermissionsExt;

use mitm_fs::RealFileSystem;
use mitm_ports::{FileKind, FileSystem, WritableFile};

#[tokio::test]
async fn create_dir_sets_mode_and_refuses_existing_and_missing_parent() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let made = dir.path().join("made");
    fs.create_dir(&made, 0o700).await.unwrap();
    let mode = std::fs::metadata(&made).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700);

    let error = fs.create_dir(&made, 0o700).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);

    let file = dir.path().join("file");
    fs.create_new(&file, 0o600).await.unwrap();
    let error = fs.create_dir(&file, 0o700).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);

    let error = fs
        .create_dir(&dir.path().join("no").join("parent"), 0o700)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!dir.path().join("no").exists());
}

#[tokio::test]
async fn rename_no_replace_moves_and_keeps_an_existing_target() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let from = dir.path().join("from");
    let to = dir.path().join("to");
    let mut file = fs.create_new(&from, 0o600).await.unwrap();
    file.write_all(b"one").await.unwrap();
    file.sync_all().await.unwrap();

    fs.rename_no_replace(&from, &to).await.unwrap();
    assert!(fs.metadata(&from).await.unwrap().is_none());
    assert_eq!(fs.read(&to).await.unwrap(), b"one");

    let other = dir.path().join("other");
    let mut file = fs.create_new(&other, 0o600).await.unwrap();
    file.write_all(b"two").await.unwrap();
    file.sync_all().await.unwrap();
    let error = fs.rename_no_replace(&other, &to).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs.read(&to).await.unwrap(), b"one");
    assert_eq!(fs.read(&other).await.unwrap(), b"two");
}

#[tokio::test]
async fn rename_no_replace_reports_missing_source_and_missing_parent() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let error = fs
        .rename_no_replace(&dir.path().join("absent"), &dir.path().join("to"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);

    let from = dir.path().join("from");
    fs.create_new(&from, 0o600).await.unwrap();
    let error = fs
        .rename_no_replace(&from, &dir.path().join("no").join("to"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(from.exists());
}

#[tokio::test]
async fn rename_no_replace_across_devices_reports_crosses_devices() {
    // /dev/shm is a separate tmpfs on Linux. Where it is absent or on the same device as the
    // tempfile directory, the test prints why it skipped instead of passing silently.
    let shm = std::path::Path::new("/dev/shm");
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let Some(shm_meta) = fs.metadata(shm).await.unwrap() else {
        eprintln!(
            "SKIPPED: {} does not exist, so there is no second device",
            shm.display()
        );
        return;
    };
    let dir_meta = fs.metadata(dir.path()).await.unwrap().unwrap();
    if shm_meta.dev == dir_meta.dev {
        eprintln!(
            "SKIPPED: {} and {} are on the same device ({}), so rename cannot cross devices",
            shm.display(),
            dir.path().display(),
            dir_meta.dev
        );
        return;
    }
    let from = dir.path().join("from");
    fs.create_new(&from, 0o600).await.unwrap();
    let to = shm.join(format!("mitm-fs-test-{}", std::process::id()));
    let error = fs.rename_no_replace(&from, &to).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
    assert!(from.exists());
    assert!(!to.exists());
}

#[tokio::test]
async fn read_dir_lists_names_and_kinds_and_none_for_missing() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    fs.create_new(&dir.path().join("a"), 0o600).await.unwrap();
    fs.create_dir(&dir.path().join("b"), 0o700).await.unwrap();
    let mut entries = fs.read_dir(dir.path()).await.unwrap().unwrap();
    entries.sort_by(|x, y| x.name.cmp(&y.name));
    let listed: Vec<_> = entries
        .iter()
        .map(|entry| (entry.name.to_str().unwrap().to_string(), entry.kind))
        .collect();
    assert_eq!(
        listed,
        vec![
            ("a".to_string(), FileKind::File),
            ("b".to_string(), FileKind::Directory),
        ]
    );
    assert!(
        fs.read_dir(&dir.path().join("missing"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn try_lock_exclusive_is_held_until_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let path = dir.path().join("lock");
    let first = fs.try_lock_exclusive(&path, 0o600).await.unwrap();
    assert!(first.is_some());
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o600);
    // A second handle on the same file cannot take the lock.
    assert!(fs.try_lock_exclusive(&path, 0o600).await.unwrap().is_none());
    drop(first);
    assert!(fs.try_lock_exclusive(&path, 0o600).await.unwrap().is_some());
}

#[tokio::test]
async fn metadata_reports_the_device_of_the_entry() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let meta = fs.metadata(dir.path()).await.unwrap().unwrap();
    assert_eq!(meta.dev, std::fs::metadata(dir.path()).unwrap().dev());
}

#[tokio::test]
async fn metadata_reports_one_device_for_entries_of_one_directory() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let file = dir.path().join("file");
    let sub = dir.path().join("sub");
    fs.create_new(&file, 0o600).await.unwrap();
    fs.create_dir(&sub, 0o700).await.unwrap();
    let file_meta = fs.metadata(&file).await.unwrap().unwrap();
    let sub_meta = fs.metadata(&sub).await.unwrap().unwrap();
    assert_eq!(file_meta.dev, sub_meta.dev);
}

#[tokio::test]
async fn create_dir_keeps_mode_bits_that_the_umask_would_clear() {
    // 0o775 loses group write under the common umask 022 unless the mode is set explicitly.
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let made = dir.path().join("made");
    fs.create_dir(&made, 0o775).await.unwrap();
    let mode = std::fs::metadata(&made).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o775);
}

#[tokio::test]
async fn read_dir_of_an_empty_directory_is_some_empty() {
    let dir = tempfile::tempdir().unwrap();
    let fs = RealFileSystem::new();
    let entries = fs.read_dir(dir.path()).await.unwrap();
    assert_eq!(entries, Some(Vec::new()));
}
