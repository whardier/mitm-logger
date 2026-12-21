//! batch: the open Batch of one Batch_Key (Requirement 4).
//!
//! An `OpenBatch` owns one Staging_File in the Tmp_Area, created with `create_new` and mode
//! `0o600` when the Batch opens. `append` renders a Record as one Element, compresses it when
//! the run compresses, and writes it to that file at once, so no Element of an open Batch
//! stays in memory (Requirement 4 criterion 14). It keeps the Element count and the
//! uncompressed byte count, and reports the first finalize trigger that holds, in the order of
//! Requirement 4 criterion 6: batching disabled, the Batch_Record_Limit, the Batch_Byte_Limit,
//! and a Record that ends its Batch_Key. The age trigger is a monotonic deadline that the
//! Batch_Key task waits for with `Clock::sleep` (Requirement 4 criterion 3).
//!
//! `finish` consumes the Batch, so no Element is appended after finalization. It ends the zstd
//! frame, writes the rest, calls `sync_all`, and drops the file handle, which is step 1 of the
//! landing sequence. The Time_Bucket selection and the rename belong to the landing module.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use mitm_ports::{Clock, FileSystem, NormalizedHost, WritableFile};
use mitm_record::ids::{IdGenerator, SpoolTimestamp};
use mitm_record::record::{BatchKey, Record, RecordKind, SessionBatching, batch_key};

use crate::compress::FrameWriter;
use crate::config::SpoolConfig;
use crate::element::{PayloadContext, to_node};
use crate::error::{BatchCause, BatchFailure};
use crate::layout::{StagingKind, TMP_DIR, batch_identifier, host_dir_name, staging_name};
use crate::yaml::write_document;

/// The mode of a Batch's Staging_File: owner read and write only (Requirement 1 criterion 19).
pub const BATCH_FILE_MODE: u32 = 0o600;

/// The Batch_Identifier shown in a failure that happens before the Batch has one.
const UNOPENED_BATCH_ID: &str = "unopened";

/// The settings of one Batch that the finalize triggers read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchLimits {
    /// Whether batching is enabled (Requirement 4 criterion 8).
    pub batching: bool,
    /// The Batch_Record_Limit.
    pub record_limit: u64,
    /// The Batch_Byte_Limit, counted on the uncompressed serialized bytes.
    pub byte_limit: u64,
    /// The Batch_Age_Limit.
    pub age_limit: Duration,
    /// How Session_Records are grouped, which decides whether a Session close ends a Batch.
    pub session_batching: SessionBatching,
}

impl BatchLimits {
    /// Takes the limits from the validated settings.
    pub fn from_config(config: &SpoolConfig) -> Self {
        BatchLimits {
            batching: config.batching,
            record_limit: u64::from(config.batch_record_limit),
            byte_limit: config.batch_byte_limit,
            age_limit: Duration::from_secs(u64::from(config.batch_age_limit_secs)),
            session_batching: config.session_batching,
        }
    }
}

/// The reason an appended Element finalizes its Batch, in the order of Requirement 4
/// criterion 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Batching is disabled, so each Batch holds one Element (Requirement 4 criterion 8).
    BatchingDisabled,
    /// The Element count reached the Batch_Record_Limit (Requirement 4 criterion 2).
    RecordLimit,
    /// The serialized size reached the Batch_Byte_Limit (Requirement 4 criterion 13).
    ByteLimit,
    /// The Record ended its Batch_Key (Requirement 4 criterion 4).
    BatchKeyEnd,
}

/// The open Batch of one Batch_Key.
pub struct OpenBatch<F: FileSystem> {
    id: String,
    key: BatchKey,
    kind: RecordKind,
    host: NormalizedHost,
    open_time: SpoolTimestamp,
    opened_at: Duration,
    tmp_path: PathBuf,
    file: F::File,
    frame: Option<FrameWriter>,
    limits: BatchLimits,
    elements: u64,
    bytes: u64,
    scratch: Vec<u8>,
}

impl<F: FileSystem> fmt::Debug for OpenBatch<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBatch")
            .field("id", &self.id)
            .field("tmp_path", &self.tmp_path)
            .field("elements", &self.elements)
            .field("bytes", &self.bytes)
            .field("compressed", &self.frame.is_some())
            .finish_non_exhaustive()
    }
}

/// A Batch whose file handle is dropped: what the landing steps work from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedBatch {
    /// The Batch_Identifier.
    pub id: String,
    /// The Batch_Key.
    pub key: BatchKey,
    /// The kind of the first Record, which selects the Kind_Directory.
    pub kind: RecordKind,
    /// The Normalized_Host of the Batch's Records.
    pub host: NormalizedHost,
    /// The Batch_Open_Time.
    pub open_time: SpoolTimestamp,
    /// The Staging_File, joined to the Spool path.
    pub tmp_path: PathBuf,
    /// The number of Elements written.
    pub elements: u64,
    /// The serialized size before compression.
    pub bytes: u64,
    /// Whether the file is a zstd frame (the extension is `.yaml.zst`).
    pub compressed: bool,
}

impl ClosedBatch {
    /// Describes a failure of this Batch for the log.
    pub fn failure(&self, cause: BatchCause) -> BatchFailure {
        BatchFailure {
            batch_id: self.id.clone(),
            elements: self.elements,
            cause,
        }
    }
}

/// A Batch that could not be finished. The Staging_File may exist, so the caller fails the
/// Batch through the one failure path with `batch.tmp_path`.
#[derive(Debug)]
pub struct FinishFailure {
    /// The Batch as far as it got.
    pub batch: ClosedBatch,
    /// What failed.
    pub cause: BatchCause,
}

/// Wraps an I/O error of one step.
fn io_cause(operation: &'static str, source: io::Error) -> BatchCause {
    BatchCause::Io { operation, source }
}

impl<F: FileSystem> OpenBatch<F> {
    /// Opens the Batch for `first`, which becomes its first Element once `append` is called.
    ///
    /// The Batch_Open_Time is the clock reading, raised to `previous_open` (the Batch_Open_Time
    /// of the same Batch_Key's previous Batch in this run) when the reading is earlier. The age
    /// deadline starts at the monotonic reading taken here. The zstd frame, when compressing,
    /// is created before the file, so a failure of it leaves nothing to delete.
    pub async fn open<C: Clock>(
        fs: &F,
        clock: &C,
        ids: &IdGenerator,
        config: &SpoolConfig,
        previous_open: Option<SpoolTimestamp>,
        first: &Record,
    ) -> Result<Self, BatchFailure> {
        let unopened = |cause| BatchFailure {
            batch_id: UNOPENED_BATCH_ID.to_owned(),
            elements: 0,
            cause,
        };
        let reading = SpoolTimestamp::from_system_time(clock.now())
            .map_err(|error| unopened(io_cause("clock reading", io::Error::other(error))))?;
        let open_time = previous_open.map_or(reading, |previous| reading.max(previous));
        let opened_at = clock.monotonic();

        let key = batch_key(first, config.session_batching);
        let id = batch_identifier(open_time, &key, first.sequence().unwrap_or(0), ids);
        let failure = |cause| BatchFailure {
            batch_id: id.clone(),
            elements: 0,
            cause,
        };

        let frame = if config.compression {
            Some(FrameWriter::new().map_err(|error| failure(io_cause("compress", error)))?)
        } else {
            None
        };
        let tmp_path = config
            .path
            .join(TMP_DIR)
            .join(staging_name(StagingKind::Batch, ids.next()));
        let file = fs
            .create_new(&tmp_path, BATCH_FILE_MODE)
            .await
            .map_err(|error| failure(io_cause("create_new", error)))?;
        Ok(OpenBatch {
            id,
            key,
            kind: first.kind(),
            host: first.host().clone(),
            open_time,
            opened_at,
            tmp_path,
            file,
            frame,
            limits: BatchLimits::from_config(config),
            elements: 0,
            bytes: 0,
            scratch: Vec::new(),
        })
    }

    /// Writes `record` as the next Element and returns the first finalize trigger that holds.
    ///
    /// The Element is in the Staging_File when this returns `Ok`. An Element larger than the
    /// Batch_Byte_Limit is written whole (Requirement 4 criterion 13). On `Err` the caller
    /// fails the Batch: `elements()` counts only the Elements written before the failure.
    pub async fn append(&mut self, record: &Record) -> Result<Option<Trigger>, BatchCause> {
        let host_dir = host_dir_name(record.host()).map_err(BatchCause::Layout)?;
        let node = to_node(
            record,
            &PayloadContext {
                host_dir: &host_dir,
            },
        )
        .map_err(|error| io_cause("serialize element", io::Error::other(error)))?;
        self.scratch.clear();
        write_document(&node, &mut self.scratch);

        let to_write: &[u8] = match self.frame.as_mut() {
            Some(frame) => frame
                .element(&self.scratch)
                .map_err(|error| io_cause("compress", error))?,
            None => &self.scratch,
        };
        self.file
            .write_all(to_write)
            .await
            .map_err(|error| io_cause("write_all", error))?;

        let length = u64::try_from(self.scratch.len()).unwrap_or(u64::MAX);
        self.bytes = self.bytes.saturating_add(length);
        self.elements = self.elements.saturating_add(1);
        Ok(self.trigger(record))
    }

    /// The first trigger that holds after appending `record`, in the order of Requirement 4
    /// criterion 6.
    fn trigger(&self, record: &Record) -> Option<Trigger> {
        if !self.limits.batching {
            Some(Trigger::BatchingDisabled)
        } else if self.elements >= self.limits.record_limit {
            Some(Trigger::RecordLimit)
        } else if self.bytes >= self.limits.byte_limit {
            Some(Trigger::ByteLimit)
        } else if record.ends_batch_key(self.limits.session_batching) {
            Some(Trigger::BatchKeyEnd)
        } else {
            None
        }
    }

    /// The monotonic reading at which the Batch_Age_Limit has elapsed.
    pub fn deadline(&self) -> Duration {
        self.opened_at.saturating_add(self.limits.age_limit)
    }

    /// The monotonic time left until the deadline, zero once it has passed. The Batch_Key task
    /// passes it to `Clock::sleep`.
    pub fn remaining(&self, monotonic_now: Duration) -> Duration {
        self.deadline().saturating_sub(monotonic_now)
    }

    /// Returns true when the Batch_Age_Limit has elapsed at `monotonic_now`.
    pub fn age_elapsed(&self, monotonic_now: Duration) -> bool {
        self.remaining(monotonic_now).is_zero()
    }

    /// The Batch_Identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The Batch_Key.
    pub fn key(&self) -> &BatchKey {
        &self.key
    }

    /// The Batch_Open_Time, to pass as `previous_open` when the key opens its next Batch.
    pub fn open_time(&self) -> SpoolTimestamp {
        self.open_time
    }

    /// The Staging_File path.
    pub fn tmp_path(&self) -> &std::path::Path {
        &self.tmp_path
    }

    /// The number of Elements written.
    pub fn elements(&self) -> u64 {
        self.elements
    }

    /// The serialized size so far, before compression.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Describes a failure of this Batch for the log.
    pub fn failure(&self, cause: BatchCause) -> BatchFailure {
        BatchFailure {
            batch_id: self.id.clone(),
            elements: self.elements,
            cause,
        }
    }

    /// Finalizes the Batch: ends the zstd frame and writes its last bytes when compressing,
    /// calls `sync_all`, and drops the file handle (Requirements 6 criterion 2, 10 criterion 5).
    pub async fn finish(self) -> Result<ClosedBatch, Box<FinishFailure>> {
        let OpenBatch {
            id,
            key,
            kind,
            host,
            open_time,
            tmp_path,
            mut file,
            frame,
            elements,
            bytes,
            ..
        } = self;
        let closed = ClosedBatch {
            id,
            key,
            kind,
            host,
            open_time,
            tmp_path,
            elements,
            bytes,
            compressed: frame.is_some(),
        };
        let result = Self::flush(&mut file, frame).await;
        drop(file);
        match result {
            Ok(()) => Ok(closed),
            Err(cause) => Err(Box::new(FinishFailure {
                batch: closed,
                cause,
            })),
        }
    }

    async fn flush(file: &mut F::File, frame: Option<FrameWriter>) -> Result<(), BatchCause> {
        if let Some(mut frame) = frame {
            let rest = frame
                .finish()
                .map_err(|error| io_cause("compress", error))?;
            file.write_all(rest)
                .await
                .map_err(|error| io_cause("write_all", error))?;
        }
        file.sync_all()
            .await
            .map_err(|error| io_cause("sync_all", error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::UNIX_EPOCH;

    use mitm_ports::FileSystem;
    use mitm_record::ids::RunId;
    use mitm_record::session::{SessionClose, SessionEndReason};
    use mitm_record::ws::{WsClose, WsEndReason};
    use mitm_testkit::{FakeClock, MemFs, Op};

    const SPOOL: &str = "/spool";
    const WALL_SECS: u64 = 1_774_102_507;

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

    async fn fs() -> MemFs {
        let fs = MemFs::new();
        fs.create_dir_all(&Path::new(SPOOL).join("tmp"), 0o700)
            .await
            .unwrap();
        fs
    }

    fn clock() -> FakeClock {
        FakeClock::new(UNIX_EPOCH + Duration::from_secs(WALL_SECS))
    }

    fn ids() -> IdGenerator {
        IdGenerator::new(RunId::from_u128(9))
    }

    fn host(name: &str) -> NormalizedHost {
        NormalizedHost::from_normalized(name.as_bytes().to_vec())
    }

    fn stamp(secs: u64) -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::from_secs(secs)).unwrap()
    }

    fn session_close(ids: &IdGenerator, host_name: &str, sequence: u64) -> Record {
        Record::SessionClose(SessionClose {
            capture_time: stamp(WALL_SECS),
            session_id: ids.next(),
            host: host(host_name),
            sequence,
            exchange_count: 0,
            end_reason: SessionEndReason::ClientClosed,
            error: None,
        })
    }

    fn ws_close(ids: &IdGenerator, sequence: u64) -> Record {
        Record::WsClose(WsClose {
            capture_time: stamp(WALL_SECS),
            session_id: ids.next(),
            host: host("example.com"),
            connection_id: ids.next(),
            sequence,
            message_count: 0,
            close_frames: None,
            end_reason: WsEndReason::ClientClosed,
            error: None,
        })
    }

    async fn open(
        fs: &MemFs,
        clock: &FakeClock,
        ids: &IdGenerator,
        config: &SpoolConfig,
        record: &Record,
    ) -> OpenBatch<MemFs> {
        OpenBatch::open(fs, clock, ids, config, None, record)
            .await
            .unwrap()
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

    #[tokio::test(flavor = "current_thread")]
    async fn open_creates_a_private_staging_file_in_the_tmp_area() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let record = session_close(&ids, "a.example", 0);
        let batch = open(&fs, &clock, &ids, &config(), &record).await;

        let path = batch.tmp_path().to_path_buf();
        assert_eq!(path.parent(), Some(Path::new("/spool/tmp")));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(crate::layout::is_staging_name(name), "{name}");
        assert!(name.starts_with("batch_"));
        assert_eq!(fs.mode(&path), Some(0o600));
        assert_eq!(fs.contents(&path), Some(Vec::new()));
        assert!(fs.ops().contains(&Op::CreateNew));
        assert_eq!(batch.elements(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_element_is_in_the_file_when_append_returns() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let first = session_close(&ids, "a.example", 0);
        let second = session_close(&ids, "a.example", 1);
        let mut batch = open(&fs, &clock, &ids, &config(), &first).await;

        assert_eq!(batch.append(&first).await.unwrap(), None);
        let one = element_bytes(&first);
        assert_eq!(fs.contents(batch.tmp_path()), Some(one.clone()));

        assert_eq!(batch.append(&second).await.unwrap(), None);
        let mut both = one;
        both.extend(element_bytes(&second));
        assert_eq!(fs.contents(batch.tmp_path()), Some(both.clone()));
        assert_eq!(batch.elements(), 2);
        assert_eq!(batch.bytes(), both.len() as u64);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_record_limit_finalizes_at_the_nth_element() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let mut config = config();
        config.batch_record_limit = 3;
        let records: Vec<_> = (0..3)
            .map(|n| session_close(&ids, "a.example", n))
            .collect();
        let mut batch = open(&fs, &clock, &ids, &config, &records[0]).await;
        assert_eq!(batch.append(&records[0]).await.unwrap(), None);
        assert_eq!(batch.append(&records[1]).await.unwrap(), None);
        assert_eq!(
            batch.append(&records[2]).await.unwrap(),
            Some(Trigger::RecordLimit)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_byte_limit_finalizes_and_an_oversized_element_is_written_whole() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let mut config = config();
        config.batch_byte_limit = 1;
        let record = session_close(&ids, "a.example", 0);
        let mut batch = open(&fs, &clock, &ids, &config, &record).await;
        assert_eq!(
            batch.append(&record).await.unwrap(),
            Some(Trigger::ByteLimit)
        );
        assert_eq!(fs.contents(batch.tmp_path()), Some(element_bytes(&record)));
        assert!(batch.bytes() > config.batch_byte_limit);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disabled_batching_finalizes_after_one_element_and_wins_the_order() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let mut config = config();
        config.batching = false;
        config.batch_record_limit = 1;
        config.batch_byte_limit = 1;
        let record = ws_close(&ids, 4);
        let mut batch = open(&fs, &clock, &ids, &config, &record).await;
        assert_eq!(
            batch.append(&record).await.unwrap(),
            Some(Trigger::BatchingDisabled)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn record_limit_precedes_byte_limit_precedes_key_end() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let mut config = config();
        config.batch_record_limit = 1;
        config.batch_byte_limit = 1;
        let record = ws_close(&ids, 0);
        let mut batch = open(&fs, &clock, &ids, &config, &record).await;
        assert_eq!(
            batch.append(&record).await.unwrap(),
            Some(Trigger::RecordLimit)
        );

        config.batch_record_limit = 1_000;
        let record = ws_close(&ids, 0);
        let mut batch = open(&fs, &clock, &ids, &config, &record).await;
        assert_eq!(
            batch.append(&record).await.unwrap(),
            Some(Trigger::ByteLimit)
        );

        config.batch_byte_limit = 1 << 30;
        let record = ws_close(&ids, 0);
        let mut batch = open(&fs, &clock, &ids, &config, &record).await;
        assert_eq!(
            batch.append(&record).await.unwrap(),
            Some(Trigger::BatchKeyEnd)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_session_close_ends_a_batch_only_under_per_session_batching() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let record = session_close(&ids, "a.example", 7);
        let mut per_host = open(&fs, &clock, &ids, &config(), &record).await;
        assert_eq!(per_host.append(&record).await.unwrap(), None);

        let mut config = config();
        config.session_batching = SessionBatching::PerSession;
        let mut per_session = open(&fs, &clock, &ids, &config, &record).await;
        assert_eq!(
            per_session.append(&record).await.unwrap(),
            Some(Trigger::BatchKeyEnd)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_age_deadline_follows_the_monotonic_clock_only() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        clock.advance(Duration::from_secs(5));
        let record = session_close(&ids, "a.example", 0);
        let batch = open(&fs, &clock, &ids, &config(), &record).await;
        assert_eq!(batch.deadline(), Duration::from_secs(65));
        assert_eq!(batch.remaining(clock.monotonic()), Duration::from_secs(60));

        clock.set_wall(UNIX_EPOCH + Duration::from_secs(10));
        assert!(!batch.age_elapsed(clock.monotonic()));
        clock.advance(Duration::from_secs(59));
        assert!(!batch.age_elapsed(clock.monotonic()));
        assert_eq!(batch.remaining(clock.monotonic()), Duration::from_secs(1));
        clock.advance(Duration::from_secs(1));
        assert!(batch.age_elapsed(clock.monotonic()));
        clock.advance(Duration::from_secs(100));
        assert_eq!(batch.remaining(clock.monotonic()), Duration::ZERO);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn open_time_is_raised_to_the_previous_one_when_the_clock_went_back() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let record = session_close(&ids, "a.example", 0);
        let later = stamp(WALL_SECS + 500);
        let batch = OpenBatch::open(&fs, &clock, &ids, &config(), Some(later), &record)
            .await
            .unwrap();
        assert_eq!(batch.open_time(), later);
        assert!(batch.id().starts_with(&later.render()));

        let earlier = stamp(WALL_SECS - 500);
        let batch = OpenBatch::open(&fs, &clock, &ids, &config(), Some(earlier), &record)
            .await
            .unwrap();
        assert_eq!(batch.open_time(), stamp(WALL_SECS));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn batch_identifiers_follow_the_key() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let record = session_close(&ids, "a.example", 0);
        let batch = open(&fs, &clock, &ids, &config(), &record).await;
        let parts: Vec<_> = batch.id().split('_').collect();
        assert_eq!(parts.len(), 2, "{}", batch.id());
        assert_eq!(parts[0].len(), 26);
        assert!(matches!(batch.key(), BatchKey::SessionHost(_)));

        let record = ws_close(&ids, 42);
        let batch = open(&fs, &clock, &ids, &config(), &record).await;
        let parts: Vec<_> = batch.id().split('_').collect();
        assert_eq!(parts.len(), 3, "{}", batch.id());
        assert_eq!(parts[2], "00000000000000000042");
        assert!(matches!(batch.key(), BatchKey::Ws(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn finish_syncs_the_uncompressed_file_last() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let record = session_close(&ids, "a.example", 0);
        let mut batch = open(&fs, &clock, &ids, &config(), &record).await;
        batch.append(&record).await.unwrap();
        let closed = batch.finish().await.unwrap();

        assert_eq!(closed.elements, 1);
        assert_eq!(closed.kind, RecordKind::SessionClose);
        assert_eq!(closed.host, host("a.example"));
        assert!(!closed.compressed);
        assert_eq!(fs.contents(&closed.tmp_path), Some(element_bytes(&record)));
        let ops = fs.ops();
        assert_eq!(ops.last(), Some(&Op::SyncAll));
        assert!(!ops.contains(&Op::RenameNoReplace));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_compressed_batch_is_one_frame_of_the_same_bytes() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let mut config = config();
        config.compression = true;
        let records: Vec<_> = (0..3)
            .map(|n| session_close(&ids, "a.example", n))
            .collect();
        let mut batch = open(&fs, &clock, &ids, &config, &records[0]).await;
        let mut expected = Vec::new();
        for record in &records {
            batch.append(record).await.unwrap();
            expected.extend(element_bytes(record));
            let so_far = fs.contents(batch.tmp_path()).unwrap();
            assert!(!so_far.is_empty(), "each Element is flushed to the file");
        }
        assert_eq!(batch.bytes(), expected.len() as u64);
        let closed = batch.finish().await.unwrap();
        assert!(closed.compressed);
        let frame = fs.contents(&closed.tmp_path).unwrap();
        assert_eq!(&frame[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
        assert_eq!(
            zstd::stream::decode_all(frame.as_slice()).unwrap(),
            expected
        );
        assert_eq!(fs.ops().last(), Some(&Op::SyncAll));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_create_names_the_batch_and_leaves_no_file() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        fs.fail_on(Op::CreateNew, 1);
        let record = session_close(&ids, "a.example", 0);
        let failure = OpenBatch::open(&fs, &clock, &ids, &config(), None, &record)
            .await
            .unwrap_err();
        assert_eq!(failure.elements, 0);
        assert!(failure.batch_id.starts_with("2026"));
        assert!(matches!(
            failure.cause,
            BatchCause::Io {
                operation: "create_new",
                ..
            }
        ));
        assert!(fs.entries(Path::new("/spool/tmp")).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_write_fails_the_batch_with_the_count_before_it() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let first = session_close(&ids, "a.example", 0);
        let second = session_close(&ids, "a.example", 1);
        let mut batch = open(&fs, &clock, &ids, &config(), &first).await;
        batch.append(&first).await.unwrap();
        fs.fail_on(Op::Write, 2);
        let cause = batch.append(&second).await.unwrap_err();
        assert!(matches!(
            cause,
            BatchCause::Io {
                operation: "write_all",
                ..
            }
        ));
        let failure = batch.failure(cause);
        assert_eq!(failure.elements, 1);
        assert_eq!(failure.batch_id, batch.id());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_sync_is_reported_with_the_closed_batch() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let record = session_close(&ids, "a.example", 0);
        let mut batch = open(&fs, &clock, &ids, &config(), &record).await;
        batch.append(&record).await.unwrap();
        fs.fail_on(Op::SyncAll, 1);
        let failed = batch.finish().await.unwrap_err();
        assert!(matches!(
            failed.cause,
            BatchCause::Io {
                operation: "sync_all",
                ..
            }
        ));
        assert_eq!(failed.batch.elements, 1);
        assert!(fs.exists(&failed.batch.tmp_path));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_host_directory_name_over_255_bytes_fails_the_append() {
        let (fs, clock, ids) = (fs().await, clock(), ids());
        let long = NormalizedHost::from_normalized(vec![0xff; 100]);
        let mut record = session_close(&ids, "a.example", 0);
        if let Record::SessionClose(close) = &mut record {
            close.host = long;
        }
        let mut batch = open(&fs, &clock, &ids, &config(), &record).await;
        let cause = batch.append(&record).await.unwrap_err();
        assert!(matches!(cause, BatchCause::Layout(_)));
        assert_eq!(batch.elements(), 0);
        assert_eq!(fs.contents(batch.tmp_path()), Some(Vec::new()));
    }
}
