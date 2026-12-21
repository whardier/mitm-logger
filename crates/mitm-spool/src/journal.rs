//! journal: the journal task, Journal_File naming and rotation, and Landing_Manifest files.
//!
//! One task owns every Journal_File and Landing_Manifest write (Requirement 9 criterion 4).
//! It holds the `WritableFile` of the newest Journal_File it created and appends through that
//! handle, never by path, so an external rename of the file does not redirect the appends.
//! It appends only to the newest Journal_File it created, and it creates a replacement only
//! after `close_current` has dropped the handle of the old file, so a Journal_File with a
//! later 26-character timestamp proves that the older file will receive nothing more
//! (Requirement 9 criterion 19). It never calls `sync_all` (Requirement 9 criterion 10).
//!
//! A Journal_File holds only Journal_Lines, each written with one `write_all`. A Journal_Line
//! is the path of a Batch_File relative to the Spool path, followed by one LF byte.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mitm_ports::{Clock, FileSystem, WritableFile};
use mitm_record::ids::{IdGenerator, SpoolTimestamp};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::error::StartupError;
use crate::layout::{JOURNAL_DIR, StagingKind, TMP_DIR, staging_name};

/// The size at which built-in rotation closes a Journal_File (Requirement 9 criterion 7).
pub const ROTATE_BYTES: u64 = 64 * 1024 * 1024;

/// The age, in monotonic time, at which built-in rotation closes a Journal_File.
pub const ROTATE_AGE: Duration = Duration::from_secs(60 * 60);

/// The mode of a Journal_File and of a Landing_Manifest: owner read and write only.
const FILE_MODE: u32 = 0o600;

/// The length of the timestamp that begins a Journal_File name.
const TIMESTAMP_LEN: usize = 26;

/// Built-in journal rotation settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalConfig {
    /// Whether the task rotates by size and age. SIGHUP rotation works either way.
    pub rotation: bool,
    /// The size at which a file that holds a Journal_Line is rotated.
    pub rotate_bytes: u64,
    /// The monotonic age at which a file that holds a Journal_Line is rotated.
    pub rotate_age: Duration,
}

impl JournalConfig {
    /// The settings of Requirement 9 criterion 7 with rotation on or off.
    pub fn new(rotation: bool) -> Self {
        JournalConfig {
            rotation,
            rotate_bytes: ROTATE_BYTES,
            rotate_age: ROTATE_AGE,
        }
    }
}

/// Where and as whom the journal task works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalParams {
    /// The Spool path.
    pub spool: PathBuf,
    /// The process id that goes into every Journal_File name.
    pub pid: u32,
    /// The rotation settings.
    pub config: JournalConfig,
}

/// A failed Journal_File or Landing_Manifest operation, with the path and the cause that the
/// task logs.
#[derive(Debug)]
pub struct JournalFailure {
    /// The path of the file, or of the directory when no name was formed.
    pub path: PathBuf,
    /// The cause.
    pub source: io::Error,
}

impl JournalFailure {
    fn new(path: PathBuf, source: io::Error) -> Self {
        JournalFailure { path, source }
    }

    fn task_ended() -> Self {
        JournalFailure::new(
            PathBuf::new(),
            io::Error::new(io::ErrorKind::BrokenPipe, "the journal task has ended"),
        )
    }
}

impl fmt::Display for JournalFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "journal operation on {} failed: {}",
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for JournalFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Names the Landing_Manifest of one Batch in the messages to the journal task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ManifestKey(pub u64);

/// A request to the journal task.
#[derive(Debug)]
enum Message {
    /// Append `path` to the Batch's Landing_Manifest, creating the file on the first line.
    Manifest {
        batch: ManifestKey,
        path: String,
        reply: oneshot::Sender<Result<(), JournalFailure>>,
    },
    /// Append the Journal_Line of a landed Batch_File.
    Journal {
        batch: ManifestKey,
        path: String,
        reply: oneshot::Sender<Result<(), JournalFailure>>,
    },
    /// Remove the Batch's Landing_Manifest.
    DropManifest {
        batch: ManifestKey,
        reply: oneshot::Sender<Result<(), JournalFailure>>,
    },
    /// SIGHUP: close the current Journal_File and create the next one at once.
    Rotate,
    /// Close the current Journal_File, create no replacement, and end the task.
    Shutdown { reply: oneshot::Sender<()> },
}

/// The sending side of the journal task. Clones share the task.
#[derive(Debug, Clone)]
pub struct JournalHandle {
    sender: mpsc::UnboundedSender<Message>,
}

impl JournalHandle {
    async fn request(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<(), JournalFailure>>) -> Message,
    ) -> Result<(), JournalFailure> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .send(build(reply))
            .map_err(|_| JournalFailure::task_ended())?;
        answer.await.map_err(|_| JournalFailure::task_ended())?
    }

    /// Appends `path` (relative to the Spool path) to the Landing_Manifest of `batch`. The
    /// caller issues the rename that the line protects only after this returns `Ok`.
    pub async fn manifest_line(
        &self,
        batch: ManifestKey,
        path: impl Into<String>,
    ) -> Result<(), JournalFailure> {
        let path = path.into();
        self.request(|reply| Message::Manifest { batch, path, reply })
            .await
    }

    /// Appends the Journal_Line of a Batch_File that has landed. `Err` means the line could
    /// not be appended to the current or to a replacement Journal_File.
    pub async fn journal_line(
        &self,
        batch: ManifestKey,
        path: impl Into<String>,
    ) -> Result<(), JournalFailure> {
        let path = path.into();
        self.request(|reply| Message::Journal { batch, path, reply })
            .await
    }

    /// Removes the Landing_Manifest of `batch`. `Ok` when it never had one.
    pub async fn drop_manifest(&self, batch: ManifestKey) -> Result<(), JournalFailure> {
        self.request(|reply| Message::DropManifest { batch, reply })
            .await
    }

    /// Asks for the SIGHUP rotation and does not wait for it.
    pub fn rotate_journal(&self) {
        // A send error means the task has ended, and then there is nothing to rotate.
        let _ = self.sender.send(Message::Rotate);
    }

    /// Closes the current Journal_File after every earlier message has been handled, and
    /// returns when the task has done so. A task that has already ended counts as done.
    pub async fn shutdown(&self) {
        let (reply, answer) = oneshot::channel();
        if self.sender.send(Message::Shutdown { reply }).is_ok() {
            let _ = answer.await;
        }
    }
}

/// Creates the first Journal_File (Requirement 9 criterion 1) and starts the journal task.
///
/// # Errors
///
/// Returns `StartupError::Journal` when the first file cannot be created.
pub async fn start<F, C>(
    fs: Arc<F>,
    clock: Arc<C>,
    ids: Arc<IdGenerator>,
    params: JournalParams,
) -> Result<(JournalHandle, JoinHandle<()>), StartupError>
where
    F: FileSystem + 'static,
    C: Clock + 'static,
{
    let mut writer = Writer::new(fs, clock, ids, params);
    if let Err(failure) = writer.create_file().await {
        return Err(StartupError::Journal {
            path: failure.path,
            source: failure.source,
        });
    }
    let (sender, receiver) = mpsc::unbounded_channel();
    let task = tokio::spawn(writer.run(receiver));
    Ok((JournalHandle { sender }, task))
}

/// The Journal_File that the task is appending to.
struct Current<W> {
    file: W,
    path: PathBuf,
    lines: u64,
    bytes: u64,
    /// The monotonic reading when the file was created.
    created: Duration,
}

/// One Landing_Manifest file.
struct Manifest<W> {
    file: W,
    path: PathBuf,
}

/// The state of the journal task.
struct Writer<F: FileSystem, C> {
    fs: Arc<F>,
    clock: Arc<C>,
    ids: Arc<IdGenerator>,
    journal_dir: PathBuf,
    tmp_dir: PathBuf,
    pid: u32,
    config: JournalConfig,
    current: Option<Current<F::File>>,
    /// The timestamp of the newest Journal_File this task created, so that names keep
    /// sorting in creation order even when every earlier file was removed.
    last_created: Option<SpoolTimestamp>,
    manifests: HashMap<ManifestKey, Manifest<F::File>>,
}

impl<F: FileSystem, C: Clock> Writer<F, C> {
    fn new(fs: Arc<F>, clock: Arc<C>, ids: Arc<IdGenerator>, params: JournalParams) -> Self {
        Writer {
            fs,
            clock,
            ids,
            journal_dir: params.spool.join(JOURNAL_DIR),
            tmp_dir: params.spool.join(TMP_DIR),
            pid: params.pid,
            config: params.config,
            current: None,
            last_created: None,
            manifests: HashMap::new(),
        }
    }

    /// Handles messages in arrival order until `Shutdown` or until every handle is dropped.
    async fn run(mut self, mut receiver: mpsc::UnboundedReceiver<Message>) {
        while let Some(message) = receiver.recv().await {
            match message {
                Message::Manifest { batch, path, reply } => {
                    let _ = reply.send(self.manifest_line(batch, &path).await);
                }
                Message::Journal { batch, path, reply } => {
                    let result = self.journal_line(&path).await;
                    if let Err(failure) = &result {
                        tracing::error!(
                            path = %failure.path.display(),
                            error = %failure.source,
                            batch = batch.0,
                            "journal line could not be appended"
                        );
                    }
                    let _ = reply.send(result);
                }
                Message::DropManifest { batch, reply } => {
                    let _ = reply.send(self.drop_manifest(batch).await);
                }
                Message::Rotate => self.rotate().await,
                Message::Shutdown { reply } => {
                    self.close_current();
                    let _ = reply.send(());
                    return;
                }
            }
        }
        self.close_current();
    }

    /// Drops the handle of the current Journal_File and writes nothing. After this returns,
    /// nothing is appended to that file.
    fn close_current(&mut self) {
        self.current = None;
    }

    /// Picks the name of the next Journal_File (Requirement 9 criterion 2).
    async fn next_timestamp(
        fs: &F,
        clock: &C,
        journal_dir: &Path,
        last_created: Option<SpoolTimestamp>,
    ) -> Result<SpoolTimestamp, JournalFailure> {
        let fail = |source| JournalFailure::new(journal_dir.to_path_buf(), source);
        let candidate = SpoolTimestamp::from_system_time(clock.now()).map_err(|error| {
            fail(io::Error::new(
                io::ErrorKind::InvalidData,
                error.to_string(),
            ))
        })?;
        let entries = fs
            .read_dir(journal_dir)
            .await
            .map_err(fail)?
            .unwrap_or_default();
        let latest = entries
            .iter()
            .filter_map(|entry| {
                let name = entry.name.to_str()?;
                SpoolTimestamp::parse(name.get(..TIMESTAMP_LEN)?).ok()
            })
            .chain(last_created)
            .max();
        match latest {
            Some(latest) if latest >= candidate => {
                let next = latest.as_duration().checked_add(Duration::from_nanos(1));
                next.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "timestamp overflow"))
                    .and_then(|duration| {
                        SpoolTimestamp::from_duration(duration).map_err(|error| {
                            io::Error::new(io::ErrorKind::InvalidData, error.to_string())
                        })
                    })
                    .map_err(fail)
            }
            _ => Ok(candidate),
        }
    }

    /// Creates the next Journal_File and makes it the current one. It closes the current one
    /// first, so a replacement never exists while the old handle is open.
    async fn create_file(&mut self) -> Result<(), JournalFailure> {
        self.close_current();
        let timestamp =
            Self::next_timestamp(&self.fs, &self.clock, &self.journal_dir, self.last_created)
                .await?;
        let path = self
            .journal_dir
            .join(format!("{timestamp}_{}.log", self.pid));
        let file = self
            .fs
            .create_new(&path, FILE_MODE)
            .await
            .map_err(|source| JournalFailure::new(path.clone(), source))?;
        self.last_created = Some(timestamp);
        self.current = Some(Current {
            file,
            path,
            lines: 0,
            bytes: 0,
            created: self.clock.monotonic(),
        });
        Ok(())
    }

    /// SIGHUP: close the current file and create the new one at once. A failed creation
    /// leaves no current file, and the next Journal_Line tries again.
    async fn rotate(&mut self) {
        self.close_current();
        if let Err(failure) = self.create_file().await {
            log_creation_failure(&failure);
        }
    }

    /// Whether built-in rotation closes the current file before the next Journal_Line.
    fn rotation_due(&self) -> bool {
        let Some(current) = &self.current else {
            return false;
        };
        self.config.rotation
            && current.lines >= 1
            && (current.bytes >= self.config.rotate_bytes
                || self.clock.monotonic().saturating_sub(current.created) >= self.config.rotate_age)
    }

    /// Appends one Journal_Line (Requirement 9 criteria 4, 7, and 11).
    async fn journal_line(&mut self, path: &str) -> Result<(), JournalFailure> {
        let line =
            line_bytes(path).map_err(|source| JournalFailure::new(PathBuf::new(), source))?;
        if self.rotation_due() {
            self.close_current();
        }
        if self.current.is_none()
            && let Err(failure) = self.create_file().await
        {
            log_creation_failure(&failure);
            return self.append_to_replacement(&line).await;
        }
        match self.append(&line).await {
            Ok(()) => Ok(()),
            Err(failure) => {
                tracing::warn!(
                    path = %failure.path.display(),
                    error = %failure.source,
                    "journal append failed, trying a new journal file"
                );
                self.append_to_replacement(&line).await
            }
        }
    }

    /// Writes `line` to the current file with one `write_all`.
    async fn append(&mut self, line: &[u8]) -> Result<(), JournalFailure> {
        let current = self.current.as_mut().ok_or_else(|| {
            JournalFailure::new(
                self.journal_dir.clone(),
                io::Error::other("no current journal file"),
            )
        })?;
        current
            .file
            .write_all(line)
            .await
            .map_err(|source| JournalFailure::new(current.path.clone(), source))?;
        current.lines = current.lines.saturating_add(1);
        current.bytes = current.bytes.saturating_add(line.len() as u64);
        Ok(())
    }

    /// The append-failure path: drop the failed file's handle, create a new Journal_File,
    /// and append there. A file whose append failed is never written again, because its
    /// handle is gone before the replacement exists.
    async fn append_to_replacement(&mut self, line: &[u8]) -> Result<(), JournalFailure> {
        self.close_current();
        self.create_file().await?;
        let result = self.append(line).await;
        if result.is_err() {
            self.close_current();
        }
        result
    }

    /// Appends a path to the Landing_Manifest of `batch`: one `write_all`, no sync.
    async fn manifest_line(
        &mut self,
        batch: ManifestKey,
        path: &str,
    ) -> Result<(), JournalFailure> {
        let line =
            line_bytes(path).map_err(|source| JournalFailure::new(PathBuf::new(), source))?;
        if !self.manifests.contains_key(&batch) {
            let name = staging_name(StagingKind::Manifest, self.ids.next());
            let manifest_path = self.tmp_dir.join(name);
            let file = self
                .fs
                .create_new(&manifest_path, FILE_MODE)
                .await
                .map_err(|source| JournalFailure::new(manifest_path.clone(), source))?;
            self.manifests.insert(
                batch,
                Manifest {
                    file,
                    path: manifest_path,
                },
            );
        }
        let manifest = self.manifests.get_mut(&batch).ok_or_else(|| {
            JournalFailure::new(self.tmp_dir.clone(), io::Error::other("manifest missing"))
        })?;
        manifest
            .file
            .write_all(&line)
            .await
            .map_err(|source| JournalFailure::new(manifest.path.clone(), source))
    }

    /// Removes the Landing_Manifest of `batch`. A file that is already gone is not an error.
    async fn drop_manifest(&mut self, batch: ManifestKey) -> Result<(), JournalFailure> {
        let Some(manifest) = self.manifests.remove(&batch) else {
            return Ok(());
        };
        let Manifest { file, path } = manifest;
        drop(file);
        match self.fs.remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => {
                tracing::error!(
                    path = %path.display(),
                    error = %source,
                    "landing manifest could not be removed"
                );
                Err(JournalFailure::new(path, source))
            }
        }
    }
}

/// Forms the bytes of one line: `path` and an LF. A path that holds an LF would make two
/// lines out of one write, so it is refused.
fn line_bytes(path: &str) -> io::Result<Vec<u8>> {
    if path.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a journal path must not contain a line feed",
        ));
    }
    let mut line = Vec::with_capacity(path.len().saturating_add(1));
    line.extend_from_slice(path.as_bytes());
    line.push(b'\n');
    Ok(line)
}

fn log_creation_failure(failure: &JournalFailure) {
    tracing::error!(
        path = %failure.path.display(),
        error = %failure.source,
        "journal file could not be created"
    );
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, UNIX_EPOCH};

    use mitm_ports::{DirEntry, FileMeta};
    use mitm_record::ids::RunId;
    use mitm_testkit::{FakeClock, MemFs, Op};

    use super::*;

    const SPOOL: &str = "/spool";
    const PID: u32 = 4242;
    /// 2001-09-09T01:46:40Z.
    const START_SECS: u64 = 1_000_000_000;

    fn journal_dir() -> PathBuf {
        Path::new(SPOOL).join("journal")
    }

    fn rendered(secs: u64, nanos: u32) -> String {
        SpoolTimestamp::from_duration(Duration::new(secs, nanos))
            .unwrap()
            .render()
    }

    fn journal_path(secs: u64, nanos: u32) -> PathBuf {
        journal_dir().join(format!("{}_{PID}.log", rendered(secs, nanos)))
    }

    /// Journal_File names in the Journal_Directory, sorted byte-wise.
    fn journal_names(fs: &MemFs) -> Vec<String> {
        let mut names: Vec<String> = fs
            .entries(&journal_dir())
            .iter()
            .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned()))
            .collect();
        names.sort();
        names
    }

    fn text(fs: &MemFs, name: &str) -> String {
        String::from_utf8(fs.contents(&journal_dir().join(name)).unwrap()).unwrap()
    }

    async fn base_fs() -> MemFs {
        let fs = MemFs::new();
        fs.create_dir_all(&journal_dir(), 0o700).await.unwrap();
        fs.create_dir_all(&Path::new(SPOOL).join("tmp"), 0o700)
            .await
            .unwrap();
        fs
    }

    fn clock_at(secs: u64) -> FakeClock {
        FakeClock::new(UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn params(rotation: bool) -> JournalParams {
        JournalParams {
            spool: PathBuf::from(SPOOL),
            pid: PID,
            config: JournalConfig::new(rotation),
        }
    }

    fn writer<F: FileSystem>(
        fs: F,
        clock: &FakeClock,
        params: JournalParams,
    ) -> Writer<F, FakeClock> {
        Writer::new(
            Arc::new(fs),
            Arc::new(clock.clone()),
            Arc::new(IdGenerator::new(RunId::from_u128(7))),
            params,
        )
    }

    /// A `FileSystem` that delegates to `MemFs` and logs creations, writes, and handle drops
    /// of journal files, in order.
    #[derive(Clone)]
    struct Spy {
        inner: MemFs,
        log: Arc<Mutex<Vec<String>>>,
    }

    struct SpyFile {
        inner: <MemFs as FileSystem>::File,
        name: String,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Spy {
        fn new(inner: MemFs) -> Self {
            Spy {
                inner,
                log: Arc::default(),
            }
        }

        fn events(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    fn file_name(path: &Path) -> String {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned()
    }

    impl WritableFile for SpyFile {
        async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("write {}", self.name));
            self.inner.write_all(bytes).await
        }

        async fn sync_all(&mut self) -> io::Result<()> {
            self.log.lock().unwrap().push(format!("sync {}", self.name));
            self.inner.sync_all().await
        }
    }

    impl Drop for SpyFile {
        fn drop(&mut self) {
            self.log.lock().unwrap().push(format!("drop {}", self.name));
        }
    }

    impl FileSystem for Spy {
        type File = SpyFile;
        type Lock = <MemFs as FileSystem>::Lock;

        async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
            self.inner.create_dir_all(path, mode).await
        }

        async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
            let name = file_name(path);
            self.log.lock().unwrap().push(format!("create {name}"));
            let inner = self.inner.create_new(path, mode).await?;
            Ok(SpyFile {
                inner,
                name,
                log: self.log.clone(),
            })
        }

        async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.inner.read(path).await
        }

        async fn metadata(&self, path: &Path) -> io::Result<Option<FileMeta>> {
            self.inner.metadata(path).await
        }

        async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.inner.link_no_replace(from, to).await
        }

        async fn remove_file(&self, path: &Path) -> io::Result<()> {
            self.inner.remove_file(path).await
        }

        async fn sync_dir(&self, path: &Path) -> io::Result<()> {
            self.inner.sync_dir(path).await
        }

        async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
            self.inner.create_dir(path, mode).await
        }

        async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.inner.rename_no_replace(from, to).await
        }

        async fn read_dir(&self, path: &Path) -> io::Result<Option<Vec<DirEntry>>> {
            self.inner.read_dir(path).await
        }

        async fn try_lock_exclusive(
            &self,
            path: &Path,
            mode: u32,
        ) -> io::Result<Option<Self::Lock>> {
            self.inner.try_lock_exclusive(path, mode).await
        }
    }

    /// Checks the ordering rules over a Spy log: a file's handle is dropped before the next
    /// file is created, and every write goes to the newest file created.
    fn assert_finality_order(events: &[String]) {
        let mut newest: Option<&str> = None;
        let mut open: Option<&str> = None;
        for event in events {
            let (verb, name) = event.split_once(' ').unwrap();
            if !name.ends_with(".log") {
                continue;
            }
            match verb {
                "create" => {
                    assert_eq!(
                        open, None,
                        "{name} created while a handle is open: {events:?}"
                    );
                    newest = Some(name);
                    open = Some(name);
                }
                "write" => {
                    assert_eq!(newest, Some(name), "write to a file that is not the newest");
                    assert_eq!(open, Some(name), "write after the handle was dropped");
                }
                "drop" => {
                    assert_eq!(open, Some(name));
                    open = None;
                }
                _ => assert_eq!(verb, "write", "unexpected journal event: {event}"),
            }
        }
    }

    #[tokio::test]
    async fn first_file_is_named_from_the_clock_and_pid_with_mode_0600() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();

        let path = journal_path(START_SECS, 0);
        assert_eq!(journal_names(&fs), vec![file_name(&path)]);
        assert_eq!(fs.mode(&path), Some(0o600));
        assert_eq!(fs.contents(&path), Some(Vec::new()));
        assert_eq!(file_name(&path).len(), 26 + 1 + 4 + 4);
    }

    #[tokio::test]
    async fn name_is_latest_existing_plus_one_nanosecond_when_not_later() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        // Existing names: one in the future, one equal to the candidate, one earlier, one
        // that is not a Journal_File name at all.
        for (secs, nanos) in [
            (START_SECS + 5, 999_999_999),
            (START_SECS, 0),
            (START_SECS - 9, 1),
        ] {
            fs.create_new(&journal_path(secs, nanos), 0o600)
                .await
                .unwrap();
        }
        fs.create_new(&journal_dir().join("notes.txt"), 0o600)
            .await
            .unwrap();

        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();

        // 999_999_999 ns plus 1 ns carries into the next second.
        let expected = journal_path(START_SECS + 6, 0);
        let names = journal_names(&fs);
        assert!(names.contains(&file_name(&expected)), "{names:?}");
        assert_eq!(names.last().map(String::as_str), Some("notes.txt"));
        let newest_log = names.iter().rfind(|n| n.ends_with(".log")).unwrap();
        assert_eq!(newest_log, &file_name(&expected));
    }

    #[tokio::test]
    async fn equal_timestamp_from_another_pid_moves_one_nanosecond_on() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let other = journal_dir().join(format!("{}_1.log", rendered(START_SECS, 0)));
        fs.create_new(&other, 0o600).await.unwrap();
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        assert!(fs.exists(&journal_path(START_SECS, 1)));
    }

    #[tokio::test]
    async fn names_keep_sorting_after_the_clock_moves_backwards_and_files_vanish() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        // The clock goes back and an external tool removes the earlier file.
        clock.set_wall(UNIX_EPOCH + Duration::from_secs(START_SECS - 3600));
        fs.remove_file(&journal_path(START_SECS, 0)).await.unwrap();
        w.rotate().await;
        assert!(fs.exists(&journal_path(START_SECS, 1)));
        assert_eq!(journal_names(&fs).len(), 1);
    }

    #[tokio::test]
    async fn each_line_is_one_write_of_the_complete_line_and_nothing_is_synced() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        w.journal_line("ready/a/http/x.yaml").await.unwrap();
        w.journal_line("ready/b/ws/y.yaml.zst").await.unwrap();

        let name = file_name(&journal_path(START_SECS, 0));
        assert_eq!(
            text(&fs, &name),
            "ready/a/http/x.yaml\nready/b/ws/y.yaml.zst\n"
        );
        let ops = fs.ops();
        assert_eq!(ops.iter().filter(|op| **op == Op::Write).count(), 2);
        assert!(!ops.contains(&Op::SyncAll));
        assert!(!ops.contains(&Op::SyncDir));
    }

    #[tokio::test]
    async fn a_path_with_a_line_feed_is_refused_and_writes_nothing() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        assert!(w.journal_line("ready/a\nready/b").await.is_err());
        assert!(!fs.ops().contains(&Op::Write));
    }

    #[tokio::test]
    async fn rotation_by_size_closes_before_creating_and_leaves_the_old_file_unchanged() {
        let fs = base_fs().await;
        let spy = Spy::new(fs.clone());
        let clock = clock_at(START_SECS);
        let mut config = params(true);
        config.config.rotate_bytes = 30;
        let mut w = writer(spy.clone(), &clock, config);
        w.create_file().await.unwrap();

        w.journal_line("ready/one.yaml").await.unwrap(); // 15 bytes
        w.journal_line("ready/two.yaml").await.unwrap(); // 30 bytes, now due
        let first = file_name(&journal_path(START_SECS, 0));
        assert_eq!(journal_names(&fs), vec![first.clone()]);

        clock.advance(Duration::from_secs(1));
        w.journal_line("ready/three.yaml").await.unwrap();
        let names = journal_names(&fs);
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(text(&fs, &first), "ready/one.yaml\nready/two.yaml\n");
        assert_eq!(text(&fs, names.last().unwrap()), "ready/three.yaml\n");
        assert_finality_order(&spy.events());
    }

    #[tokio::test]
    async fn rotation_by_age_needs_a_line_in_the_file_and_ignores_wall_clock_jumps() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();

        // An hour passes with an empty file: the first line goes into it.
        clock.advance(ROTATE_AGE);
        w.journal_line("ready/one.yaml").await.unwrap();
        assert_eq!(journal_names(&fs).len(), 1);

        // The file now holds a line and is an hour old: the next line rotates.
        w.journal_line("ready/two.yaml").await.unwrap();
        assert_eq!(journal_names(&fs).len(), 2);

        // A wall-clock jump of ten hours is not age: the new file stays.
        clock.set_wall(UNIX_EPOCH + Duration::from_secs(START_SECS + 10 * 3600));
        w.journal_line("ready/three.yaml").await.unwrap();
        assert_eq!(journal_names(&fs).len(), 2);
    }

    #[tokio::test]
    async fn rotation_by_age_triggers_at_one_hour_after_creation() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        w.journal_line("ready/one.yaml").await.unwrap();
        clock.advance(ROTATE_AGE - Duration::from_nanos(1));
        w.journal_line("ready/two.yaml").await.unwrap();
        assert_eq!(journal_names(&fs).len(), 1);
        clock.advance(Duration::from_nanos(1));
        w.journal_line("ready/three.yaml").await.unwrap();
        let names = journal_names(&fs);
        assert_eq!(names.len(), 2);
        assert_eq!(text(&fs, names.last().unwrap()), "ready/three.yaml\n");
    }

    #[tokio::test]
    async fn rotation_disabled_never_rotates_by_size_or_age() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut config = params(false);
        config.config.rotate_bytes = 1;
        let mut w = writer(fs.clone(), &clock, config);
        w.create_file().await.unwrap();
        for _ in 0..3 {
            w.journal_line("ready/x.yaml").await.unwrap();
            clock.advance(ROTATE_AGE);
        }
        assert_eq!(journal_names(&fs).len(), 1);
    }

    #[tokio::test]
    async fn sighup_creates_the_new_file_at_once_even_with_rotation_disabled() {
        let fs = base_fs().await;
        let spy = Spy::new(fs.clone());
        let clock = clock_at(START_SECS);
        let mut w = writer(spy.clone(), &clock, params(false));
        w.create_file().await.unwrap();
        w.journal_line("ready/one.yaml").await.unwrap();
        clock.advance(Duration::from_secs(1));
        w.rotate().await;
        let names = journal_names(&fs);
        assert_eq!(names.len(), 2);
        assert_eq!(text(&fs, names.last().unwrap()), "");
        w.journal_line("ready/two.yaml").await.unwrap();
        assert_eq!(text(&fs, names.first().unwrap()), "ready/one.yaml\n");
        assert_eq!(text(&fs, names.last().unwrap()), "ready/two.yaml\n");
        assert_finality_order(&spy.events());
    }

    #[tokio::test]
    async fn a_renamed_file_keeps_receiving_lines_until_sighup() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        let original = journal_path(START_SECS, 0);
        let renamed = journal_dir().join(format!("{}_{PID}.log.1", rendered(START_SECS, 0)));
        w.journal_line("ready/one.yaml").await.unwrap();
        fs.rename_no_replace(&original, &renamed).await.unwrap();
        w.journal_line("ready/two.yaml").await.unwrap();
        assert_eq!(
            String::from_utf8(fs.contents(&renamed).unwrap()).unwrap(),
            "ready/one.yaml\nready/two.yaml\n"
        );
        assert!(!fs.exists(&original));

        clock.advance(Duration::from_secs(1));
        w.rotate().await;
        w.journal_line("ready/three.yaml").await.unwrap();
        assert_eq!(
            String::from_utf8(fs.contents(&renamed).unwrap()).unwrap(),
            "ready/one.yaml\nready/two.yaml\n"
        );
        assert_eq!(
            text(&fs, &file_name(&journal_path(START_SECS + 1, 0))),
            "ready/three.yaml\n"
        );
    }

    #[tokio::test]
    async fn sighup_creates_the_new_file_after_the_current_one_was_removed() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        fs.remove_file(&journal_path(START_SECS, 0)).await.unwrap();
        w.rotate().await;
        w.journal_line("ready/one.yaml").await.unwrap();
        assert_eq!(journal_names(&fs).len(), 1);
        assert_eq!(
            text(&fs, &file_name(&journal_path(START_SECS, 1))),
            "ready/one.yaml\n"
        );
    }

    #[tokio::test]
    async fn append_failure_moves_the_line_to_a_new_file_and_never_writes_the_old_one_again() {
        let fs = base_fs().await;
        let spy = Spy::new(fs.clone());
        let clock = clock_at(START_SECS);
        let mut w = writer(spy.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        w.journal_line("ready/one.yaml").await.unwrap();
        fs.fail_on(Op::Write, 2);
        w.journal_line("ready/two.yaml").await.unwrap();
        w.journal_line("ready/three.yaml").await.unwrap();

        let names = journal_names(&fs);
        assert_eq!(names.len(), 2);
        assert_eq!(text(&fs, names.first().unwrap()), "ready/one.yaml\n");
        assert_eq!(
            text(&fs, names.last().unwrap()),
            "ready/two.yaml\nready/three.yaml\n"
        );
        assert_finality_order(&spy.events());
    }

    #[tokio::test]
    async fn append_failing_on_the_replacement_too_fails_the_line() {
        let fs = base_fs().await;
        let spy = Spy::new(fs.clone());
        let clock = clock_at(START_SECS);
        let mut w = writer(spy.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        fs.fail_on(Op::Write, 1);
        fs.fail_on(Op::Write, 2);
        assert!(w.journal_line("ready/one.yaml").await.is_err());
        // Both files exist, neither holds a line, and the next line starts a new file.
        assert_eq!(journal_names(&fs).len(), 2);
        w.journal_line("ready/two.yaml").await.unwrap();
        let names = journal_names(&fs);
        assert_eq!(names.len(), 3);
        assert_eq!(text(&fs, names.last().unwrap()), "ready/two.yaml\n");
        assert_finality_order(&spy.events());
    }

    #[tokio::test]
    async fn replacement_creation_failure_fails_the_line_and_the_next_line_tries_again() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        fs.fail_on(Op::Write, 1);
        fs.fail_on(Op::CreateNew, 2);
        assert!(w.journal_line("ready/one.yaml").await.is_err());
        assert_eq!(journal_names(&fs).len(), 1);
        w.journal_line("ready/two.yaml").await.unwrap();
        let names = journal_names(&fs);
        assert_eq!(names.len(), 2);
        assert_eq!(text(&fs, names.first().unwrap()), "");
        assert_eq!(text(&fs, names.last().unwrap()), "ready/two.yaml\n");
    }

    #[tokio::test]
    async fn failed_sighup_creation_is_retried_before_the_next_line() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        fs.fail_on(Op::CreateNew, 2);
        w.rotate().await;
        assert_eq!(journal_names(&fs).len(), 1);
        w.journal_line("ready/one.yaml").await.unwrap();
        let names = journal_names(&fs);
        assert_eq!(names.len(), 2);
        assert_eq!(text(&fs, names.last().unwrap()), "ready/one.yaml\n");
    }

    #[tokio::test]
    async fn start_fails_with_the_path_and_cause_when_the_first_file_cannot_be_created() {
        let fs = base_fs().await;
        fs.fail_on(Op::CreateNew, 1);
        let clock = clock_at(START_SECS);
        let result = start(
            Arc::new(fs.clone()),
            Arc::new(clock),
            Arc::new(IdGenerator::new(RunId::from_u128(1))),
            params(true),
        )
        .await;
        assert!(
            matches!(&result, Err(StartupError::Journal { path, .. }) if *path == journal_path(START_SECS, 0)),
            "{:?}",
            result.map(|_| ())
        );
    }

    #[tokio::test]
    async fn the_task_appends_rotates_on_request_and_shutdown_creates_no_replacement() {
        let fs = base_fs().await;
        let spy = Spy::new(fs.clone());
        let clock = clock_at(START_SECS);
        let (handle, task) = start(
            Arc::new(spy.clone()),
            Arc::new(clock.clone()),
            Arc::new(IdGenerator::new(RunId::from_u128(1))),
            params(true),
        )
        .await
        .unwrap();

        let batch = ManifestKey(1);
        handle.journal_line(batch, "ready/one.yaml").await.unwrap();
        clock.advance(Duration::from_secs(2));
        handle.rotate_journal();
        handle.journal_line(batch, "ready/two.yaml").await.unwrap();
        handle.shutdown().await;
        task.await.unwrap();

        let names = journal_names(&fs);
        assert_eq!(names.len(), 2);
        assert_eq!(text(&fs, names.first().unwrap()), "ready/one.yaml\n");
        assert_eq!(text(&fs, names.last().unwrap()), "ready/two.yaml\n");
        let events = spy.events();
        assert_eq!(
            events.last().map(String::as_str),
            Some(format!("drop {}", names.last().unwrap()).as_str())
        );
        assert_finality_order(&events);

        // The task has ended: requests fail instead of hanging.
        assert!(
            handle
                .journal_line(batch, "ready/three.yaml")
                .await
                .is_err()
        );
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn only_files_created_in_this_run_are_ever_written() {
        let fs = base_fs().await;
        let old = journal_path(START_SECS - 100, 0);
        let mut earlier = fs.create_new(&old, 0o600).await.unwrap();
        earlier
            .write_all(b"ready/partial-without-lf")
            .await
            .unwrap();
        drop(earlier);
        let before = fs.contents(&old);

        let spy = Spy::new(fs.clone());
        let clock = clock_at(START_SECS);
        let mut w = writer(spy.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        w.journal_line("ready/one.yaml").await.unwrap();
        w.rotate().await;
        w.journal_line("ready/two.yaml").await.unwrap();

        assert_eq!(fs.contents(&old), before);
        assert!(!spy.events().iter().any(|e| e.contains(&file_name(&old))));
        assert!(!fs.ops().contains(&Op::Read));
    }

    #[tokio::test]
    async fn manifest_file_is_created_on_the_first_line_and_removed_by_drop() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        let tmp = Path::new(SPOOL).join("tmp");
        assert!(fs.entries(&tmp).is_empty());

        let key = ManifestKey(9);
        w.manifest_line(key, "ready/h/payload/p.bin").await.unwrap();
        w.manifest_line(key, "ready/h/http/b.yaml").await.unwrap();
        let files = fs.entries(&tmp);
        assert_eq!(files.len(), 1);
        let name = file_name(files.first().unwrap());
        assert!(crate::layout::is_staging_name(&name), "{name}");
        assert!(name.starts_with("manifest_"));
        assert_eq!(fs.mode(files.first().unwrap()), Some(0o600));
        assert_eq!(
            fs.contents(files.first().unwrap()).unwrap(),
            b"ready/h/payload/p.bin\nready/h/http/b.yaml\n".to_vec()
        );
        assert!(!fs.ops().contains(&Op::SyncAll));
        // The manifest did not touch the journal file.
        assert_eq!(text(&fs, &file_name(&journal_path(START_SECS, 0))), "");

        // A second Batch gets its own file.
        w.manifest_line(ManifestKey(10), "ready/h/http/c.yaml")
            .await
            .unwrap();
        assert_eq!(fs.entries(&tmp).len(), 2);

        w.drop_manifest(key).await.unwrap();
        assert_eq!(fs.entries(&tmp).len(), 1);
        // Dropping a Batch that has no manifest, or twice, is not an error.
        w.drop_manifest(key).await.unwrap();
        w.drop_manifest(ManifestKey(77)).await.unwrap();
    }

    #[tokio::test]
    async fn manifest_failures_are_reported_and_a_vanished_manifest_drops_cleanly() {
        let fs = base_fs().await;
        let clock = clock_at(START_SECS);
        let mut w = writer(fs.clone(), &clock, params(true));
        w.create_file().await.unwrap();
        let tmp = Path::new(SPOOL).join("tmp");

        // Creation of the manifest fails: nothing is recorded, a retry creates it.
        fs.fail_on(Op::CreateNew, 2);
        assert!(
            w.manifest_line(ManifestKey(1), "ready/a.yaml")
                .await
                .is_err()
        );
        assert!(fs.entries(&tmp).is_empty());
        w.manifest_line(ManifestKey(1), "ready/a.yaml")
            .await
            .unwrap();

        // The write of a later line fails: the caller sees it.
        fs.fail_on(Op::Write, 2);
        assert!(
            w.manifest_line(ManifestKey(1), "ready/b.yaml")
                .await
                .is_err()
        );

        // The file was removed externally: dropping it is not an error.
        let path = fs.entries(&tmp).into_iter().next().unwrap();
        fs.remove_file(&path).await.unwrap();
        w.drop_manifest(ManifestKey(1)).await.unwrap();
    }
}
