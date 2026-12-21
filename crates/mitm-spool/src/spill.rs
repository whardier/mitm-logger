//! spill: Spill_Files and the move of a Record's Payload_Files into the Ready_Area.
//!
//! A capture task writes a payload larger than the Inline_Payload_Limit into a `SpillFile` in
//! the Tmp_Area as the bytes arrive. Each `write_all` goes straight to the file, so nothing
//! but the caller's slice is held in memory (Requirement 8 criterion 1). `finish` flushes the
//! file and returns `Payload::Spilled`. Before a Record's Element is written, `move_payloads`
//! moves each Spill_File of the Record into the Payload_Directory of its Host_Directory by a
//! no-replace rename and never by a copy (Requirement 8 criteria 2 and 5).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mitm_ports::{FileSystem, WritableFile};
use mitm_record::ids::IdGenerator;
use mitm_record::payload::{Payload, PayloadTag, SpillId};

use crate::journal::{JournalHandle, ManifestKey};
use crate::layout::{
    PAYLOAD_DIR, READY_DIR, StagingKind, TMP_DIR, payload_file_name, staging_name,
};

/// The mode of a Spill_File: owner read and write only (Requirement 1 criterion 19).
const SPILL_FILE_MODE: u32 = 0o600;

/// The mode of a directory the writer creates: owner read, write, and execute only.
const DIR_MODE: u32 = 0o700;

/// Returns the path of the Spill_File `id` under the Spool path `spool`.
pub fn spill_path(spool: &Path, id: SpillId) -> PathBuf {
    spool
        .join(TMP_DIR)
        .join(staging_name(StagingKind::Spill, id.id()))
}

/// One Spill_File that is being written. It holds the open file and a byte count, never the
/// payload bytes.
pub struct SpillFile<F: FileSystem> {
    fs: Arc<F>,
    id: SpillId,
    path: PathBuf,
    file: F::File,
    len: u64,
    /// Set when a write or the flush failed. The file has been removed by then.
    failed: bool,
}

impl<F: FileSystem> fmt::Debug for SpillFile<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpillFile")
            .field("id", &self.id)
            .field("path", &self.path)
            .field("len", &self.len)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl<F: FileSystem> SpillFile<F> {
    /// Creates the Spill_File `tmp/spill_<run>_<counter>.tmp` with mode `0o600`, taking its
    /// name from a new generated id.
    ///
    /// # Errors
    ///
    /// Returns the error of `create_new`. Nothing remains in the Tmp_Area then.
    pub async fn create(fs: Arc<F>, spool: &Path, ids: &IdGenerator) -> io::Result<Self> {
        let id = SpillId::new(ids.next());
        let path = spill_path(spool, id);
        let file = fs.create_new(&path, SPILL_FILE_MODE).await?;
        Ok(SpillFile {
            fs,
            id,
            path,
            file,
            len: 0,
            failed: false,
        })
    }

    /// The identifier that `finish` puts in `Payload::Spilled`.
    pub fn id(&self) -> SpillId {
        self.id
    }

    /// The path of the Spill_File.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The number of bytes written so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// True when no byte has been written.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends `bytes` to the file.
    ///
    /// # Errors
    ///
    /// Returns the write error. The file is then removed, and every later call on this
    /// `SpillFile` fails, so the caller stops capturing the payload and calls `discard`.
    pub async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.failed {
            return Err(removed_error());
        }
        if let Err(error) = self.file.write_all(bytes).await {
            self.remove_after_failure().await;
            return Err(error);
        }
        let written = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.len = self.len.saturating_add(written);
        Ok(())
    }

    /// Flushes the file to stable storage (Requirement 10 criterion 7), closes it, and returns
    /// the payload for the Record.
    ///
    /// # Errors
    ///
    /// Returns the `sync_all` error, or the earlier write error's marker. The file is removed
    /// when the flush fails.
    pub async fn finish(mut self) -> io::Result<Payload> {
        if self.failed {
            return Err(removed_error());
        }
        if let Err(error) = self.file.sync_all().await {
            self.remove_after_failure().await;
            return Err(error);
        }
        let payload = Payload::Spilled {
            spill: self.id,
            len: self.len,
        };
        // Dropping `self` closes the file; the Spill_File stays in the Tmp_Area for the move.
        Ok(payload)
    }

    /// Closes and deletes the Spill_File, for a capture that stopped (Requirement 5
    /// criterion 7 of the http-capture spec). A file that is already gone is not an error.
    pub async fn discard(self) {
        let SpillFile { fs, path, file, .. } = self;
        drop(file);
        remove_ignoring_missing(fs.as_ref(), &path).await;
    }

    async fn remove_after_failure(&mut self) {
        self.failed = true;
        remove_ignoring_missing(self.fs.as_ref(), &self.path).await;
    }
}

fn removed_error() -> io::Error {
    io::Error::other("the spill file was removed after an earlier failure")
}

/// Removes `path`, treating `NotFound` as done and logging any other failure.
async fn remove_ignoring_missing<F: FileSystem>(fs: &F, path: &Path) {
    match fs.remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                cause = %error,
                "could not delete a spill file"
            );
        }
    }
}

/// Why the payloads of one Record could not be moved.
#[derive(Debug)]
pub struct PayloadMoveError {
    /// The Record_Identifier of the dropped Record.
    pub record_identifier: String,
    /// The step that failed, such as `"rename_no_replace"`.
    pub operation: &'static str,
    /// The path the step worked on, relative to the Spool path when it is in the Ready_Area.
    pub path: PathBuf,
    /// The cause.
    pub source: io::Error,
}

impl fmt::Display for PayloadMoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "record {} dropped: {} of {} failed: {}",
            self.record_identifier,
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for PayloadMoveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// What a Record's payload move needs to know about where it works.
#[derive(Debug, Clone, Copy)]
pub struct MoveTarget<'a> {
    /// The Spool path.
    pub spool: &'a Path,
    /// The Host_Directory name of the Record's Normalized_Host.
    pub host_dir: &'a str,
    /// The Record_Identifier, which begins every Payload_File name.
    pub record_identifier: &'a str,
    /// The Landing_Manifest of the Batch the Record joins.
    pub manifest: ManifestKey,
}

/// The directories that one move created.
#[derive(Debug, Default)]
struct Created {
    /// `ready/<host-dir>` was created by this move.
    host: bool,
    /// `ready/<host-dir>/payload` was created by this move.
    payload: bool,
}

/// Moves every `Payload::Spilled` of a Record into the Ready_Area, in order, before the
/// Record's Element is written (Requirements 8 criteria 2, 5, and 6).
///
/// For each Spill_File it appends the destination to the Batch's Landing_Manifest first,
/// creates a missing Host_Directory and Payload_Directory with mode `0o700` (an existing one
/// is left alone), and renames the file without replacing. After the last rename it flushes
/// the Payload_Directory, the Host_Directory when it created the Payload_Directory, and the
/// parent of the highest directory it created (Requirement 10 criterion 7).
///
/// Returns the Ready_Area paths moved, relative to the Spool path with `/` separators.
///
/// # Errors
///
/// On any failure it deletes the Payload_Files it already moved for this Record, deletes the
/// Record's remaining Spill_Files, and returns the error. The caller logs it and drops the
/// Record without touching its Batch. Manifest lines already appended stay.
pub async fn move_payloads<F: FileSystem>(
    fs: &F,
    journal: &JournalHandle,
    target: MoveTarget<'_>,
    payloads: &[(PayloadTag, &Payload)],
) -> Result<Vec<String>, PayloadMoveError> {
    let spills: Vec<(PayloadTag, SpillId)> = payloads
        .iter()
        .filter_map(|(tag, payload)| match payload {
            Payload::Spilled { spill, .. } => Some((*tag, *spill)),
            Payload::Utf8(_) | Payload::Base64(_) => None,
        })
        .collect();
    if spills.is_empty() {
        return Ok(Vec::new());
    }

    let mut moved: Vec<String> = Vec::new();
    match move_all(fs, journal, &target, &spills, &mut moved).await {
        Ok(()) => Ok(moved),
        Err(error) => {
            for relative in &moved {
                remove_ignoring_missing(fs, &target.spool.join(relative)).await;
            }
            for (_, spill) in &spills {
                remove_ignoring_missing(fs, &spill_path(target.spool, *spill)).await;
            }
            Err(error)
        }
    }
}

async fn move_all<F: FileSystem>(
    fs: &F,
    journal: &JournalHandle,
    target: &MoveTarget<'_>,
    spills: &[(PayloadTag, SpillId)],
    moved: &mut Vec<String>,
) -> Result<(), PayloadMoveError> {
    let fail = |operation: &'static str, path: &Path, source: io::Error| PayloadMoveError {
        record_identifier: target.record_identifier.to_owned(),
        operation,
        path: path.to_path_buf(),
        source,
    };

    let host_relative = format!("{READY_DIR}/{}", target.host_dir);
    let payload_relative = format!("{host_relative}/{PAYLOAD_DIR}");
    let ready = target.spool.join(READY_DIR);
    let host_dir = target.spool.join(&host_relative);
    let payload_dir = target.spool.join(&payload_relative);

    let mut created = Created::default();
    let mut dirs_ready = false;

    for (tag, spill) in spills {
        let relative = format!(
            "{payload_relative}/{}",
            payload_file_name(target.record_identifier, *tag)
        );
        journal
            .manifest_line(target.manifest, relative.as_str())
            .await
            .map_err(|failure| {
                fail(
                    "manifest_line",
                    Path::new(&relative),
                    io::Error::other(failure),
                )
            })?;

        if !dirs_ready {
            created.host = create_dir_if_missing(fs, &host_dir)
                .await
                .map_err(|error| fail("create_dir", Path::new(&host_relative), error))?;
            created.payload = create_dir_if_missing(fs, &payload_dir)
                .await
                .map_err(|error| fail("create_dir", Path::new(&payload_relative), error))?;
            dirs_ready = true;
        }

        fs.rename_no_replace(
            &spill_path(target.spool, *spill),
            &target.spool.join(&relative),
        )
        .await
        .map_err(|error| fail("rename_no_replace", Path::new(&relative), error))?;
        moved.push(relative);
    }

    // Flush order: the files' directory first, then each directory created on the path, then
    // the parent of the highest one created.
    fs.sync_dir(&payload_dir)
        .await
        .map_err(|error| fail("sync_dir", Path::new(&payload_relative), error))?;
    if created.host {
        fs.sync_dir(&host_dir)
            .await
            .map_err(|error| fail("sync_dir", Path::new(&host_relative), error))?;
        fs.sync_dir(&ready)
            .await
            .map_err(|error| fail("sync_dir", Path::new(READY_DIR), error))?;
    } else if created.payload {
        fs.sync_dir(&host_dir)
            .await
            .map_err(|error| fail("sync_dir", Path::new(&host_relative), error))?;
    }
    Ok(())
}

/// Creates `dir` with mode `0o700`. Returns true when this call created it and false when it
/// already existed, which includes a directory that another writer created in between.
async fn create_dir_if_missing<F: FileSystem>(fs: &F, dir: &Path) -> io::Result<bool> {
    match fs.create_dir(dir, DIR_MODE).await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mitm_record::ids::RunId;
    use mitm_testkit::{FakeClock, MemFs, Op};
    use std::time::{Duration, UNIX_EPOCH};

    use crate::journal::{JournalConfig, JournalParams};

    const SPOOL: &str = "/spool";
    const RECORD_ID: &str = "20250101T000000.000000000Z_g";
    const HOST: &str = "example.com";

    fn spool() -> &'static Path {
        Path::new(SPOOL)
    }

    async fn base_fs() -> MemFs {
        let fs = MemFs::new();
        for dir in ["tmp", "ready", "journal"] {
            fs.create_dir_all(&spool().join(dir), 0o700).await.unwrap();
        }
        fs
    }

    fn ids() -> Arc<IdGenerator> {
        Arc::new(IdGenerator::new(RunId::from_u128(0xabc)))
    }

    async fn journal(fs: &MemFs, ids: &Arc<IdGenerator>) -> JournalHandle {
        let clock = Arc::new(FakeClock::new(
            UNIX_EPOCH + Duration::from_secs(1_000_000_000),
        ));
        let params = JournalParams {
            spool: spool().to_path_buf(),
            pid: 7,
            config: JournalConfig::new(true),
        };
        let (handle, _task) =
            crate::journal::start(Arc::new(fs.clone()), clock, ids.clone(), params)
                .await
                .unwrap();
        handle
    }

    async fn spill_with(fs: &MemFs, ids: &IdGenerator, bytes: &[u8]) -> Payload {
        let mut file = SpillFile::create(Arc::new(fs.clone()), spool(), ids)
            .await
            .unwrap();
        file.write_all(bytes).await.unwrap();
        file.finish().await.unwrap()
    }

    fn target(manifest: u64) -> MoveTarget<'static> {
        MoveTarget {
            spool: spool(),
            host_dir: HOST,
            record_identifier: RECORD_ID,
            manifest: ManifestKey(manifest),
        }
    }

    fn payload_dir() -> PathBuf {
        spool().join("ready").join(HOST).join("payload")
    }

    fn tmp_entries(fs: &MemFs) -> Vec<PathBuf> {
        fs.entries(&spool().join("tmp"))
    }

    fn spill_files(fs: &MemFs) -> Vec<PathBuf> {
        tmp_entries(fs)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("spill_"))
            })
            .collect()
    }

    #[tokio::test]
    async fn spill_file_is_named_by_grammar_with_mode_0600_and_holds_the_bytes() {
        let fs = base_fs().await;
        let ids = ids();
        let mut file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        let path = file.path().to_path_buf();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(crate::layout::is_staging_name(&name), "{name}");
        assert!(name.starts_with("spill_") && name.ends_with(".tmp"));
        assert_eq!(path.parent(), Some(spool().join("tmp").as_path()));
        assert_eq!(fs.mode(&path), Some(0o600));
        assert!(file.is_empty());

        file.write_all(b"abc").await.unwrap();
        file.write_all(b"").await.unwrap();
        file.write_all(&[0xff, 0x00]).await.unwrap();
        assert_eq!(file.len(), 5);
        let id = file.id();
        let payload = file.finish().await.unwrap();
        assert_eq!(payload, Payload::Spilled { spill: id, len: 5 });
        assert_eq!(fs.contents(&path), Some(vec![b'a', b'b', b'c', 0xff, 0x00]));
        assert_eq!(spill_path(spool(), id), path);
        // The flush came after the last write, and the file was not copied or renamed.
        let ops = fs.ops();
        assert_eq!(ops.last(), Some(&Op::SyncAll));
        assert!(!ops.contains(&Op::RenameNoReplace));
    }

    #[tokio::test]
    async fn every_spill_file_gets_a_new_name() {
        let fs = base_fs().await;
        let ids = ids();
        let a = spill_with(&fs, &ids, b"a").await;
        let b = spill_with(&fs, &ids, b"b").await;
        assert_ne!(a, b);
        assert_eq!(spill_files(&fs).len(), 2);
    }

    #[tokio::test]
    async fn an_empty_spill_file_is_a_zero_length_payload() {
        let fs = base_fs().await;
        let ids = ids();
        let file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        let id = file.id();
        assert_eq!(
            file.finish().await.unwrap(),
            Payload::Spilled { spill: id, len: 0 }
        );
    }

    #[tokio::test]
    async fn large_payload_is_written_in_pieces_without_buffering() {
        let fs = base_fs().await;
        let ids = ids();
        let mut file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        let chunk = vec![7u8; 64 * 1024];
        for _ in 0..32 {
            file.write_all(&chunk).await.unwrap();
        }
        assert_eq!(file.len(), 32 * 64 * 1024);
        // One Port write per call: the module keeps no copy of the bytes.
        let writes = fs.ops().iter().filter(|op| **op == Op::Write).count();
        assert_eq!(writes, 32);
    }

    #[tokio::test]
    async fn create_failure_leaves_nothing() {
        let fs = base_fs().await;
        fs.fail_on(Op::CreateNew, 1);
        let ids = ids();
        let result = SpillFile::create(Arc::new(fs.clone()), spool(), &ids).await;
        assert!(result.is_err());
        assert!(tmp_entries(&fs).is_empty());
    }

    #[tokio::test]
    async fn write_failure_removes_the_file_and_fails_later_calls() {
        let fs = base_fs().await;
        let ids = ids();
        let mut file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        file.write_all(b"ok").await.unwrap();
        fs.fail_on(Op::Write, 2);
        assert!(file.write_all(b"bad").await.is_err());
        assert!(spill_files(&fs).is_empty());
        assert!(file.write_all(b"more").await.is_err());
        assert!(file.finish().await.is_err());
    }

    #[tokio::test]
    async fn sync_failure_removes_the_file() {
        let fs = base_fs().await;
        let ids = ids();
        let mut file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        file.write_all(b"x").await.unwrap();
        fs.fail_on(Op::SyncAll, 1);
        assert!(file.finish().await.is_err());
        assert!(spill_files(&fs).is_empty());
    }

    #[tokio::test]
    async fn discard_deletes_the_file_and_tolerates_a_missing_one() {
        let fs = base_fs().await;
        let ids = ids();
        let mut file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        file.write_all(b"x").await.unwrap();
        file.discard().await;
        assert!(spill_files(&fs).is_empty());

        let file = SpillFile::create(Arc::new(fs.clone()), spool(), &ids)
            .await
            .unwrap();
        fs.remove_file(file.path()).await.unwrap();
        file.discard().await;
    }

    #[tokio::test]
    async fn move_renames_the_spill_file_and_flushes_directories_in_order() {
        let fs = base_fs().await;
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let payload = spill_with(&fs, &ids, b"hello large").await;
        let source = spill_files(&fs).remove(0);
        let calls_before = fs.calls().len();

        let moved = move_payloads(&fs, &journal, target(1), &[(PayloadTag::Req, &payload)])
            .await
            .unwrap();
        let expected_rel = format!("ready/{HOST}/payload/{RECORD_ID}_req.bin");
        assert_eq!(moved, vec![expected_rel.clone()]);
        let dest = spool().join(&expected_rel);
        assert_eq!(fs.contents(&dest), Some(b"hello large".to_vec()));
        assert_eq!(fs.mode(&dest), Some(0o600));
        assert!(!fs.exists(&source));
        assert_eq!(fs.mode(&spool().join("ready").join(HOST)), Some(0o700));
        assert_eq!(fs.mode(&payload_dir()), Some(0o700));

        // Manifest line before any directory creation or rename.
        let calls: Vec<_> = fs.calls().into_iter().skip(calls_before).collect();
        let first_manifest_write = calls
            .iter()
            .position(|c| c.op == Op::Write && c.path.to_string_lossy().contains("manifest_"))
            .unwrap();
        let first_create_dir = calls.iter().position(|c| c.op == Op::CreateDir).unwrap();
        let rename = calls
            .iter()
            .position(|c| c.op == Op::RenameNoReplace)
            .unwrap();
        assert!(first_manifest_write < first_create_dir && first_create_dir < rename);
        assert_eq!(
            calls.get(rename).unwrap().to.as_deref(),
            Some(dest.as_path())
        );
        let syncs: Vec<_> = calls
            .iter()
            .filter(|c| c.op == Op::SyncDir)
            .map(|c| c.path.clone())
            .collect();
        assert!(calls.iter().position(|c| c.op == Op::SyncDir).unwrap() > rename);
        assert_eq!(
            syncs,
            vec![
                payload_dir(),
                spool().join("ready").join(HOST),
                spool().join("ready"),
            ]
        );
        // The manifest names the destination.
        let manifest = fs
            .entries(&spool().join("tmp"))
            .into_iter()
            .find(|p| p.to_string_lossy().contains("manifest_"))
            .unwrap();
        assert_eq!(
            fs.contents(&manifest),
            Some(format!("{expected_rel}\n").into_bytes())
        );
    }

    #[tokio::test]
    async fn existing_directories_are_kept_and_only_the_payload_directory_is_flushed() {
        let fs = base_fs().await;
        fs.create_dir_all(&payload_dir(), 0o755).await.unwrap();
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let payload = spill_with(&fs, &ids, b"x").await;
        let calls_before = fs.calls().len();
        move_payloads(&fs, &journal, target(1), &[(PayloadTag::Res, &payload)])
            .await
            .unwrap();
        assert_eq!(fs.mode(&payload_dir()), Some(0o755));
        let syncs: Vec<_> = fs
            .calls()
            .into_iter()
            .skip(calls_before)
            .filter(|c| c.op == Op::SyncDir)
            .map(|c| c.path)
            .collect();
        assert_eq!(syncs, vec![payload_dir()]);
    }

    #[tokio::test]
    async fn payload_directory_created_alone_flushes_its_parent() {
        let fs = base_fs().await;
        fs.create_dir_all(&spool().join("ready").join(HOST), 0o700)
            .await
            .unwrap();
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let payload = spill_with(&fs, &ids, b"x").await;
        let calls_before = fs.calls().len();
        move_payloads(&fs, &journal, target(1), &[(PayloadTag::Res, &payload)])
            .await
            .unwrap();
        let syncs: Vec<_> = fs
            .calls()
            .into_iter()
            .skip(calls_before)
            .filter(|c| c.op == Op::SyncDir)
            .map(|c| c.path)
            .collect();
        assert_eq!(syncs, vec![payload_dir(), spool().join("ready").join(HOST)]);
    }

    #[tokio::test]
    async fn inline_payloads_make_no_port_call() {
        let fs = base_fs().await;
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let calls_before = fs.calls().len();
        let a = Payload::inline(b"small");
        let b = Payload::inline(&[0xff]);
        let moved = move_payloads(
            &fs,
            &journal,
            target(1),
            &[(PayloadTag::Req, &a), (PayloadTag::Res, &b)],
        )
        .await
        .unwrap();
        assert!(moved.is_empty());
        assert_eq!(fs.calls().len(), calls_before);
    }

    #[tokio::test]
    async fn several_payloads_are_moved_with_their_own_tags() {
        let fs = base_fs().await;
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let req = spill_with(&fs, &ids, b"request").await;
        let res = spill_with(&fs, &ids, b"response").await;
        let moved = move_payloads(
            &fs,
            &journal,
            target(1),
            &[(PayloadTag::Req, &req), (PayloadTag::Res, &res)],
        )
        .await
        .unwrap();
        assert_eq!(moved.len(), 2);
        assert_eq!(
            fs.contents(&payload_dir().join(format!("{RECORD_ID}_req.bin"))),
            Some(b"request".to_vec())
        );
        assert_eq!(
            fs.contents(&payload_dir().join(format!("{RECORD_ID}_res.bin"))),
            Some(b"response".to_vec())
        );
        assert!(spill_files(&fs).is_empty());
    }

    #[tokio::test]
    async fn failed_second_rename_deletes_the_first_payload_file_and_both_spills() {
        let fs = base_fs().await;
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let req = spill_with(&fs, &ids, b"request").await;
        let res = spill_with(&fs, &ids, b"response").await;
        fs.fail_on(Op::RenameNoReplace, 2);
        let error = move_payloads(
            &fs,
            &journal,
            target(1),
            &[(PayloadTag::Req, &req), (PayloadTag::Res, &res)],
        )
        .await
        .unwrap_err();
        assert_eq!(error.operation, "rename_no_replace");
        assert_eq!(error.record_identifier, RECORD_ID);
        assert!(error.to_string().contains(RECORD_ID));
        assert!(fs.entries(&payload_dir()).is_empty());
        assert!(spill_files(&fs).is_empty());
        // The directories stay: nothing in the Ready_Area is removed but Payload_Files.
        assert!(fs.exists(&payload_dir()));
    }

    #[tokio::test]
    async fn destination_that_exists_is_left_alone_and_fails_the_move() {
        let fs = base_fs().await;
        fs.create_dir_all(&payload_dir(), 0o700).await.unwrap();
        let existing = payload_dir().join(format!("{RECORD_ID}_req.bin"));
        let mut other = fs.create_new(&existing, 0o600).await.unwrap();
        other.write_all(b"theirs").await.unwrap();
        let ids = ids();
        let journal = journal(&fs, &ids).await;
        let req = spill_with(&fs, &ids, b"mine").await;
        let error = move_payloads(&fs, &journal, target(1), &[(PayloadTag::Req, &req)])
            .await
            .unwrap_err();
        assert_eq!(error.source.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs.contents(&existing), Some(b"theirs".to_vec()));
        assert!(spill_files(&fs).is_empty());
    }

    #[tokio::test]
    async fn failure_at_each_step_drops_the_record_and_leaves_no_payload_file() {
        for (op, nth) in [
            (Op::Write, 2),
            (Op::CreateDir, 1),
            (Op::CreateDir, 2),
            (Op::RenameNoReplace, 1),
            (Op::SyncDir, 1),
            (Op::SyncDir, 2),
            (Op::SyncDir, 3),
        ] {
            let fs = base_fs().await;
            let ids = ids();
            let journal = journal(&fs, &ids).await;
            let payload = spill_with(&fs, &ids, b"data").await;
            // `Write` 2 is the manifest line: the spill write above was Write 1.
            fs.fail_on(op, nth);
            let result =
                move_payloads(&fs, &journal, target(1), &[(PayloadTag::Req, &payload)]).await;
            assert!(result.is_err(), "{op:?} #{nth} did not fail the move");
            assert!(
                fs.entries(&payload_dir()).is_empty(),
                "{op:?} #{nth} left a Payload_File"
            );
            assert!(
                spill_files(&fs).is_empty(),
                "{op:?} #{nth} left a Spill_File"
            );
        }
    }
}
