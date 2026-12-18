//! Space Lens: what takes up space in a folder, or on the startup disk.
//!
//! One parallel walk sizes every child at once (each queued directory is tagged with the
//! child it belongs to), so the work spreads over all workers however uneven the
//! children are, and partial sizes can be shown while it runs: about every 200 ms a
//! `progress` listing carries the largest 200 children's sizes so far, "scanning" until its whole
//! subtree is read, then "complete" (or "partial").
//!
//! Repeat scans of unchanged directories come from `dircache` (see there for what that
//! can miss and for how long). A directory is stat-ed before it is read only when its ids
//! are not already known: its parent's listing carries them, and a record FSEvents
//! vouches for is used without any call.

use crate::dircache::{self, Rec};
use crate::fs::walk::{self, Queued, Seen, Visitor};
use crate::fs::{self, Detail, Entry, Kind};
use crate::size::Links;
use serde::Serialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub files: u64,
    pub is_dir: bool,
    /// "complete"; "partial" when part of it could not be read (size is a lower bound);
    /// "scanning" in a `progress` listing while its size is still growing
    pub scan_status: &'static str,
    /// A real item the user may act on. Overview rows (Home, Applications, System &
    /// other…) are summaries and must never be offered for removal.
    pub selectable: bool,
    /// Opaque identity/content stamp captured by the listing, not at removal time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trash_token: Option<String>,
    /// Stands for the many smaller files of the folder, listed as one row (`merge_small`).
    /// Its path is the folder itself; it can be neither opened nor removed.
    pub rest: bool,
    /// A folder a tool regenerates (`cleanable.rs`): worth highlighting, never removed for
    /// the user.
    pub cleanable: bool,
    /// Some of it could not be read for lack of permission (so Full Disk Access may add
    /// to it): `scan_status` is then "partial" too.
    pub denied: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Listing {
    pub path: Option<PathBuf>,
    pub overview: bool,
    pub entries: Vec<Item>,
    pub total_size: u64,
    pub total_files: u64,
    pub scan_status: &'static str,
    pub cancelled: bool,
}

/// A part to size: one child of the folder, or one root of the overview.
struct Part {
    name: String,
    path: PathBuf,
    is_dir: bool,
    /// Size known without walking (files, symlinks, mount points)
    fixed: u64,
    walk: bool,
    trash_token: Option<String>,
}

/// Sizes the children of `dir`, calling `progress` with partial results while it runs.
/// With `cache` (a directory), unchanged directories are taken from `dircache` there.
pub fn list(
    dir: &Path,
    cache: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Listing),
) -> io::Result<Listing> {
    list_filtered(dir, cache, cancel, progress, &crate::guard::ScanExclusions::default())
}

pub(crate) fn list_filtered(
    dir: &Path, cache: Option<&Path>, cancel: &AtomicBool, progress: &mut dyn FnMut(&Listing),
    policy: &crate::guard::ScanExclusions,
) -> io::Result<Listing> {
    policy.check_root(dir)?;
    // The MFT indexes the entire volume; aggregate cache records cannot subtract hidden
    // children. Neither may be read or populated during a filtered scan.
    let cache = cache.filter(|_| !policy.active());
    let _mft = (!policy.active()).then(|| fs::mft_session(dir, cancel));
    let links = Links::default();
    let mut parts = Vec::new();
    let blocked = policy.entry_filter(dir);
    fs::read_dir(dir, Detail::Basic, &mut |e: &Entry| {
        if blocked(e) { return; }
        let walk = e.kind == Kind::Dir && !e.mount_point && e.error.is_none();
        // a directory's own blocks count; a mount point is another volume (0); a hard-linked
        // file counts once
        let counted =
            walk || (e.kind != Kind::Dir && (e.nlink == 1 || links.first_time(e.dev, e.ino)));
        parts.push(Part {
            name: e.name.to_string_lossy().into_owned(),
            path: dir.join(&e.name),
            is_dir: e.kind == Kind::Dir,
            fixed: if counted { e.alloc } else { 0 },
            walk,
            trash_token: crate::guard::space_token(e),
        });
    })?;
    Ok(measure(
        Some(dir.to_path_buf()),
        false,
        parts,
        HashMap::new(),
        policy,
        links,
        cache,
        cancel,
        progress,
    ))
}

/// The startup disk at a glance: the big user and system areas, plus what the volume
/// uses outside them.
pub fn overview(
    cache: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Listing),
) -> io::Result<Listing> {
    overview_filtered(cache, cancel, progress, &crate::guard::ScanExclusions::default())
}

pub(crate) fn overview_filtered(
    cache: Option<&Path>, cancel: &AtomicBool, progress: &mut dyn FnMut(&Listing),
    policy: &crate::guard::ScanExclusions,
) -> io::Result<Listing> {
    let cache = cache.filter(|_| !policy.active());
    let mut parts = Vec::new();
    let mut skip: HashMap<PathBuf, Vec<OsString>> = HashMap::new();
    for (name, path) in overview_roots() {
        if !policy.blocks_root(&path) && fs::stat(&path, Detail::Basic).is_ok_and(|e| e.kind == Kind::Dir) {
            parts.push(Part {
                name,
                path,
                is_dir: true,
                fixed: 0,
                walk: true,
                trash_token: None,
            });
        }
    }
    // a root inside another root is sized once, as its own part
    for p in &parts {
        if let (Some(parent), Some(name)) = (p.path.parent(), p.path.file_name())
            && parts.iter().any(|q| q.path == parent)
        {
            skip.entry(parent.to_path_buf())
                .or_default()
                .push(name.to_os_string());
        }
    }
    let mut listing = measure(
        None,
        true,
        parts,
        skip,
        policy,
        Links::default(),
        cache,
        cancel,
        progress,
    );
    if !policy.active() && let Some(used) = volume_used(Path::new(&root_volume())) {
        let rest = used.saturating_sub(listing.total_size);
        if rest > 0 && !listing.cancelled {
            listing.entries.push(Item {
                name: "System & other".into(),
                path: PathBuf::from(root_volume()),
                size: rest,
                files: 0,
                is_dir: false,
                scan_status: "complete",
                selectable: false,
                trash_token: None,
                rest: false,
                cleanable: false,
                denied: false,
            });
            listing.total_size += rest;
            sort(&mut listing.entries);
        }
    }
    Ok(listing)
}

/// Tests: wait for the cache (and its FSEvents replay) before walking, so a small tree is
/// taken from it rather than read while it loads.
#[doc(hidden)]
pub static AWAIT_CACHE: AtomicBool = AtomicBool::new(false);

#[allow(clippy::too_many_arguments)]
fn measure(
    path: Option<PathBuf>,
    overview: bool,
    parts: Vec<Part>,
    skip: HashMap<PathBuf, Vec<OsString>>,
    policy: &crate::guard::ScanExclusions,
    links: Links,
    cache: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Listing),
) -> Listing {
    let watched: Vec<PathBuf> = match &path {
        Some(p) => vec![p.clone()],
        None => parts
            .iter()
            .filter(|p| p.walk)
            .map(|p| p.path.clone())
            .collect(),
    };
    // before anything is read: changes after these positions are replayed by the next scan
    let marks = cache.map_or_else(dircache::Marks::default, |_| {
        dircache::Marks::start(&watched)
    });
    let mut sizer = PartSizer {
        policy,
        left: parts
            .iter()
            .map(|p| AtomicU64::new(u64::from(p.walk)))
            .collect(),
        cache: cache.map(|c| dircache::load_in_background(c, watched)),
        marks,
        found: Mutex::new(dircache::Table::default()),
        now: dircache::now(),
        sizes: parts.iter().map(|p| AtomicU64::new(p.fixed)).collect(),
        files: parts
            .iter()
            .map(|p| AtomicU64::new(u64::from(!p.is_dir)))
            .collect(),
        partial: parts.iter().map(|_| AtomicBool::new(false)).collect(),
        denied: parts.iter().map(|_| AtomicBool::new(false)).collect(),
        links,
        skip,
        errors: Mutex::new(Vec::new()),
        defer: AtomicBool::new(true),
        late: Mutex::new(Vec::new()),
    };
    if AWAIT_CACHE.load(Ordering::Relaxed)
        && let Some(slot) = &sizer.cache
    {
        slot.wait().history.wait();
    }
    let roots: Vec<(PathBuf, u32)> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| p.walk)
        .map(|(i, p)| (p.path.clone(), i as u32))
        .collect();

    let snapshot = |done: bool| {
        let rows: Vec<Row> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| Row {
                i,
                name: &p.name,
                size: sizer.sizes[i].load(Ordering::Relaxed),
                files: sizer.files[i].load(Ordering::Relaxed),
                status: if sizer.partial[i].load(Ordering::Relaxed)
                    || (done && cancel.load(Ordering::Relaxed))
                {
                    "partial"
                } else if done || sizer.left[i].load(Ordering::Relaxed) == 0 {
                    "complete"
                } else {
                    "scanning"
                },
            })
            .filter(|r| !overview || r.size > 0)
            .collect();
        summarize(
            path.clone(),
            overview,
            rows,
            |r| {
                let p = &parts[r.i];
                let selectable = !overview && p.trash_token.is_some() && !protected(&p.path);
                Item {
                    name: p.name.clone(),
                    path: p.path.clone(),
                    size: r.size,
                    files: r.files,
                    is_dir: p.is_dir,
                    scan_status: r.status,
                    selectable,
                    trash_token: if selectable { p.trash_token.clone() } else { None },
                    rest: false,
                    cleanable: false,
                    denied: sizer.denied[r.i].load(Ordering::Relaxed),
                }
            },
            cancel.load(Ordering::Relaxed),
            done,
        )
    };

    std::thread::scope(|scope| {
        let walker = scope.spawn(|| {
            walk::background();
            let threads = walk::default_threads();
            walk::walk_tagged(roots, threads, Detail::Basic, cancel, &sizer);
            // the deferred folders, into the same rows (`left` still counts them)
            sizer.defer.store(false, Ordering::Relaxed);
            let late = std::mem::take(&mut *sizer.late.lock().unwrap());
            walk::walk_tagged(late, threads, Detail::Basic, cancel, &sizer);
        });
        let mut last = Instant::now();
        while !walker.is_finished() {
            std::thread::sleep(Duration::from_millis(20));
            if last.elapsed() >= Duration::from_millis(200) {
                progress(&snapshot(false));
                last = Instant::now();
            }
        }
    });
    let mut listing = snapshot(true);
    if !overview && let Some(dir) = &path {
        mark_cleanable(&mut listing.entries, policy);
        merge_small(dir, &mut listing.entries);
    }
    if let Some(dir) = cache {
        let old = sizer.cache.take().and_then(|c| c.get().cloned());
        dircache::store(dir, old, sizer.found.into_inner().unwrap(), &sizer.marks);
    }
    listing
}

/// Flags the folders of a finished listing that a tool regenerates. Before `merge_small`:
/// the project file that vouches for one (a small `package.json`) may be merged away.
fn mark_cleanable(entries: &mut [Item], policy: &crate::guard::ScanExclusions) {
    let names: std::collections::HashSet<String> = entries.iter().map(|e| e.name.clone()).collect();
    for e in entries.iter_mut().filter(|e| e.is_dir) {
        e.cleanable = crate::cleanable::is_cleanable_when(&e.path, &e.name, e.size,
            |m| names.contains(m), || !policy.blocks_root(&e.path.join("CACHEDIR.TAG")));
    }
}

/// Parts of the system the user cannot clean from here: SIP guards most of them, and
/// the rest (swap, system databases, caches the OS rebuilds) is not for hand removal.
#[cfg(target_os = "macos")]
fn protected(path: &Path) -> bool {
    ["/System", "/usr", "/bin", "/sbin", "/private", "/cores"]
        .iter()
        .any(|p| path.starts_with(p))
}

#[cfg(not(target_os = "macos"))]
fn protected(_path: &Path) -> bool {
    false
}

/// Files kept as rows of their own in a folder's listing (the biggest); the rest are one row.
const FILES_KEPT: usize = 300;
/// Fewer left over than this are not worth a row of their own.
const MERGE_MIN: usize = 50;

/// A folder with tens of thousands of files (a cache, `node_modules`) would be as many rows
/// to send, parse and draw, almost all of them a few KB. Keeps its folders and its biggest
/// `FILES_KEPT` files; the others become one "smaller files" row with their total size and
/// count. `entries` is sorted largest first, so the kept files are the leading ones.
fn merge_small(dir: &Path, entries: &mut Vec<Item>) {
    if entries.iter().filter(|e| !e.is_dir).count() < FILES_KEPT + MERGE_MIN {
        return;
    }
    let (mut kept, mut size, mut files, mut partial, mut denied) = (0, 0u64, 0u64, false, false);
    entries.retain(|e| {
        if e.is_dir {
            return true;
        }
        kept += 1;
        if kept <= FILES_KEPT {
            return true;
        }
        size += e.size;
        files += e.files;
        partial |= e.scan_status == "partial";
        denied |= e.denied;
        false
    });
    entries.push(Item {
        name: "smaller files".into(),
        path: dir.to_path_buf(),
        size,
        files,
        is_dir: false,
        scan_status: if partial { "partial" } else { "complete" },
        selectable: false,
                trash_token: None,
        rest: true,
        cleanable: false,
        denied,
    });
    sort(entries);
}

/// What a snapshot knows of one child without building its `Item` (names and paths are
/// cloned only for the rows that are shown).
struct Row<'a> {
    i: usize,
    name: &'a str,
    size: u64,
    files: u64,
    status: &'static str,
}

/// Totals and status always describe all children, even in a capped progress preview, which
/// builds only the largest 200 `Item`s: a folder with tens of thousands of children is
/// snapshotted five times a second.
fn summarize<'a>(
    path: Option<PathBuf>,
    overview: bool,
    mut rows: Vec<Row<'a>>,
    make: impl Fn(&Row<'a>) -> Item,
    cancelled: bool,
    done: bool,
) -> Listing {
    let total_size = rows.iter().map(|r| r.size).sum();
    let total_files = rows.iter().map(|r| r.files).sum();
    let scan_status = if rows.iter().any(|r| r.status == "partial") {
        "partial"
    } else if rows.iter().any(|r| r.status == "scanning") {
        "scanning"
    } else {
        "complete"
    };
    // largest first; equal sizes by name so the order is stable
    let order = |a: &Row, b: &Row| b.size.cmp(&a.size).then_with(|| a.name.cmp(b.name));
    if !done && rows.len() > 200 {
        rows.select_nth_unstable_by(199, order);
        rows.truncate(200);
    }
    rows.sort_by(order);
    Listing {
        path,
        overview,
        entries: rows.iter().map(make).collect(),
        total_size,
        total_files,
        scan_status,
        cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_caps_rows_but_keeps_full_totals_and_status() {
        let names: Vec<String> = (0..250).map(|i| format!("{i:03}")).collect();
        let rows = || {
            (0..250u64)
                .rev() // arrive unsorted
                .map(|i| Row {
                    i: i as usize,
                    name: &names[i as usize],
                    size: i,
                    files: 1,
                    status: if i == 0 { "partial" } else { "complete" },
                })
                .collect::<Vec<_>>()
        };
        let make = |r: &Row| Item {
            name: r.name.to_string(),
            path: PathBuf::from(format!("/{}", r.i)),
            size: r.size,
            files: r.files,
            is_dir: true,
            scan_status: r.status,
            selectable: true,
            trash_token: None,
            rest: false,
            cleanable: false,
            denied: false,
        };
        let progress = summarize(None, false, rows(), make, true, false);
        assert_eq!(progress.entries.len(), 200);
        assert_eq!(progress.entries.first().unwrap().size, 249);
        assert_eq!(progress.entries.last().unwrap().size, 50);
        assert_eq!(progress.total_size, (0..250).sum::<u64>());
        assert_eq!(progress.total_files, 250);
        assert_eq!(progress.scan_status, "partial");
        assert!(progress.cancelled);
        let final_listing = summarize(None, false, rows(), make, false, true);
        assert_eq!(final_listing.entries.len(), 250);
        assert_eq!(progress.total_size, final_listing.total_size);
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn item(name: String, size: u64, is_dir: bool) -> Item {
        Item {
            path: PathBuf::from(&name),
            name,
            size,
            files: 1,
            is_dir,
            scan_status: "complete",
            selectable: true,
            trash_token: None,
            rest: false,
            cleanable: false,
            denied: false,
        }
    }

    #[test]
    fn small_files_become_one_row_and_nothing_is_lost() {
        let mut v: Vec<Item> = (0..1000u64)
            .map(|i| item(format!("f{i}"), i, false))
            .collect();
        v.push(item("dir".into(), 1, true)); // a folder is never merged, however small
        sort(&mut v);
        let total: u64 = v.iter().map(|e| e.size).sum();
        merge_small(Path::new("/x"), &mut v);
        assert_eq!(
            v.iter().filter(|e| !e.is_dir && !e.rest).count(),
            FILES_KEPT
        );
        assert!(v.iter().any(|e| e.is_dir));
        let rest = v.iter().find(|e| e.rest).unwrap();
        assert_eq!(
            (rest.files, rest.selectable, rest.is_dir),
            (700, false, false)
        );
        assert_eq!(v.iter().map(|e| e.size).sum::<u64>(), total);
        // the biggest file is still listed, and the order stays largest first
        assert!(v.iter().any(|e| e.size == 999 && !e.rest));
        assert!(v.windows(2).all(|w| w[0].size >= w[1].size));
        // few files: untouched
        let mut few: Vec<Item> = (0..FILES_KEPT as u64)
            .map(|i| item(format!("f{i}"), i, false))
            .collect();
        merge_small(Path::new("/x"), &mut few);
        assert!(few.iter().all(|e| !e.rest));
    }
}

/// Largest first; equal sizes by name so the order is stable.
fn sort(items: &mut [Item]) {
    items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
}

thread_local! {
    /// The directory this worker is reading, as it will be cached
    static READING: RefCell<Option<Rec>> = const { RefCell::new(None) };
}

struct PartSizer<'a> {
    policy: &'a crate::guard::ScanExclusions,
    /// directories of each part queued or being read; 0: the part is fully sized
    left: Vec<AtomicU64>,
    /// The cache, once its background read is done (until then folders are read as usual)
    cache: Option<Arc<std::sync::OnceLock<Arc<dircache::Cache>>>>,
    /// directories read in this scan, for the cache
    found: Mutex<dircache::Table>,
    now: i64,
    /// FSEvents id at the start of the scan (0: none)
    marks: dircache::Marks,
    sizes: Vec<AtomicU64>,
    files: Vec<AtomicU64>,
    partial: Vec<AtomicBool>,
    /// some of the part was refused for lack of permission
    denied: Vec<AtomicBool>,
    links: Links,
    /// directories that are parts of their own, by parent
    skip: HashMap<PathBuf, Vec<OsString>>,
    errors: Mutex<Vec<String>>,
    /// First pass: `node_modules` and `target` (about two thirds of the files of a
    /// developer's folder) are not entered but listed in `late`, and read once everything
    /// else is sized, so the rest of the listing appears first.
    defer: AtomicBool,
    late: Mutex<Vec<(PathBuf, u32)>>,
}

impl PartSizer<'_> {
    fn skipped(&self, dir: &Path, name: &std::ffi::OsStr) -> bool {
        !self.skip.is_empty()
            && self
                .skip
                .get(dir)
                .is_some_and(|names| names.iter().any(|n| n == name))
    }

    /// Updates the cache record of the directory being read, if one is kept.
    fn note(&self, f: impl FnOnce(&mut Option<Rec>)) {
        if self.cache.is_some() {
            READING.with_borrow_mut(f);
        }
    }
}

/// `dir`'s ids from a stat; `Err` is the answer for `known` (true: a mount point, skip).
fn stat_ids(dir: &Path) -> Result<Seen, bool> {
    // an error: reading it reports it
    let me = fs::stat(dir, Detail::Basic).map_err(|_| false)?;
    if me.mount_point {
        return Err(true); // mounted since it was listed: another volume
    }
    if me.kind != Kind::Dir || me.ino == 0 {
        return Err(false);
    }
    Ok(Seen {
        dev: me.dev,
        ino: me.ino,
        mtime: Some(me.mtime),
    })
}

impl Visitor for PartSizer<'_> {
    fn policy(&self) -> Option<&crate::guard::ScanExclusions> { Some(self.policy) }

    fn known(&self, dir: &Path, tag: u32, seen: Option<Seen>, subdirs: &mut Vec<Queued>) -> bool {
        let Some(cache) = &self.cache else {
            return false;
        };
        READING.set(None);
        // its ids: from its parent's listing or record (no mtime then), else a stat
        let mut me = match seen.filter(|s| s.ino != 0) {
            Some(s) => s,
            None => match stat_ids(dir) {
                Ok(s) => s,
                Err(skip) => return skip,
            },
        };
        let key = (me.dev, me.ino);
        let record = cache.get().and_then(|t| Some((t, t.get(key)?)));
        let vouch = record
            .as_ref()
            .map(|(t, r)| t.vouched(key, r, me.mtime, self.now));
        // not vouched for: the mtime rule, or a record for the read, need the mtime
        if vouch != Some(Some(true)) && me.mtime.is_none() {
            match stat_ids(dir) {
                Ok(s) => me = s,
                Err(skip) => return skip,
            }
        }
        let usable = match (&record, vouch) {
            (Some(_), Some(Some(ok))) => ok,
            (Some((_, r)), Some(None)) => {
                (me.dev, me.ino) == key && me.mtime.is_some_and(|m| r.usable(m, self.now))
            }
            _ => false,
        };
        let Some((_, r)) = record.filter(|_| usable) else {
            READING.set(Some(Rec {
                dev: me.dev,
                ino: me.ino,
                mtime: me.mtime.unwrap_or_default(),
                at: self.now,
                ev: self.marks.ev(me.dev),
                ..Rec::default()
            }));
            return false;
        };
        let i = tag as usize;
        self.files[i].fetch_add(r.files, Ordering::Relaxed);
        let mut bytes = r.bytes;
        for &(dev, ino, alloc) in r.links {
            if self.links.first_time(dev, ino) {
                bytes += alloc;
            }
        }
        for (name, alloc, ino) in r.dirs() {
            if self.skipped(dir, name.as_ref()) {
                continue;
            }
            bytes += alloc;
            self.left[i].fetch_add(1, Ordering::Relaxed);
            let seen = Seen {
                dev: key.0,
                ino,
                mtime: None,
            };
            subdirs.push((dir.join(name), tag, Some(seen)));
        }
        self.sizes[i].fetch_add(bytes, Ordering::Relaxed);
        true
    }

    fn entry(&self, dir: &Path, tag: u32, e: &Entry) -> Option<u32> {
        let i = tag as usize;
        match e.kind {
            Kind::Dir => {
                if e.mount_point {
                    return None;
                }
                self.note(|r| match (r.as_mut(), e.name.to_str()) {
                    (Some(rec), Some(name)) => rec.add_dir(name, e.alloc, e.ino),
                    _ => *r = None, // a name the cache file cannot hold
                });
                if self.skipped(dir, &e.name) {
                    return None;
                }
                self.sizes[i].fetch_add(e.alloc, Ordering::Relaxed);
                self.left[i].fetch_add(1, Ordering::Relaxed);
                if self.defer.load(Ordering::Relaxed)
                    && (e.name == "node_modules" || e.name == "target")
                {
                    self.late.lock().unwrap().push((dir.join(&e.name), tag));
                    return None;
                }
                Some(tag)
            }
            _ => {
                self.files[i].fetch_add(1, Ordering::Relaxed);
                let single = e.nlink == 1;
                if single || self.links.first_time(e.dev, e.ino) {
                    self.sizes[i].fetch_add(e.alloc, Ordering::Relaxed);
                }
                self.note(|r| {
                    if let Some(rec) = r {
                        rec.files += 1;
                        if single {
                            rec.bytes += e.alloc;
                        } else {
                            rec.links.push((e.dev, e.ino, e.alloc));
                        }
                    }
                });
                None
            }
        }
    }

    /// An empty subdirectory: nothing in it to size (its own blocks were counted by `entry`).
    /// Done as `known` and `done` would after reading it, record included, so that a
    /// repeat scan takes it from the cache and does not open it either.
    fn empty(&self, _dir: &Path, tag: u32, e: &Entry) -> bool {
        self.left[tag as usize].fetch_sub(1, Ordering::Relaxed);
        // modified in the last seconds: it could change again within the same mtime
        if self.cache.is_some() && e.ino != 0 && e.mtime + 2 <= self.now {
            self.found.lock().unwrap().push(&Rec {
                dev: e.dev,
                ino: e.ino,
                mtime: e.mtime,
                at: self.now,
                ev: self.marks.ev(e.dev),
                ..Rec::default()
            });
        }
        true
    }

    fn error(&self, path: &Path, tag: u32, err: io::Error) {
        self.note(|r| *r = None);
        // EDEADLK: a cloud file or folder that is not on this Mac (see `keep_dataless_offline`);
        // it takes no space here, so leaving it out loses nothing
        if err.kind() == io::ErrorKind::NotFound
            || offline_cloud(&err)
        {
            return;
        }
        self.partial[tag as usize].store(true, Ordering::Relaxed);
        if err.kind() == io::ErrorKind::PermissionDenied {
            self.denied[tag as usize].store(true, Ordering::Relaxed);
        }
        let mut errors = self.errors.lock().unwrap();
        if errors.len() < 20 {
            errors.push(format!("{}: {err}", path.display()));
        }
    }

    fn done(&self, _dir: &Path, tag: u32) {
        self.left[tag as usize].fetch_sub(1, Ordering::Relaxed);
        if let Some(rec) = self.cache.as_ref().and_then(|_| READING.take())
            // modified in the last seconds: it could change again within the same mtime
            && rec.mtime + 2 <= self.now
        {
            self.found.lock().unwrap().push(&rec);
        }
    }
}

/// `EDEADLK`: what a read of a cloud file that is not on this Mac fails with.
fn offline_cloud(err: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    return err.raw_os_error() == Some(libc::EDEADLK);
    #[cfg(not(target_os = "macos"))]
    return {
        let _ = err;
        false
    };
}

#[cfg(target_os = "macos")]
fn overview_roots() -> Vec<(String, PathBuf)> {
    // ~/Library stays inside Home: opening Home then lists it, and the sizes add up
    let mut roots = vec![

        ("Applications".into(), PathBuf::from("/Applications")),
        ("System Library".into(), PathBuf::from("/Library")),
        // what the volume holds outside those three: named, so "System & other" is only
        // what no folder explains
        ("System".into(), PathBuf::from("/System")),
        ("Private data".into(), PathBuf::from("/private")),
        ("Optional software".into(), PathBuf::from("/opt")),
        ("Unix tools".into(), PathBuf::from("/usr")),
    ];
    if let Ok(home) = crate::context::Context::home_from_env() { roots.insert(0, ("Home".into(), home)); }
    roots
}

#[cfg(windows)]
fn overview_roots() -> Vec<(String, PathBuf)> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut roots = Vec::new();
    if let Ok(p) = crate::context::Context::home_from_env() {
        roots.push(("Home".into(), p));
    }
    for (name, var) in [
        ("Programs", "ProgramFiles"),
        ("Programs (x86)", "ProgramFiles(x86)"),
        ("Program Data", "ProgramData"),
        ("Windows", "SystemRoot"),
    ] {
        if let Some(p) = env(var) {
            roots.push((name.into(), p));
        }
    }
    roots
}

#[cfg(not(any(target_os = "macos", windows)))]
fn overview_roots() -> Vec<(String, PathBuf)> {
    crate::context::Context::home_from_env().ok().map(|h| ("Home".into(), h)).into_iter().collect()
}

#[cfg(windows)]
fn root_volume() -> String {
    std::env::var("SystemDrive")
        .map(|d| format!("{d}\\"))
        .unwrap_or_else(|_| "C:\\".into())
}

#[cfg(not(windows))]
fn root_volume() -> String {
    "/".into()
}

/// Bytes in use on the volume holding `path`.
#[cfg(target_os = "macos")]
fn volume_used(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // the APFS container is shared by several volumes: f_blocks - f_bfree counts this one
    Some((st.f_blocks - st.f_bfree) * st.f_bsize as u64)
}

#[cfg(not(target_os = "macos"))]
fn volume_used(_path: &Path) -> Option<u64> {
    None
}
