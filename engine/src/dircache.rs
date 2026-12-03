//! Space Lens directory cache: what each directory's own entries added up to when it was
//! last read, keyed by (volume, file id) and checked against FSEvents or the directory's mtime.
//!
//! A re-scan takes a known directory from its record instead of listing it, and its
//! subdirectories (name, size, file id) come from the record too. Two ways to know that a
//! record still holds:
//!
//! 1. FSEvents (macOS) or the NTFS change journal (Windows, `usn.rs`, no administrator
//!    rights needed; it names the changed folders by file id, so no stat is needed to
//!    map them, and a window of `VOUCHED_AGE` applies).
//!    On FSEvents, a scan notes the event id at its start in every record it writes,
//!    and each volume's event store UUID in a side file. The next scan replays the history
//!    of its roots since the oldest such id (`fsevents.rs`) and stats each directory the
//!    events name. FSEvents reports any change to a directory's entries, a file written in
//!    place included, as that directory; so a record no later event names is trusted
//!    *without a stat* (a repeat scan becomes table lookups) for `VOUCHED_AGE`, and one an
//!    event names is read again whatever its mtime.
//! 2. Otherwise (Windows on a volume without a journal, or when it was lost; macOS when the history broke: dropped events, wrapped ids, a
//!    subtree to rescan, a mount, a volume whose event store changed, no stored id), the
//!    directory is stat-ed and its mtime compared. That covers entries added, removed or
//!    renamed, but NOT a file growing or shrinking in place (a log, a database, a VM disk):
//!    such a record is trusted for `MAX_AGE` only, and within that window a file that grew
//!    in place in an otherwise unchanged directory shows its old size.
//!
//! Limits of (1): events name paths, so a directory whose contents changed and which was
//! then renamed while another directory took its old path, all since the last scan, is
//! missed until `VOUCHED_AGE`. History the system purged early (it keeps days of it unless
//! the disk is nearly full) is not detected. The replay runs in the background after the
//! cache is read (tens to hundreds of ms); until it is in, records go by the mtime rule.
//!
//! That is acceptable for Space Lens, whose sizes are informational and which re-reads
//! everything at least every `VOUCHED_AGE`. It is not used for System Junk or `size`: those
//! sizes decide what is offered for removal (`clean.rs` drops items sized 0), and
//! "what deleting frees" (APFS private size) changes without any mtime changing.
//!
//! Memory: a whole startup disk is several hundred thousand directories, so the records
//! live in one sorted table (fixed-size rows, names and sizes in shared buffers, looked
//! up by binary search) and the file is read and written one line per directory.
//!
//! mtimes have one-second resolution here, so a directory modified in the second it was
//! read could change again unseen: such "hot" directories are not recorded.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Seconds a record is trusted on its mtime alone (bounds how stale an in-place file
/// growth can be).
pub const MAX_AGE: i64 = 3600;
/// Seconds a record FSEvents vouches for is trusted; past that it is read again anyway.
///
/// Windows: shorter, as NTFS posts the changes of a file that is still open only when it
/// closes (`usn.rs`), so a growing log or database can look unchanged for a while.
pub const VOUCHED_AGE: i64 = if cfg!(windows) { 3600 } else { 24 * 3600 };
/// Seconds a record is kept in the file.
const KEPT: i64 = if cfg!(any(target_os = "macos", windows)) {
    VOUCHED_AGE
} else {
    MAX_AGE
};

/// One directory as read in a scan (and one line of the cache file).
#[derive(Clone, Debug, Default)]
pub struct Rec {
    pub dev: u64,
    pub ino: u64,
    pub mtime: i64,
    /// When it was read, seconds since the epoch
    pub at: i64,
    /// FSEvents id at the start of the scan that read it (0: none)
    pub ev: u64,
    /// Allocated bytes and number of its non-directory entries; `bytes` leaves out the
    /// hard-linked ones, which are in `links`
    pub bytes: u64,
    pub files: u64,
    /// Files whose link count is not 1 (or unknown): (dev, ino, allocated)
    pub links: Vec<(u64, u64, u64)>,
    /// Subdirectories, mount points excluded: their names joined by NUL (which no name
    /// contains), and their (allocated, file id) in the same order
    pub names: String,
    pub subs: Vec<(u64, u64)>,
}

impl Rec {
    pub fn add_dir(&mut self, name: &str, alloc: u64, ino: u64) {
        if !self.subs.is_empty() {
            self.names.push('\0');
        }
        self.names.push_str(name);
        self.subs.push((alloc, ino));
    }
}

/// A row of the table: the record's numbers and where its parts are in the buffers. Kept
/// small, as a whole disk has a million of them: `dev` is an index into `Table::devs`, the
/// number of subdirectories is the number of names (`names` joined by NUL), and the
/// numbers that cannot reach 2^32 are 32 bits.
#[derive(Clone, Copy)]
struct Row {
    ino: u64,
    mtime: i64,
    ev: u64,
    bytes: u64,
    dev: u32,
    at: u32,
    files: u32,
    /// start in `Table::names`, and its length
    names: u32,
    names_len: u32,
    /// start in `Table::subs`
    subs: u32,
    /// start in `Table::links`, and the number of links
    links: u32,
    links_len: u32,
}

/// The records of a cache file, sorted by (dev, ino).
#[derive(Default)]
pub struct Table {
    /// records in the file, superseded and expired ones included
    read: usize,
    rows: Vec<Row>,
    /// the volumes the rows are on
    devs: Vec<u64>,
    names: String,
    subs: Vec<(u64, u64)>,
    links: Vec<(u64, u64, u64)>,
}

/// A table as one scan uses it: the records, shared by the scans that follow one another
/// (`shared`), and what FSEvents says about them for this scan's roots.
pub struct Cache {
    table: Arc<Table>,
    /// Set once the FSEvents history is replayed (`None`: it cannot tell); until then
    /// the mtime rule decides
    pub history: OnceLock<Option<History>>,
}

/// What the FSEvents history says since the records were read.
#[derive(Default)]
pub struct History {
    /// Volumes whose history was replayed without a break: dev -> the first event id its
    /// current event store vouches from
    since: HashMap<u64, u64>,
    /// Directories named by an event in that history: (dev, ino) -> its last event id
    changed: HashMap<(u64, u64), u64>,
}

/// A record as the table holds it.
pub struct View<'a> {
    pub files: u64,
    pub bytes: u64,
    pub links: &'a [(u64, u64, u64)],
    mtime: i64,
    at: i64,
    ev: u64,
    names: &'a str,
    subs: &'a [(u64, u64)],
}

impl View<'_> {
    pub fn usable(&self, mtime: i64, now: i64) -> bool {
        self.mtime == mtime && now - self.at < MAX_AGE
    }

    /// (name, allocated, file id) of each subdirectory.
    pub fn dirs(&self) -> impl Iterator<Item = (&str, u64, u64)> {
        let names = (!self.subs.is_empty())
            .then(|| self.names.split('\0'))
            .into_iter()
            .flatten();
        names.zip(self.subs).map(|(n, &(a, i))| (n, a, i))
    }
}

impl From<Vec<Rec>> for Table {
    fn from(recs: Vec<Rec>) -> Table {
        let mut t = Table::default();
        for r in &recs {
            t.push(r);
        }
        t
    }
}

impl Cache {
    pub fn new(table: Table) -> Arc<Cache> {
        Arc::new(Cache {
            table: Arc::new(table),
            history: OnceLock::new(),
        })
    }

    pub fn get(&self, key: (u64, u64)) -> Option<View<'_>> {
        self.table.get(key)
    }

    /// What FSEvents says about record `v` of directory `key` (whose `mtime` may be known):
    /// `Some(true)` nothing changed in it since it was read, `Some(false)` read it again
    /// (changed, or too old), `None` no usable history (the mtime rule decides).
    pub fn vouched(&self, key: (u64, u64), v: &View, mtime: Option<i64>, now: i64) -> Option<bool> {
        let h = self.history.get()?.as_ref()?;
        let since = *h.since.get(&key.0)?;
        if v.ev == 0 || v.ev < since {
            return None;
        }
        let changed =
            h.changed.get(&key).is_some_and(|&id| id > v.ev) || mtime.is_some_and(|m| m != v.mtime);
        Some(!changed && now - v.at < VOUCHED_AGE)
    }
}

impl Table {
    pub(crate) fn push(&mut self, r: &Rec) {
        self.push_parts(&r.parts());
    }

    /// Adds a record; one the compact row cannot hold is left out (it is read again).
    fn push_parts(&mut self, p: &Parts) {
        let [dev, ino, mtime, at, ev, bytes, files] = p.nums;
        let subs_ok = p.subs.len() == subs_in(p.names);
        let small = |n: usize| u32::try_from(n).ok();
        let (Some(files), Some(names), Some(names_len), Some(subs), Some(links), Some(links_len), true) = (
            u32::try_from(files).ok(),
            small(self.names.len()),
            small(p.names.len()),
            small(self.subs.len()),
            small(self.links.len()),
            small(p.links.len()),
            subs_ok && self.names.len() + p.names.len() < u32::MAX as usize,
        ) else {
            return;
        };
        let dev = match self.devs.iter().position(|&d| d == dev) {
            Some(i) => i,
            None => {
                self.devs.push(dev);
                self.devs.len() - 1
            }
        };
        self.rows.push(Row {
            ino,
            mtime: mtime as i64,
            ev,
            bytes,
            dev: dev as u32,
            at: (at as i64).clamp(0, i64::from(u32::MAX)) as u32,
            files,
            names,
            names_len,
            subs,
            links,
            links_len,
        });
        self.names.push_str(p.names);
        self.subs.extend_from_slice(p.subs);
        self.links.extend_from_slice(p.links);
    }

    fn dev(&self, r: &Row) -> u64 {
        self.devs[r.dev as usize]
    }

    fn view(&self, row: &Row) -> View<'_> {
        let names = &self.names[row.names as usize..(row.names + row.names_len) as usize];
        let subs = row.subs as usize..row.subs as usize + subs_in(names);
        let links = row.links as usize..(row.links + row.links_len) as usize;
        View {
            files: u64::from(row.files),
            bytes: row.bytes,
            links: &self.links[links],
            mtime: row.mtime,
            at: i64::from(row.at),
            ev: row.ev,
            names,
            subs: &self.subs[subs],
        }
    }

    pub fn get(&self, key: (u64, u64)) -> Option<View<'_>> {
        let i = self
            .rows
            .binary_search_by_key(&key, |r| (self.devs[r.dev as usize], r.ino))
            .ok()?;
        Some(self.view(&self.rows[i]))
    }

    /// Sorts the rows by (dev, ino). They were pushed in file order (appended records
    /// last); a stable sort keeps that order among equal keys, and the last one of each key
    /// wins.
    fn settle(&mut self) {
        let devs = &self.devs;
        self.rows.reverse();
        self.rows.sort_by_key(|r| (devs[r.dev as usize], r.ino));
        self.rows.dedup_by_key(|r| (devs[r.dev as usize], r.ino));
        self.rows.shrink_to_fit();
        self.names.shrink_to_fit();
        self.subs.shrink_to_fit();
        self.links.shrink_to_fit();
    }

    pub(crate) fn finish(mut self) -> Table {
        self.settle();
        self
    }

    /// Adds the records of a scan just appended to the file, which supersede the same
    /// directories' older ones.
    fn absorb(&mut self, found: &Table) {
        for r in &found.rows {
            self.push_parts(&found.parts(r));
        }
        self.read += found.rows.len();
        self.settle();
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// Subdirectories in `names` (joined by NUL).
fn subs_in(names: &str) -> usize {
    if names.is_empty() {
        0
    } else {
        names.bytes().filter(|&b| b == 0).count() + 1
    }
}

/// Cache folders a `store` of this process is writing to: `read` cuts a damaged tail only
/// when none is. ponytail: in-process only; another process appending at once is caught
/// by the size check alone.
static WRITING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Marks `dir` as being written until dropped.
struct Writing(PathBuf);

impl Writing {
    fn start(dir: &Path) -> Writing {
        writing().push(dir.to_path_buf());
        Writing(dir.to_path_buf())
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        let mut w = writing();
        if let Some(i) = w.iter().position(|d| *d == self.0) {
            w.swap_remove(i);
        }
    }
}

fn writing() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    WRITING.lock().unwrap_or_else(|p| p.into_inner())
}

fn file(dir: &Path) -> PathBuf {
    dir.join("space-dirs-v6.bin")
}

/// Per volume: dev, event store UUID, first event id records on it may rely on.
#[cfg(any(target_os = "macos", windows))]
fn volumes_file(dir: &Path) -> PathBuf {
    dir.join("space-dirs-v5.vol")
}

#[cfg(any(target_os = "macos", windows))]
fn read_volumes(dir: &Path) -> HashMap<u64, (u128, u64)> {
    let bytes = std::fs::read(volumes_file(dir)).unwrap_or_default();
    bytes
        .as_chunks::<32>()
        .0
        .iter()
        .map(|c| {
            let n = |i: usize| u64::from_le_bytes(c[i..i + 8].try_into().unwrap());
            let uuid = u128::from_le_bytes(c[8..24].try_into().unwrap());
            (n(0), (uuid, n(24)))
        })
        .collect()
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// The file: records one after another in a small binary layout (a whole disk is tens of
// MB; JSON took seconds to read). New records are appended; a later record of the same
// directory wins; the file is rewritten when appends make up a large part of it.

/// A record's parts, borrowed: from a `Rec` or from a row of a `Table`.
struct Parts<'a> {
    nums: [u64; 7],
    names: &'a str,
    subs: &'a [(u64, u64)],
    links: &'a [(u64, u64, u64)],
}

impl Rec {
    fn parts(&self) -> Parts<'_> {
        Parts {
            nums: [
                self.dev,
                self.ino,
                self.mtime as u64,
                self.at as u64,
                self.ev,
                self.bytes,
                self.files,
            ],
            names: &self.names,
            subs: &self.subs,
            links: &self.links,
        }
    }
}

impl Table {
    fn parts(&self, r: &Row) -> Parts<'_> {
        let v = self.view(r);
        Parts {
            nums: [
                self.dev(r),
                r.ino,
                r.mtime as u64,
                u64::from(r.at),
                r.ev,
                r.bytes,
                u64::from(r.files),
            ],
            names: v.names,
            subs: v.subs,
            links: v.links,
        }
    }
}

/// LEB128: 7 bits per byte, so the small numbers of a record take a byte or two.
fn varint(out: &mut impl Write, mut n: u64) -> std::io::Result<()> {
    while n >= 0x80 {
        out.write_all(&[n as u8 | 0x80])?;
        n >>= 7;
    }
    out.write_all(&[n as u8])
}

fn unvarint(input: &mut impl Read, left: &mut u64) -> std::io::Result<u64> {
    let (mut n, mut shift) = (0u64, 0);
    loop {
        let mut b = [0u8];
        if *left == 0 || shift > 63 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        input.read_exact(&mut b)?;
        *left -= 1;
        n |= u64::from(b[0] & 0x7F) << shift;
        if b[0] < 0x80 {
            return Ok(n);
        }
        shift += 7;
    }
}

fn put(out: &mut impl Write, r: &Parts) -> std::io::Result<()> {
    for n in r.nums {
        varint(out, n)?;
    }
    for n in [r.names.len(), r.subs.len(), r.links.len()] {
        varint(out, n as u64)?;
    }
    out.write_all(r.names.as_bytes())?;
    for &(a, i) in r.subs {
        varint(out, a)?;
        varint(out, i)?;
    }
    for &(d, i, a) in r.links {
        varint(out, d)?;
        varint(out, i)?;
        varint(out, a)?;
    }
    Ok(())
}

/// One record, or an error at the end of the file or on a damaged record: a record cut
/// short by a crash mid-append, or lengths that do not fit in the `left` bytes of the file
/// (never trusted for an allocation: every entry takes at least a byte).
fn get(input: &mut impl Read, whole: &mut u64) -> std::io::Result<Rec> {
    // `whole` is only used up by a record that is read entirely (a damaged tail is cut off
    // where the last good record ended)
    let mut rest = *whole;
    let left = &mut rest;
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let mut nums = [0u64; 7];
    for n in &mut nums {
        *n = unvarint(input, left)?;
    }
    let (names_len, subs_len, links_len) = (
        unvarint(input, left)?,
        unvarint(input, left)?,
        unvarint(input, left)?,
    );
    if names_len
        .saturating_add(subs_len.saturating_mul(2))
        .saturating_add(links_len.saturating_mul(3))
        > *left
    {
        return Err(bad());
    }
    let mut names = vec![0u8; names_len as usize];
    input.read_exact(&mut names)?;
    *left -= names_len;
    let mut subs = Vec::with_capacity(subs_len as usize);
    for _ in 0..subs_len {
        subs.push((unvarint(input, left)?, unvarint(input, left)?));
    }
    let mut links = Vec::with_capacity(links_len as usize);
    for _ in 0..links_len {
        links.push((
            unvarint(input, left)?,
            unvarint(input, left)?,
            unvarint(input, left)?,
        ));
    }
    let names = String::from_utf8(names).map_err(|_| bad())?;
    let count = if subs.is_empty() {
        0
    } else {
        names.split('\0').count()
    };
    // a subdirectory name is joined to its parent's path: one that is not a single plain
    // component (a forged or damaged file) could point the scan elsewhere
    let plain = |n: &str| {
        !(n.is_empty()
            || n == "."
            || n == ".."
            || n.contains('/')
            || cfg!(windows) && n.contains('\\'))
    };
    if count != subs.len() || !subs.is_empty() && !names.split('\0').all(plain) {
        return Err(bad());
    }
    *whole = rest;
    Ok(Rec {
        dev: nums[0],
        ino: nums[1],
        mtime: nums[2] as i64,
        at: nums[3] as i64,
        ev: nums[4],
        bytes: nums[5],
        files: nums[6],
        names,
        subs,
        links,
    })
}

use std::io::Read;
use std::sync::atomic::Ordering;

/// The last table read or saved in this process, kept for the scans that follow (opening
/// folders one after another would read a whole-disk cache again and again, tens of MB
/// each, and the allocator keeps what it gave back). Dropped after `IDLE`.
struct Shared {
    dir: PathBuf,
    /// the file's length and modification time the table matches
    file: Option<(u64, std::time::SystemTime)>,
    table: Arc<Table>,
    used: std::time::Instant,
}

const IDLE: std::time::Duration = std::time::Duration::from_secs(90);

static SHARED: std::sync::Mutex<Option<Shared>> = std::sync::Mutex::new(None);
static REAPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn shared_lock() -> std::sync::MutexGuard<'static, Option<Shared>> {
    SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

fn file_id(dir: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(file(dir)).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// The shared table, if it is of `dir` and the file is as it left it.
fn shared(dir: &Path) -> Option<Arc<Table>> {
    let mut g = shared_lock();
    let s = g.as_mut()?;
    if s.dir != dir || s.file.is_none() || s.file != file_id(dir) {
        return None;
    }
    s.used = std::time::Instant::now();
    Some(s.table.clone())
}

/// Keeps `table`, which matches the file now, for the next scan.
fn share(dir: &Path, table: Arc<Table>) {
    let mut g = shared_lock();
    *g = Some(Shared {
        dir: dir.to_path_buf(),
        file: file_id(dir),
        table,
        used: std::time::Instant::now(),
    });
    if !REAPER.swap(true, Ordering::Relaxed) {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(IDLE / 3);
                let mut g = shared_lock();
                if g.as_ref().is_none_or(|s| s.used.elapsed() >= IDLE) {
                    *g = None;
                    REAPER.store(false, Ordering::Relaxed);
                    return;
                }
            }
        });
    }
}

/// Takes the shared table of `dir` away from the others (it will be changed); `None` if
/// there is none or it is of another folder.
fn take_shared(dir: &Path) -> Option<Arc<Table>> {
    let mut g = shared_lock();
    if g.as_ref()?.dir != dir {
        return None;
    }
    g.take().map(|s| s.table)
}

/// Reads the records kept in `dir` on another thread (or takes the shared ones), then
/// (macOS, Windows) replays the change history of `roots`: a small folder is listed before
/// a whole-disk cache could be read, so the scan starts at once and uses the cache from the
/// moment it is there, with the mtime rule until the history is in.
pub fn load_in_background(dir: &Path, roots: Vec<PathBuf>) -> Arc<OnceLock<Arc<Cache>>> {
    let slot = Arc::new(OnceLock::new());
    let (dir, fill) = (dir.to_path_buf(), slot.clone());
    std::thread::spawn(move || {
        crate::fs::walk::background();
        // one table is read at a time, and a read nobody waits for any more (the scan is
        // done and let go of the slot) is dropped
        static READING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = READING.lock().unwrap_or_else(|p| p.into_inner());
        let gone = || Arc::strong_count(&fill) == 1;
        let table = match shared(&dir) {
            Some(t) => t,
            None => {
                let Some(t) = read_until(&dir, &gone).filter(|_| !gone()) else {
                    return;
                };
                let t = Arc::new(t);
                share(&dir, t.clone());
                t
            }
        };
        let cache = Arc::new(Cache {
            table,
            history: OnceLock::new(),
        });
        let _ = fill.set(cache.clone());
        #[cfg(any(target_os = "macos", windows))]
        let history = cache.table.replay(&dir, &roots);
        #[cfg(not(any(target_os = "macos", windows)))]
        let history = None;
        drop(roots);
        let _ = cache.history.set(history);
    });
    slot
}

/// Where each volume's change log stood when a scan started: the position its records
/// carry in `ev`, so the next scan asks what changed after it.
#[derive(Default)]
pub struct Marks {
    /// FSEvents ids are global to the machine
    #[cfg(target_os = "macos")]
    id: u64,
    /// per volume (dev): the journal's next position, and the journal's id
    #[cfg(windows)]
    vols: HashMap<u64, (u64, u64)>,
}

impl Marks {
    /// Taken before anything is read: changes after it are replayed by the next scan.
    pub fn start(roots: &[PathBuf]) -> Marks {
        #[cfg(target_os = "macos")]
        {
            let _ = roots;
            Marks {
                id: crate::fsevents::current_id(),
            }
        }
        #[cfg(windows)]
        {
            let mut vols = HashMap::new();
            for root in roots {
                let (Ok(e), Some(j)) = (
                    crate::fs::stat(root, crate::fs::Detail::Basic),
                    crate::usn::query(root),
                ) else {
                    continue;
                };
                vols.entry(e.dev).or_insert((j.next.max(0) as u64, j.id));
            }
            Marks { vols }
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = roots;
            Marks::default()
        }
    }

    /// The position for records on volume `dev` (0: none, the mtime rule decides).
    pub fn ev(&self, dev: u64) -> u64 {
        #[cfg(target_os = "macos")]
        {
            let _ = dev;
            self.id
        }
        #[cfg(windows)]
        {
            self.vols.get(&dev).map_or(0, |v| v.0)
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = dev;
            0
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    fn volume(&self, dev: u64) -> Option<u128> {
        #[cfg(target_os = "macos")]
        {
            let _ = self;
            crate::fsevents::volume_uuid(dev)
        }
        #[cfg(windows)]
        {
            self.vols.get(&dev).map(|v| u128::from(v.1))
        }
    }
}

#[cfg(windows)]
impl Table {
    /// The journal's changes of the volumes of `roots` since the oldest record that can rely
    /// on them; `None` when no volume can say.
    fn replay(&self, dir: &Path, roots: &[PathBuf]) -> Option<History> {
        // more changed folders than this: listing them one by one is no cheaper than a scan
        const MAX_FOLDERS: usize = 200_000;
        let saved = read_volumes(dir);
        let (mut since, mut changed) = (HashMap::new(), HashMap::new());
        for root in roots {
            let Ok(e) = crate::fs::stat(root, crate::fs::Detail::Basic) else {
                continue;
            };
            let dev = e.dev;
            let Some(&(id, s)) = saved.get(&dev).filter(|_| !since.contains_key(&dev)) else {
                continue;
            };
            // a journal deleted and created again has another id: nothing saved holds
            let Ok(id) = u64::try_from(id) else { continue };
            if crate::usn::query(root).is_none_or(|j| j.id != id) {
                continue;
            }
            let Some(from) = self
                .rows
                .iter()
                .filter(|r| self.dev(r) == dev && r.ev > 0 && r.ev >= s)
                .map(|r| r.ev)
                .min()
            else {
                continue;
            };
            if let crate::usn::Changes::Folders(f) =
                crate::usn::changes(root, id, from as i64, MAX_FOLDERS)
            {
                since.insert(dev, s);
                for (folder, usn) in f {
                    // +1: a change at the very position a scan started at is after it
                    changed.insert((dev, folder), usn.max(0) as u64 + 1);
                }
            }
        }
        (!since.is_empty()).then_some(History { since, changed })
    }
}

#[cfg(target_os = "macos")]
impl Table {
    /// The history of `roots` since the oldest record that can rely on it; `None` when
    /// it broke or no record can.
    fn replay(&self, dir: &Path, roots: &[PathBuf]) -> Option<History> {
        let devs: Vec<u64> = roots
            .iter()
            .filter_map(|r| crate::fs::stat(r, crate::fs::Detail::Basic).ok())
            .map(|e| e.dev)
            .collect();
        let since: HashMap<u64, u64> = read_volumes(dir)
            .into_iter()
            .filter(|(dev, (uuid, _))| {
                devs.contains(dev) && crate::fsevents::volume_uuid(*dev) == Some(*uuid)
            })
            .map(|(dev, (_, since))| (dev, since))
            .collect();
        let from = self
            .rows
            .iter()
            .filter(|r| r.ev > 0 && since.get(&self.dev(r)).is_some_and(|&s| r.ev >= s))
            .map(|r| r.ev)
            .min()?;
        let events = crate::fsevents::changes(roots, from, &dir.join("space-dirs-v5.sync"))?;
        let mut paths: HashMap<PathBuf, u64> = HashMap::new();
        for (path, id) in events {
            let last = paths.entry(path).or_default();
            *last = (*last).max(id);
        }
        let mut changed = HashMap::new();
        for (path, id) in paths {
            // gone: nothing to drop (its parent changed too)
            if let Ok(e) = crate::fs::stat(&path, crate::fs::Detail::Basic) {
                let last: &mut u64 = changed.entry((e.dev, e.ino)).or_default();
                *last = (*last).max(id);
            }
        }
        Some(History { since, changed })
    }
}

/// The records kept in `dir`.
pub fn read(dir: &Path) -> Table {
    read_until(dir, &|| false).unwrap_or_default()
}

/// `read`, given up (`None`) as soon as `stop` says nobody waits for the records any more.
fn read_until(dir: &Path, stop: &dyn Fn() -> bool) -> Option<Table> {
    let now = now();
    let mut table = Table::default();
    if let Ok(f) = std::fs::File::open(file(dir)) {
        let size = f.metadata().map_or(0, |m| m.len());
        let mut left = size;
        let mut input = std::io::BufReader::with_capacity(1 << 20, f);
        while left > 0 {
            if table.read % 4096 == 0 && stop() {
                return None;
            }
            let Ok(r) = get(&mut input, &mut left) else {
                // damaged tail (a crash mid-append): cut it off, so appends land after
                // the last good record instead of behind the damage. Not while a store of
                // this process writes, nor if the file grew since (an append may be what
                // looked damaged).
                let w = writing();
                if !w.iter().any(|d| d == dir)
                    && let Ok(f) = std::fs::OpenOptions::new().write(true).open(file(dir))
                    && f.metadata().is_ok_and(|m| m.len() == size)
                {
                    let _ = f.set_len(size - left); // under the lock: no store starts meanwhile
                }
                drop(w);
                break;
            };
            table.read += 1;
            if now - r.at < KEPT {
                table.push(&r);
            }
        }
    }
    Some(table.finish())
}

/// Saves the records of a scan. `old` is the cache as read for that scan, if the read
/// finished (if not, nothing is saved). Few new records in a file that is not mostly
/// superseded records are appended; otherwise the file is rewritten with only what is
/// still fresh. The table that matches the file afterwards is kept for the next scan.
pub fn store(dir: &Path, old: Option<Arc<Cache>>, found: impl Into<Table>, marks: &Marks) {
    // rows packed as the scan pushed them; `finish` sorts them by (dev, ino)
    let mut found: Table = found.into().finish();
    if found.is_empty() || std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let _writing = Writing::start(dir);
    // (dev, the scan's event id) of what is saved
    #[cfg(any(target_os = "macos", windows))]
    let found_devs: Vec<(u64, u64)> = {
        let mut v: Vec<(u64, u64)> = found.rows.iter().map(|r| (found.dev(r), r.ev)).collect();
        v.sort_unstable();
        v.dedup_by_key(|d| d.0);
        v
    };
    let path = file(dir);
    let appending = match &old {
        // the background read has not finished (a quick scan): appending now could race
        // with it, and a quick scan's few folders are not worth it
        None if path.exists() => return,
        None => false,
        Some(c) => {
            let t = &c.table;
            found.rows.len() * 4 < t.rows.len() && t.read < t.rows.len() * 2
        }
    };
    // the table of the file as rewritten
    let mut rewritten: Option<Table> = None;
    let result = if appending {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|f| {
                let mut out = std::io::BufWriter::new(f);
                found
                    .rows
                    .iter()
                    .try_for_each(|r| put(&mut out, &found.parts(r)))?;
                out.flush()
            })
    } else {
        let now = now();
        // what the file keeps of the old records: those this scan did not read again
        let keep: Vec<usize> = old.as_ref().map_or_else(Vec::new, |c| {
            (0..c.table.rows.len())
                .filter(|&i| {
                    let row = &c.table.rows[i];
                    found.get((c.table.dev(row), row.ino)).is_none() && now - i64::from(row.at) < KEPT
                })
                .collect()
        });
        let mut merged = std::mem::take(&mut found);
        if let Some(c) = &old {
            for i in keep {
                merged.push_parts(&c.table.parts(&c.table.rows[i]));
            }
        }
        merged.read = merged.rows.len();
        merged.settle();
        let tmp = crate::fs::tmp_path(dir, "space-dirs");
        let written = (|| -> std::io::Result<()> {
            let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            for r in &merged.rows {
                put(&mut out, &merged.parts(r))?;
            }
            out.flush()
        })();
        rewritten = Some(merged);
        written
            .and_then(|()| std::fs::rename(&tmp, &path))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
    };
    // the shared table follows the file (changed in place when no scan holds it)
    if result.is_err() {
        drop(take_shared(dir));
    } else if let Some(merged) = rewritten {
        share(dir, Arc::new(merged));
    } else {
        let mine = take_shared(dir);
        drop(old);
        if let Some(mut table) = mine
            && let Some(t) = Arc::get_mut(&mut table)
        {
            t.absorb(&found);
            share(dir, table);
        }
    }
    #[cfg(any(target_os = "macos", windows))]
    if result.is_ok() {
        store_volumes(dir, &found_devs, marks);
    }
    let _ = result;
    for older in [
        "space-dirs-v1.json",
        "space-dirs-v2.json",
        "space-dirs-v3.jsonl",
        "space-dirs-v4.bin",
        "space-dirs-v5.bin",
    ] {
        let _ = std::fs::remove_file(dir.join(older));
    }
}

/// Notes each volume's change log identity (macOS: event store UUID; Windows: journal id). A new one (or a first) vouches from the scan's
/// event id only: older records on it keep the mtime rule.
#[cfg(any(target_os = "macos", windows))]
fn store_volumes(dir: &Path, found: &[(u64, u64)], marks: &Marks) {
    let mut vols = read_volumes(dir);
    for &(dev, ev) in found {
        let Some(uuid) = marks.volume(dev).filter(|_| ev > 0) else {
            vols.remove(&dev);
            continue;
        };
        if vols.get(&dev).is_none_or(|v| v.0 != uuid) {
            vols.insert(dev, (uuid, ev));
        }
    }
    let mut bytes = Vec::with_capacity(vols.len() * 32);
    for (dev, (uuid, since)) in vols {
        bytes.extend_from_slice(&dev.to_le_bytes());
        bytes.extend_from_slice(&uuid.to_le_bytes());
        bytes.extend_from_slice(&since.to_le_bytes());
    }
    let _ = crate::fs::write_atomic(&volumes_file(dir), bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(ino: u64, bytes: u64) -> Rec {
        let mut r = Rec {
            dev: 1,
            ino,
            mtime: 5,
            at: now(),
            bytes,
            files: 1,
            ev: 42,
            ..Rec::default()
        };
        r.add_dir("a", 10, 1000);
        r.add_dir("b c", 20, 1001);
        r.links.push((1, 99, 7));
        r
    }

    #[test]
    fn appended_records_win_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("oc-dircache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        store(
            &dir,
            None,
            (1..=100).map(|i| rec(i, i)).collect::<Vec<_>>(),
            &Marks::default(),
        );
        let t = Cache::new(read(&dir));
        store(&dir, Some(t), vec![rec(7, 7000)], &Marks::default()); // few records: appended
        let t = read(&dir);
        assert_eq!(t.len(), 100);
        let v = t.get((1, 7)).unwrap();
        assert_eq!(v.bytes, 7000);
        assert_eq!(
            v.dirs().collect::<Vec<_>>(),
            vec![("a", 10, 1000), ("b c", 20, 1001)]
        );
        assert_eq!(v.links, &[(1, 99, 7)]);
        assert_eq!(v.ev, 42);
        assert_eq!(t.get((1, 8)).unwrap().bytes, 8);

        // a crash mid-append: a header promising more than the file holds, then garbage
        let path = file(&dir);
        let good = std::fs::metadata(&path).unwrap().len();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(&[0xFF; 70]).unwrap();
        drop(f);
        let t = read(&dir);
        assert_eq!(t.len(), 100, "the good records survive");
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            good,
            "the damaged tail is cut off"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_with_a_path_for_a_name_is_damaged() {
        for bad in ["../up", "a/b", "..", "."] {
            let mut r = rec(1, 1);
            r.add_dir(bad, 1, 2);
            let mut bytes = Vec::new();
            put(&mut bytes, &r.parts()).unwrap();
            let mut left = bytes.len() as u64;
            assert!(get(&mut bytes.as_slice(), &mut left).is_err(), "{bad}");
        }
        let mut bytes = Vec::new();
        put(&mut bytes, &rec(1, 1).parts()).unwrap();
        let mut left = bytes.len() as u64;
        assert!(get(&mut bytes.as_slice(), &mut left).is_ok());
    }

    #[test]
    fn a_table_takes_in_a_later_scan_and_keeps_rows_small() {
        assert_eq!(std::mem::size_of::<Row>(), 64);
        let mut t = Table::from(vec![rec(1, 1), rec(2, 2)]).finish();
        t.absorb(&Table::from(vec![rec(2, 20), rec(3, 3)]).finish());
        assert_eq!(t.len(), 3);
        assert_eq!(t.get((1, 2)).unwrap().bytes, 20, "the later record wins");
        assert_eq!(t.get((1, 3)).unwrap().bytes, 3);
        let v = t.get((1, 2)).unwrap();
        assert_eq!(v.dirs().count(), 2);
        assert!(t.get((2, 2)).is_none());
    }

    /// Records read at event 42 on volume 1, then FSEvents history in various states.
    #[test]
    fn fsevents_vouch_or_fall_back() {
        let mut t = Table::default();
        for ino in [7, 8] {
            t.push(&rec(ino, 1));
        }
        let mut old = rec(9, 1);
        old.at -= VOUCHED_AGE;
        t.push(&old);
        let mut t = Cache {
            table: Arc::new(t.finish()),
            history: OnceLock::new(),
        };
        let now = now();
        let ask = |t: &Cache, ino| t.vouched((1, ino), &t.get((1, ino)).unwrap(), None, now);
        let with = |t: &mut Cache, since: u64, changed: &[((u64, u64), u64)]| {
            t.history = OnceLock::new();
            let _ = t.history.set(Some(History {
                since: HashMap::from([(1, since)]),
                changed: changed.iter().copied().collect(),
            }));
        };

        // history not replayed yet, or broken (dropped, wrapped, rescan, missing id)
        assert_eq!(ask(&t, 7), None);
        let _ = t.history.set(None);
        assert_eq!(ask(&t, 7), None);
        // the volume's event store changed after the records were written: mtime rule
        with(&mut t, 50, &[]);
        assert_eq!(ask(&t, 7), None);

        // 8 changed after it was read, 7 before
        with(&mut t, 10, &[((1, 8), 43), ((1, 7), 40)]);
        assert_eq!(ask(&t, 7), Some(true), "no stat needed");
        assert_eq!(ask(&t, 8), Some(false), "read again whatever its mtime");
        assert_eq!(ask(&t, 9), Some(false), "past VOUCHED_AGE");
        let seven = t.get((1, 7)).unwrap();
        assert_eq!(
            t.vouched((1, 7), &seven, Some(6), now),
            Some(false),
            "listed mtime differs"
        );
        assert!(t.get((1, 7)).unwrap().usable(5, now));
    }
}
