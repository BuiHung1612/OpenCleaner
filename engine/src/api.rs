//! Requests the app sends, as JSON: quick ones answered at once (`call`), long ones run
//! as jobs that report events until `{"event":"done"}` (`run`).

use crate::context::Context;
use crate::rules::RuleSet;
use crate::{
    apps, clean, finders, guard, hogs, ledger, maintenance, picks, procs, size, space, status,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Version,
    /// Fast scans: every core at normal priority (off: leave room for the user's work).
    Priority {
        fast: bool,
    },
    /// Dashboard reading (CPU since the previous reading).
    Status {
        #[serde(default)]
        skip_trash: bool,
    },
    /// Trash measurement can walk a large tree; keep it separate from live metrics.
    TrashSize,
    Size {
        paths: Vec<PathBuf>,
        #[serde(default = "allocated")]
        mode: size::Mode,
        #[serde(default)]
        all_volumes: bool,
    },
    /// Space Lens: the children of `path` by size, or the startup disk overview.
    /// Emits `progress` listings while it runs, then one `space` listing.
    Space {
        path: Option<PathBuf>,
    },
    /// The cleaning rules and their groups, for the review screen.
    Rules,
    /// System Junk scan: `progress` summaries, then one `plan` (nothing is removed).
    /// `list` adds every item's path and size to its rule.
    Scan {
        #[serde(default)]
        list: bool,
    },
    /// User-initiated Dashboard preview. Only eligible, same-volume cache roots, never a general scan.
    #[cfg(target_os = "macos")]
    GoalScan { target_bytes: u64 },
    /// Windows: asks the app `name` (an exe name, as a rule's `in_use_id`) to close, as
    /// closing its window does, waits up to 10 s for it to go, then scans like `scan` with
    /// `list`. (macOS asks apps to quit itself.)
    QuitAndScan {
        name: String,
    },
    /// Remove the items of `rules` from a scanned plan, except the paths in `skip`:
    /// `progress`, then `cleaned`.
    Clean {
        plan: u64,
        rules: Vec<String>,
        #[serde(default)]
        skip: Vec<std::path::PathBuf>,
        /// for an item path, only these of its children
        #[serde(default)]
        parts: std::collections::HashMap<PathBuf, Vec<PathBuf>>,
    },
    /// Installed apps at once (`apps`), then their sizes as they are measured (`sizes`).
    Apps,
    /// What uninstalling these apps would move to the Trash: the bundles and their
    /// leftovers, as a pick list (`picks`).
    UninstallPlan {
        paths: Vec<PathBuf>,
    },
    /// Windows: starts the vendor's uninstaller of the app registered under `key`.
    RunUninstaller {
        key: String,
    },
    /// Space Lens: check the selected objects before asking for confirmation on macOS.
    TrashCheck {
        items: Vec<SpacePick>,
    },
    /// Space Lens: moves the picked paths to the Trash / Recycle Bin (`removed`).
    TrashPaths {
        items: Vec<SpacePick>,
    },
    /// Installer files in Downloads and on the Desktop (`picks`).
    Installers,
    /// Files of at least `min_mib` MiB idle for `days` days, and old screenshots (`picks`).
    LargeOld {
        #[serde(default = "large_mib")]
        min_mib: u64,
        #[serde(default = "idle_days")]
        days: i64,
    },
    /// Identical files of at least `min_mib` MiB in the user's folders (`picks`).
    Duplicates {
        #[serde(default = "one")]
        min_mib: u64,
    },
    /// Hidden items in the home folder, each with what it belongs to (`picks`).
    HomeItems,
    /// Rebuildable build folders in projects (`picks`).
    Projects {
        #[serde(default)]
        roots: Vec<PathBuf>,
    },
    /// Act on the picked `items` (indexes) of a pick list: `progress`, then `removed`.
    /// `parts`: for an index, only these children of its folder.
    Remove {
        plan: u64,
        items: Vec<usize>,
        #[serde(default)]
        parts: std::collections::HashMap<usize, Vec<PathBuf>>,
    },
    /// Universal apps that Slim Apps can cut down to their arm64 code (`picks`).
    Slim,
    /// Optimization tasks and the Touch ID state.
    Maintenance,
    /// Runs the chosen tasks that need no password; returns the script for the others
    /// (`admin_script`, for the app to run with administrator rights).
    Optimize {
        tasks: Vec<String>,
    },
    /// The script that turns Touch ID for sudo on or off (needs administrator rights).
    TouchidScript {
        enable: bool,
    },
    /// Process Doctor: stuck, heavy and left-behind processes of the user (`findings`),
    /// the apps holding the most memory (`groups`) and the machine's memory state.
    /// With `app`, inspect only that Dashboard group; with `app` and `pid`, the named
    /// raw process row. Includes neutral rows and pre-truncation `scope` totals.
    Hogs {
        app: Option<String>,
        pid: Option<i32>,
    },
    /// Quits a process listed by `hogs` (`pid` with its `started`); `force` kills it at once.
    /// Replies `outcome`: `exited`, or `still_running` after a polite request.
    QuitProcess {
        pid: i32,
        started: u64,
        #[serde(default)]
        force: bool,
    },
    /// What starts at login (`items`).
    StartupItems,
    /// Turns off one of the user's startup items (`path` and `label` as listed).
    DisableStartup {
        path: PathBuf,
        #[serde(default)]
        label: String,
    },
    /// Turns back on an item OpenCleaner turned off (`path` and `label` as listed under
    /// `turned_off` by `startup_items`).
    EnableStartup {
        path: PathBuf,
        #[serde(default)]
        label: String,
    },
    /// macOS: apps allowed to use the camera, microphone, screen, all files or
    /// accessibility (`grants`), or `needs_full_disk_access`.
    Permissions,
    /// Past cleanups, newest first.
    History {
        #[serde(default = "history_limit")]
        limit: usize,
    },
    /// Folders the user never wants scanned or removed (`paths`).
    Exclusions,
    SetExclusions {
        paths: Vec<PathBuf>,
    },
    /// Moves items OpenCleaner put in the Trash back where they were (`results`, one per
    /// item: "ok" or why not).
    PutBack {
        items: Vec<Moved>,
    },
    /// Developer Tools: what Docker and the iOS Simulator can give back (read-only).
    Devtools,
    /// Runs the cleanup commands of the chosen Developer Tools items (`freed`, `ran`, `failures`).
    DevtoolsClean {
        items: Vec<String>,
        #[serde(default)]
        docker_target: Option<crate::devtools::DockerTarget>,
    },
}

#[derive(Deserialize)]
struct SpacePick {
    path: PathBuf,
    trash_token: String,
}

#[derive(Deserialize)]
struct Moved {
    from: PathBuf,
    to: PathBuf,
}

fn history_limit() -> usize {
    200
}

fn rule_set() -> &'static RuleSet {
    static SET: OnceLock<RuleSet> = OnceLock::new();
    SET.get_or_init(RuleSet::builtin)
}

fn allocated() -> size::Mode {
    size::Mode::Allocated
}

fn large_mib() -> u64 {
    500
}

fn idle_days() -> i64 {
    180
}

fn one() -> u64 {
    1
}

fn parse(request: &str) -> Result<Request, Value> {
    serde_json::from_str(request)
        .map_err(|e| json!({"ok": false, "error": format!("bad request: {e}")}))
}

/// Answers a quick request.
pub fn call(request: &str) -> Value {
    let req = match parse(request) {
        Ok(Request::Version) => return json!({"ok": true, "version": crate::VERSION}),
        Ok(req) => req,
        Err(e) => return e,
    };
    let context = match Context::from_env() {
        Ok(ctx) => ctx,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    // MCP and the UI may be separate long-running processes sharing these settings.
    let ctx = &context;
    if let Err(e) = guard::refresh_exclusions(ctx)
        && !matches!(req, Request::SetExclusions { .. } | Request::Exclusions)
    {
        return json!({"ok": false, "error": e});
    }
    match req {
        Request::Priority { fast } => {
            crate::fs::walk::FAST.store(fast, std::sync::atomic::Ordering::Relaxed);
            json!({"ok": true})
        }
        Request::Status { skip_trash } => {
            let mut v = serde_json::to_value(status::read(!skip_trash)).unwrap_or(Value::Null);
            v["ok"] = json!(true);
            v
        }
        Request::TrashSize => json!({"ok": true, "trash_size": status::trash_size()}),
        Request::Rules => {
            let set = rule_set();
            let groups: Vec<Value> = set
                .groups
                .iter()
                .map(|g| {
                    let rules: Vec<Value> = set
                        .rules
                        .iter()
                        .filter(|r| r.group == g.id)
                        .map(|r| json!({"id": r.id, "title": r.title, "note": r.note, "default": r.default}))
                        .collect();
                    json!({"id": g.id, "title": g.title, "rules": rules})
                })
                .collect();
            json!({"ok": true, "groups": groups})
        }
        Request::RunUninstaller { key } => match apps::run_uninstaller(&key) {
            Ok(name) => {
                let mut ledger = ledger::Writer::open(ctx);
                let now = ledger::now();
                ledger.write(&ledger::Line::Session {
                    id: now,
                    command: "uninstall".into(),
                    started: now,
                    finished: now,
                    items: 1,
                    bytes: 0,
                    failed: 0,
                });
                json!({"ok": true, "started": name})
            }
            Err(e) => json!({"ok": false, "error": e}),
        },
        Request::Maintenance => {
            json!({"ok": true, "tasks": maintenance::tasks(), "touchid": maintenance::touchid_status()})
        }
        Request::Optimize { tasks } => json!({
            "ok": true,
            "results": maintenance::run_user(&tasks),
            "admin_script": maintenance::admin_script(&tasks),
        }),
        Request::TouchidScript { enable } => match maintenance::touchid_script(enable) {
            Ok(script) => json!({"ok": true, "script": script}),
            Err(e) => json!({"ok": false, "error": e}),
        },
        // a damaged list: nothing is removed until it is saved again (setting it replaces it)
        Request::Exclusions => match guard::load_exclusions(ctx) {
            Ok(paths) => json!({"ok": true, "paths": paths}),
            Err(e) => json!({"ok": false, "error": e, "paths": []}),
        },
        Request::SetExclusions { paths } => match guard::set_exclusions(ctx, paths) {
            Ok(()) => json!({"ok": true, "paths": guard::exclusions(ctx)}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        },
        Request::TrashCheck { items } => {
            #[cfg(target_os = "macos")]
            {
                let mut failures = Vec::new();
                let mut permission_hints = Vec::new();
                let mut checked = Vec::with_capacity(items.len());
                for item in items {
                    let (reason, hint) =
                        match guard::check_trash_path_checked(&item.path, &item.trash_token, ctx) {
                            Err(why) => (Some(why.to_string()), None),
                            Ok(real) => match crate::trash::trash_preflight(&real) {
                                Ok(()) => (None, None),
                                Err(e) => (Some(e.to_string()), crate::trash::permission_hint(&real, &ctx.home, &e)),
                            },
                        };
                    checked.push(json!({
                        "path": item.path, "trash_token": item.trash_token, "ready": reason.is_none(),
                        "reason": reason, "permission_area": hint.as_ref().map(|h| h.area)
                    }));
                    if let Some(why) = reason {
                        failures.push(format!("{}: {why}", item.path.display()));
                    }
                    permission_hints.extend(hint);
                }
                json!({"ok": true, "items": checked, "failures": failures, "permission_hints": permission_hints})
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = items;
                json!({"ok": false, "error": "Trash preflight is only available on macOS"})
            }
        }
        Request::PutBack { items } => {
            let stamps = ledger::trashed_stamps(
                ctx,
                items.iter().map(|m| (m.from.as_path(), m.to.as_path())),
            );
            let results: Vec<String> = items
                .iter()
                .zip(stamps)
                .map(|(m, recorded)| {
                    let was = match recorded {
                        Ok(s) => s,
                        Err(why) => return why.to_string(),
                    };
                    match crate::trash::put_back_checked(&m.from, &m.to, &was) {
                        Ok(()) => "ok".into(),
                        Err(e) => e.to_string(),
                    }
                })
                .collect();
            json!({"ok": true, "results": results})
        }
        Request::Hogs { app, pid } => {
            let scope = match (app.as_deref(), pid) {
                (None, None) => None,
                (Some(app), pid) if !app.trim().is_empty() => Some(hogs::Scope { app, pid }),
                _ => return json!({"ok": false, "error": "Choose a named app or process."}),
            };
            let report = match hogs::read_scoped(scope) {
                Ok(report) => report,
                Err(error) => return json!({"ok": false, "error": error}),
            };
            let mut v = serde_json::to_value(report).unwrap_or(Value::Null);
            v["ok"] = json!(true);
            v
        }
        Request::QuitProcess {
            pid,
            started,
            force,
        } => match hogs::quit(pid, started, force) {
            Ok(outcome) => json!({"ok": true, "outcome": outcome}),
            Err(e) => json!({"ok": false, "error": e}),
        },
        Request::StartupItems => {
            json!({"ok": true, "items": crate::startup::list(ctx), "turned_off": crate::startup::turned_off(ctx)})
        }
        Request::EnableStartup { path, label } => {
            match crate::startup::enable(ctx, &path, &label) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        Request::DisableStartup { path, label } => {
            match crate::startup::disable(ctx, &path, &label) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        Request::Permissions => {
            #[cfg(target_os = "macos")]
            let mut v = crate::startup::permissions(ctx);
            #[cfg(not(target_os = "macos"))]
            let mut v = json!({"grants": [], "needs_full_disk_access": false});
            v["ok"] = json!(true);
            v
        }
        Request::Devtools => {
            let mut v = serde_json::to_value(crate::devtools::list(ctx)).unwrap_or(Value::Null);
            v["ok"] = json!(true);
            v
        }
        Request::DevtoolsClean { items, docker_target } => {
            let mut v =
                serde_json::to_value(crate::devtools::clean(ctx, &items, docker_target.as_ref())).unwrap_or(Value::Null);
            v["ok"] = json!(true);
            v
        }
        Request::History { limit } => {
            let mut v = ledger::sessions(ctx, limit);
            v["ok"] = json!(true);
            v
        }
        req => {
            let mut out = Vec::new();
            run_request(req, ctx, &AtomicBool::new(false), &mut |v| out.push(v));
            json!({"ok": true, "events": out})
        }
    }
}

/// Runs a request as a job, reporting each event; the last one is `{"event":"done"}`.
pub fn run(request: &str, cancel: &AtomicBool, emit: &mut dyn FnMut(Value)) {
    // scans and removals yield the CPU and the disk to whatever the user is doing
    crate::fs::walk::background();
    match parse(request) {
        Err(e) => emit(json!({"event": "error", "error": e["error"]})),
        Ok(Request::Version) => emit(json!({"event": "version", "version": crate::VERSION})),
        Ok(req) => match Context::from_env() {
            Ok(ctx) => match guard::refresh_exclusions(&ctx) {
                Ok(()) => run_request(req, &ctx, cancel, emit),
                Err(e) => emit(json!({"event": "error", "error": e})),
            },
            Err(e) => emit(json!({"event": "error", "error": e})),
        },
    }
    emit(json!({"event": "done"}));
}

/// Asks the app to close (taskkill without /F: its windows get WM_CLOSE, so it can save
/// first), then waits for it to go.
fn quit_app(name: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // an exe name only: never a path or a filter
        if name.is_empty() || name.contains(['\\', '/', '"', '*']) {
            return;
        }
        let _ = std::process::Command::new("taskkill")
            .args(["/IM", name])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output();
    }
    for _ in 0..40 {
        if !procs::Running::snapshot().contains(name) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

fn run_request(req: Request, ctx: &Context, cancel: &AtomicBool, emit: &mut dyn FnMut(Value)) {
    match req {
        Request::Version => emit(json!({"event": "version", "version": crate::VERSION})),
        Request::Priority { fast } => {
            crate::fs::walk::FAST.store(fast, std::sync::atomic::Ordering::Relaxed);
            emit(json!({"event": "priority", "fast": fast}));
        }
        Request::Status { skip_trash } => {
            let mut v = serde_json::to_value(status::read(!skip_trash)).unwrap_or(Value::Null);
            v["event"] = json!("status");
            emit(v);
        }
        Request::TrashSize => {
            emit(json!({"event": "trash_size", "trash_size": status::trash_size()}))
        }
        Request::Size {
            paths,
            mode,
            all_volumes,
        } => {
            let opts = size::Options {
                mode,
                one_volume: !all_volumes,
                ..Default::default()
            };
            let policy = match guard::ScanExclusions::load(ctx) {
                Ok(policy) => policy,
                Err(e) => { emit(json!({"event":"error","error":e})); return; }
            };
            let links = size::Links::default();
            for path in paths {
                match size::measure_filtered(&path, &opts, &links, cancel, &policy) {
                    Ok(r) => emit(json!({"event": "size", "path": path, "report": r})),
                    Err(e) => emit(json!({"event": "size", "path": path, "error": e.to_string()})),
                }
            }
        }
        Request::Rules
        | Request::History { .. }
        | Request::Exclusions
        | Request::SetExclusions { .. }
        | Request::PutBack { .. }
        | Request::TrashCheck { .. }
        | Request::Maintenance
        | Request::RunUninstaller { .. }
        | Request::Optimize { .. }
        | Request::TouchidScript { .. }
        | Request::Hogs { .. }
        | Request::QuitProcess { .. }
        | Request::StartupItems
        | Request::DisableStartup { .. }
        | Request::EnableStartup { .. }
        | Request::Permissions
        | Request::Devtools
        | Request::DevtoolsClean { .. } => emit(json!({"event": "error", "error": "use call"})),
        Request::Apps => {
            let list = apps::list(ctx, &procs::Running::snapshot());
            emit(json!({"event": "apps", "apps": list}));
            let paths: Vec<PathBuf> = list.iter().map(|a| a.path.clone()).collect();
            let mut progress =
                |sizes: &[u64]| emit(json!({"event": "sizes", "sizes": sizes, "final": false}));
            let sizes = apps::sizes(ctx, &paths, cancel, &mut progress);
            emit(json!({"event": "sizes", "sizes": sizes, "final": true}));
        }
        Request::UninstallPlan { paths } => {
            let running = procs::Running::snapshot();
            let known = apps::list(ctx, &running);
            let mut all = Vec::new();
            for path in &paths {
                match known.iter().find(|a| a.path == *path) {
                    Some(app) => {
                        all.extend(apps::uninstall_plan(app, &known, &paths, ctx, cancel))
                    }
                    None => emit(
                        json!({"event": "error", "path": path, "error": "not an installed app OpenCleaner can remove"}),
                    ),
                }
            }
            emit_value("picks", &picks::store("uninstall", all, ctx), emit);
        }
        Request::Slim => {
            #[cfg(target_os = "macos")]
            let found = crate::slim::candidates(
                &apps::list(ctx, &procs::Running::snapshot()),
                &ledger::slim_refusals(ctx),
            );
            #[cfg(not(target_os = "macos"))]
            let found = Vec::new();
            emit_value("picks", &picks::store("slim", found, ctx), emit);
        }
        Request::TrashPaths { items } => {
            let mut ledger = ledger::Writer::open(ctx);
            let session = ledger::now();
            let mut removed = 0;
            let mut failed = Vec::new();
            let mut permission_hints = Vec::new();
            let mut undo = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let p = &item.path;
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                // Space Lens moves what the user points at, but never from or holding an
                // excluded folder, checked where the item really is
                let (p, result) = match guard::check_trash_path_checked(p, &item.trash_token, ctx) {
                    Ok(real) => {
                        let r = crate::trash::move_to_trash(&real);
                        (real, r)
                    }
                    Err(why) => (p.clone(), Err(std::io::Error::other(why))),
                };
                let (word, reason, trashed) = match result {
                    Ok(to) => {
                        removed += 1;
                        ("removed", None, to)
                    }
                    Err(e) => {
                        failed.push(format!("{}: {e}", p.display()));
                        if let Some(hint) = crate::trash::permission_hint(&p, &ctx.home, &e) {
                            permission_hints.push(hint);
                        }
                        ("failed", Some(e.to_string()), None)
                    }
                };
                if let Some(receipt) = ledger.write_with_undo(&ledger::Line::Item {
                    session,
                    rule: "space_lens".into(),
                    path: p,
                    bytes: 0,
                    result: word.into(),
                    reason,
                    stamp: trashed.as_deref().and_then(guard::stamp),
                    trashed,
                }, ledger::Retained::default()) {
                    undo.push(receipt);
                }
                emit(json!({"event": "trash_progress", "processed": index + 1, "removed": removed}));
            }
            ledger.write(&ledger::Line::Session {
                id: session,
                command: "space_lens".into(),
                started: session,
                finished: ledger::now(),
                items: removed,
                bytes: 0,
                failed: failed.len() as u64,
            });
            emit(
                json!({"event": "removed", "removed": removed, "failed": failed.len(), "failures": failed,
                    "permission_hints": permission_hints, "undo": undo}),
            );
        }
        Request::LargeOld { min_mib, days } => {
            let found = crate::files::large_old(ctx, min_mib, days, cancel);
            emit_value("picks", &picks::store("large_old", found, ctx), emit);
        }
        Request::Duplicates { min_mib } => {
            let found = crate::files::duplicates(ctx, min_mib, cancel);
            emit_value("picks", &picks::store("duplicates", found, ctx), emit);
        }
        Request::Installers => {
            let found = finders::installers(ctx);
            emit_value("picks", &picks::store("installers", found, ctx), emit);
        }
        Request::HomeItems => {
            let found = crate::dotfiles::home_items(ctx, cancel);
            emit_value("picks", &picks::store("home_items", found, ctx), emit);
        }
        Request::Projects { roots } => {
            let found = finders::projects(ctx, &roots, cancel);
            emit_value("picks", &picks::store("projects", found, ctx), emit);
        }
        Request::Remove { plan, items, parts } => {
            let mut progress = |o: &picks::Outcome, total: u64| {
                let mut v = serde_json::to_value(o).unwrap_or(Value::Null);
                v["event"] = json!("progress");
                v["total"] = json!(total);
                emit(v);
            };
            match picks::execute(ctx, plan, &items, &parts, cancel, &mut progress) {
                Ok(outcome) => {
                    let mut v = serde_json::to_value(&outcome).unwrap_or(Value::Null);
                    v["event"] = json!("removed");
                    v["undo"] = json!(outcome.undo);
                    emit(v);
                }
                Err(e) => emit(json!({"event": "removed", "error": e})),
            }
        }
        #[cfg(target_os = "macos")]
        Request::GoalScan { target_bytes } => {
            let running = procs::Running::snapshot();
            match clean::goal::scan(ctx, rule_set(), &running, target_bytes, cancel) {
                Ok(plan) => emit_value("goal_plan", &plan, emit),
                Err(error) => emit(json!({"event": "error", "error": error})),
            }
        }
        Request::QuitAndScan { name } => {
            quit_app(&name);
            run_request(Request::Scan { list: true }, ctx, cancel, emit);
        }
        Request::Scan { list } => {
            let t = std::time::Instant::now();
            let running = procs::Running::snapshot();
            if std::env::var_os("OC_TRACE").is_some() {
                eprintln!("scan: running apps in {:?}", t.elapsed());
            }
            let mut progress = |p: &clean::PlanSummary| emit_value("progress", p, &mut *emit);
            let plan = clean::scan_with(ctx, rule_set(), &running, list, cancel, &mut progress);
            emit_value("plan", &plan, emit);
        }
        Request::Clean {
            plan,
            rules,
            skip,
            parts,
        } => {
            let mut progress = |o: &clean::Outcome, total: u64| {
                let mut v = serde_json::to_value(o).unwrap_or(Value::Null);
                v["event"] = json!("progress");
                v["total"] = json!(total);
                emit(v);
            };
            match clean::execute(ctx, plan, &rules, &skip, &parts, cancel, &mut progress) {
                Ok(outcome) => emit_value("cleaned", &outcome, emit),
                Err(e) => emit(json!({"event": "cleaned", "error": e})),
            }
        }
        Request::Space { path } => {
            let mut progress = |l: &space::Listing| emit_listing("progress", l, &mut *emit);
            let result = guard::ScanExclusions::load(ctx).map_err(std::io::Error::other)
                .and_then(|policy| match &path {
                    Some(p) => space::list_filtered(p, Some(&ctx.data_dir), cancel, &mut progress, &policy),
                    None => space::overview_filtered(Some(&ctx.data_dir), cancel, &mut progress, &policy),
                });
            match result {
                Ok(l) => emit_listing("space", &l, emit),
                Err(e) => emit(json!({"event": "space", "path": path, "error": e.to_string()})),
            }
        }
    }
}

fn emit_listing(event: &str, listing: &space::Listing, emit: &mut dyn FnMut(Value)) {
    let mut v = serde_json::to_value(listing).unwrap_or(Value::Null);
    v["event"] = json!(event);
    emit(v);
}

fn emit_value<T: serde::Serialize>(event: &str, value: &T, emit: &mut dyn FnMut(Value)) {
    let mut v = serde_json::to_value(value).unwrap_or(Value::Null);
    v["event"] = json!(event);
    emit(v);
}
