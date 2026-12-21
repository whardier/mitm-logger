//! landing: the landing steps of a Batch_File and the one failure path of a Batch.
//!
//! `land` moves a finished Batch_File from the Tmp_Area into its Time_Bucket in the Ready_Area
//! and records it in the journal, in this order (design.md, "Batch_Key task: finalize and
//! land"):
//!
//! 1. One clock reading selects the Time_Bucket (Requirement 3 criteria 1 to 3), and the
//!    destination goes to the Batch's Landing_Manifest before any call that could create it
//!    (Requirement 9 criterion 12).
//! 2. A fresh clock reading is taken directly before every `create_dir` and every
//!    `rename_no_replace` of this Batch. A reading more than 1 second after the end of the
//!    selected minute selects a new Time_Bucket, appends its destination to the manifest, and
//!    takes a new reading, so no other call of the Batch lies between a reading and its call
//!    (Requirement 3 criteria 2 and 4).
//! 3. The missing directories are created top down with mode `0o700`, `AlreadyExists` meaning
//!    present. The rename is tried at most 3 times, and only `NotFound` is retried
//!    (Requirement 2 criteria 3 and 5).
//! 4. The Time_Bucket, the directories this Batch created, and the parent of the highest of
//!    them are flushed (Requirement 10 criterion 6).
//! 5. The Journal_Line is appended, the Landing_Manifest is dropped, and the Batch's
//!    Spill_Files that are still in the Tmp_Area are deleted.
//!
//! Every failure goes through `fail_batch` (design.md, "Failing a Batch"). Nothing here
//! deletes a directory (Requirement 2 criterion 7), and nothing touches a file in the
//! Ready_Area after the landing except the deletions of a failed Batch.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use mitm_ports::{Clock, FileSystem};
use mitm_record::ids::SpoolTimestamp;
use mitm_record::payload::SpillId;

use crate::batch::{ClosedBatch, OpenBatch};
use crate::error::{BatchCause, BatchFailure};
use crate::journal::{JournalHandle, ManifestKey};
use crate::layout::{batch_file_name, host_dir_name, time_bucket_path};
use crate::spill::spill_path;

/// The mode of a directory the writer creates (Requirement 1 criterion 18).
const DIR_MODE: u32 = 0o700;

/// The most rename attempts for one Batch_File, counting those made in an earlier
/// Time_Bucket (Requirement 2 criterion 5).
pub const MAX_RENAME_ATTEMPTS: u32 = 3;

/// How long after the end of its minute a reading may still use a Time_Bucket (Requirement 3
/// criterion 4).
const RESELECT_GRACE: Duration = Duration::from_secs(1);

/// The latest Finalize_Time taken in this run, shared by every Batch_Key task so that
/// Finalize_Times never decrease (Requirement 3 criterion 3).
#[derive(Debug, Default)]
pub struct FinalizeTimes {
    latest: Mutex<Option<SpoolTimestamp>>,
}

impl FinalizeTimes {
    /// Creates the state of a new run, which has taken no reading yet.
    pub fn new() -> Self {
        FinalizeTimes::default()
    }

    /// Takes one clock reading and returns it raised to the latest one taken so far. The
    /// first reading of a run is returned unchanged.
    ///
    /// # Errors
    ///
    /// Returns `BatchCause::Io` when the reading is outside the range of a timestamp.
    pub fn take<C: Clock>(&self, clock: &C) -> Result<SpoolTimestamp, BatchCause> {
        let reading =
            SpoolTimestamp::from_system_time(clock.now()).map_err(|error| BatchCause::Io {
                operation: "clock reading",
                source: io::Error::other(error),
            })?;
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let adjusted = latest.map_or(reading, |previous| reading.max(previous));
        *latest = Some(adjusted);
        Ok(adjusted)
    }
}

/// What a landing works with.
pub struct LandingEnv<'a, F, C> {
    /// The filesystem Port.
    pub fs: &'a F,
    /// The clock Port.
    pub clock: &'a C,
    /// The journal task.
    pub journal: &'a JournalHandle,
    /// The run's Finalize_Times.
    pub finalize: &'a FinalizeTimes,
    /// The Spool path.
    pub spool: &'a Path,
    /// The Landing_Manifest of this Batch.
    pub manifest: ManifestKey,
}

/// The files that belong to a Batch besides its own Batch_File.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attachments {
    /// The Payload_Files already moved into the Ready_Area for the Batch's Records, relative
    /// to the Spool path with `/` separators, as `spill::move_payloads` returns them.
    pub payload_files: Vec<String>,
    /// The Spill_Files of the Batch's Records, deleted if still in the Tmp_Area.
    pub spills: Vec<SpillId>,
}

/// A Batch_File that has landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    /// The Batch_File path relative to the Spool path, as written to the journal.
    pub path: String,
    /// The Finalize_Time that selected its Time_Bucket.
    pub finalize_time: SpoolTimestamp,
}

/// Finishes `open` (the zstd frame, `sync_all`, closing the file) and lands it.
///
/// # Errors
///
/// Returns the failure after `fail_batch` has cleaned up and logged it.
pub async fn finish_and_land<F, C>(
    env: &LandingEnv<'_, F, C>,
    open: OpenBatch<F>,
    attachments: &Attachments,
) -> Result<Landed, BatchFailure>
where
    F: FileSystem,
    C: Clock,
{
    match open.finish().await {
        Ok(closed) => land(env, &closed, attachments).await,
        Err(finish) => {
            let failure = finish.batch.failure(finish.cause);
            // The Payload_Files of the Batch's Records were moved before the Batch was
            // finished, so they go with it (Requirement 8 criterion 7).
            fail_batch(
                env,
                &failure,
                &finish.batch.tmp_path,
                &attachments.payload_files,
                attachments,
            )
            .await;
            Err(failure)
        }
    }
}

/// Lands a closed Batch.
///
/// # Errors
///
/// On any failure it runs `fail_batch` and returns the failure, which has been logged. The
/// caller then clears its open Batch and does not retry the Records.
pub async fn land<F, C>(
    env: &LandingEnv<'_, F, C>,
    batch: &ClosedBatch,
    attachments: &Attachments,
) -> Result<Landed, BatchFailure>
where
    F: FileSystem,
    C: Clock,
{
    let host_dir = match host_dir_name(&batch.host) {
        Ok(name) => name,
        Err(error) => {
            // Requirement 1 criterion 9: no directory is created for such a host.
            let failure = batch.failure(BatchCause::Layout(error));
            fail_batch(
                env,
                &failure,
                &batch.tmp_path,
                &attachments.payload_files,
                attachments,
            )
            .await;
            return Err(failure);
        }
    };
    let mut lander = Lander {
        env,
        batch,
        host_dir,
        file_name: batch_file_name(&batch.id, batch.compressed),
        selection: None,
        renamed: None,
    };
    match lander.run(attachments).await {
        Ok(landed) => Ok(landed),
        Err(cause) => {
            let failure = batch.failure(cause);
            let mut ready_files = attachments.payload_files.clone();
            ready_files.extend(lander.renamed.take());
            fail_batch(env, &failure, &batch.tmp_path, &ready_files, attachments).await;
            Err(failure)
        }
    }
}

/// The one failure path of a Batch (design.md, "Failing a Batch").
///
/// It deletes the Tmp_Area file, the Ready_Area files in `ready_files`, the Spill_Files, and
/// the Landing_Manifest, in that order, treating a missing file as deleted, and logs
/// `batch_id`, `elements`, and `cause`. It never logs payload bytes or header values.
pub async fn fail_batch<F, C>(
    env: &LandingEnv<'_, F, C>,
    failure: &BatchFailure,
    tmp_path: &Path,
    ready_files: &[String],
    attachments: &Attachments,
) where
    F: FileSystem,
    C: Clock,
{
    remove_quietly(env.fs, tmp_path).await;
    for relative in ready_files {
        remove_quietly(env.fs, &env.spool.join(relative)).await;
    }
    for spill in &attachments.spills {
        remove_quietly(env.fs, &spill_path(env.spool, *spill)).await;
    }
    if let Err(error) = env.journal.drop_manifest(env.manifest).await {
        tracing::warn!(
            batch_id = %failure.batch_id,
            cause = %error,
            "could not remove the landing manifest of a failed batch"
        );
    }
    tracing::error!(
        batch_id = %failure.batch_id,
        elements = failure.elements,
        cause = %failure.cause,
        "batch failed"
    );
}

/// Removes `path`, treating `NotFound` as done and logging any other failure.
async fn remove_quietly<F: FileSystem>(fs: &F, path: &Path) {
    match fs.remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                cause = %error,
                "could not delete a file of a failed batch"
            );
        }
    }
}

/// The Time_Bucket that a Finalize_Time selects.
#[derive(Debug, Clone)]
struct Selection {
    time: SpoolTimestamp,
    /// The Time_Bucket relative to the Spool path.
    bucket: PathBuf,
    /// The Batch_File destination relative to the Spool path, with `/` separators.
    destination: String,
}

/// Joins the components of a relative path with `/`, whatever the platform separator is.
fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// The time since the epoch at which the UTC minute containing `time` ends.
fn minute_end(time: SpoolTimestamp) -> Duration {
    Duration::from_secs((time.unix_secs() / 60).saturating_add(1).saturating_mul(60))
}

fn io_cause(operation: &'static str, source: io::Error) -> BatchCause {
    BatchCause::Io { operation, source }
}

struct Lander<'a, F, C> {
    env: &'a LandingEnv<'a, F, C>,
    batch: &'a ClosedBatch,
    host_dir: String,
    file_name: String,
    selection: Option<Selection>,
    /// The destination of the Batch_File once its rename has succeeded.
    renamed: Option<String>,
}

impl<F: FileSystem, C: Clock> Lander<'_, F, C> {
    fn select(&self, time: SpoolTimestamp) -> Selection {
        let bucket = time_bucket_path(&self.host_dir, self.batch.kind, time);
        let destination = format!("{}/{}", slash_path(&bucket), self.file_name);
        Selection {
            time,
            bucket,
            destination,
        }
    }

    /// Selects the Time_Bucket of `time` and appends its destination to the manifest.
    async fn adopt(&mut self, time: SpoolTimestamp) -> Result<(), BatchCause> {
        let selection = self.select(time);
        self.env
            .journal
            .manifest_line(self.env.manifest, selection.destination.as_str())
            .await
            .map_err(|failure| io_cause("manifest_line", io::Error::other(failure)))?;
        self.selection = Some(selection);
        Ok(())
    }

    /// Takes the reading that directly precedes one `create_dir` or rename. Returns true when
    /// the reading selected a new Time_Bucket, in which case the destination has been added to
    /// the manifest and the caller starts its directory walk again with a new reading.
    async fn checked_reading(&mut self) -> Result<bool, BatchCause> {
        let mut changed = false;
        loop {
            let reading = self.env.finalize.take(self.env.clock)?;
            let late = match &self.selection {
                Some(selection) => {
                    reading.as_duration()
                        > minute_end(selection.time).saturating_add(RESELECT_GRACE)
                }
                None => true,
            };
            if !late {
                return Ok(changed);
            }
            self.adopt(reading).await?;
            changed = true;
        }
    }

    fn current(&self) -> Result<&Selection, BatchCause> {
        self.selection
            .as_ref()
            .ok_or_else(|| io_cause("select time bucket", io::Error::other("no selection")))
    }

    /// The directories of the current Time_Bucket, top down, below the Ready_Area root.
    fn directories(&self) -> Result<Vec<PathBuf>, BatchCause> {
        let mut dirs: Vec<PathBuf> = self
            .current()?
            .bucket
            .ancestors()
            .filter(|dir| dir.components().count() >= 2)
            .map(Path::to_path_buf)
            .collect();
        dirs.reverse();
        Ok(dirs)
    }

    async fn run(&mut self, attachments: &Attachments) -> Result<Landed, BatchCause> {
        let fs = self.env.fs;
        let spool = self.env.spool;

        // The Batch's first reading selects its Time_Bucket.
        let first = self.env.finalize.take(self.env.clock)?;
        self.adopt(first).await?;

        let mut created: Vec<PathBuf> = Vec::new();
        let mut attempts: u32 = 0;
        'attempt: loop {
            for dir in self.directories()? {
                if self.checked_reading().await? {
                    continue 'attempt;
                }
                match fs.create_dir(&spool.join(&dir), DIR_MODE).await {
                    Ok(()) => {
                        if !created.contains(&dir) {
                            created.push(dir);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(io_cause("create_dir", error)),
                }
            }
            if self.checked_reading().await? {
                continue 'attempt;
            }
            let destination = self.current()?.destination.clone();
            attempts = attempts.saturating_add(1);
            match fs
                .rename_no_replace(&self.batch.tmp_path, &spool.join(&destination))
                .await
            {
                Ok(()) => {
                    self.renamed = Some(destination);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(BatchCause::DestinationExists {
                        path: PathBuf::from(destination),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if attempts >= MAX_RENAME_ATTEMPTS {
                        return Err(BatchCause::RenameAttemptsExhausted { attempts });
                    }
                }
                Err(error) => return Err(io_cause("rename_no_replace", error)),
            }
        }

        let selection = self.current()?.clone();
        self.flush(&selection, &created).await?;

        self.env
            .journal
            .journal_line(self.env.manifest, selection.destination.as_str())
            .await
            .map_err(|failure| io_cause("journal_line", io::Error::other(failure)))?;
        if let Err(error) = self.env.journal.drop_manifest(self.env.manifest).await {
            // The Batch_File is complete and journaled, so a manifest that stays is only
            // collected again by the next startup.
            tracing::warn!(
                batch_id = %self.batch.id,
                cause = %error,
                "could not remove the landing manifest"
            );
        }
        for spill in &attachments.spills {
            remove_quietly(fs, &spill_path(spool, *spill)).await;
        }
        Ok(Landed {
            path: selection.destination,
            finalize_time: selection.time,
        })
    }

    /// Flushes the Time_Bucket, each directory this Batch created, deepest first, and the
    /// parent of the highest one (Requirement 10 criterion 6).
    async fn flush(&self, selection: &Selection, created: &[PathBuf]) -> Result<(), BatchCause> {
        let mut dirs: Vec<PathBuf> = vec![selection.bucket.clone()];
        for dir in created.iter().rev() {
            if !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        if let Some(highest) = created.iter().min_by_key(|dir| dir.components().count())
            && let Some(parent) = highest.parent()
            && !dirs.iter().any(|dir| dir == parent)
        {
            dirs.push(parent.to_path_buf());
        }
        for dir in dirs {
            match self.env.fs.sync_dir(&self.env.spool.join(&dir)).await {
                Ok(()) => {}
                // A directory that only an earlier attempt created and that a Consumer has
                // since removed was empty, because the file landed elsewhere, so it has
                // nothing to flush. The chain of the file that landed is never skipped.
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && !selection.bucket.ancestors().any(|chain| chain == dir) => {}
                Err(error) => return Err(io_cause("sync_dir", error)),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::UNIX_EPOCH;

    use mitm_ports::{DirEntry, FileMeta, NormalizedHost};
    use mitm_record::ids::{IdGenerator, RunId};
    use mitm_record::record::{Record, RecordKind, SessionBatching};
    use mitm_record::session::{SessionClose, SessionEndReason};
    use mitm_testkit::{FakeClock, MemFs, Op};

    use crate::config::SpoolConfig;
    use crate::journal::{JournalConfig, JournalParams};
    use crate::layout::bucket_components;
    use crate::spill::SpillFile;

    const SPOOL: &str = "/spool";
    /// The start of a UTC minute, 2026-03-21T14:15:00Z or near it.
    const MINUTE_START: u64 = 1_774_102_500;
    const HOST: &str = "example.com";

    fn spool() -> &'static Path {
        Path::new(SPOOL)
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

    fn wall(secs_into_minute: u64) -> std::time::SystemTime {
        UNIX_EPOCH + Duration::from_secs(MINUTE_START + secs_into_minute)
    }

    fn stamp(secs: u64) -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::from_secs(secs)).unwrap()
    }

    fn bucket_dir(secs: u64) -> PathBuf {
        let [day, hour, minute] = bucket_components(stamp(secs));
        spool()
            .join("ready")
            .join(HOST)
            .join("session")
            .join(day)
            .join(hour)
            .join(minute)
    }

    struct Fixture {
        fs: MemFs,
        clock: FakeClock,
        ids: Arc<IdGenerator>,
        journal: JournalHandle,
        finalize: FinalizeTimes,
    }

    impl Fixture {
        async fn new() -> Self {
            Self::with_fs(MemFs::new()).await
        }

        async fn with_fs(fs: MemFs) -> Self {
            for dir in ["tmp", "ready", "journal"] {
                fs.create_dir_all(&spool().join(dir), 0o700).await.unwrap();
            }
            let clock = FakeClock::new(wall(30));
            let ids = Arc::new(IdGenerator::new(RunId::from_u128(0xabc)));
            let params = JournalParams {
                spool: spool().to_path_buf(),
                pid: 7,
                config: JournalConfig::new(true),
            };
            let (journal, _task) = crate::journal::start(
                Arc::new(fs.clone()),
                Arc::new(clock.clone()),
                ids.clone(),
                params,
            )
            .await
            .unwrap();
            Fixture {
                fs,
                clock,
                ids,
                journal,
                finalize: FinalizeTimes::new(),
            }
        }

        fn env(&self) -> LandingEnv<'_, MemFs, FakeClock> {
            self.with(&self.fs)
        }

        fn with<'a, G>(&'a self, fs: &'a G) -> LandingEnv<'a, G, FakeClock> {
            LandingEnv {
                fs,
                clock: &self.clock,
                journal: &self.journal,
                finalize: &self.finalize,
                spool: spool(),
                manifest: ManifestKey(1),
            }
        }

        fn record(&self) -> Record {
            Record::SessionClose(SessionClose {
                capture_time: stamp(MINUTE_START),
                session_id: self.ids.next(),
                host: NormalizedHost::from_normalized(HOST.as_bytes().to_vec()),
                sequence: 0,
                exchange_count: 0,
                end_reason: SessionEndReason::ClientClosed,
                error: None,
            })
        }

        async fn open_batch<G: FileSystem>(&self, fs: &G) -> OpenBatch<G> {
            let record = self.record();
            let mut open = OpenBatch::open(fs, &self.clock, &self.ids, &config(), None, &record)
                .await
                .unwrap();
            open.append(&record).await.unwrap();
            open
        }

        async fn make_spill(&self) -> SpillId {
            let mut file = SpillFile::create(Arc::new(self.fs.clone()), spool(), &self.ids)
                .await
                .unwrap();
            file.write_all(b"s").await.unwrap();
            let payload = file.finish().await.unwrap();
            match payload {
                mitm_record::payload::Payload::Spilled { spill, .. } => Some(spill),
                _ => None,
            }
            .unwrap()
        }

        fn journal_text(&self) -> String {
            let mut text = String::new();
            for path in self.fs.entries(&spool().join("journal")) {
                text.push_str(&String::from_utf8(self.fs.contents(&path).unwrap()).unwrap());
            }
            text
        }

        fn tmp_names(&self) -> Vec<String> {
            self.fs
                .entries(&spool().join("tmp"))
                .iter()
                .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
                .collect()
        }

        fn calls_of(&self, op: Op) -> Vec<PathBuf> {
            self.fs
                .calls()
                .into_iter()
                .filter(|call| call.op == op)
                .map(|call| call.path)
                .collect()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn lands_in_the_time_bucket_and_flushes_and_journals_in_order() {
        let fx = Fixture::new().await;
        let open = fx.open_batch(&fx.fs).await;
        let id = open.id().to_owned();
        let tmp = open.tmp_path().to_path_buf();
        let spill_id = fx.make_spill().await;
        let attachments = Attachments {
            payload_files: Vec::new(),
            spills: vec![spill_id],
        };

        let landed = finish_and_land(&fx.env(), open, &attachments)
            .await
            .unwrap();

        let bucket = bucket_dir(MINUTE_START + 30);
        let file = bucket.join(format!("{id}.yaml"));
        assert!(fx.fs.exists(&file));
        assert!(!fx.fs.exists(&tmp));
        assert_eq!(
            landed.path,
            file.strip_prefix(spool()).unwrap().to_str().unwrap()
        );
        assert_eq!(landed.finalize_time, stamp(MINUTE_START + 30));
        assert_eq!(fx.journal_text(), format!("{}\n", landed.path));
        // Only the Journal_File remains in the Spool besides the Ready_Area: no manifest,
        // no Spill_File, no Staging_File.
        assert!(fx.tmp_names().is_empty(), "{:?}", fx.tmp_names());

        // Every directory the Batch created has mode 0700.
        let host = spool().join("ready").join(HOST);
        for dir in [&host, &bucket] {
            assert_eq!(fx.fs.mode(dir), Some(0o700));
        }

        let calls = fx.fs.calls();
        let rename = calls
            .iter()
            .position(|call| call.op == Op::RenameNoReplace)
            .unwrap();
        // A manifest line was written before the rename, and the file was synced before it.
        let manifest_write = calls[..rename].iter().any(|call| {
            call.op == Op::Write
                && call
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("manifest_"))
        });
        assert!(manifest_write);
        assert!(calls[..rename].iter().any(|call| call.op == Op::SyncAll));
        // The directories are created top down.
        let created: Vec<PathBuf> = calls[..rename]
            .iter()
            .filter(|call| call.op == Op::CreateDir)
            .map(|call| call.path.clone())
            .collect();
        assert_eq!(created.len(), 5);
        assert_eq!(created.first(), Some(&host));
        assert_eq!(created.last(), Some(&bucket));
        // The flushes follow the rename: the bucket, the created directories deepest first,
        // then the parent of the highest.
        let synced: Vec<PathBuf> = calls[rename..]
            .iter()
            .filter(|call| call.op == Op::SyncDir)
            .map(|call| call.path.clone())
            .collect();
        let mut expected = vec![bucket.clone()];
        expected.extend(created.iter().rev().skip(1).cloned());
        expected.push(spool().join("ready"));
        assert_eq!(synced, expected);
        // The Journal_Line is written after the last flush.
        let last_sync = calls
            .iter()
            .rposition(|call| call.op == Op::SyncDir)
            .unwrap();
        let journal_write = calls
            .iter()
            .rposition(|call| {
                call.op == Op::Write && call.path.starts_with(spool().join("journal"))
            })
            .unwrap();
        assert!(journal_write > last_sync);
        // The manifest was removed after the Journal_Line.
        let manifest_removal = calls
            .iter()
            .rposition(|call| call.op == Op::RemoveFile)
            .unwrap();
        assert!(manifest_removal > journal_write);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_bucket_follows_the_landing_time_and_not_the_open_time() {
        let fx = Fixture::new().await;
        let open = fx.open_batch(&fx.fs).await;
        fx.clock.advance(Duration::from_secs(150));
        let landed = finish_and_land(&fx.env(), open, &Attachments::default())
            .await
            .unwrap();
        assert!(
            landed.path.contains(&slash_path(
                bucket_dir(MINUTE_START + 180)
                    .strip_prefix(spool())
                    .unwrap()
            )),
            "{}",
            landed.path
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_reading_one_second_late_keeps_the_bucket_and_a_later_one_reselects() {
        for (advance_ms, minute_offset) in [(1_500_u64, 0_u64), (2_500, 60)] {
            let fx = Fixture::new().await;
            fx.clock.set_wall(wall(59));
            let open = fx.open_batch(&fx.fs).await;
            let id = open.id().to_owned();

            // Move the clock after the first create_dir call, as a slow call would.
            let clock = fx.clock.clone();
            let fired = Arc::new(AtomicU32::new(0));
            let counter = fired.clone();
            let manifests = Arc::new(Mutex::new(Vec::<String>::new()));
            let seen = manifests.clone();
            let fs_for_hook = fx.fs.clone();
            fx.fs.on_call(move |call| {
                if call.op == Op::CreateDir && counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    clock.advance(Duration::from_millis(advance_ms));
                }
                if call.op == Op::RenameNoReplace {
                    for path in fs_for_hook.entries(Path::new("/spool/tmp")) {
                        let named = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("manifest_"));
                        if named && let Some(bytes) = fs_for_hook.contents(&path) {
                            seen.lock().unwrap().push(String::from_utf8(bytes).unwrap());
                        }
                    }
                }
            });

            let landed = finish_and_land(&fx.env(), open, &Attachments::default())
                .await
                .unwrap();
            let expected = bucket_dir(MINUTE_START + minute_offset).join(format!("{id}.yaml"));
            assert_eq!(
                landed.path,
                expected.strip_prefix(spool()).unwrap().to_str().unwrap(),
                "advance {advance_ms} ms"
            );
            assert!(fx.fs.exists(&expected));
            // One rename, and the reselection is not counted as an attempt.
            assert_eq!(fx.calls_of(Op::RenameNoReplace).len(), 1);
            // The manifest named the new destination before the rename was issued.
            let manifest = manifests.lock().unwrap().last().cloned().unwrap();
            let lines: Vec<&str> = manifest.lines().collect();
            assert_eq!(lines.len(), if minute_offset == 0 { 1 } else { 2 });
            assert_eq!(lines.last().copied(), Some(landed.path.as_str()));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn finalize_times_never_decrease_within_a_run() {
        let fx = Fixture::new().await;
        let first = fx.open_batch(&fx.fs).await;
        fx.clock.advance(Duration::from_secs(300));
        let landed_first = finish_and_land(&fx.env(), first, &Attachments::default())
            .await
            .unwrap();
        assert_eq!(landed_first.finalize_time, stamp(MINUTE_START + 330));

        // The wall clock goes back five minutes.
        fx.clock.set_wall(wall(30));
        let second = fx.open_batch(&fx.fs).await;
        let manifest = ManifestKey(2);
        let env = LandingEnv {
            manifest,
            ..fx.env()
        };
        let landed_second = finish_and_land(&env, second, &Attachments::default())
            .await
            .unwrap();
        assert_eq!(landed_second.finalize_time, stamp(MINUTE_START + 330));
    }

    #[test]
    fn the_first_reading_of_a_run_is_unchanged() {
        let times = FinalizeTimes::new();
        let clock = FakeClock::new(wall(5));
        assert_eq!(times.take(&clock).unwrap(), stamp(MINUTE_START + 5));
        clock.set_wall(wall(1));
        assert_eq!(times.take(&clock).unwrap(), stamp(MINUTE_START + 5));
        clock.set_wall(wall(9));
        assert_eq!(times.take(&clock).unwrap(), stamp(MINUTE_START + 9));
    }

    /// A `MemFs` whose first renames fail with `NotFound`, as when a Consumer removed a
    /// directory of the destination path.
    #[derive(Clone)]
    struct MissingDirFs {
        inner: MemFs,
        failures: Arc<AtomicU32>,
    }

    impl FileSystem for MissingDirFs {
        type File = <MemFs as FileSystem>::File;
        type Lock = <MemFs as FileSystem>::Lock;

        async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
            self.inner.create_dir_all(path, mode).await
        }

        async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
            self.inner.create_new(path, mode).await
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
            let remaining = self.failures.load(Ordering::SeqCst);
            if remaining > 0 {
                self.failures.store(remaining - 1, Ordering::SeqCst);
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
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

    #[tokio::test(flavor = "current_thread")]
    async fn a_missing_directory_is_recreated_and_the_third_rename_succeeds() {
        let fx = Fixture::new().await;
        let flaky = MissingDirFs {
            inner: fx.fs.clone(),
            failures: Arc::new(AtomicU32::new(2)),
        };
        let open = fx.open_batch(&flaky).await;
        let landed = finish_and_land(&fx.with(&flaky), open, &Attachments::default())
            .await
            .unwrap();
        assert!(fx.fs.exists(&spool().join(&landed.path)));
        // Two failed renames and the successful one; the directories were walked each time.
        assert_eq!(fx.calls_of(Op::RenameNoReplace).len(), 1);
        assert_eq!(fx.calls_of(Op::CreateDir).len(), 15);
        assert_eq!(fx.journal_text(), format!("{}\n", landed.path));
    }

    /// A `MemFs` whose first rename fails with `NotFound` after moving the clock to a later
    /// minute, and whose `sync_dir` then reports the earlier bucket as removed, as when a
    /// Consumer removed that empty directory.
    #[derive(Clone)]
    struct RemovedEarlierBucketFs {
        inner: MemFs,
        clock: FakeClock,
        gone: Arc<Mutex<Option<PathBuf>>>,
        /// When set, every `sync_dir` of this path fails with `NotFound`.
        always_gone: Option<PathBuf>,
    }

    impl FileSystem for RemovedEarlierBucketFs {
        type File = <MemFs as FileSystem>::File;
        type Lock = <MemFs as FileSystem>::Lock;

        async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
            self.inner.create_dir_all(path, mode).await
        }

        async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
            self.inner.create_new(path, mode).await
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
            let earlier = self.gone.lock().unwrap().clone();
            if earlier.as_deref() == Some(path) || self.always_gone.as_deref() == Some(path) {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            self.inner.sync_dir(path).await
        }

        async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
            self.inner.create_dir(path, mode).await
        }

        async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            let first = self.gone.lock().unwrap().is_none();
            if first {
                *self.gone.lock().unwrap() = to.parent().map(Path::to_path_buf);
                self.clock.advance(Duration::from_secs(150));
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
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

    #[tokio::test(flavor = "current_thread")]
    async fn a_removed_earlier_attempt_directory_is_skipped_by_the_flush() {
        let fx = Fixture::new().await;
        let flaky = RemovedEarlierBucketFs {
            inner: fx.fs.clone(),
            clock: fx.clock.clone(),
            gone: Arc::default(),
            always_gone: None,
        };
        let open = fx.open_batch(&flaky).await;
        let landed = finish_and_land(&fx.with(&flaky), open, &Attachments::default())
            .await
            .unwrap();
        let later = bucket_dir(MINUTE_START + 180);
        assert!(
            landed
                .path
                .contains(&slash_path(later.strip_prefix(spool()).unwrap()))
        );
        assert!(fx.fs.exists(&spool().join(&landed.path)));
        assert_eq!(fx.journal_text(), format!("{}\n", landed.path));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_removed_directory_on_the_landed_chain_still_fails_the_batch() {
        let fx = Fixture::new().await;
        let flaky = RemovedEarlierBucketFs {
            inner: fx.fs.clone(),
            clock: fx.clock.clone(),
            gone: Arc::default(),
            always_gone: Some(bucket_dir(MINUTE_START + 180)),
        };
        let open = fx.open_batch(&flaky).await;
        let failure = finish_and_land(&fx.with(&flaky), open, &Attachments::default())
            .await
            .unwrap_err();
        assert!(matches!(
            failure.cause,
            BatchCause::Io {
                operation: "sync_dir",
                ..
            }
        ));
        assert_eq!(fx.journal_text(), "");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn three_failed_renames_fail_the_batch_and_clean_up() {
        let fx = Fixture::new().await;
        let flaky = MissingDirFs {
            inner: fx.fs.clone(),
            failures: Arc::new(AtomicU32::new(3)),
        };
        let open = fx.open_batch(&flaky).await;
        let tmp = open.tmp_path().to_path_buf();
        let failure = finish_and_land(&fx.with(&flaky), open, &Attachments::default())
            .await
            .unwrap_err();
        assert!(matches!(
            failure.cause,
            BatchCause::RenameAttemptsExhausted { attempts: 3 }
        ));
        assert_eq!(failure.elements, 1);
        assert!(!fx.fs.exists(&tmp));
        assert!(fx.tmp_names().is_empty());
        assert_eq!(fx.journal_text(), "");
        // Requirement 2 criterion 7: no directory is deleted, and nothing was renamed.
        assert!(fx.fs.exists(&bucket_dir(MINUTE_START + 30)));
        assert!(fx.calls_of(Op::RenameNoReplace).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_existing_destination_fails_the_batch_and_is_left_unchanged() {
        let fx = Fixture::new().await;
        let open = fx.open_batch(&fx.fs).await;
        let destination = bucket_dir(MINUTE_START + 30).join(format!("{}.yaml", open.id()));
        fx.fs
            .create_dir_all(destination.parent().unwrap(), 0o700)
            .await
            .unwrap();
        let mut existing = fx.fs.create_new(&destination, 0o600).await.unwrap();
        mitm_ports::WritableFile::write_all(&mut existing, b"mine")
            .await
            .unwrap();

        let failure = finish_and_land(&fx.env(), open, &Attachments::default())
            .await
            .unwrap_err();
        assert!(matches!(
            failure.cause,
            BatchCause::DestinationExists { .. }
        ));
        assert_eq!(fx.fs.contents(&destination), Some(b"mine".to_vec()));
        assert!(fx.tmp_names().is_empty());
        assert_eq!(fx.journal_text(), "");
        assert_eq!(fx.calls_of(Op::RenameNoReplace).len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_host_directory_name_over_255_bytes_creates_no_directory() {
        let fx = Fixture::new().await;
        let tmp = spool().join("tmp").join("batch_x.tmp");
        fx.fs.create_new(&tmp, 0o600).await.unwrap();
        let batch = ClosedBatch {
            id: "b".to_owned(),
            key: mitm_record::record::BatchKey::SessionHost(NormalizedHost::from_normalized(
                vec![b'a'; 300],
            )),
            kind: RecordKind::SessionClose,
            host: NormalizedHost::from_normalized(vec![b'a'; 300]),
            open_time: stamp(MINUTE_START),
            tmp_path: tmp.clone(),
            elements: 4,
            bytes: 10,
            compressed: false,
        };
        let failure = land(&fx.env(), &batch, &Attachments::default())
            .await
            .unwrap_err();
        assert!(matches!(failure.cause, BatchCause::Layout(_)));
        assert_eq!(failure.elements, 4);
        assert!(fx.calls_of(Op::CreateDir).is_empty());
        assert!(fx.calls_of(Op::RenameNoReplace).is_empty());
        assert!(!fx.fs.exists(&tmp));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_flush_removes_the_batch_file_its_payloads_and_its_spills() {
        let fx = Fixture::new().await;
        // A Payload_File that an earlier step of this Batch moved.
        let payload = "ready/example.com/payload/p_req.bin";
        fx.fs
            .create_dir_all(&spool().join("ready/example.com/payload"), 0o700)
            .await
            .unwrap();
        fx.fs
            .create_new(&spool().join(payload), 0o600)
            .await
            .unwrap();
        let spill = fx.make_spill().await;
        let open = fx.open_batch(&fx.fs).await;
        let id = open.id().to_owned();
        let attachments = Attachments {
            payload_files: vec![payload.to_owned()],
            spills: vec![spill],
        };
        fx.fs.fail_on(Op::SyncDir, 1);

        let failure = finish_and_land(&fx.env(), open, &attachments)
            .await
            .unwrap_err();
        assert!(matches!(
            failure.cause,
            BatchCause::Io {
                operation: "sync_dir",
                ..
            }
        ));
        assert_eq!(failure.batch_id, id);
        // The renamed Batch_File, the Payload_File, the Spill_File, and the manifest are gone.
        assert!(
            !fx.fs
                .exists(&bucket_dir(MINUTE_START + 30).join(format!("{id}.yaml")))
        );
        assert!(!fx.fs.exists(&spool().join(payload)));
        assert!(fx.tmp_names().is_empty(), "{:?}", fx.tmp_names());
        // No Journal_Line for a failed Batch.
        assert_eq!(fx.journal_text(), "");
        // The directories stay.
        assert!(fx.fs.exists(&bucket_dir(MINUTE_START + 30)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_sync_all_fails_the_batch_before_any_rename() {
        let fx = Fixture::new().await;
        let open = fx.open_batch(&fx.fs).await;
        let tmp = open.tmp_path().to_path_buf();
        fx.fs.fail_on(Op::SyncAll, 1);
        let failure = finish_and_land(&fx.env(), open, &Attachments::default())
            .await
            .unwrap_err();
        assert!(matches!(
            failure.cause,
            BatchCause::Io {
                operation: "sync_all",
                ..
            }
        ));
        assert!(!fx.fs.exists(&tmp));
        assert!(fx.calls_of(Op::RenameNoReplace).is_empty());
        assert!(fx.calls_of(Op::CreateDir).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_journal_line_that_cannot_be_appended_removes_the_landed_files() {
        let fx = Fixture::new().await;
        let open = fx.open_batch(&fx.fs).await;
        let id = open.id().to_owned();
        // Writes so far: the Element (1). The manifest line is 2, the Journal_Line is 3, and
        // its retry on a replacement Journal_File is 4.
        fx.fs.fail_on(Op::Write, 3);
        fx.fs.fail_on(Op::Write, 4);
        let failure = finish_and_land(&fx.env(), open, &Attachments::default())
            .await
            .unwrap_err();
        assert!(matches!(
            failure.cause,
            BatchCause::Io {
                operation: "journal_line",
                ..
            }
        ));
        assert!(
            !fx.fs
                .exists(&bucket_dir(MINUTE_START + 30).join(format!("{id}.yaml")))
        );
        assert!(fx.tmp_names().is_empty(), "{:?}", fx.tmp_names());
        assert_eq!(fx.journal_text(), "");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_existing_directory_keeps_its_mode_and_is_not_flushed_as_created() {
        let fx = Fixture::new().await;
        let host = spool().join("ready").join(HOST);
        fx.fs.create_dir_all(&host, 0o755).await.unwrap();
        let open = fx.open_batch(&fx.fs).await;
        finish_and_land(&fx.env(), open, &Attachments::default())
            .await
            .unwrap();
        assert_eq!(fx.fs.mode(&host), Some(0o755));
        // `ready/example.com` existed, so the parent of the highest created directory is
        // `ready/example.com`, which is flushed once and last.
        let synced = fx.calls_of(Op::SyncDir);
        assert_eq!(synced.last(), Some(&host));
        assert_eq!(synced.iter().filter(|path| **path == host).count(), 1);
    }
}
