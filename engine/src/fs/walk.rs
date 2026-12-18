//! Parallel tree walk. Workers share one LIFO queue of directories (depth-first keeps it
//! short on wide trees); each reads a whole directory in bulk, reports every entry to
//! the visitor and queues the subdirectories the visitor wants entered.
//!
//! Every queued directory carries a tag, inherited by what is found below it unless the
//! visitor gives a new one. One walk can so size many roots, or every child of a
//! folder, at once: the work spreads over all workers however uneven the parts are.

use super::{Detail, Entry, Kind};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

/// What the parent's listing said about a queued directory, so `known` need not stat it.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub dev: u64,
    pub ino: u64,
    /// `None` when the id comes from a cache rather than a listing
    pub mtime: Option<i64>,
}

/// A directory to walk: path, tag, and what is already known about it.
pub type Queued = (PathBuf, u32, Option<Seen>);

pub trait Visitor: Sync {
    /// Called for every entry of `dir` (which carries `tag`). For a directory, returning
    /// a tag walks into it with that tag; `None` skips it.
    fn entry(&self, dir: &Path, tag: u32, entry: &Entry) -> Option<u32>;
    /// When set, entries in excluded trees never reach callbacks (including errors),
    /// the work queue, aggregate sizes or logs.
    fn policy(&self) -> Option<&crate::guard::ScanExclusions> { None }
    /// A subdirectory `entry` of `dir` that the listing says is empty, which `entry` has
    /// just agreed to walk into (as tag `tag`): a visitor that accounts for it here, as it
    /// would after reading it, returns true and it is not queued or read. The default
    /// reads it.
    fn empty(&self, _dir: &Path, _tag: u32, _entry: &Entry) -> bool {
        false
    }
    /// A directory (or an entry in it, under the directory tagged `tag`) could not be read.
    fn error(&self, path: &Path, tag: u32, err: io::Error);
    /// Before `dir` is read: a visitor that already knows it (from a cache) accounts for
    /// it here, adds the subdirectories to walk to `subdirs` and returns true; `dir` is
    /// then not read. `seen`: its ids as listed in its parent (none for a root).
    fn known(
        &self,
        _dir: &Path,
        _tag: u32,
        _seen: Option<Seen>,
        _subdirs: &mut Vec<Queued>,
    ) -> bool {
        false
    }
    /// `dir` is finished: read (or failed to read), or known. Not called once cancelled.
    fn done(&self, _dir: &Path, _tag: u32) {}
}

/// Fast mode: scans take every core at normal priority. Off (the default), they run below
/// interactive work (and on a machine under 8 cores leave one free), so it stays smooth.
pub static FAST: AtomicBool = AtomicBool::new(false);

/// Worker threads: one per core from 8 cores up, one fewer below that, unless fast.
/// Measured on an 8-core Mac (a Space Lens scan of ~110k folders, 2 runs each): 6 threads
/// 5.4-5.7 s, 8 threads 5.0 s, 12-24 threads 4.9 s; the 99th-percentile wake-up delay of a
/// probe thread was 0.6-0.8 ms at 6 threads, 0.8-2 ms at 8, 2-4 ms at 12 and 24-40 ms at 24.
/// Not measured below 8 cores or on a cold disk.
pub fn default_threads() -> usize {
    if let Some(n) = std::env::var("OC_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return n.clamp(1, 256);
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    threads_for_cores(cores, FAST.load(Ordering::Relaxed))
}

fn threads_for_cores(cores: usize, fast: bool) -> usize {
    if fast {
        cores.clamp(4, 64)
    } else {
        cores
            .saturating_sub(usize::from(cores < 8))
            .clamp(1, 48)
    }
}

struct Queue {
    dirs: Vec<Queued>,
    /// directories queued or being read
    pending: usize,
}

/// Walks everything under `root` (a directory), tagged 0. Returns early, with a partial
/// walk, once `cancel` is set.
pub fn walk(
    root: &Path,
    threads: usize,
    detail: Detail,
    cancel: &AtomicBool,
    visitor: &dyn Visitor,
) {
    walk_tagged(
        vec![(root.to_path_buf(), 0)],
        threads,
        detail,
        cancel,
        visitor,
    );
}

/// Walks several directories in one pool, each with its tag.
pub fn walk_tagged(
    roots: Vec<(PathBuf, u32)>,
    threads: usize,
    detail: Detail,
    cancel: &AtomicBool,
    visitor: &dyn Visitor,
) {
    if roots.is_empty() {
        return;
    }
    let pending = roots.len();
    let state = Mutex::new(Queue {
        dirs: roots.into_iter().map(|(p, t)| (p, t, None)).collect(),
        pending,
    });
    let ready = Condvar::new();
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| worker(&state, &ready, detail, cancel, visitor));
        }
    });
}

fn worker(
    state: &Mutex<Queue>,
    ready: &Condvar,
    detail: Detail,
    cancel: &AtomicBool,
    visitor: &dyn Visitor,
) {
    background();
    let mut subdirs = Vec::new();
    let policy = visitor.policy().filter(|p| p.active());
    loop {
        let (dir, tag, seen) = {
            let mut q = state.lock().unwrap();
            loop {
                if q.pending == 0 {
                    return;
                }
                if let Some(dir) = q.dirs.pop() {
                    break dir;
                }
                q = ready.wait(q).unwrap();
            }
        };

        subdirs.clear();
        if !cancel.load(Ordering::Relaxed) && !visitor.known(&dir, tag, seen, &mut subdirs) {
            let blocked = policy.map(|p| p.entry_filter(&dir));
            let result = super::read_dir_cancellable(&dir, detail, cancel, &mut |e: &Entry| {
                if blocked.as_ref().is_some_and(|entry| entry(e)) { return; }
                if let Some(code) = e.error {
                    visitor.error(&dir.join(&e.name), tag, io::Error::from_raw_os_error(code));
                    return;
                }
                if let Some(sub_tag) = visitor.entry(&dir, tag, e)
                    && e.kind == Kind::Dir
                    && !(e.empty && visitor.empty(&dir, sub_tag, e))
                {
                    let seen = Seen {
                        dev: e.dev,
                        ino: e.ino,
                        mtime: Some(e.mtime),
                    };
                    subdirs.push((dir.join(&e.name), sub_tag, Some(seen)));
                }
            });
            // a listing stopped by cancel is not an error the user should see
            if let Err(err) = result
                && !cancel.load(Ordering::Relaxed)
            {
                visitor.error(&dir, tag, err);
            }
        }
        if !cancel.load(Ordering::Relaxed) {
            visitor.done(&dir, tag);
        }

        let mut q = state.lock().unwrap();
        let added = subdirs.len();
        q.dirs.append(&mut subdirs);
        q.pending = q.pending + added - 1;
        let finished = q.pending == 0;
        drop(q);
        // Workers sleep only while the queue is empty and someone is still reading, so they
        // need waking for exactly two things:
        // - the walk is over (pending == 0): wake everyone so they return. Once cancelled,
        //   nobody queues anything, so pending reaches 0 as the queued directories are
        //   skipped and this wakes everyone; waking all on cancel too just drains faster.
        // - new directories: this worker takes one of them itself on its next turn, so wake
        //   one sleeper per other directory. A wake-up that finds the queue already emptied
        //   (by a worker that was not asleep) goes back to sleep; a notify with no sleeper
        //   is harmless, as every awake worker pops before it waits.
        // notify_all after every directory woke every idle worker to fight over one entry.
        if finished || cancel.load(Ordering::Relaxed) {
            ready.notify_all();
        } else {
            for _ in 1..added {
                ready.notify_one();
            }
        }
    }
}

/// Runs this thread below interactive work (the UI thread stays above it; a scan the user is
/// watching is not a background job, and at UTILITY its workers were starved by other apps,
/// measured ~14% slower and far worse under load): the machine stays responsive during a scan
/// or a removal, and the disk serves other apps first when they need it.
pub fn background() {
    if FAST.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::threads_for_cores;

    #[test]
    fn normal_scans_leave_a_core_free_below_eight_cores() {
        for (cores, workers) in [(1, 1), (2, 1), (3, 2), (4, 3), (7, 6), (8, 8), (16, 16), (128, 48)] {
            assert_eq!(threads_for_cores(cores, false), workers);
            assert_eq!(threads_for_cores(cores, true), cores.clamp(4, 64));
        }
    }
}
