//! mitm-fs: the filesystem Adapter. It implements the `FileSystem` Port on `tokio::fs`
//! and `std::os::unix`, and only translates calls.

#![deny(unsafe_code)]

mod rename;

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use mitm_ports::{DirEntry, FileKind, FileMeta, FileSystem, WritableFile};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;

/// Mask of the Unix permission bits reported in `FileMeta::mode`.
const PERMISSION_MASK: u32 = 0o7777;

/// The real filesystem.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RealFileSystem;

impl RealFileSystem {
    pub fn new() -> Self {
        RealFileSystem
    }
}

/// A file created by `RealFileSystem::create_new`.
#[derive(Debug)]
pub struct RealFile {
    file: File,
}

impl WritableFile for RealFile {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes).await
    }

    async fn sync_all(&mut self) -> io::Result<()> {
        // Flush tokio's internal buffer first so that sync_all covers every written byte.
        self.file.flush().await?;
        self.file.sync_all().await
    }
}

impl FileSystem for RealFileSystem {
    type File = RealFile;
    type Lock = std::fs::File;

    async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(path)
            .await
    }

    async fn create_new(&self, path: &Path, mode: u32) -> io::Result<RealFile> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)
            .await?;
        // The umask can clear requested bits at creation, so set the mode explicitly.
        file.set_permissions(Permissions::from_mode(mode)).await?;
        Ok(RealFile { file })
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        tokio::fs::read(path).await
    }

    async fn metadata(&self, path: &Path) -> io::Result<Option<FileMeta>> {
        match tokio::fs::symlink_metadata(path).await {
            Ok(meta) => {
                let file_type = meta.file_type();
                let kind = if file_type.is_file() {
                    FileKind::File
                } else if file_type.is_dir() {
                    FileKind::Directory
                } else {
                    // Symlinks, sockets, FIFOs, and devices are not regular files.
                    FileKind::Other
                };
                Ok(Some(FileMeta {
                    kind,
                    mode: meta.mode() & PERMISSION_MASK,
                    len: meta.len(),
                    dev: meta.dev(),
                }))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let from = from.to_path_buf();
        let to = to.to_path_buf();
        // hard_link fails with AlreadyExists instead of replacing `to`.
        tokio::task::spawn_blocking(move || std::fs::hard_link(from, to))
            .await
            .map_err(io::Error::other)?
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        tokio::fs::remove_file(path).await
    }

    async fn sync_dir(&self, path: &Path) -> io::Result<()> {
        File::open(path).await?.sync_all().await
    }

    async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
        tokio::fs::DirBuilder::new().mode(mode).create(path).await?;
        // The umask can clear requested bits at creation, so set the mode explicitly.
        tokio::fs::set_permissions(path, Permissions::from_mode(mode)).await
    }

    async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let from = from.to_path_buf();
        let to = to.to_path_buf();
        tokio::task::spawn_blocking(move || rename::rename_no_replace(&from, &to))
            .await
            .map_err(io::Error::other)?
    }

    async fn read_dir(&self, path: &Path) -> io::Result<Option<Vec<DirEntry>>> {
        let mut reader = match tokio::fs::read_dir(path).await {
            Ok(reader) => reader,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut entries = Vec::new();
        while let Some(entry) = reader.next_entry().await? {
            let file_type = entry.file_type().await?;
            let kind = if file_type.is_file() {
                FileKind::File
            } else if file_type.is_dir() {
                FileKind::Directory
            } else {
                FileKind::Other
            };
            entries.push(DirEntry {
                name: entry.file_name(),
                kind,
            });
        }
        Ok(Some(entries))
    }

    async fn try_lock_exclusive(&self, path: &Path, mode: u32) -> io::Result<Option<Self::Lock>> {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(mode)
                .open(path)?;
            match file.try_lock() {
                Ok(()) => Ok(Some(file)),
                Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                Err(std::fs::TryLockError::Error(error)) => Err(error),
            }
        })
        .await
        .map_err(io::Error::other)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & PERMISSION_MASK
    }

    #[tokio::test]
    async fn create_dir_all_applies_requested_mode() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a").join("b");
        let fs = RealFileSystem::new();
        fs.create_dir_all(&target, 0o700).await.unwrap();
        assert!(target.is_dir());
        assert_eq!(mode_of(&target), 0o700);
    }

    #[tokio::test]
    async fn create_new_sets_mode_and_writes_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let fs = RealFileSystem::new();
        let mut file = fs.create_new(&path, 0o600).await.unwrap();
        file.write_all(b"hello").await.unwrap();
        file.sync_all().await.unwrap();
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(fs.read(&path).await.unwrap(), b"hello");
    }

    #[tokio::test]
    async fn create_new_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("once");
        let fs = RealFileSystem::new();
        fs.create_new(&path, 0o644).await.unwrap();
        let error = fs.create_new(&path, 0o644).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[tokio::test]
    async fn metadata_reports_kind_mode_len_and_absence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let fs = RealFileSystem::new();
        let mut file = fs.create_new(&path, 0o640).await.unwrap();
        file.write_all(b"abc").await.unwrap();
        file.sync_all().await.unwrap();
        let meta = fs.metadata(&path).await.unwrap().unwrap();
        assert_eq!(meta.kind, FileKind::File);
        assert_eq!(meta.mode, 0o640);
        assert_eq!(meta.len, 3);
        let dir_meta = fs.metadata(dir.path()).await.unwrap().unwrap();
        assert_eq!(dir_meta.kind, FileKind::Directory);
        assert!(
            fs.metadata(&dir.path().join("missing"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn link_no_replace_links_and_refuses_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let to = dir.path().join("to");
        let fs = RealFileSystem::new();
        let mut file = fs.create_new(&from, 0o600).await.unwrap();
        file.write_all(b"data").await.unwrap();
        file.sync_all().await.unwrap();
        fs.link_no_replace(&from, &to).await.unwrap();
        assert_eq!(fs.read(&to).await.unwrap(), b"data");

        let other = dir.path().join("other");
        let mut file = fs.create_new(&other, 0o600).await.unwrap();
        file.write_all(b"new").await.unwrap();
        file.sync_all().await.unwrap();
        let error = fs.link_no_replace(&other, &to).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs.read(&to).await.unwrap(), b"data");
    }

    #[tokio::test]
    async fn remove_file_removes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone");
        let fs = RealFileSystem::new();
        fs.create_new(&path, 0o600).await.unwrap();
        fs.remove_file(&path).await.unwrap();
        assert!(fs.metadata(&path).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn sync_dir_succeeds_on_directory_and_fails_on_missing() {
        let dir = tempfile::tempdir().unwrap();
        let fs = RealFileSystem::new();
        fs.sync_dir(dir.path()).await.unwrap();
        let error = fs.sync_dir(&dir.path().join("missing")).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
