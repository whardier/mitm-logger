//! A reference reader of the Consumer contract for Journal_Files (Requirement 9 criteria 17
//! and 19).
//!
//! It reads the Journal_Directory of a `MemFs` without logging a call, ignores a final
//! fragment that is not followed by an LF, and classes a Journal_File as final exactly when
//! another Journal_File has a later 26-character timestamp prefix. A file that an external
//! tool renamed keeps its prefix, so it is still found whatever suffix it now has.

use std::path::Path;

use mitm_record::ids::SpoolTimestamp;
use mitm_testkit::MemFs;

/// The length of the timestamp prefix of a Journal_File name.
const STAMP_LEN: usize = 26;

/// One Journal_File as a Consumer sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalFile {
    /// The file name in the Journal_Directory.
    pub name: String,
    /// The 26-character timestamp prefix of the name.
    pub stamp: String,
    /// Every complete Journal_Line, without its LF.
    pub lines: Vec<String>,
    /// The bytes after the last LF. A Consumer ignores them.
    pub fragment: Vec<u8>,
    /// True when a Journal_File with a later timestamp prefix exists.
    pub is_final: bool,
}

/// Every Journal_File, ordered by timestamp prefix and then by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JournalView {
    pub files: Vec<JournalFile>,
}

/// Returns the timestamp prefix of `name` when it has one.
pub fn stamp_of(name: &str) -> Option<&str> {
    let prefix = name.get(..STAMP_LEN)?;
    SpoolTimestamp::parse(prefix).ok()?;
    Some(prefix)
}

/// Reads the Journal_Directory `<spool>/journal`.
pub fn read_journal(fs: &MemFs, spool: &Path) -> JournalView {
    let dir = spool.join("journal");
    let mut files: Vec<JournalFile> = fs
        .entries(&dir)
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_owned();
            let stamp = stamp_of(&name)?.to_owned();
            let bytes = fs.contents(&path)?;
            let (lines, fragment) = split_lines(&bytes);
            Some(JournalFile {
                name,
                stamp,
                lines,
                fragment,
                is_final: false,
            })
        })
        .collect();
    files.sort_by(|a, b| (&a.stamp, &a.name).cmp(&(&b.stamp, &b.name)));
    let newest = files.last().map(|file| file.stamp.clone());
    for file in &mut files {
        file.is_final = newest.as_ref().is_some_and(|newest| *newest > file.stamp);
    }
    JournalView { files }
}

fn split_lines(bytes: &[u8]) -> (Vec<String>, Vec<u8>) {
    let mut lines = Vec::new();
    let mut rest = bytes;
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        let (line, tail) = rest.split_at(end);
        lines.push(String::from_utf8_lossy(line).into_owned());
        rest = tail.get(1..).unwrap_or_default();
    }
    (lines, rest.to_vec())
}

impl JournalView {
    /// The file with the latest timestamp prefix, which is never final.
    pub fn newest(&self) -> Option<&JournalFile> {
        self.files.last()
    }

    /// Every complete Journal_Line of every file, in file order.
    pub fn lines(&self) -> Vec<String> {
        self.files
            .iter()
            .flat_map(|file| file.lines.iter().cloned())
            .collect()
    }

    /// The file with this name, if present.
    pub fn file(&self, name: &str) -> Option<&JournalFile> {
        self.files.iter().find(|file| file.name == name)
    }
}
