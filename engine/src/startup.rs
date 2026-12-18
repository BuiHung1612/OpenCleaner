//! Startup Items: what starts when the user logs in, turning off the user's own ones, and
//! (macOS) which apps hold privacy permissions.
//!
//! macOS: launchd property lists in ~/Library/LaunchAgents (the user's: may be turned off)
//! and /Library/LaunchAgents, /Library/LaunchDaemons (the system's: shown only, changing
//! them needs administrator rights). Login items added in System Settings (SMAppService)
//! live in a database only root can read, without a public API to list them: not listed.
//! Windows: the Run keys of the user and the machine, and the two Startup folders.
//!
//! Turning an item off records it in the history so it can be put back: the plist or
//! shortcut goes to the Trash / Recycle Bin, a Run value's command is kept in the ledger.

use crate::context::Context;
use crate::guard::{self, Purpose, Refusal};
use crate::ledger::{self, Line};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub name: String,
    /// The plist or shortcut; for a Run value, its registry key.
    pub path: PathBuf,
    /// launchd label, or the Run value's name.
    pub label: String,
    pub program: String,
    /// "user": OpenCleaner may turn it off; "system": needs administrator rights.
    pub scope: &'static str,
    pub enabled: bool,
}

/// A friendly name: the app the program lives in, else the program's file name, else the
/// label.
fn display_name(program: &str, label: &str) -> String {
    let p = Path::new(program);
    p.ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"))
        .or(Some(p).filter(|p| !p.as_os_str().is_empty()))
        .and_then(|a| a.file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| label.to_string())
}

/// A launchd job's name: the app any of its arguments lives in; else, for a job run
/// through a shell or interpreter ("sh -c …"), the first program path it runs; else the
/// program's file name; else the label.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn job_name(exe: &str, args: &[String], label: &str) -> String {
    const RUNNERS: [&str; 10] = [
        "sh",
        "bash",
        "zsh",
        "env",
        "python3",
        "python",
        "osascript",
        "open",
        "perl",
        "ruby",
    ];
    let words: Vec<&str> = args
        .iter()
        .flat_map(|a| a.split_whitespace())
        .map(|w| w.trim_matches(|c| c == '"' || c == '\''))
        .collect();
    let in_app = words.iter().map(Path::new).find_map(|p| {
        p.ancestors()
            .find(|a| a.extension().is_some_and(|e| e == "app"))
    });
    if let Some(app) = in_app {
        return display_name(&app.to_string_lossy(), label);
    }
    let runner = |w: &str| {
        Path::new(w)
            .file_name()
            .is_some_and(|n| RUNNERS.contains(&n.to_string_lossy().as_ref()))
    };
    if !runner(exe) {
        return display_name(exe, label);
    }
    words
        .iter()
        .find(|w| w.starts_with('/') && !runner(w))
        .map_or_else(|| label.to_string(), |w| display_name(w, label))
}

/// A file that may be turned off: a plain file sitting directly in `dir`, inside the
/// home, with no link on the way (the System Junk guards, with `dir` as the root).
pub fn check_user_file(ctx: &Context, path: &Path, dir: &Path) -> Result<(), Refusal> {
    if path.parent() != Some(dir) {
        return Err("not directly in the startup folder");
    }
    guard::check_for(path, dir, ctx, Purpose::Clean)?;
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err("not a plain file");
    }
    Ok(())
}

/// Construct the recovery record while the original is still known.
fn recovery_record(item: &Item, session: u64, trashed: Option<PathBuf>, reg_type: Option<u32>) -> Line {
    let stamp = trashed.as_deref().and_then(guard::stamp);
    Line::Startup {
        session,
        path: item.path.clone(),
        label: item.label.clone(),
        program: item.program.clone(),
        trashed,
        stamp,
        reg_type,
    }
}

fn record_session(ledger: &mut ledger::Writer, now: u64) {
    ledger.write(&Line::Session {
        id: now,
        command: "startup".into(),
        started: now,
        finished: ledger::now(),
        items: 1,
        bytes: 0,
        failed: 0,
    });
}

/// Records files that went to the Trash. If logging fails they can still be restored there.
fn record(ctx: &Context, item: &Item, trashed: Option<PathBuf>) {
    let mut ledger = ledger::Writer::open(ctx);
    let now = ledger::now();
    ledger.write(&recovery_record(item, now, trashed, None));
    record_session(&mut ledger, now);
}

/// Registry values do not have a Trash. Do not remove one until its undo record is durable.
#[cfg(any(windows, test))]
fn record_run_change(
    ctx: &Context,
    item: &Item,
    kind: u32,
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut ledger = ledger::Writer::open(ctx);
    let now = ledger::now();
    ledger.write_durable(&recovery_record(item, now, None, Some(kind)))
        .map_err(|e| format!("Could not save startup recovery information; not changed: {e}"))?;
    change()?;
    record_session(&mut ledger, now);
    Ok(())
}

/// What OpenCleaner turned off, oldest first, the latest record of each item only, with
/// where its file went in the Trash.
#[cfg(any(target_os = "macos", windows))]
/// What the latest record of `path` says its plist looked like in the Trash.
#[cfg(target_os = "macos")]
fn stamp_of(ctx: &Context, path: &Path) -> Option<guard::Stamp> {
    ledger::lines(ctx)
        .filter_map(|l| match l {
            Line::Startup { path: p, stamp, .. } if p == path => Some(stamp),
            _ => None,
        })
        .last()
        .flatten()
}

fn records(ctx: &Context) -> Vec<(Item, Option<PathBuf>)> {
    let mut out: Vec<(Item, Option<PathBuf>)> = Vec::new();
    for line in ledger::lines(ctx) {
        if let Line::Startup {
            path,
            label,
            program,
            trashed,
            ..
        } = line
        {
            out.retain(|(i, _)| !(i.path == path && i.label == label));
            out.push((
                Item {
                    name: display_name(&program, &label),
                    path,
                    label,
                    program,
                    scope: "user",
                    enabled: false,
                },
                trashed,
            ));
        }
    }
    out
}

/// The registry type to write a Run value back with: the one recorded when it was turned
/// off (REG_SZ 1 or REG_EXPAND_SZ 2); for older records, expandable if it holds a %VAR%.
#[cfg(any(windows, test))]
fn restore_type(recorded: Option<u32>, program: &str) -> u32 {
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    match recorded {
        Some(t @ (REG_SZ | REG_EXPAND_SZ)) => t,
        _ if program.contains('%') => REG_EXPAND_SZ,
        _ => REG_SZ,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn run_values_come_back_with_their_type() {
        use super::restore_type;
        assert_eq!(
            restore_type(Some(1), "%TEMP%\\x.exe"),
            1,
            "recorded: kept as it was"
        );
        assert_eq!(restore_type(Some(2), "C:\\x.exe"), 2);
        assert_eq!(restore_type(None, "%TEMP%\\x.exe"), 2, "old line: guessed");
        assert_eq!(restore_type(None, "C:\\x.exe"), 1);
        assert_eq!(restore_type(Some(7), "C:\\x.exe"), 1, "never another type");
    }

    #[test]
    fn registry_change_requires_durable_recovery_and_only_logs_success_afterward() {
        use super::*;
        let dir = std::env::temp_dir().join(format!(
            "oc-startup-recovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        ));
        std::fs::create_dir(&dir).unwrap();
        let data_dir = dir.join("data");
        let ctx = Context { home: dir.clone(), vars: Default::default(), data_dir: data_dir.clone() };
        let item = Item {
            name: "Example".into(),
            path: "fake-registry-path".into(),
            label: "Example".into(),
            program: "%HOME%/example.exe".into(),
            scope: "user",
            enabled: true,
        };
        // The recovery path is unavailable, even if the test runs with elevated permissions.
        std::fs::write(&data_dir, b"not a directory").unwrap();
        let failed = record_run_change(&ctx, &item, 2, || panic!("must not touch registry"));
        assert!(failed.is_err());
        std::fs::remove_file(&data_dir).unwrap();

        record_run_change(&ctx, &item, 2, || {
            assert!(matches!(
                ledger::lines(&ctx).next(),
                Some(Line::Startup { program, reg_type: Some(2), .. }) if program == item.program
            ));
            assert!(ledger::sessions(&ctx, 5)["sessions"].as_array().unwrap().is_empty());
            Ok(())
        }).unwrap();
        assert_eq!(ledger::sessions(&ctx, 5)["sessions"][0]["items"], 1);

        let failed = record_run_change(&ctx, &item, 2, || Err("changed externally".into()));
        assert_eq!(failed, Err("changed externally".into()));
        assert_eq!(ledger::sessions(&ctx, 5)["sessions"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn jobs_run_through_a_shell_are_named_after_what_they_run() {
        use super::job_name;
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sh = args(&["/bin/sh", "-c", "exec '/opt/tools/bin/syncd' --quiet"]);
        assert_eq!(job_name("/bin/sh", &sh, "com.x.sync"), "syncd");
        let app = args(&[
            "/bin/sh",
            "-c",
            "/Applications/Foo.app/Contents/MacOS/helper",
        ]);
        assert_eq!(job_name("/bin/sh", &app, "l"), "Foo");
        assert_eq!(
            job_name("/bin/sh", &args(&["/bin/sh", "-c", "echo hi"]), "com.x.y"),
            "com.x.y"
        );
        assert_eq!(job_name("/usr/local/bin/tool", &[], "l"), "tool");
    }
}

#[cfg(target_os = "macos")]
pub use mac::{
    agents_dir, disable, enable, list, permissions, put_back, read_plist, read_tcc, turned_off,
};

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use serde_json::{Value, json};
    use std::process::Command;

    pub fn agents_dir(ctx: &Context) -> PathBuf {
        ctx.home.join("Library/LaunchAgents")
    }

    pub fn read_plist(path: &Path, scope: &'static str) -> Option<Item> {
        let v = plist::Value::from_file(path).ok()?;
        let d = v.as_dictionary()?;
        let text = |k: &str| d.get(k).and_then(|v| v.as_string()).map(str::to_owned);
        // a plist without a label (a leftover) still shows under its file name
        let label = text("Label").filter(|l| !l.is_empty()).unwrap_or_else(|| {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let args: Vec<String> = d
            .get("ProgramArguments")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_string().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let exe = text("Program")
            .or_else(|| args.first().cloned())
            .unwrap_or_default();
        let program = if args.is_empty() {
            exe.clone()
        } else {
            args.join(" ")
        };
        Some(Item {
            name: job_name(&exe, &args, &label),
            path: path.to_path_buf(),
            label,
            program,
            scope,
            enabled: !d
                .get("Disabled")
                .and_then(|v| v.as_boolean())
                .unwrap_or(false),
        })
    }

    fn list_dir(dir: &Path, scope: &'static str, policy: &guard::ScanExclusions) -> Vec<Item> {
        if policy.blocks_root(dir) { return Vec::new(); }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut items: Vec<Item> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| !policy.blocks_root(p) && p.extension().is_some_and(|e| e == "plist"))
            .filter_map(|p| read_plist(&p, scope))
            .collect();
        items.sort_by_key(|i| i.name.to_lowercase());
        items
    }

    pub fn list(ctx: &Context) -> Vec<Item> {
        let Ok(policy) = guard::ScanExclusions::load(ctx) else { return Vec::new(); };
        let mut out = list_dir(&agents_dir(ctx), "user", &policy);
        for dir in ["/Library/LaunchAgents", "/Library/LaunchDaemons"] {
            out.extend(list_dir(Path::new(dir), "system", &policy));
        }
        // the same job installed twice (an agent and a daemon, or user and system): once
        let mut seen = std::collections::HashSet::new();
        out.retain(|i| seen.insert((i.label.clone(), i.program.clone())));
        out
    }

    /// Stops the agent now (`launchctl bootout`) and moves its plist to the Trash, so it
    /// does not start at the next login. `_label` is for Windows Run values.
    pub fn disable(ctx: &Context, path: &Path, _label: &str) -> Result<(), String> {
        check_user_file(ctx, path, &agents_dir(ctx))?;
        let item = read_plist(path, "user").ok_or("not a launchd property list")?;
        let uid = unsafe { libc::getuid() };
        // an agent that is not loaded fails here; the file going is what matters
        let _ = Command::new("/bin/launchctl")
            .arg("bootout")
            .arg(format!("gui/{uid}"))
            .arg(path)
            .output();
        let trashed = crate::trash::move_to_trash(path).map_err(|e| e.to_string())?;
        record(ctx, &item, trashed);
        Ok(())
    }

    /// The plist of a record in the Trash: where the history says, or (older records) the
    /// same name in the home Trash, if it still holds that agent.
    fn trashed_copy(ctx: &Context, item: &Item, trashed: &Option<PathBuf>) -> Option<PathBuf> {
        let p = match trashed {
            Some(t) => t.clone(),
            None => ctx.home.join(".Trash").join(item.path.file_name()?),
        };
        (read_plist(&p, "user")?.label == item.label).then_some(p)
    }

    /// Items OpenCleaner turned off that can be turned back on: the plist is in the Trash
    /// and nothing took its place. Newest first.
    pub fn turned_off(ctx: &Context) -> Vec<Item> {
        records(ctx)
            .into_iter()
            .rev()
            .filter(|(i, t)| {
                std::fs::symlink_metadata(&i.path).is_err() && trashed_copy(ctx, i, t).is_some()
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Moves a plist OpenCleaner turned off back from the Trash to where it was: only
    /// directly into the user's LaunchAgents, never over something that is there now.
    pub fn put_back(ctx: &Context, path: &Path) -> Result<(), String> {
        let dir = agents_dir(ctx);
        if path.parent() != Some(dir.as_path()) {
            return Err("not directly in the startup folder".into());
        }
        guard::check_for(path, &dir, ctx, Purpose::Clean)?;
        let (item, trashed) = records(ctx)
            .into_iter()
            .rev()
            .find(|(i, _)| i.path == path)
            .ok_or("not turned off by OpenCleaner")?;
        let from = trashed_copy(ctx, &item, &trashed).ok_or("no longer in the Trash")?;
        // the very file that went to the Trash (newer records say what it was); older
        // records fall back to the label check in trashed_copy
        match stamp_of(ctx, path) {
            Some(was) => crate::trash::put_back_checked(path, &from, &was),
            None => crate::trash::put_back(path, &from),
        }
        .map_err(|e| e.to_string())
    }

    /// Turns an item OpenCleaner turned off back on: its plist back in place, then loaded
    /// (`launchctl bootstrap`). `_label` is for Windows Run values.
    pub fn enable(ctx: &Context, path: &Path, _label: &str) -> Result<(), String> {
        put_back(ctx, path)?;
        let uid = unsafe { libc::getuid() };
        // not loaded now (already loaded, or refused): it still starts at the next login
        let _ = Command::new("/bin/launchctl")
            .arg("bootstrap")
            .arg(format!("gui/{uid}"))
            .arg(path)
            .output();
        Ok(())
    }

    /// TCC services shown, by the short name the app uses.
    const SERVICES: &[(&str, &str)] = &[
        ("kTCCServiceCamera", "camera"),
        ("kTCCServiceMicrophone", "microphone"),
        ("kTCCServiceScreenCapture", "screen"),
        ("kTCCServiceSystemPolicyAllFiles", "files"),
        ("kTCCServiceAccessibility", "accessibility"),
    ];

    /// The allowed grants in one TCC database. A missing database has none; one that
    /// cannot be read (no Full Disk Access) is an error.
    pub fn read_tcc(db: &Path) -> Result<Vec<Value>, String> {
        match std::fs::metadata(db) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.to_string()),
            Ok(_) => {}
        }
        let names: Vec<String> = SERVICES.iter().map(|(s, _)| format!("'{s}'")).collect();
        let query = format!(
            "SELECT service, client FROM access WHERE auth_value = 2 AND service IN ({})",
            names.join(",")
        );
        let out = Command::new("/usr/bin/sqlite3")
            .args(["-readonly", "-json"])
            .arg(db)
            .arg(query)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
        Ok(rows
            .iter()
            .filter_map(|r| {
                let service = SERVICES.iter().find(|(s, _)| r["service"] == *s)?.1;
                Some(json!({"service": service, "client": r["client"]}))
            })
            .collect())
    }

    /// Grants from the user's and the system's databases (camera and microphone live in
    /// the user's, the others in the system's). Reading them needs Full Disk Access.
    pub fn permissions(ctx: &Context) -> Value {
        let mut grants = Vec::new();
        for db in [
            ctx.home
                .join("Library/Application Support/com.apple.TCC/TCC.db"),
            PathBuf::from("/Library/Application Support/com.apple.TCC/TCC.db"),
        ] {
            match read_tcc(&db) {
                Ok(g) => grants.extend(g),
                Err(_) => return json!({"grants": [], "needs_full_disk_access": true}),
            }
        }
        json!({"grants": grants, "needs_full_disk_access": false})
    }
}

#[cfg(windows)]
pub use win::{disable, enable, list, turned_off};

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        RRF_NOEXPAND, RRF_RT_REG_BINARY, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey,
        RegDeleteKeyValueW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
    };

    /// The user's Run values OpenCleaner removed that are still gone. Newest first.
    pub fn turned_off(ctx: &Context) -> Vec<Item> {
        records(ctx)
            .into_iter()
            .rev()
            .filter(|(i, _)| {
                i.path == Path::new(HKCU_RUN) && value(HKEY_CURRENT_USER, RUN, &i.label).is_none()
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Writes back the user's Run value `label` with the command the history kept, unless
    /// a value of that name is there now. (Shortcuts went to the Recycle Bin: restored
    /// from there.)
    pub fn enable(ctx: &Context, path: &Path, label: &str) -> Result<(), String> {
        if path != Path::new(HKCU_RUN) {
            return Err("only the user's Run values can be turned back on here".into());
        }
        let (item, _) = records(ctx)
            .into_iter()
            .rev()
            .find(|(i, _)| i.path == path && i.label == label)
            .ok_or("not turned off by OpenCleaner")?;
        if value(HKEY_CURRENT_USER, RUN, label).is_some() {
            return Err("something else is there now".into());
        }
        // the type it had (the latest record of it), read without expanding
        let recorded = ledger::lines(ctx)
            .filter_map(|l| match l {
                Line::Startup {
                    path: p,
                    label: l,
                    reg_type,
                    ..
                } if p == path && l == label => Some(reg_type),
                _ => None,
            })
            .last()
            .flatten();
        let kind = restore_type(recorded, &item.program);
        let (sub, name, data) = (wide(RUN), wide(label), wide(&item.program));
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                sub.as_ptr(),
                name.as_ptr(),
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("the registry refused (error {rc})"));
        }
        Ok(())
    }

    const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const APPROVED: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";
    const HKCU_RUN: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn startup_dir(ctx: &Context) -> Option<PathBuf> {
        Some(
            ctx.vars
                .get("APPDATA")?
                .join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"),
        )
    }

    /// A Run value's command as stored (environment variables not expanded).
    fn value(key: HKEY, sub: &str, name: &str) -> Option<String> {
        value_typed(key, sub, name).map(|(v, _)| v)
    }

    /// A Run value's command and registry type (REG_SZ or REG_EXPAND_SZ), whatever its length.
    fn value_typed(key: HKEY, sub: &str, name: &str) -> Option<(String, u32)> {
        let (sub, name) = (wide(sub), wide(name));
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        // ask the size first; retry if the value grew in between
        for _ in 0..4 {
            let mut bytes = 0u32;
            let rc = unsafe {
                RegGetValueW(
                    key,
                    sub.as_ptr(),
                    name.as_ptr(),
                    flags,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut bytes,
                )
            };
            if rc != ERROR_SUCCESS {
                return None;
            }
            let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
            let mut bytes = (buf.len() * 2) as u32;
            let mut kind = 0u32;
            let rc = unsafe {
                RegGetValueW(
                    key,
                    sub.as_ptr(),
                    name.as_ptr(),
                    flags,
                    &mut kind,
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if rc == ERROR_MORE_DATA {
                continue;
            }
            if rc != ERROR_SUCCESS {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Some((String::from_utf16_lossy(&buf[..end]), kind));
        }
        None
    }

    /// Task Manager's on/off switch: an odd first byte under StartupApproved means off.
    fn approved(root: HKEY, kind: &str, name: &str) -> bool {
        let (sub, name) = (wide(&format!("{APPROVED}\\{kind}")), wide(name));
        let mut data = [0u8; 12];
        let mut len = data.len() as u32;
        let rc = unsafe {
            RegGetValueW(
                root,
                sub.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_BINARY,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut len,
            )
        };
        rc != ERROR_SUCCESS || data[0] & 1 == 0
    }

    fn run_values(root: HKEY, view: u32, scope: &'static str, shown: &str) -> Vec<Item> {
        let mut out = Vec::new();
        let mut key: HKEY = std::ptr::null_mut();
        let path = wide(RUN);
        if unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ | view, &mut key) }
            != ERROR_SUCCESS
        {
            return out;
        }
        let mut index = 0u32;
        loop {
            let mut name = [0u16; 16384];
            let mut len = name.len() as u32;
            let rc = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != ERROR_SUCCESS {
                break;
            }
            index += 1;
            let label = String::from_utf16_lossy(&name[..len as usize]);
            let Some(program) = value(key, "", &label) else {
                continue;
            };
            // the program is the quoted part, or the first word
            let exe = match program.strip_prefix('"') {
                Some(rest) => rest.split('"').next(),
                None => program.split(' ').next(),
            }
            .unwrap_or("")
            .to_string();
            out.push(Item {
                name: display_name(&exe, &label),
                path: PathBuf::from(shown),
                enabled: approved(root, "Run", &label),
                label,
                program,
                scope,
            });
        }
        unsafe { RegCloseKey(key) };
        out
    }

    fn folder(dir: &Path, scope: &'static str, root: HKEY, policy: &guard::ScanExclusions) -> Vec<Item> {
        if policy.blocks_root(dir) { return Vec::new(); }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| !policy.blocks_root(&e.path()) && !e.file_name().eq_ignore_ascii_case("desktop.ini"))
            .map(|e| {
                let label = e.file_name().to_string_lossy().into_owned();
                Item {
                    name: e
                        .path()
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                    path: e.path(),
                    program: e.path().to_string_lossy().into(),
                    enabled: approved(root, "StartupFolder", &label),
                    label,
                    scope,
                }
            })
            .collect()
    }

    pub fn list(ctx: &Context) -> Vec<Item> {
        let Ok(policy) = guard::ScanExclusions::load(ctx) else { return Vec::new(); };
        let mut out = run_values(HKEY_CURRENT_USER, 0, "user", HKCU_RUN);
        if let Some(dir) = startup_dir(ctx) {
            out.extend(folder(&dir, "user", HKEY_CURRENT_USER, &policy));
        }
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let shown = "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
            for item in run_values(HKEY_LOCAL_MACHINE, view, "system", shown) {
                if !out
                    .iter()
                    .any(|i| i.path == item.path && i.label == item.label)
                {
                    out.push(item);
                }
            }
        }
        if let Some(data) = ctx.vars.get("PROGRAMDATA") {
            let dir = data.join("Microsoft\\Windows\\Start Menu\\Programs\\StartUp");
            out.extend(folder(&dir, "system", HKEY_LOCAL_MACHINE, &policy));
        }
        out
    }

    /// Removes the user's Run value `label` (its command is kept in the ledger), or moves
    /// a shortcut in the user's Startup folder to the Recycle Bin.
    pub fn disable(ctx: &Context, path: &Path, label: &str) -> Result<(), String> {
        if path == Path::new(HKCU_RUN) {
            let (program, kind) =
                value_typed(HKEY_CURRENT_USER, RUN, label).ok_or("no such startup item")?;
            let item = Item {
                name: label.into(),
                path: path.into(),
                label: label.into(),
                program,
                scope: "user",
                enabled: true,
            };
            return record_run_change(ctx, &item, kind, || {
                // The program that owns it could have updated it while the journal synced.
                if !value_typed(HKEY_CURRENT_USER, RUN, label)
                    .is_some_and(|(value, ty)| value == item.program && ty == kind)
                {
                    return Err("the startup item changed; refresh and try again".into());
                }
                let (sub, name) = (wide(RUN), wide(label));
                let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, sub.as_ptr(), name.as_ptr()) };
                if rc != ERROR_SUCCESS {
                    return Err(format!("the registry refused (error {rc})"));
                }
                Ok(())
            });
        }
        let dir = startup_dir(ctx).ok_or("no Startup folder")?;
        check_user_file(ctx, path, &dir)?;
        crate::trash::move_to_trash(path).map_err(|e| e.to_string())?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        record(
            ctx,
            &Item {
                name: name.clone().into(),
                path: path.into(),
                label: name.into(),
                program: String::new(),
                scope: "user",
                enabled: true,
            },
            None,
        );
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn list(_ctx: &Context) -> Vec<Item> {
    Vec::new()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn turned_off(_ctx: &Context) -> Vec<Item> {
    Vec::new()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn enable(_ctx: &Context, _path: &Path, _label: &str) -> Result<(), String> {
    Err("not supported here".into())
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn disable(_ctx: &Context, _path: &Path, _label: &str) -> Result<(), String> {
    Err("not supported here".into())
}
