//! File system access. Each platform lists a directory in bulk (one system call returns
//! many entries with their sizes), so a walk costs one call per batch of entries instead
//! of one `lstat` per file:
//!
//! - macOS: `getattrlistbulk(2)` (`mac.rs`)
//! - Windows: `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` (`win.rs`)
//! - anything else, and volumes without the bulk call: `read_dir` + `lstat` (`portable.rs`)

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

#[cfg(target_os = "macos")]
mod mac;
mod portable;
pub mod walk;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub(crate) use win::wide;
#[cfg(windows)]
mod win_mft;

/// A temporary file name in `dir`, unique across processes (pid) and across jobs of this
/// process (a counter), so two writers never share one.
pub fn tmp_path(dir: &Path, stem: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(".{stem}-{}-{n}.tmp", std::process::id()))
}

/// Writes `path` through a temporary file and a rename: a reader sees the old content or
/// the new, never part of it.
pub fn write_atomic(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let stem = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = tmp_path(dir, &stem);
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// How much to ask the system for each entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    /// Type, ids, link count, allocated and logical size, times, flags.
    Basic,
    /// Basic plus each file's private size (`Entry::private`). On APFS this makes the
    /// kernel look up every file's extents and costs about twice the walk time, so only
    /// "what would deleting free" asks for it.
    Freed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

/// One directory entry, as much as the platform reports in its bulk listing.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
    /// Volume the entry lives on. For a mount point this is the volume underneath:
    /// check `mount_point`.
    pub dev: u64,
    /// File id (inode). 0 when unknown.
    pub ino: u64,
    /// Hard link count; 0 when the listing does not say (Windows bulk listings): such a file
    /// may be linked elsewhere, so sizes count it once per file id.
    pub nlink: u32,
    /// Bytes allocated on disk (what `du` counts).
    pub alloc: u64,
    /// Logical length.
    pub len: u64,
    /// Bytes only this file holds, i.e. what deleting it frees (APFS clones share blocks).
    pub private: Option<u64>,
    /// Transparently compressed (its private size is not reliable).
    pub compressed: bool,
    /// Modification and access times, seconds since the Unix epoch.
    pub mtime: i64,
    pub atime: i64,
    /// A directory where another volume is mounted.
    pub mount_point: bool,
    /// The entry is listed but its attributes could not be read.
    pub error: Option<i32>,
    /// A cloud file whose contents are not on this computer (OneDrive "online-only"):
    /// removing it frees nothing here, reading it would download it.
    pub online_only: bool,
    /// A directory the listing says holds no entries at all (APFS only; false when unknown).
    pub empty: bool,
}

impl Entry {
    fn empty(name: OsString) -> Self {
        Entry {
            name,
            kind: Kind::Other,
            dev: 0,
            ino: 0,
            nlink: 1,
            alloc: 0,
            len: 0,
            private: None,
            compressed: false,
            mtime: 0,
            atime: 0,
            mount_point: false,
            error: None,
            online_only: false,
            empty: false,
        }
    }

    /// Bytes deleting this file would free: its private size when the volume knows it
    /// and the file is not compressed, never more than what it occupies.
    pub fn freed(&self) -> u64 {
        match self.private {
            Some(p) if !self.compressed => p.min(self.alloc),
            _ => self.alloc,
        }
    }
}

/// Calls `visit` for every entry of the directory `dir` (not recursive, no `.`/`..`).
pub fn read_dir(dir: &Path, detail: Detail, visit: &mut dyn FnMut(&Entry)) -> io::Result<()> {
    read_dir_cancellable(dir, detail, &AtomicBool::new(false), visit)
}

/// `read_dir` that stops between bulk batches once `cancel` is set, so a directory with
/// millions of entries does not hold up a cancelled walk. Stopping returns
/// `ErrorKind::Interrupted` (the listing is partial: never cache it as complete).
pub fn read_dir_cancellable(
    dir: &Path,
    detail: Detail,
    cancel: &AtomicBool,
    visit: &mut dyn FnMut(&Entry),
) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        match mac::read_dir(dir, detail, cancel, visit) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
            other => return other,
        }
    }
    #[cfg(windows)]
    // only the scan's plain listing: Freed asks for details the table does not hold
    if detail == Detail::Basic && win_mft::read_dir(dir, visit).is_some() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let _ = detail;
        match win::read_dir(dir, cancel, visit) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
            other => return other,
        }
    }
    // ponytail: the portable fallback lists in one go, no cancel check (fallback volumes only)
    let _ = (detail, cancel);
    portable::read_dir(dir, visit)
}

/// The `read_dir` + `lstat` listing, for comparing against the bulk one in tests.
#[doc(hidden)]
pub fn read_dir_portable(dir: &Path, visit: &mut dyn FnMut(&Entry)) -> io::Result<()> {
    portable::read_dir(dir, visit)
}

/// The entry for `path` itself, without following a final symlink.
pub fn stat(path: &Path, detail: Detail) -> io::Result<Entry> {
    #[cfg(target_os = "macos")]
    {
        match mac::stat(path, detail) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
            other => return other,
        }
    }
    #[cfg(windows)]
    {
        let _ = detail;
        win::stat(path)
    }
    #[cfg(not(windows))]
    {
        let _ = detail;
        portable::stat(path)
    }
}

/// Keeps the volume's file table loaded while a whole-drive scan runs (Windows, elevated, NTFS);
/// a no-op everywhere else. Hold it for the duration of the scan.
#[must_use]
pub struct MftSession {
    #[cfg(windows)]
    letter: Option<char>,
}

/// Loads the NTFS file table when `root` is a whole drive, so the walk below it lists from
/// memory instead of reading every directory. Loading stops early once `cancel` is set.
pub fn mft_session(root: &Path, cancel: &AtomicBool) -> MftSession {
    #[cfg(windows)]
    {
        MftSession { letter: win_mft::acquire(root, cancel) }
    }
    #[cfg(not(windows))]
    {
        let _ = (root, cancel);
        MftSession {}
    }
}

#[cfg(windows)]
impl Drop for MftSession {
    fn drop(&mut self) {
        if let Some(l) = self.letter {
            win_mft::release(l);
        }
    }
}
