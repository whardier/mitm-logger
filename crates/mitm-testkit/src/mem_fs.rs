//! `MemFs`: an in-memory implementation of the `FileSystem` Port.
//!
//! It holds files and directories with Unix modes, supports hard links that share one
//! inode, injects failures on the nth call of an operation, and records every call in
//! order so tests can assert sequencing. It touches no real file.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mitm_ports::{DirEntry, FileKind, FileMeta, FileSystem, WritableFile};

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
    CreateDir,
    RenameNoReplace,
    ReadDir,
    TryLockExclusive,
    /// `WritableFile::write_all`.
    Write,
    /// `WritableFile::sync_all`.
    SyncAll,
}

/// One entry of the call log. Failed and injected-failure calls are logged too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub op: Op,
    /// The path argument. For `LinkNoReplace` and `RenameNoReplace` it is the source (`from`).
    pub path: PathBuf,
    /// The destination (`to`) of `LinkNoReplace` and `RenameNoReplace`, `None` for every
    /// other operation.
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
    /// Device ids by path prefix. The longest matching prefix wins.
    devices: Vec<(PathBuf, u64)>,
    /// Paths locked through a live `MemLock`.
    locks: BTreeSet<PathBuf>,
    /// Paths that report as locked by another holder.
    locked_elsewhere: BTreeSet<PathBuf>,
    /// Calls left before the freeze starts. `None` means no freeze is planned.
    freeze_remaining: Option<usize>,
    /// Runs before each call, outside the state lock.
    hook: Option<Hook>,
    /// Directory entries that a power loss keeps: those whose creation, rename, or removal
    /// a `sync_dir` of the parent followed. Entries directly under the root need no sync.
    durable_entries: BTreeMap<PathBuf, Entry>,
    /// Each inode as of its creation and its last `sync_all`, which is what a power loss keeps.
    synced_inodes: HashMap<u64, Inode>,
    /// Renamed directories by destination, with the source path, so the durable subtree
    /// follows the directory when its new parent is synced.
    moved_from: BTreeMap<PathBuf, PathBuf>,
}

/// The hook of `MemFs::on_call`.
#[derive(Clone)]
struct Hook(Arc<dyn Fn(&Call) + Send + Sync>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hook")
    }
}

/// What a `MemFs::crash_image` keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashKind {
    /// The process was killed on a running host: the whole tree survives.
    Process,
    /// The host lost power: only synced file bytes and synced directory entries survive.
    PowerLoss,
}

/// Whether `path` sits directly under the root, where no `sync_dir` can reach it.
fn is_top_level(path: &Path) -> bool {
    match path.parent() {
        None => true,
        Some(parent) => parent.as_os_str().is_empty() || parent == Path::new("/"),
    }
}

/// Whether `path` is a direct child of `dir`, where `dir` of `/` or empty is the root.
fn is_child_of(path: &Path, dir: &Path) -> bool {
    if dir.as_os_str().is_empty() || dir == Path::new("/") {
        is_top_level(path)
    } else {
        path.parent() == Some(dir)
    }
}

/// The device of every entry that no `set_device` prefix covers.
const DEFAULT_DEVICE: u64 = 1;

impl State {
    /// Log the call, count it, and report whether an injected failure fires on it.
    fn begin(&mut self, op: Op, path: &Path, to: Option<&Path>) -> io::Result<()> {
        if let Some(remaining) = self.freeze_remaining {
            if remaining == 0 {
                return Err(io::Error::other("frozen: the process was killed"));
            }
            self.freeze_remaining = Some(remaining - 1);
        }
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

    fn device_of(&self, path: &Path) -> u64 {
        self.devices
            .iter()
            .filter(|(prefix, _)| path.starts_with(prefix))
            .max_by_key(|(prefix, _)| prefix.components().count())
            .map_or(DEFAULT_DEVICE, |(_, dev)| *dev)
    }

    /// Make the current children of `dir` durable, and forget durable children that no
    /// longer exist. A directory renamed here brings its durable subtree along.
    fn sync_children(&mut self, dir: &Path) {
        let current: Vec<(PathBuf, Entry)> = self
            .entries
            .iter()
            .filter(|(path, _)| is_child_of(path, dir))
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect();
        for (child, entry) in &current {
            let Some(from) = self.moved_from.remove(child) else {
                continue;
            };
            if !matches!(entry, Entry::Dir { .. }) || self.durable_entries.contains_key(child) {
                continue;
            }
            let carried: Vec<PathBuf> = self
                .durable_entries
                .keys()
                .filter(|path| path.starts_with(&from) && **path != from)
                .cloned()
                .collect();
            for old in carried {
                if let Some(durable) = self.durable_entries.remove(&old)
                    && let Ok(rest) = old.strip_prefix(&from)
                {
                    self.durable_entries.insert(child.join(rest), durable);
                }
            }
        }
        self.durable_entries.retain(|path, _| {
            !is_child_of(path, dir) || current.iter().any(|(child, _)| child == path)
        });
        for (child, entry) in current {
            self.durable_entries.insert(child, entry);
        }
    }

    /// Record that a file was synced: a power loss now keeps its bytes so far.
    fn sync_inode(&mut self, inode: u64) {
        if let Some(node) = self.inodes.get(&inode) {
            self.synced_inodes.insert(inode, node.clone());
        }
    }

    /// Create an inode, which a power loss keeps empty until its first `sync_all`.
    fn new_inode(&mut self, mode: u32) -> u64 {
        let inode = self.next_inode;
        self.next_inode += 1;
        let node = Inode {
            mode,
            data: Vec::new(),
        };
        self.synced_inodes.insert(inode, node.clone());
        self.inodes.insert(inode, node);
        inode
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

    /// Entries at and under `prefix` report device `dev`. The longest matching prefix
    /// wins, and the default device is 1. Logs no call.
    pub fn set_device(&self, prefix: &Path, dev: u64) {
        let mut state = self.lock();
        state.devices.retain(|(existing, _)| existing != prefix);
        state.devices.push((prefix.to_path_buf(), dev));
    }

    /// Make `try_lock_exclusive` on `path` return `Ok(None)`, as when another process
    /// holds the lock. Logs no call.
    pub fn lock_held_elsewhere(&self, path: &Path) {
        self.lock().locked_elsewhere.insert(path.to_path_buf());
    }

    /// Run `hook` with each call before the call is logged or executed, frozen calls
    /// included. The hook runs outside the state lock, so it may use the inspection
    /// helpers of this `MemFs` and advance a `FakeClock`. A later call replaces the hook.
    pub fn on_call(&self, hook: impl Fn(&Call) + Send + Sync + 'static) {
        self.lock().hook = Some(Hook(Arc::new(hook)));
    }

    /// After `n` more calls, every call fails with `ErrorKind::Other`, is not logged, and
    /// changes nothing. This models a kill at that point.
    pub fn freeze_after(&self, n: usize) {
        self.lock().freeze_remaining = Some(n);
    }

    /// A new `MemFs` holding what survives `kind`. The image has an empty call log, no
    /// planned failures, no hook, no freeze, and no locks, and everything in it is durable.
    #[must_use]
    pub fn crash_image(&self, kind: CrashKind) -> MemFs {
        let state = self.lock();
        let (entries, inodes) = match kind {
            CrashKind::Process => (state.entries.clone(), state.inodes.clone()),
            CrashKind::PowerLoss => {
                let mut entries: BTreeMap<PathBuf, Entry> = BTreeMap::new();
                // Parents sort before their children, so one pass checks every chain.
                for (path, entry) in &state.durable_entries {
                    let parent_kept = is_top_level(path)
                        || path
                            .parent()
                            .is_some_and(|p| matches!(entries.get(p), Some(Entry::Dir { .. })));
                    let data_kept = match entry {
                        Entry::Dir { .. } => true,
                        Entry::File { inode } => state.synced_inodes.contains_key(inode),
                    };
                    if parent_kept && data_kept {
                        entries.insert(path.clone(), entry.clone());
                    }
                }
                let inodes = state
                    .synced_inodes
                    .iter()
                    .filter(|(inode, _)| {
                        entries
                            .values()
                            .any(|entry| *entry == Entry::File { inode: **inode })
                    })
                    .map(|(inode, node)| (*inode, node.clone()))
                    .collect();
                (entries, inodes)
            }
        };
        let image = State {
            durable_entries: entries.clone(),
            synced_inodes: inodes.clone(),
            entries,
            inodes,
            next_inode: state.next_inode,
            devices: state.devices.clone(),
            ..State::default()
        };
        MemFs {
            state: Arc::new(Mutex::new(image)),
        }
    }

    /// Run the hook, if any, for a call that is about to start. The state lock is not held.
    fn pre(&self, op: Op, path: &Path, to: Option<&Path>) {
        let hook = self.lock().hook.clone();
        if let Some(Hook(hook)) = hook {
            hook(&Call {
                op,
                path: path.to_path_buf(),
                to: to.map(Path::to_path_buf),
            });
        }
    }

    /// Every path strictly under `prefix`, in path order, without logging a call.
    #[must_use]
    pub fn entries(&self, prefix: &Path) -> Vec<PathBuf> {
        self.lock()
            .entries
            .keys()
            .filter(|path| path.starts_with(prefix) && path.as_path() != prefix)
            .cloned()
            .collect()
    }
}

/// An exclusive advisory lock taken by `MemFs::try_lock_exclusive`. Dropping it releases
/// the lock.
#[derive(Debug)]
pub struct MemLock {
    state: Arc<Mutex<State>>,
    path: PathBuf,
}

impl Drop for MemLock {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.locks.remove(&self.path);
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
        self.fs.pre(Op::Write, &self.path, None);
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
        self.fs.pre(Op::SyncAll, &self.path, None);
        let mut state = self.fs.lock();
        state.begin(Op::SyncAll, &self.path, None)?;
        state.sync_inode(self.inode);
        Ok(())
    }
}

impl FileSystem for MemFs {
    type File = MemFile;
    type Lock = MemLock;

    async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.pre(Op::CreateDirAll, path, None);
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
        state.sync_children(Path::new("/"));
        Ok(())
    }

    async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
        self.pre(Op::CreateNew, path, None);
        let mut state = self.lock();
        state.begin(Op::CreateNew, path, None)?;
        if state.entries.contains_key(path) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "path already exists",
            ));
        }
        state.check_parent(path)?;
        let inode = state.new_inode(mode);
        state
            .entries
            .insert(path.to_path_buf(), Entry::File { inode });
        state.sync_children(Path::new("/"));
        Ok(MemFile {
            fs: self.clone(),
            path: path.to_path_buf(),
            inode,
        })
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.pre(Op::Read, path, None);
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
        self.pre(Op::Metadata, path, None);
        let mut state = self.lock();
        state.begin(Op::Metadata, path, None)?;
        let dev = state.device_of(path);
        match state.entries.get(path) {
            None => Ok(None),
            Some(Entry::Dir { mode }) => Ok(Some(FileMeta {
                kind: FileKind::Directory,
                mode: *mode,
                len: 0,
                dev,
            })),
            Some(Entry::File { inode }) => Ok(state.inodes.get(inode).map(|node| FileMeta {
                kind: FileKind::File,
                mode: node.mode,
                len: node.data.len() as u64,
                dev,
            })),
        }
    }

    async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.pre(Op::LinkNoReplace, from, Some(to));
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
        state.sync_children(Path::new("/"));
        Ok(())
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.pre(Op::RemoveFile, path, None);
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
        state.sync_children(Path::new("/"));
        Ok(())
    }

    async fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.pre(Op::SyncDir, path, None);
        let mut state = self.lock();
        state.begin(Op::SyncDir, path, None)?;
        // The root is implicit and always present, and its entries are always durable.
        if path == Path::new("/") {
            return Ok(());
        }
        match state.entries.get(path) {
            Some(Entry::Dir { .. }) => {
                state.sync_children(path);
                Ok(())
            }
            Some(Entry::File { .. }) => Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "path is not a directory",
            )),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no such directory")),
        }
    }

    async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.pre(Op::CreateDir, path, None);
        let mut state = self.lock();
        state.begin(Op::CreateDir, path, None)?;
        if state.entries.contains_key(path) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "path already exists",
            ));
        }
        state.check_parent(path)?;
        state
            .entries
            .insert(path.to_path_buf(), Entry::Dir { mode });
        state.sync_children(Path::new("/"));
        Ok(())
    }

    async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.pre(Op::RenameNoReplace, from, Some(to));
        let mut state = self.lock();
        state.begin(Op::RenameNoReplace, from, Some(to))?;
        if !state.entries.contains_key(from) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }
        state.check_parent(to)?;
        // The kernel rejects a cross-device rename before it looks at the target.
        if state.device_of(from) != state.device_of(to) {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        if state.entries.contains_key(to) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "rename target already exists",
            ));
        }
        if to.starts_with(from) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot move a directory into itself",
            ));
        }
        // Re-key the entry and, for a directory, everything under it. Inodes are not
        // touched, so a held `MemFile` keeps writing to the moved file.
        if matches!(state.entries.get(from), Some(Entry::Dir { .. })) {
            state
                .moved_from
                .insert(to.to_path_buf(), from.to_path_buf());
        }
        let moved: Vec<PathBuf> = state
            .entries
            .keys()
            .filter(|path| path.starts_with(from))
            .cloned()
            .collect();
        for old in moved {
            if let Some(entry) = state.entries.remove(&old)
                && let Ok(rest) = old.strip_prefix(from)
            {
                state.entries.insert(to.join(rest), entry);
            }
        }
        state.sync_children(Path::new("/"));
        Ok(())
    }

    async fn read_dir(&self, path: &Path) -> io::Result<Option<Vec<DirEntry>>> {
        self.pre(Op::ReadDir, path, None);
        let mut state = self.lock();
        state.begin(Op::ReadDir, path, None)?;
        match state.entries.get(path) {
            None => return Ok(None),
            Some(Entry::File { .. }) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "path is not a directory",
                ));
            }
            Some(Entry::Dir { .. }) => {}
        }
        let listing = state
            .entries
            .iter()
            .filter(|(entry_path, _)| entry_path.parent() == Some(path))
            .filter_map(|(entry_path, entry)| {
                Some(DirEntry {
                    name: entry_path.file_name()?.to_os_string(),
                    kind: match entry {
                        Entry::Dir { .. } => FileKind::Directory,
                        Entry::File { .. } => FileKind::File,
                    },
                })
            })
            .collect();
        Ok(Some(listing))
    }

    async fn try_lock_exclusive(&self, path: &Path, mode: u32) -> io::Result<Option<Self::Lock>> {
        self.pre(Op::TryLockExclusive, path, None);
        let mut state = self.lock();
        state.begin(Op::TryLockExclusive, path, None)?;
        match state.entries.get(path) {
            Some(Entry::Dir { .. }) => {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    "path is a directory",
                ));
            }
            Some(Entry::File { .. }) => {}
            None => {
                state.check_parent(path)?;
                let inode = state.new_inode(mode);
                state
                    .entries
                    .insert(path.to_path_buf(), Entry::File { inode });
                state.sync_children(Path::new("/"));
            }
        }
        if state.locked_elsewhere.contains(path) || state.locks.contains(path) {
            return Ok(None);
        }
        state.locks.insert(path.to_path_buf());
        Ok(Some(MemLock {
            state: Arc::clone(&self.state),
            path: path.to_path_buf(),
        }))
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

    #[tokio::test]
    async fn crash_images_freeze_and_hook() -> io::Result<()> {
        let fs = MemFs::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let probe = fs.clone();
        fs.on_call(move |call| {
            // The hook runs before the call is logged.
            if let Ok(mut seen) = sink.lock() {
                seen.push((call.op, probe.calls().len()));
            }
        });
        fs.create_dir_all(&p("/a/b"), 0o755).await?;
        let mut synced = fs.create_new(&p("/a/b/synced"), 0o600).await?;
        synced.write_all(b"one").await?;
        synced.sync_all().await?;
        synced.write_all(b"two").await?;
        let _unsynced = fs.create_new(&p("/a/b/unsynced"), 0o600).await?;
        fs.sync_dir(&p("/a/b")).await?;
        fs.create_new(&p("/a/b/late"), 0o600).await?;
        fs.rename_no_replace(&p("/a/b/synced"), &p("/a/b/moved"))
            .await?;
        assert_eq!(seen.lock().map(|v| v[0]).ok(), Some((Op::CreateDirAll, 0)));

        let process = fs.crash_image(CrashKind::Process);
        assert_eq!(process.contents(&p("/a/b/moved")), Some(b"onetwo".to_vec()));
        assert!(process.calls().is_empty());

        let power = fs.crash_image(CrashKind::PowerLoss);
        // /a is under the root, but /a/b was never synced into /a.
        assert!(power.exists(&p("/a")));
        assert!(!power.exists(&p("/a/b")));
        fs.sync_dir(&p("/a")).await?;
        let power = fs.crash_image(CrashKind::PowerLoss);
        assert_eq!(power.contents(&p("/a/b/synced")), Some(b"one".to_vec()));
        assert_eq!(power.contents(&p("/a/b/unsynced")), Some(Vec::new()));
        assert!(!power.exists(&p("/a/b/moved")));
        assert!(!power.exists(&p("/a/b/late")));

        fs.freeze_after(1);
        fs.sync_dir(&p("/a/b")).await?;
        let before = fs.calls().len();
        assert!(fs.create_dir(&p("/a/c"), 0o700).await.is_err());
        assert!(!fs.exists(&p("/a/c")));
        assert_eq!(fs.calls().len(), before);
        Ok(())
    }

    #[tokio::test]
    async fn rename_lock_dir_and_device_behaviour() -> io::Result<()> {
        let fs = MemFs::new();
        fs.create_dir(&p("/s"), 0o700).await?;
        assert_eq!(
            fs.create_dir(&p("/s"), 0o700).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        assert_eq!(
            fs.create_dir(&p("/x/y"), 0o700)
                .await
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::NotFound)
        );
        let mut file = fs.create_new(&p("/s/a"), 0o600).await?;
        fs.rename_no_replace(&p("/s/a"), &p("/s/b")).await?;
        file.write_all(b"x").await?;
        assert_eq!(fs.contents(&p("/s/b")), Some(b"x".to_vec()));
        let other = fs.create_new(&p("/s/c"), 0o600).await?;
        drop(other);
        assert_eq!(
            fs.rename_no_replace(&p("/s/b"), &p("/s/c"))
                .await
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        fs.set_device(&p("/s"), 7);
        fs.create_dir(&p("/t"), 0o700).await?;
        assert_eq!(
            fs.rename_no_replace(&p("/s/b"), &p("/t/b"))
                .await
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::CrossesDevices)
        );
        assert_eq!(fs.metadata(&p("/s/b")).await?.map(|m| m.dev), Some(7));
        assert_eq!(fs.read_dir(&p("/s")).await?.map(|v| v.len()), Some(2));
        assert_eq!(fs.read_dir(&p("/nope")).await?, None);
        let first = fs.try_lock_exclusive(&p("/s/lock"), 0o600).await?;
        assert!(first.is_some());
        assert!(fs.try_lock_exclusive(&p("/s/lock"), 0o600).await?.is_none());
        drop(first);
        assert!(fs.try_lock_exclusive(&p("/s/lock"), 0o600).await?.is_some());
        assert_eq!(fs.entries(&p("/s")).len(), 3);
        Ok(())
    }
}
