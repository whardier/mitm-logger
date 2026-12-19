//! `MemFs`: an in-memory implementation of the `FileSystem` Port.
//!
//! It holds files and directories with Unix modes, supports hard links that share one
//! inode, injects failures on the nth call of an operation, and records every call in
//! order so tests can assert sequencing. It touches no real file.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mitm_ports::{FileKind, FileMeta, FileSystem, WritableFile};

/// One `FileSystem` or `WritableFile` operation, as named in the call log and by `fail_on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Op {
    CreateDirAll,
    CreateNew,
    Read,
    Metadata,
    LinkNoReplace,
    RemoveFile,
    SyncDir,
    /// `WritableFile::write_all`.
    Write,
    /// `WritableFile::sync_all`.
    SyncAll,
}

/// One entry of the call log. Failed and injected-failure calls are logged too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub op: Op,
    /// The path argument. For `LinkNoReplace` it is the source (`from`).
    pub path: PathBuf,
    /// The destination (`to`) of `LinkNoReplace`, `None` for every other operation.
    pub to: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Dir { mode: u32 },
    File { inode: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Inode {
    mode: u32,
    data: Vec<u8>,
}

#[derive(Debug, Default)]
struct State {
    entries: BTreeMap<PathBuf, Entry>,
    inodes: HashMap<u64, Inode>,
    next_inode: u64,
    log: Vec<Call>,
    counts: HashMap<Op, usize>,
    /// Pending injected failures: (operation, 1-based call number of that operation).
    failures: Vec<(Op, usize)>,
}

impl State {
    /// Log the call, count it, and report whether an injected failure fires on it.
    fn begin(&mut self, op: Op, path: &Path, to: Option<&Path>) -> io::Result<()> {
        self.log.push(Call {
            op,
            path: path.to_path_buf(),
            to: to.map(Path::to_path_buf),
        });
        let count = self.counts.entry(op).or_insert(0);
        *count += 1;
        let nth = *count;
        if let Some(index) = self.failures.iter().position(|f| *f == (op, nth)) {
            self.failures.remove(index);
            return Err(io::Error::other(format!(
                "injected failure: {op:?} call {nth}"
            )));
        }
        Ok(())
    }

    /// The parent of `path` must be a directory. The empty path and the root always are.
    fn check_parent(&self, path: &Path) -> io::Result<()> {
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != Path::new("/") => parent,
            _ => return Ok(()),
        };
        match self.entries.get(parent) {
            Some(Entry::Dir { .. }) => Ok(()),
            Some(Entry::File { .. }) => Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "parent is not a directory",
            )),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "parent directory does not exist",
            )),
        }
    }

    fn file_inode(&self, path: &Path) -> io::Result<u64> {
        match self.entries.get(path) {
            Some(Entry::File { inode }) => Ok(*inode),
            Some(Entry::Dir { .. }) => Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "path is a directory",
            )),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no such file")),
        }
    }
}

/// In-memory `FileSystem`. Clones share one tree, one call log, and one failure plan.
#[derive(Debug, Clone, Default)]
pub struct MemFs {
    state: Arc<Mutex<State>>,
}

impl MemFs {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic in another test thread must not hide this test's own result.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Make the `nth` call of `op` (counting from 1, over the whole life of this `MemFs`,
    /// failed calls included) return an `io::Error` of kind `Other` and change nothing.
    /// The failure fires once.
    pub fn fail_on(&self, op: Op, nth: usize) {
        self.lock().failures.push((op, nth));
    }

    /// Every call so far, in the order made.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.lock().log.clone()
    }

    /// The operations of every call so far, in the order made.
    #[must_use]
    pub fn ops(&self) -> Vec<Op> {
        self.lock().log.iter().map(|call| call.op).collect()
    }

    /// Inspect a file's bytes without logging a call. `None` when it is not a file.
    #[must_use]
    pub fn contents(&self, path: &Path) -> Option<Vec<u8>> {
        let state = self.lock();
        let inode = state.file_inode(path).ok()?;
        state.inodes.get(&inode).map(|node| node.data.clone())
    }

    /// Inspect an entry's mode without logging a call. `None` when it does not exist.
    #[must_use]
    pub fn mode(&self, path: &Path) -> Option<u32> {
        let state = self.lock();
        match state.entries.get(path)? {
            Entry::Dir { mode } => Some(*mode),
            Entry::File { inode } => state.inodes.get(inode).map(|node| node.mode),
        }
    }

    /// Whether any entry exists at `path`, without logging a call.
    #[must_use]
    pub fn exists(&self, path: &Path) -> bool {
        self.lock().entries.contains_key(path)
    }
}

/// A file opened by `MemFs::create_new`. It appends to the inode it created.
#[derive(Debug)]
pub struct MemFile {
    fs: MemFs,
    path: PathBuf,
    inode: u64,
}

impl WritableFile for MemFile {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.fs.lock();
        state.begin(Op::Write, &self.path, None)?;
        match state.inodes.get_mut(&self.inode) {
            Some(node) => {
                node.data.extend_from_slice(bytes);
                Ok(())
            }
            None => Err(io::Error::new(io::ErrorKind::NotFound, "file was removed")),
        }
    }

    async fn sync_all(&mut self) -> io::Result<()> {
        self.fs.lock().begin(Op::SyncAll, &self.path, None)
    }
}

impl FileSystem for MemFs {
    type File = MemFile;

    async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        let mut state = self.lock();
        state.begin(Op::CreateDirAll, path, None)?;
        // Collect the missing ancestors first so a conflict changes nothing.
        let mut missing = Vec::new();
        for ancestor in path.ancestors() {
            if ancestor.as_os_str().is_empty() || ancestor == Path::new("/") {
                break;
            }
            match state.entries.get(ancestor) {
                Some(Entry::Dir { .. }) => break,
                Some(Entry::File { .. }) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "a file exists on the path",
                    ));
                }
                None => missing.push(ancestor.to_path_buf()),
            }
        }
        for dir in missing {
            state.entries.insert(dir, Entry::Dir { mode });
        }
        Ok(())
    }

    async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
        let mut state = self.lock();
        state.begin(Op::CreateNew, path, None)?;
        if state.entries.contains_key(path) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "path already exists",
            ));
        }
        state.check_parent(path)?;
        let inode = state.next_inode;
        state.next_inode += 1;
        state.inodes.insert(
            inode,
            Inode {
                mode,
                data: Vec::new(),
            },
        );
        state
            .entries
            .insert(path.to_path_buf(), Entry::File { inode });
        Ok(MemFile {
            fs: self.clone(),
            path: path.to_path_buf(),
            inode,
        })
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut state = self.lock();
        state.begin(Op::Read, path, None)?;
        let inode = state.file_inode(path)?;
        state
            .inodes
            .get(&inode)
            .map(|node| node.data.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }

    async fn metadata(&self, path: &Path) -> io::Result<Option<FileMeta>> {
        let mut state = self.lock();
        state.begin(Op::Metadata, path, None)?;
        match state.entries.get(path) {
            None => Ok(None),
            Some(Entry::Dir { mode }) => Ok(Some(FileMeta {
                kind: FileKind::Directory,
                mode: *mode,
                len: 0,
            })),
            Some(Entry::File { inode }) => Ok(state.inodes.get(inode).map(|node| FileMeta {
                kind: FileKind::File,
                mode: node.mode,
                len: node.data.len() as u64,
            })),
        }
    }

    async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut state = self.lock();
        state.begin(Op::LinkNoReplace, from, Some(to))?;
        let inode = state.file_inode(from)?;
        if state.entries.contains_key(to) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "link target already exists",
            ));
        }
        state.check_parent(to)?;
        state
            .entries
            .insert(to.to_path_buf(), Entry::File { inode });
        Ok(())
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        let mut state = self.lock();
        state.begin(Op::RemoveFile, path, None)?;
        let inode = state.file_inode(path)?;
        state.entries.remove(path);
        // The inode lives on while another name still refers to it.
        let still_linked = state
            .entries
            .values()
            .any(|entry| *entry == Entry::File { inode });
        if !still_linked {
            state.inodes.remove(&inode);
        }
        Ok(())
    }

    async fn sync_dir(&self, path: &Path) -> io::Result<()> {
        let mut state = self.lock();
        state.begin(Op::SyncDir, path, None)?;
        match state.entries.get(path) {
            Some(Entry::Dir { .. }) => Ok(()),
            Some(Entry::File { .. }) => Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "path is not a directory",
            )),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no such directory")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> PathBuf {
        PathBuf::from(text)
    }

    #[tokio::test]
    async fn create_new_and_link_refuse_to_replace() -> io::Result<()> {
        let fs = MemFs::new();
        fs.create_dir_all(&p("/ca"), 0o700).await?;
        let mut key = fs.create_new(&p("/ca/tmp-key"), 0o600).await?;
        key.write_all(b"secret").await?;
        key.sync_all().await?;

        let again = fs.create_new(&p("/ca/tmp-key"), 0o600).await;
        assert_eq!(
            again.err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );

        fs.link_no_replace(&p("/ca/tmp-key"), &p("/ca/key")).await?;
        let second = fs.link_no_replace(&p("/ca/tmp-key"), &p("/ca/key")).await;
        assert_eq!(
            second.err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );

        fs.remove_file(&p("/ca/tmp-key")).await?;
        assert_eq!(fs.read(&p("/ca/key")).await?, b"secret");
        assert_eq!(fs.mode(&p("/ca/key")), Some(0o600));
        assert_eq!(fs.mode(&p("/ca")), Some(0o700));
        Ok(())
    }

    #[tokio::test]
    async fn fail_on_fires_once_on_the_nth_call_and_calls_are_ordered() -> io::Result<()> {
        let fs = MemFs::new();
        fs.fail_on(Op::SyncDir, 2);
        fs.create_dir_all(&p("/d"), 0o755).await?;
        fs.sync_dir(&p("/d")).await?;
        assert!(fs.sync_dir(&p("/d")).await.is_err());
        fs.sync_dir(&p("/d")).await?;
        assert_eq!(
            fs.ops(),
            vec![Op::CreateDirAll, Op::SyncDir, Op::SyncDir, Op::SyncDir]
        );
        Ok(())
    }
}
