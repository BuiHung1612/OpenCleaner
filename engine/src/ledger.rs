//! History: every removal attempt and every session, as JSON Lines in
//! `<data dir>/history.jsonl`, so what was removed can always be looked up.

use crate::context::Context;
use crate::guard::{self, Stamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn path(ctx: &Context) -> PathBuf {
    ctx.data_dir.join("history.jsonl")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Line {
    Session {
        id: u64,
        command: String,
        started: u64,
        finished: u64,
        items: u64,
        bytes: u64,
        failed: u64,
    },
    Item {
        session: u64,
        rule: String,
        path: PathBuf,
        bytes: u64,
        result: String,
        reason: Option<String>,
        /// Where it went in the Trash, for putting it back (absent in older lines).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trashed: Option<PathBuf>,
        /// The item in the Trash right after it went there: only that object is put back
        /// (absent in older lines, which are then not put back).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stamp: Option<Stamp>,
    },
    /// A startup item turned off, with what it takes to turn it back on: the plist or
    /// shortcut's original path (it went to the Trash), or a Run value's name and command.
    Startup {
        session: u64,
        path: PathBuf,
        label: String,
        program: String,
        /// Where the plist went in the Trash (absent in older lines and for Run values).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trashed: Option<PathBuf>,
        /// The plist as it was in the Trash right after it went there: turning it back on
        /// moves only that very file (absent in older lines and for Run values).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stamp: Option<crate::guard::Stamp>,
        /// A Run value's registry type (REG_SZ 1, REG_EXPAND_SZ 2), restored as it was
        /// (absent in older lines and for files).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reg_type: Option<u32>,
    },
}

impl Line {
    /// A session that did nothing (all skipped): not worth a row in the History.
    fn is_empty_session(&self) -> bool {
        matches!(
            self,
            Line::Session {
                items: 0,
                bytes: 0,
                failed: 0,
                ..
            }
        )
    }
}

/// These are not free disk space: trash retains the object, and Slim retains its original.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Retained {
    #[serde(default, skip_serializing_if = "zero")]
    pub trashed_bytes: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub slimmed_bytes: u64,
}

fn zero(n: &u64) -> bool {
    *n == 0
}

impl Retained {
    pub fn add(&mut self, other: Self) {
        self.trashed_bytes = self.trashed_bytes.saturating_add(other.trashed_bytes);
        self.slimmed_bytes = self.slimmed_bytes.saturating_add(other.slimmed_bytes);
    }
}

// The numeric session/start fields are still Unix seconds, including for old readers.
// The opaque run key distinguishes independent writers even within the same nanosecond.
fn run_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    static SEED: OnceLock<u64> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seed = SEED.get_or_init(|| RandomState::new().hash_one(SystemTime::now()));
    format!(
        "{seed:016x}-{:x}-{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Deserialize, Serialize)]
struct Record<L> {
    #[serde(default)]
    run_id: Option<String>,
    #[serde(flatten)]
    retained: Retained,
    #[serde(flatten)]
    line: L,
}

/// An exact, journaled Trash move from this operation. The client can only ask
/// Put Back to restore it; that endpoint checks the ledger and object again.
#[derive(Clone, Debug, Serialize)]
pub struct UndoItem {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// One writer per operation. A completed summary closes this run even if a caller
/// reuses the writer. Appends cannot interleave with other engine processes.
pub struct Writer {
    file: io::Result<fs::File>,
    #[cfg(unix)]
    directory: PathBuf,
    run: String,
}

impl Writer {
    pub fn open(ctx: &Context) -> Writer {
        let file = fs::create_dir_all(&ctx.data_dir).and_then(|_| {
            // Windows cannot lock a handle opened for append access alone.
            OpenOptions::new()
                .read(true)
                .create(true)
                .append(true)
                .open(path(ctx))
        });
        Writer {
            file,
            #[cfg(unix)]
            directory: ctx.data_dir.clone(),
            run: run_id(),
        }
    }

    pub fn write(&mut self, line: &Line) {
        self.write_accounted(line, Retained::default());
    }

    pub(crate) fn write_accounted(&mut self, line: &Line, retained: Retained) {
        let _ = self.append(line, retained, false);
    }

    /// Record the item once. Never offer Undo for an unjournaled move, an
    /// unverified Trash item, or an original path that is already occupied.
    pub(crate) fn write_with_undo(&mut self, line: &Line, retained: Retained) -> Option<UndoItem> {
        self.append(line, retained, false).ok()?;
        if let Line::Item {
            path,
            result,
            trashed: Some(to),
            stamp: Some(was),
            ..
        } = line
            && result == "removed"
            && was.ino != 0
            && crate::trash::is_restore_candidate(path, to)
        {
            return Some(UndoItem { from: path.clone(), to: to.clone() });
        }
        None
    }

    /// Required for operations whose recovery data must be on disk before they proceed.
    pub fn write_durable(&mut self, line: &Line) -> io::Result<()> {
        self.append(line, Retained::default(), true)
    }

    fn append(&mut self, line: &Line, retained: Retained, durable: bool) -> io::Result<()> {
        let run = if matches!(line, Line::Session { .. }) {
            std::mem::replace(&mut self.run, run_id())
        } else {
            self.run.clone()
        };
        if line.is_empty_session() {
            return Ok(());
        }
        let mut record = serde_json::to_vec(&Record {
            run_id: Some(run),
            retained,
            line,
        })?;
        record.push(b'\n');
        let f = self
            .file
            .as_mut()
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))?;
        f.lock()?;
        let result = (|| {
            // A previous process may have left an incomplete final frame. In particular
            // a successful durable write must never be glued to an unreadable record.
            if f.metadata()?.len() > 0 {
                f.seek(SeekFrom::End(-1))?;
                let mut tail = [0];
                f.read_exact(&mut tail)?;
                if tail != *b"\n" {
                    f.write_all(b"\n")?;
                }
            }
            f.write_all(&record)?;
            if durable {
                f.sync_all()?;
                #[cfg(unix)]
                fs::File::open(&self.directory)?.sync_all()?;
            }
            Ok(())
        })();
        // Always release the lock, also after a failed write or flush.
        result.and(f.unlock())
    }
}

/// Skipped and failed items listed per session in History.
const PROBLEMS_SHOWN: usize = 30;

#[derive(Default)]
struct Details {
    trash: Vec<(PathBuf, PathBuf, Stamp)>,
    problems: Vec<Value>,
}

/// Sessions newest first. Join by run identity, never by physical adjacency. Old records
/// used second-resolution IDs: if two summaries share one, their individual items
/// cannot safely be attributed to either, so neither gets a guessed Put Back action.
pub fn sessions(ctx: &Context, limit: usize) -> Value {
    let mut details: HashMap<String, Details> = HashMap::new();
    let mut summaries = Vec::new();
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    let mut freed = Vec::new();
    for record in records(ctx) {
        let key = |old| {
            record
                .run_id
                .clone()
                .unwrap_or_else(|| format!("legacy:{old}"))
        };
        match record.line {
            Line::Item {
                session,
                path,
                trashed: Some(to),
                stamp: Some(was),
                ..
            } => {
                details
                    .entry(key(session))
                    .or_default()
                    .trash
                    .push((path, to, was));
            }
            Line::Item {
                session,
                path,
                result,
                reason,
                ..
            } if result == "failed" || result == "skipped" => {
                let d = details.entry(key(session)).or_default();
                if d.problems.len() < PROBLEMS_SHOWN {
                    d.problems
                        .push(json!({"path": path, "result": result, "reason": reason}));
                }
            }
            Line::Session {
                id,
                command,
                started,
                items,
                mut bytes,
                failed,
                ..
            } => {
                let run = key(id);
                if !seen.insert(run.clone()) {
                    ambiguous.insert(run.clone());
                }
                if items == 0 && bytes == 0 && failed == 0 {
                    continue;
                }
                let mut held = record.retained;
                // Earlier picks credited trash-only tools (and Slim's retained original)
                // immediately. Keep their old estimates visible, not in "freed this month".
                if record.run_id.is_none() {
                    match command.as_str() {
                        "installers" | "duplicates" | "large_old" | "home_items" | "uninstall" => {
                            held.trashed_bytes = std::mem::take(&mut bytes);
                        }
                        "slim" => held.slimmed_bytes = std::mem::take(&mut bytes),
                        _ => {}
                    }
                }
                freed.push((started, bytes));
                summaries.push((
                    run,
                    json!({
                        "command": command, "started_unix": started, "items": items,
                        "bytes": bytes, "failed": failed, "trashed_bytes": held.trashed_bytes,
                        "slimmed_bytes": held.slimmed_bytes
                    }),
                ));
            }
            _ => {}
        }
    }
    let sessions: Vec<_> = summaries
        .into_iter()
        .enumerate()
        .rev()
        .take(limit)
        .map(|(n, (key, mut value))| {
            let unique = !ambiguous.contains(&key);
            let d = if unique {
                details.remove(&key).unwrap_or_default()
            } else {
                Details::default()
            };
            value["run_id"] = json!(if unique { key } else { format!("{key}#{n}") });
            value["trashed"] = json!(
                d.trash
                    .into_iter()
                    .filter_map(|(from, to, was)| {
                        (guard::stamp(&to) == Some(was)).then(|| json!({"from": from, "to": to}))
                    })
                    .collect::<Vec<_>>()
            );
            value["problems"] = json!(d.problems);
            value
        })
        .collect();
    json!({"sessions": sessions, "months": months(&freed), "logs": {"deletions": path(ctx)}})
}

/// Bytes freed and sessions per month (UTC), oldest first, from (started, bytes) pairs.
pub fn months(sessions: &[(u64, u64)]) -> Vec<Value> {
    let mut by: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
    for &(started, bytes) in sessions {
        let m = by.entry(month(started)).or_default();
        m.0 = m.0.saturating_add(bytes);
        m.1 = m.1.saturating_add(1);
    }
    by.into_iter()
        .map(|(month, (bytes, sessions))| json!({"month": month, "bytes": bytes, "sessions": sessions}))
        .collect()
}

/// "YYYY-MM" of a Unix time, in UTC (days to civil date, Howard Hinnant's algorithm).
// ponytail: UTC, so a cleanup late on the last evening of a month can count for the next
// one in time zones east of UTC; use the local offset if that ever matters.
pub fn month(unix: u64) -> String {
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}")
}

/// Apps Slim Apps could not slim because their signature would break: path → when it last
/// tried (unix seconds). Trying again gives the same answer until the app changes.
pub fn slim_refusals(ctx: &Context) -> std::collections::HashMap<PathBuf, u64> {
    let mut out = std::collections::HashMap::new();
    for line in lines(ctx) {
        if let Line::Item {
            session,
            rule,
            path,
            result,
            reason,
            ..
        } = line
            && rule == "slim"
            && result == "failed"
            && reason.as_deref().is_some_and(|r| r.contains("signature"))
        {
            out.insert(path, session);
        }
    }
    out
}

pub(crate) fn lines(ctx: &Context) -> impl Iterator<Item = Line> {
    records(ctx).map(|r| r.line)
}

fn records(ctx: &Context) -> impl Iterator<Item = Record<Line>> {
    fs::File::open(path(ctx))
        .into_iter()
        .flat_map(|f| BufReader::new(f).lines().map_while(Result::ok))
        .filter_map(|l| serde_json::from_str(&l).ok())
}

const NOT_TRASHED: &str = "not moved to the Trash by OpenCleaner";
const UNSTAMPED_MOVE: &str =
    "moved before OpenCleaner recorded what it moved; put it back from the Trash";

// Both lookup routes process every matching record in order, including unstamped ones.
fn trash_records(
    ctx: &Context,
) -> impl Iterator<Item = (PathBuf, PathBuf, Result<Stamp, &'static str>)> {
    lines(ctx).filter_map(|line| match line {
        Line::Item {
            path,
            trashed: Some(to),
            stamp,
            ..
        } => Some((path, to, stamp.ok_or(UNSTAMPED_MOVE))),
        _ => None,
    })
}

/// Resolve a whole Put Back request with one pass over the ledger. Keep only the
/// requested (original path, Trash path) pairs, not every removal in History.
/// Results follow the request's order, including repeated selections.
pub(crate) fn trashed_stamps<'a>(
    ctx: &Context,
    pairs: impl IntoIterator<Item = (&'a Path, &'a Path)>,
) -> Vec<Result<Stamp, &'static str>> {
    let mut pairs = pairs.into_iter().peekable();
    let Some(first) = pairs.next() else {
        return Vec::new();
    };
    if pairs.peek().is_none() {
        // No need to hash paths for the ordinary one-item request.
        return vec![trashed_stamp(ctx, first.0, first.1)];
    }

    let mut slots = HashMap::new();
    let order: Vec<_> = std::iter::once(first)
        .chain(pairs)
        .map(|pair| {
            let next = slots.len();
            *slots.entry(pair).or_insert(next)
        })
        .collect();
    let mut latest = vec![Err(NOT_TRASHED); slots.len()];
    for (path, to, recorded) in trash_records(ctx) {
        if let Some(&i) = slots.get(&(path.as_path(), to.as_path())) {
            // An unstamped newer record must supersede even a valid older stamp.
            latest[i] = recorded;
        }
    }
    order.into_iter().map(|i| latest[i]).collect()
}

/// Latest record for a single original/Trash pair.
pub fn trashed_stamp(ctx: &Context, from: &Path, to: &Path) -> Result<Stamp, &'static str> {
    let mut latest = Err(NOT_TRASHED);
    for (path, trashed, recorded) in trash_records(ctx) {
        if path == from && trashed == to {
            latest = recorded;
        }
    }
    latest
}

pub fn exists(ctx: &Context) -> bool {
    Path::new(&path(ctx)).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Context {
        let dir = std::env::temp_dir().join(format!("oc-ledger-{}", run_id()));
        fs::create_dir(&dir).unwrap();
        Context {
            home: dir.clone(),
            vars: Default::default(),
            data_dir: dir,
        }
    }

    #[test]
    fn undo_receipts_require_a_successful_journal_and_a_free_original_location() {
        let ctx = fixture();
        let bin = ctx.home.join(".Trash");
        fs::create_dir(&bin).unwrap();
        let to = bin.join("selected");
        fs::write(&to, b"fixture").unwrap();
        let from = ctx.home.join("selected");
        let was = guard::stamp(&to);
        let item = |stamp| Line::Item {
            session: 1,
            rule: "space_lens".into(),
            path: from.clone(),
            bytes: 0,
            result: "removed".into(),
            reason: None,
            trashed: Some(to.clone()),
            stamp,
        };
        let mut writer = Writer::open(&ctx);
        assert!(writer.write_with_undo(&item(None), Retained::default()).is_none());
        let receipt = writer.write_with_undo(&item(was), Retained::default()).unwrap();
        assert_eq!((&receipt.from, &receipt.to), (&from, &to));
        assert_eq!(trashed_stamp(&ctx, &from, &to).ok(), was);

        fs::write(&from, b"replacement").unwrap();
        assert!(writer.write_with_undo(&item(was), Retained::default()).is_none());
        fs::remove_file(&from).unwrap();

        let no_log = Context { data_dir: to.clone(), ..ctx.clone() };
        assert!(Writer::open(&no_log).write_with_undo(&item(was), Retained::default()).is_none());
        fs::remove_dir_all(ctx.data_dir).unwrap();
    }

    fn attempt(stamp: u64, marker: &str) -> Line {
        Line::Item {
            session: stamp,
            rule: "clean".into(),
            path: marker.into(),
            bytes: 0,
            result: "failed".into(),
            reason: Some(marker.into()),
            trashed: None,
            stamp: None,
        }
    }

    fn summary(id: u64, name: &str, bytes: u64) -> Line {
        Line::Session {
            id,
            command: name.into(),
            started: id,
            finished: id,
            items: 1,
            bytes,
            failed: 0,
        }
    }

    #[test]
    fn simultaneous_writers_keep_each_others_items_out_of_their_history() {
        let ctx = fixture();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for n in 0..8 {
                let (ctx, barrier) = (&ctx, &barrier);
                scope.spawn(move || {
                    let name = format!("tool{n}");
                    let mut writer = Writer::open(ctx);
                    writer.write(&attempt(123, &name));
                    barrier.wait(); // all eight item records precede any session summary
                    writer.write_durable(&summary(123, &name, 4)).unwrap();
                });
            }
        });
        let v = sessions(&ctx, 8);
        let rows = v["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 8);
        let mut ids = HashSet::new();
        for row in rows {
            assert!(ids.insert(row["run_id"].as_str().unwrap()));
            assert_eq!(row["problems"].as_array().unwrap().len(), 1);
            assert_eq!(row["problems"][0]["reason"], row["command"]);
        }
        assert_eq!(v["months"][0]["bytes"], 32);
        assert_eq!(sessions(&ctx, 1)["months"], v["months"]);
        fs::remove_dir_all(ctx.data_dir).unwrap();
    }

    #[test]
    fn batch_trash_lookup_uses_the_latest_exact_pair_in_request_order() {
        let ctx = fixture();
        let stamp = |ino| Stamp {
            dev: 1,
            ino,
            len: 1,
            mtime: 2,
        };
        let (a, b, x, y) = (
            Path::new("a"),
            Path::new("b"),
            Path::new("x"),
            Path::new("y"),
        );
        let mut writer = Writer::open(&ctx);
        for (from, to, was) in [
            (a, x, Some(stamp(1))),
            (b, x, Some(stamp(2))),
            (a, y, Some(stamp(3))),
            (a, x, Some(stamp(4))),
            (a, y, None),
        ] {
            writer.write(&Line::Item {
                session: 1,
                rule: "space_lens".into(),
                path: from.into(),
                bytes: 0,
                result: "removed".into(),
                reason: None,
                trashed: Some(to.into()),
                stamp: was,
            });
        }
        drop(writer);
        let picks = [(b, x), (a, y), (a, x), (b, y), (a, x)];
        let batch = trashed_stamps(&ctx, picks);
        assert_eq!(
            batch,
            [
                Ok(stamp(2)),
                Err("moved before OpenCleaner recorded what it moved; put it back from the Trash"),
                Ok(stamp(4)),
                Err("not moved to the Trash by OpenCleaner"),
                Ok(stamp(4)),
            ]
        );
        for (pair, want) in picks.into_iter().zip(batch) {
            assert_eq!(trashed_stamps(&ctx, [pair]), [want]);
        }
        assert!(trashed_stamps(&ctx, []).is_empty());
        fs::remove_dir_all(ctx.data_dir).unwrap();
    }

    #[test]
    fn old_ledger_keeps_summaries_but_never_guesses_ambiguous_detail_or_counts_retained_bytes() {
        let ctx = fixture();
        let old = [
            attempt(1, "ambiguous"),
            attempt(2, "known"),
            attempt(3, "unfinished"),
            summary(1, "clean", 5),
            summary(2, "installers", 100),
            summary(1, "slim", 16),
            summary(4, "projects", 7),
        ];
        let mut file = fs::File::create(path(&ctx)).unwrap();
        for line in old {
            writeln!(file, "{}", serde_json::to_string(&line).unwrap()).unwrap();
        }
        drop(file);
        let v = sessions(&ctx, 10);
        let rows = v["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for (i, held) in [(1, 16), (2, 100)] {
            assert_eq!(rows[i]["bytes"], 0);
            assert_eq!(
                rows[i][if i == 1 {
                    "slimmed_bytes"
                } else {
                    "trashed_bytes"
                }],
                held
            );
        }
        assert_eq!(rows[2]["problems"][0]["reason"], "known");
        for i in [0, 1, 3] {
            assert_eq!(rows[i]["problems"], json!([]));
        }
        assert_ne!(rows[1]["run_id"], rows[3]["run_id"]);
        assert_eq!(v["months"][0]["bytes"], 12);
        fs::remove_dir_all(ctx.data_dir).unwrap();
    }

    #[test]
    fn durable_append_survives_a_truncated_tail() {
        let ctx = fixture();
        fs::write(
            path(&ctx),
            br#"{"t":"item","rule":"unfinished previous frame"#,
        )
        .unwrap();
        let mut writer = Writer::open(&ctx);
        writer.write_durable(&attempt(1, "required")).unwrap();
        writer.write(&summary(1, "startup", 0));
        assert_eq!(
            sessions(&ctx, 10)["sessions"][0]["problems"][0]["reason"],
            "required"
        );
        drop(writer);
        fs::remove_dir_all(ctx.data_dir).unwrap();
    }

    #[test]
    fn durable_record_reports_failure_and_retained_summary_is_not_freed() {
        let ctx = fixture();
        let mut w = Writer::open(&ctx);
        w.write_accounted(
            &summary(4, "installers", 0),
            Retained {
                trashed_bytes: 321,
                slimmed_bytes: 0,
            },
        );
        let v = sessions(&ctx, 10);
        assert_eq!(v["sessions"][0]["trashed_bytes"], 321);
        assert_eq!(v["months"][0]["bytes"], 0);
        let bad = Context {
            data_dir: path(&ctx),
            ..ctx.clone()
        }; // a file, not a directory
        assert!(
            Writer::open(&bad)
                .write_durable(&attempt(5, "startup"))
                .is_err()
        );
        drop(w);
        fs::remove_dir_all(ctx.data_dir).unwrap();
    }

    #[test]
    fn months_add_up_per_calendar_month() {
        assert_eq!(month(0), "1970-01");
        assert_eq!(month(951_782_400), "2000-02"); // 2000-02-29 00:00 UTC
        assert_eq!(month(1_798_761_599), "2026-12"); // 2026-12-31 23:59:59
        assert_eq!(month(1_798_761_600), "2027-01");
        let m = months(&[(1_798_761_599, 10), (1_798_761_000, 5), (1_798_761_600, 7)]);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m[0],
            json!({"month": "2026-12", "bytes": 15, "sessions": 2})
        );
        assert_eq!(m[1], json!({"month": "2027-01", "bytes": 7, "sessions": 1}));
    }

    #[test]
    fn sessions_that_did_nothing_are_left_out() {
        let dir = std::env::temp_dir().join(format!("oc-ledger-{}", std::process::id()));
        let ctx = Context {
            home: dir.clone(),
            vars: Default::default(),
            data_dir: dir.clone(),
        };
        let session = |items, bytes, failed| Line::Session {
            id: 1,
            command: "slim".into(),
            started: 1,
            finished: 1,
            items,
            bytes,
            failed,
        };
        let mut w = Writer::open(&ctx);
        w.write(&session(0, 0, 0));
        w.write(&session(0, 0, 1));
        w.write(&session(2, 10, 0));
        drop(w);
        // an empty one from before the rule
        let mut f = OpenOptions::new().append(true).open(path(&ctx)).unwrap();
        writeln!(f, "{}", serde_json::to_string(&session(0, 0, 0)).unwrap()).unwrap();
        let s = sessions(&ctx, 10);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(s["sessions"].as_array().unwrap().len(), 2);
    }
}
