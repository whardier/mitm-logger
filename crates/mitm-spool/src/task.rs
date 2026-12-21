//! task: the dispatcher, the Batch_Key tasks, and the public handle of the Spool_Writer.
//!
//! The structure follows "Runtime structure" in design.md:
//!
//! - `SpoolHandle::append` pushes the Record on an unbounded channel and returns. It never
//!   awaits the disk, so the relay never waits for the spool (Requirement 2 criterion 9).
//! - One dispatcher task owns the map from Batch_Key to Batch_Key task. It starts a task on
//!   the first Record of a key, and forgets a key when it routes a Record that ends it. The
//!   task then sees its channel close, drains what is queued, lands its last Batch, and ends.
//! - A Batch_Key task owns at most one open Batch. It moves a Record's payloads, appends the
//!   Element, and lands the Batch when a trigger holds or the Batch_Age_Limit elapses on the
//!   monotonic clock (`Clock::sleep`). It finishes each landing before it takes the next
//!   Record, which gives the per-key order of Requirement 4 criterion 7.
//! - Every failure of a Batch goes through `landing::fail_batch`, which logs it. Nothing is
//!   returned to the caller of `append`, and one Batch's failure does not touch another key.
//! - `SpoolHandle::shutdown` ends the dispatcher: every Batch_Key task finalizes and lands its
//!   open Batch, the journal task closes its Journal_File after the last Journal_Line, and
//!   the advisory lock of the Spool is released last (Requirements 4 criterion 5, 9
//!   criterion 16).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use mitm_ports::{Clock, FileSystem};
use mitm_record::ids::{IdGenerator, SpoolTimestamp};
use mitm_record::payload::{Payload, SpillId};
use mitm_record::record::{Record, batch_key, record_identifier};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinHandle, JoinSet};

use crate::batch::OpenBatch;
use crate::config::SpoolConfig;
use crate::error::{BatchFailure, StartupError};
use crate::journal::{JournalHandle, ManifestKey};
use crate::landing::{Attachments, FinalizeTimes, LandingEnv, fail_batch, finish_and_land};
use crate::layout::host_dir_name;
use crate::spill::{MoveTarget, SpillFile, move_payloads, spill_path};
use crate::startup;

/// A request from a `SpoolHandle` to the dispatcher.
#[derive(Debug)]
enum Command {
    /// Route a Record to the task of its Batch_Key.
    Append(Box<Record>),
    /// SIGHUP: close the current Journal_File and create the next one.
    Rotate,
    /// Reply once every Record sent before this command has been written to a Batch and the
    /// journal task has handled every message sent before it.
    #[cfg(any(test, feature = "test-support"))]
    Flush(oneshot::Sender<()>),
    /// Finalize everything, end the tasks, and reply when the lock is released.
    Shutdown(oneshot::Sender<()>),
}

/// A message from the dispatcher to one Batch_Key task.
#[derive(Debug)]
enum KeyMessage {
    Record(Box<Record>),
    #[cfg(any(test, feature = "test-support"))]
    Flush(oneshot::Sender<()>),
}

/// The sending side of the Spool_Writer. Clones share the writer.
pub struct SpoolHandle<F: FileSystem> {
    sender: mpsc::UnboundedSender<Command>,
    fs: Arc<F>,
    spool: Arc<PathBuf>,
    ids: Arc<IdGenerator>,
}

impl<F: FileSystem> Clone for SpoolHandle<F> {
    fn clone(&self) -> Self {
        SpoolHandle {
            sender: self.sender.clone(),
            fs: Arc::clone(&self.fs),
            spool: Arc::clone(&self.spool),
            ids: Arc::clone(&self.ids),
        }
    }
}

impl<F: FileSystem> std::fmt::Debug for SpoolHandle<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpoolHandle")
            .field("spool", &self.spool)
            .finish_non_exhaustive()
    }
}

impl<F: FileSystem> SpoolHandle<F> {
    /// Hands `record` to the writer. It never waits for I/O. A failure later in the pipeline
    /// is logged and nothing is returned to the caller; a writer that has stopped makes the
    /// Record be logged and dropped here.
    pub fn append(&self, record: Record) {
        if let Err(error) = self.sender.send(Command::Append(Box::new(record)))
            && let Command::Append(record) = error.0
        {
            tracing::error!(
                record_id = %record_identifier(&record),
                "the spool writer has stopped, record dropped"
            );
        }
    }

    /// Creates a Spill_File in the Tmp_Area (mode `0o600`) for one payload.
    ///
    /// # Errors
    ///
    /// Returns the error of `create_new`.
    pub async fn create_spill(&self) -> io::Result<SpillFile<F>> {
        SpillFile::create(Arc::clone(&self.fs), self.spool.as_path(), &self.ids).await
    }

    /// Asks for the SIGHUP rotation of the Journal_File (Requirement 9 criterion 9) and does
    /// not wait for it.
    pub fn rotate_journal(&self) {
        // A send error means the writer has stopped, and then there is nothing to rotate.
        let _ = self.sender.send(Command::Rotate);
    }

    /// Graceful_Shutdown (Requirements 4 criterion 5, 9 criterion 16): finalizes every open
    /// Batch and lands or fails it, appends every Journal_Line, closes the Journal_File, and
    /// releases the Spool lock, in that order. It returns when all of that is done.
    pub async fn shutdown(self) {
        let (reply, answer) = oneshot::channel();
        if self.sender.send(Command::Shutdown(reply)).is_ok() {
            // An Err means the dispatcher ended without replying, which is also done.
            let _ = answer.await;
        }
    }

    /// Waits until every command already sent has been processed: each Record is in the open
    /// Batch of its key (or its Batch has landed or failed) and the journal task has handled
    /// every message sent before this call.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn flush_for_test(&self) {
        let (reply, answer) = oneshot::channel();
        if self.sender.send(Command::Flush(reply)).is_ok() {
            let _ = answer.await;
        }
    }
}

/// The entry point of the Spool_Writer.
#[derive(Debug, Clone, Copy)]
pub struct SpoolWriter;

impl SpoolWriter {
    /// Runs the startup sequence and spawns the dispatcher and journal tasks.
    ///
    /// Returns `Ok(None)` without any Port call when `config` is `None` (Requirement 2
    /// criterion 17).
    ///
    /// # Errors
    ///
    /// Returns the `StartupError` of the first failing startup step. The binary logs it and
    /// exits before accepting a connection.
    pub async fn start<F, C>(
        fs: Arc<F>,
        clock: Arc<C>,
        config: Option<SpoolConfig>,
        ids: Arc<IdGenerator>,
        pid: u32,
    ) -> Result<Option<SpoolHandle<F>>, StartupError>
    where
        F: FileSystem + 'static,
        F::File: 'static,
        C: Clock + 'static,
    {
        let Some(config) = config else {
            return Ok(None);
        };
        let started = startup::start(
            Arc::clone(&fs),
            Arc::clone(&clock),
            Arc::clone(&ids),
            Some(&config),
            pid,
        )
        .await?;
        let Some(started) = started else {
            return Ok(None);
        };

        let spool = Arc::new(config.path.clone());
        let shared = Arc::new(Shared {
            fs: Arc::clone(&fs),
            clock,
            ids: Arc::clone(&ids),
            config,
            journal: started.journal,
            finalize: FinalizeTimes::new(),
            next_manifest: AtomicU64::new(0),
        });
        let (sender, commands) = mpsc::unbounded_channel();
        let dispatcher = Dispatcher {
            shared,
            keys: HashMap::new(),
            tasks: JoinSet::new(),
        };
        tokio::spawn(dispatcher.run(commands, started.journal_task, started.lock));
        Ok(Some(SpoolHandle {
            sender,
            fs,
            spool,
            ids,
        }))
    }
}

/// State shared by every task of one run.
struct Shared<F, C> {
    fs: Arc<F>,
    clock: Arc<C>,
    ids: Arc<IdGenerator>,
    config: SpoolConfig,
    journal: JournalHandle,
    finalize: FinalizeTimes,
    next_manifest: AtomicU64,
}

impl<F: FileSystem, C: Clock> Shared<F, C> {
    fn new_manifest(&self) -> ManifestKey {
        ManifestKey(self.next_manifest.fetch_add(1, Ordering::Relaxed))
    }

    fn landing_env(&self, manifest: ManifestKey) -> LandingEnv<'_, F, C> {
        LandingEnv {
            fs: self.fs.as_ref(),
            clock: self.clock.as_ref(),
            journal: &self.journal,
            finalize: &self.finalize,
            spool: self.config.path.as_path(),
            manifest,
        }
    }
}

fn log_join(result: Result<(), JoinError>) {
    if let Err(error) = result {
        tracing::error!(cause = %error, "a spool task ended abnormally");
    }
}

/// The task that routes Records to Batch_Key tasks.
struct Dispatcher<F: FileSystem, C> {
    shared: Arc<Shared<F, C>>,
    keys: HashMap<mitm_record::record::BatchKey, mpsc::UnboundedSender<KeyMessage>>,
    tasks: JoinSet<()>,
}

impl<F, C> Dispatcher<F, C>
where
    F: FileSystem + 'static,
    F::File: 'static,
    C: Clock + 'static,
{
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        journal_task: JoinHandle<()>,
        lock: F::Lock,
    ) {
        let mut done: Option<oneshot::Sender<()>> = None;
        // Ending without a Shutdown (every handle dropped) takes the same path below.
        while let Some(command) = commands.recv().await {
            while let Some(result) = self.tasks.try_join_next() {
                log_join(result);
            }
            match command {
                Command::Append(record) => self.route(*record),
                Command::Rotate => self.shared.journal.rotate_journal(),
                #[cfg(any(test, feature = "test-support"))]
                Command::Flush(reply) => {
                    self.flush().await;
                    let _ = reply.send(());
                }
                Command::Shutdown(reply) => {
                    done = Some(reply);
                    break;
                }
            }
        }

        // Closing the channels lets each Batch_Key task drain its queue, land its open Batch,
        // and end.
        self.keys.clear();
        while let Some(result) = self.tasks.join_next().await {
            log_join(result);
        }
        // Every Journal_Line has been appended: each task awaited its reply before ending.
        self.shared.journal.shutdown().await;
        log_join(journal_task.await);
        // The lock is released last.
        drop(lock);
        if let Some(reply) = done {
            let _ = reply.send(());
        }
    }

    fn route(&mut self, record: Record) {
        let mode = self.shared.config.session_batching;
        let key = batch_key(&record, mode);
        let ends = record.ends_batch_key(mode);
        let message = KeyMessage::Record(Box::new(record));
        let undelivered = match self.keys.get(&key) {
            Some(sender) => sender.send(message).err().map(|error| error.0),
            None => Some(message),
        };
        if let Some(message) = undelivered {
            let sender = self.spawn_key();
            if sender.send(message).is_err() {
                tracing::error!("a spool batch task ended at once, record dropped");
            }
            self.keys.insert(key.clone(), sender);
        }
        if ends {
            // Dropping the sender closes the channel once the queue is drained, which ends
            // the task after its closing Record's Batch has landed.
            self.keys.remove(&key);
        }
    }

    fn spawn_key(&mut self) -> mpsc::UnboundedSender<KeyMessage> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let task = KeyTask {
            shared: Arc::clone(&self.shared),
            open: None,
            manifest: None,
            last_open: None,
        };
        self.tasks.spawn(task.run(receiver));
        sender
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn flush(&mut self) {
        let mut answers = Vec::new();
        for sender in self.keys.values() {
            let (reply, answer) = oneshot::channel();
            if sender.send(KeyMessage::Flush(reply)).is_ok() {
                answers.push(answer);
            }
        }
        for answer in answers {
            let _ = answer.await;
        }
        // A manifest key that is never allocated: the journal task answers it after every
        // earlier message, which makes it a barrier.
        let _ = self
            .shared
            .journal
            .drop_manifest(ManifestKey(u64::MAX))
            .await;
    }
}

/// The open Batch of a key and the files that belong to it.
struct OpenState<F: FileSystem> {
    batch: OpenBatch<F>,
    attachments: Attachments,
}

/// One Batch_Key task.
struct KeyTask<F: FileSystem, C> {
    shared: Arc<Shared<F, C>>,
    open: Option<OpenState<F>>,
    /// The Landing_Manifest of the Batch that is open or about to open. It exists from the
    /// first payload move of that Batch until the Batch lands or fails.
    manifest: Option<ManifestKey>,
    /// The Batch_Open_Time of this key's previous Batch (Requirement 4 criterion 4 of the
    /// Batch_Open_Time definition: non-decreasing per Batch_Key).
    last_open: Option<SpoolTimestamp>,
}

impl<F, C> KeyTask<F, C>
where
    F: FileSystem + 'static,
    F::File: 'static,
    C: Clock + 'static,
{
    async fn run(mut self, mut receiver: mpsc::UnboundedReceiver<KeyMessage>) {
        let shared = Arc::clone(&self.shared);
        loop {
            // The age is checked before the next Record, so a Record never joins a Batch
            // whose Batch_Age_Limit has already elapsed.
            let remaining = self
                .open
                .as_ref()
                .map(|open| open.batch.remaining(shared.clock.monotonic()));
            if remaining.is_some_and(|left| left.is_zero()) {
                self.finalize().await;
                continue;
            }
            let message = match remaining {
                Some(left) => {
                    tokio::select! {
                        message = receiver.recv() => message,
                        () = shared.clock.sleep(left) => continue,
                    }
                }
                None => receiver.recv().await,
            };
            match message {
                Some(KeyMessage::Record(record)) => self.handle_record(*record).await,
                #[cfg(any(test, feature = "test-support"))]
                Some(KeyMessage::Flush(reply)) => {
                    let _ = reply.send(());
                }
                None => break,
            }
        }
        self.finish_up().await;
    }

    /// The channel closed: land the open Batch, or drop an unused Landing_Manifest.
    async fn finish_up(&mut self) {
        if self.open.is_some() {
            self.finalize().await;
        } else if let Some(manifest) = self.manifest.take()
            && let Err(error) = self.shared.journal.drop_manifest(manifest).await
        {
            tracing::warn!(cause = %error, "could not remove an unused landing manifest");
        }
    }

    fn manifest_key(&mut self) -> ManifestKey {
        let shared = &self.shared;
        *self.manifest.get_or_insert_with(|| shared.new_manifest())
    }

    async fn handle_record(&mut self, record: Record) {
        let shared = Arc::clone(&self.shared);
        let payloads = record.payloads();
        let spills: Vec<SpillId> = payloads
            .iter()
            .filter_map(|(_, payload)| match payload {
                Payload::Spilled { spill, .. } => Some(*spill),
                Payload::Utf8(_) | Payload::Base64(_) => None,
            })
            .collect();

        // Step 1 of "Batch_Key task: append": the payloads move before the Element is written.
        let mut moved: Vec<String> = Vec::new();
        if !spills.is_empty() {
            let host_dir = match host_dir_name(record.host()) {
                Ok(name) => name,
                Err(error) => {
                    tracing::error!(
                        record_id = %record_identifier(&record),
                        cause = %error,
                        "record dropped: no host directory name"
                    );
                    remove_spills(shared.fs.as_ref(), &shared.config.path, &spills).await;
                    return;
                }
            };
            let identifier = record_identifier(&record);
            let target = MoveTarget {
                spool: shared.config.path.as_path(),
                host_dir: &host_dir,
                record_identifier: &identifier,
                manifest: self.manifest_key(),
            };
            match move_payloads(shared.fs.as_ref(), &shared.journal, target, &payloads).await {
                Ok(files) => moved = files,
                Err(error) => {
                    tracing::error!(
                        record_id = %error.record_identifier,
                        operation = error.operation,
                        path = %error.path.display(),
                        cause = %error.source,
                        "payload move failed, record dropped"
                    );
                    return;
                }
            }
        }

        if self.open.is_none() {
            let opened = OpenBatch::open(
                shared.fs.as_ref(),
                shared.clock.as_ref(),
                shared.ids.as_ref(),
                &shared.config,
                self.last_open,
                &record,
            )
            .await;
            match opened {
                Ok(batch) => {
                    self.last_open = Some(batch.open_time());
                    self.open = Some(OpenState {
                        batch,
                        attachments: Attachments::default(),
                    });
                }
                Err(failure) => {
                    abandon_moved(shared.fs.as_ref(), &shared.config.path, &moved).await;
                    tracing::error!(
                        batch_id = %failure.batch_id,
                        elements = failure.elements,
                        cause = %failure.cause,
                        "batch could not be opened, record dropped"
                    );
                    return;
                }
            }
        }

        let Some(open) = self.open.as_mut() else {
            return;
        };
        open.attachments.payload_files.extend(moved);
        open.attachments.spills.extend(spills);
        match open.batch.append(&record).await {
            Ok(Some(trigger)) => {
                tracing::debug!(?trigger, "batch finalized by trigger");
                self.finalize().await;
            }
            Ok(None) => {}
            Err(cause) => self.fail_open(cause).await,
        }
    }

    /// Lands the open Batch. A failure has been logged by `fail_batch`, and the key's next
    /// Record opens a new Batch (Requirement 2 criterion 18).
    async fn finalize(&mut self) {
        let Some(open) = self.open.take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let manifest = self.take_manifest();
        let env = shared.landing_env(manifest);
        match finish_and_land(&env, open.batch, &open.attachments).await {
            Ok(landed) => {
                tracing::debug!(path = %landed.path, "batch landed");
            }
            Err(failure) => log_dropped(&failure),
        }
    }

    /// Fails the open Batch after a write error (design.md, "Failing a Batch").
    async fn fail_open(&mut self, cause: crate::error::BatchCause) {
        let Some(open) = self.open.take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let manifest = self.take_manifest();
        let env = shared.landing_env(manifest);
        let failure = open.batch.failure(cause);
        let tmp_path = open.batch.tmp_path().to_path_buf();
        // The file handle is closed before its file is deleted.
        drop(open.batch);
        fail_batch(
            &env,
            &failure,
            &tmp_path,
            &open.attachments.payload_files,
            &open.attachments,
        )
        .await;
    }

    fn take_manifest(&mut self) -> ManifestKey {
        match self.manifest.take() {
            Some(manifest) => manifest,
            None => self.shared.new_manifest(),
        }
    }
}

/// `fail_batch` has logged the failure with its cause. This only notes that the Records of the
/// Batch are gone, at a lower level.
fn log_dropped(failure: &BatchFailure) {
    tracing::debug!(
        batch_id = %failure.batch_id,
        elements = failure.elements,
        "batch dropped"
    );
}

/// Deletes the Spill_Files of a Record that cannot be written.
async fn remove_spills<F: FileSystem>(fs: &F, spool: &Path, spills: &[SpillId]) {
    for spill in spills {
        remove_ignoring_missing(fs, &spill_path(spool, *spill)).await;
    }
}

/// Deletes the Payload_Files that a Record moved before its Batch could not be opened.
async fn abandon_moved<F: FileSystem>(fs: &F, spool: &Path, moved: &[String]) {
    for relative in moved {
        remove_ignoring_missing(fs, &spool.join(relative)).await;
    }
}

async fn remove_ignoring_missing<F: FileSystem>(fs: &F, path: &Path) {
    match fs.remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                cause = %error,
                "could not delete a file of a dropped record"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    use mitm_ports::NormalizedHost;
    use mitm_record::ids::RunId;
    use mitm_record::record::SessionBatching;
    use mitm_record::session::{SessionClose, SessionEndReason};
    use mitm_record::ws::{WsClose, WsEndReason};
    use mitm_testkit::{FakeClock, MemFs, Op};

    use crate::element::{PayloadContext, to_node};
    use crate::yaml::write_document;

    const SPOOL: &str = "/spool";
    /// The start of a UTC minute.
    const MINUTE_START: u64 = 1_774_102_500;

    struct Rig {
        fs: MemFs,
        clock: FakeClock,
        ids: Arc<IdGenerator>,
        handle: SpoolHandle<MemFs>,
    }

    fn config() -> SpoolConfig {
        SpoolConfig {
            path: PathBuf::from(SPOOL),
            batching: true,
            batch_record_limit: 1_000,
            batch_age_limit_secs: 60,
            batch_byte_limit: 67_108_864,
            inline_payload_limit: 1_048_576,
            compression: false,
            session_batching: SessionBatching::PerHost,
            journal_rotation: true,
        }
    }

    async fn rig(config: SpoolConfig) -> Rig {
        let fs = MemFs::new();
        let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(MINUTE_START));
        let ids = Arc::new(IdGenerator::new(RunId::from_u128(5)));
        let handle = SpoolWriter::start(
            Arc::new(fs.clone()),
            Arc::new(clock.clone()),
            Some(config),
            Arc::clone(&ids),
            42,
        )
        .await
        .unwrap()
        .unwrap();
        Rig {
            fs,
            clock,
            ids,
            handle,
        }
    }

    fn host(name: &str) -> NormalizedHost {
        NormalizedHost::from_normalized(name.as_bytes().to_vec())
    }

    fn stamp() -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::from_secs(MINUTE_START)).unwrap()
    }

    fn session_close(rig: &Rig, host_name: &str, sequence: u64) -> Record {
        Record::SessionClose(SessionClose {
            capture_time: stamp(),
            session_id: rig.ids.next(),
            host: host(host_name),
            sequence,
            exchange_count: 0,
            end_reason: SessionEndReason::ClientClosed,
            error: None,
        })
    }

    fn ws_close(rig: &Rig) -> Record {
        Record::WsClose(WsClose {
            capture_time: stamp(),
            session_id: rig.ids.next(),
            host: host("example.com"),
            connection_id: rig.ids.next(),
            sequence: 0,
            message_count: 0,
            close_frames: None,
            end_reason: WsEndReason::ClientClosed,
            error: None,
        })
    }

    fn element_bytes(record: &Record) -> Vec<u8> {
        let host_dir = host_dir_name(record.host()).unwrap();
        let node = to_node(
            record,
            &PayloadContext {
                host_dir: &host_dir,
            },
        )
        .unwrap();
        let mut out = Vec::new();
        write_document(&node, &mut out);
        out
    }

    /// The files under `dir` whose name satisfies `keep`, in path order.
    fn files(fs: &MemFs, dir: &str, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
        fs.entries(Path::new(dir))
            .into_iter()
            .filter(|path| fs.contents(path).is_some())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(&keep)
            })
            .collect()
    }

    fn batch_files(fs: &MemFs) -> Vec<PathBuf> {
        files(fs, "/spool/ready", |name| name.ends_with(".yaml"))
    }

    fn open_batches(fs: &MemFs) -> Vec<PathBuf> {
        files(fs, "/spool/tmp", |name| name.starts_with("batch_"))
    }

    fn relative(path: &Path) -> String {
        path.strip_prefix(SPOOL)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    }

    /// Every Journal_Line of every Journal_File, in file order, and the line count per file.
    fn journal_lines(fs: &MemFs) -> Vec<Vec<String>> {
        files(fs, "/spool/journal", |_| true)
            .iter()
            .map(|path| {
                let text = String::from_utf8(fs.contents(path).unwrap()).unwrap();
                assert!(text.is_empty() || text.ends_with('\n'), "{text:?}");
                text.lines().map(str::to_owned).collect()
            })
            .collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn appended_records_become_elements_of_one_open_batch() {
        let rig = rig(config()).await;
        let first = session_close(&rig, "a.example", 0);
        let second = session_close(&rig, "a.example", 1);
        rig.handle.append(first.clone());
        rig.handle.append(second.clone());
        rig.handle.flush_for_test().await;

        let open = open_batches(&rig.fs);
        assert_eq!(open.len(), 1);
        let mut expected = element_bytes(&first);
        expected.extend(element_bytes(&second));
        assert_eq!(rig.fs.contents(&open[0]), Some(expected.clone()));
        assert!(batch_files(&rig.fs).is_empty());

        rig.handle.clone().shutdown().await;
        let landed = batch_files(&rig.fs);
        assert_eq!(landed.len(), 1);
        assert_eq!(rig.fs.contents(&landed[0]), Some(expected));
        assert!(open_batches(&rig.fs).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_record_limit_lands_the_batch_and_the_next_record_opens_another() {
        let mut limited = config();
        limited.batch_record_limit = 2;
        let rig = rig(limited).await;
        let records: Vec<_> = (0..3)
            .map(|n| session_close(&rig, "a.example", n))
            .collect();
        for record in &records {
            rig.handle.append(record.clone());
        }
        rig.handle.flush_for_test().await;

        let landed = batch_files(&rig.fs);
        assert_eq!(landed.len(), 1);
        let mut two = element_bytes(&records[0]);
        two.extend(element_bytes(&records[1]));
        assert_eq!(rig.fs.contents(&landed[0]), Some(two));
        let open = open_batches(&rig.fs);
        assert_eq!(open.len(), 1);
        assert_eq!(rig.fs.contents(&open[0]), Some(element_bytes(&records[2])));
        assert_eq!(journal_lines(&rig.fs), vec![vec![relative(&landed[0])]]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_age_limit_runs_on_the_monotonic_clock() {
        let rig = rig(config()).await;
        rig.handle.append(session_close(&rig, "a.example", 0));
        rig.handle.flush_for_test().await;

        // A wall-clock jump does not age the Batch.
        rig.clock
            .set_wall(UNIX_EPOCH + Duration::from_secs(MINUTE_START + 7_200));
        rig.handle.flush_for_test().await;
        assert!(batch_files(&rig.fs).is_empty());

        rig.clock.advance(Duration::from_secs(59));
        rig.handle.flush_for_test().await;
        assert!(batch_files(&rig.fs).is_empty());
        assert_eq!(open_batches(&rig.fs).len(), 1);

        rig.clock.advance(Duration::from_secs(1));
        rig.handle.flush_for_test().await;
        assert_eq!(batch_files(&rig.fs).len(), 1);
        assert!(open_batches(&rig.fs).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_record_that_ends_its_key_lands_without_waiting() {
        let rig = rig(config()).await;
        rig.handle.append(ws_close(&rig));
        rig.handle.flush_for_test().await;
        assert_eq!(batch_files(&rig.fs).len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_lands_every_open_batch_journals_it_and_releases_the_lock() {
        let rig = rig(config()).await;
        for (n, name) in ["a.example", "b.example", "c.example"].iter().enumerate() {
            rig.handle.append(session_close(&rig, name, n as u64));
        }
        rig.handle.flush_for_test().await;
        assert!(batch_files(&rig.fs).is_empty());
        assert!(
            rig.fs
                .try_lock_exclusive(Path::new("/spool/lock"), 0o600)
                .await
                .unwrap()
                .is_none()
        );

        rig.handle.clone().shutdown().await;

        let landed = batch_files(&rig.fs);
        assert_eq!(landed.len(), 3);
        let mut expected: Vec<String> = landed.iter().map(|path| relative(path)).collect();
        expected.sort();
        let lines = journal_lines(&rig.fs);
        assert_eq!(lines.len(), 1);
        let mut journaled = lines[0].clone();
        journaled.sort();
        assert_eq!(journaled, expected);
        assert!(files(&rig.fs, "/spool/tmp", |_| true).is_empty());
        assert!(
            rig.fs
                .try_lock_exclusive(Path::new("/spool/lock"), 0o600)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_batch_does_not_stop_other_keys_or_its_own_key() {
        let mut one_each = config();
        one_each.batch_record_limit = 1;
        let rig = rig(one_each).await;
        rig.fs.fail_on(Op::RenameNoReplace, 1);

        rig.handle.append(session_close(&rig, "a.example", 0));
        rig.handle.append(session_close(&rig, "b.example", 0));
        rig.handle.flush_for_test().await;
        assert_eq!(batch_files(&rig.fs).len(), 1);
        assert!(open_batches(&rig.fs).is_empty());

        rig.handle.append(session_close(&rig, "a.example", 1));
        rig.handle.append(session_close(&rig, "b.example", 1));
        rig.handle.flush_for_test().await;
        let landed = batch_files(&rig.fs);
        assert_eq!(landed.len(), 3);

        let mut expected: Vec<String> = landed.iter().map(|path| relative(path)).collect();
        expected.sort();
        let mut journaled: Vec<String> = journal_lines(&rig.fs).concat();
        journaled.sort();
        assert_eq!(journaled, expected);
        assert!(files(&rig.fs, "/spool/tmp", |name| name.starts_with("manifest_")).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rotate_journal_starts_a_new_file_that_later_lines_go_to() {
        let mut one_each = config();
        one_each.batch_record_limit = 1;
        let rig = rig(one_each).await;

        rig.handle.append(session_close(&rig, "a.example", 0));
        rig.handle.flush_for_test().await;
        assert_eq!(journal_lines(&rig.fs).len(), 1);

        rig.clock.advance(Duration::from_secs(1));
        rig.handle.rotate_journal();
        rig.handle.flush_for_test().await;
        let after_rotation = journal_lines(&rig.fs);
        assert_eq!(after_rotation.len(), 2);
        assert_eq!(after_rotation[0].len(), 1);
        assert!(after_rotation[1].is_empty());

        rig.handle.append(session_close(&rig, "a.example", 1));
        rig.handle.flush_for_test().await;
        let lines = journal_lines(&rig.fs);
        assert_eq!(lines[0].len(), 1);
        assert_eq!(lines[1].len(), 1);
        assert_ne!(lines[0][0], lines[1][0]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_spool_path_means_no_writer_and_no_port_call() {
        let fs = MemFs::new();
        let clock = FakeClock::default();
        let handle = SpoolWriter::start(
            Arc::new(fs.clone()),
            Arc::new(clock),
            None,
            Arc::new(IdGenerator::new(RunId::from_u128(1))),
            1,
        )
        .await
        .unwrap();
        assert!(handle.is_none());
        assert!(fs.calls().is_empty());
    }
}
