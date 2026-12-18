//! `oce mcp`: the engine as a Model Context Protocol server (JSON-RPC, one message per line
//! on stdin/stdout), so an AI agent can look at a disk, find what could go and explain it.
//!
//! Read-only on purpose: no tool removes, trashes, uninstalls or changes anything, and
//! results carry no plan id or index that would let a later call do so. Acting on a
//! proposal stays with the user, in the app.

use crate::api;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::atomic::AtomicBool;

/// Rows of one list handed to the agent (the biggest first); the rest is counted.
const CAP: usize = 200;

/// (name, what it does, input properties)
fn tools() -> Vec<(&'static str, &'static str, Value)> {
    let roots = json!({"roots": {"type": "array", "items": {"type": "string"},
        "description": "extra project folders to search besides the usual ones"}});
    vec![
        (
            "disk_status",
            "Disk, memory and CPU readings of this machine.",
            json!({}),
        ),
        (
            "space_lens",
            "What takes the room: the children of `path` by size, biggest first (omit `path` for the startup disk overview). Empty entries are left out and only the `top` biggest are listed; `omitted` says what else there is.",
            json!({"path": {"type": "string"},
                   "top": {"type": "integer", "description": "entries to list, default 40"},
                   "min_mib": {"type": "integer", "description": "leave out entries smaller than this, default 0 (empty ones only)"}}),
        ),
        (
            "measure_paths",
            "Allocated size and file count of each path.",
            json!({"paths": {"type": "array", "items": {"type": "string"}}}),
        ),
        (
            "scan_system_junk",
            "System Junk scan: caches, logs and leftovers by rule, with sizes. Nothing is removed.",
            json!({}),
        ),
        (
            "find_project_junk",
            "Rebuildable folders in projects (node_modules, target…) with git and activity signals.",
            roots.clone(),
        ),
        (
            "find_large_old",
            "Big files not opened for a long time.",
            json!({"min_mib": {"type": "integer", "description": "default 500"},
                   "days": {"type": "integer", "description": "idle days, default 180"}}),
        ),
        (
            "find_duplicates",
            "Identical files in the user's folders (one copy of each set is marked kept).",
            json!({"min_mib": {"type": "integer", "description": "default 1"}}),
        ),
        (
            "find_installers",
            "Installer files (dmg, pkg, exe…) in Downloads and on the Desktop.",
            json!({}),
        ),
        (
            "find_home_items",
            "Hidden items in the home folder, each with what it belongs to.",
            json!({}),
        ),
        (
            "developer_tools",
            "What Docker and the iOS Simulator could give back.",
            json!({}),
        ),
        (
            "processes",
            "Stuck, heavy and left-behind processes, and the apps holding the most memory.",
            json!({}),
        ),
        (
            "installed_apps",
            "Installed apps with their sizes.",
            json!({}),
        ),
        (
            "cleanup_history",
            "Past cleanups by OpenCleaner, newest first.",
            json!({"limit": {"type": "integer"}}),
        ),
        (
            "cleanup_candidates",
            "Proposal input: project junk, large old files and installers in one list, each with the engine's confidence (high: rebuildable and idle; medium: git state unknown; low: touched this week) and the reasons. Nothing is removed and nothing here can remove it; judge each row and explain to the user.",
            json!({"roots": roots["roots"], "min_mib": {"type": "integer"}, "days": {"type": "integer"}}),
        ),
    ]
}

fn tools_list() -> Value {
    let list: Vec<Value> = tools()
        .into_iter()
        .map(|(name, about, props)| {
            json!({
                "name": name,
                "description": about,
                "inputSchema": {"type": "object", "properties": props},
                "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false},
            })
        })
        .collect();
    json!({"tools": list})
}

/// Runs a job request and keeps its events; an `error` event is the answer when it fails.
fn run(req: Value) -> Result<Vec<Value>, String> {
    let mut events = Vec::new();
    api::run(&req.to_string(), &AtomicBool::new(false), &mut |e| {
        events.push(e)
    });
    match events.iter().find(|e| e["event"] == "error") {
        Some(e) => Err(e["error"].as_str().unwrap_or("error").to_string()),
        None => Ok(events),
    }
}

fn last(events: &[Value], name: &str) -> Result<Value, String> {
    let v = events
        .iter()
        .rev()
        .find(|e| e["event"] == name)
        .cloned()
        .ok_or_else(|| format!("no {name} result"))?;
    match v["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(v),
    }
}

/// A quick request (`api::call`), minus its bookkeeping.
fn quick(req: Value) -> Result<Value, String> {
    let mut v = api::call(&req.to_string());
    if v["ok"] != true {
        return Err(v["error"].as_str().unwrap_or("request failed").to_string());
    }
    if let Some(o) = v.as_object_mut() {
        o.remove("ok");
    }
    Ok(v)
}

/// Keeps the first `CAP` of `v[key]` and says how many were left out.
fn cap(v: &mut Value, key: &str) {
    if let Some(a) = v[key].as_array_mut()
        && a.len() > CAP
    {
        let left = a.len() - CAP;
        a.truncate(CAP);
        v["truncated"] = json!(left);
    }
}

/// The biggest `top` entries of a listing with at least `min_bytes` (an empty entry never
/// counts), and in `omitted` how many were left out and how many bytes they hold.
fn trim_entries(v: &mut Value, top: usize, min_bytes: u64) {
    let size = |e: &Value| e["size"].as_u64().unwrap_or(0);
    let Some(a) = v["entries"].as_array_mut() else {
        return;
    };
    let (before, bytes_before) = (a.len(), a.iter().map(size).sum::<u64>());
    a.retain(|e| size(e) >= min_bytes.max(1));
    a.sort_by_key(|e| std::cmp::Reverse(size(e)));
    a.truncate(top);
    let left = before - a.len();
    if left > 0 {
        let kept = a.iter().map(size).sum::<u64>();
        v["omitted"] = json!({"entries": left, "bytes": bytes_before - kept});
    }
}

fn picks(req: Value) -> Result<Value, String> {
    let mut v = last(&run(req)?, "picks")?;
    cap(&mut v, "items");
    Ok(v)
}

/// One row of `cleanup_candidates`: the engine's signals as a confidence and the reasons
/// in words. `None` for the copy a duplicate set keeps.
fn candidate(source: &str, p: &Value) -> Option<Value> {
    let flags: Vec<&str> = p["flags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if flags.contains(&"kept") {
        return None;
    }
    let (confidence, mut why) = if flags.contains(&"active") {
        ("low", vec!["touched in the last week".to_string()])
    } else if flags.contains(&"git_unknown") || p["preselect"] != true {
        (
            "medium",
            vec!["the engine does not preselect it".to_string()],
        )
    } else {
        (
            "high",
            vec!["idle and rebuildable or disposable".to_string()],
        )
    };
    if flags.contains(&"git_unknown") {
        why.push("git state could not be checked".into());
    }
    if let Some(d) = p["idle_days"].as_i64() {
        why.push(format!("not opened for {d} days"));
    }
    if let Some(d) = p["age_days"].as_i64() {
        why.push(format!("{d} days old"));
    }
    why.push(
        match p["action"].as_str() {
            Some("trash") => "would go to the Trash (recoverable)",
            Some("delete") => "would be deleted for good (rebuildable)",
            _ => "would be changed in place",
        }
        .into(),
    );
    Some(json!({
        "source": source,
        "path": p["path"],
        "group": p["group"],
        "bytes": p["bytes"],
        "confidence": confidence,
        "reason": why.join("; "),
        "detail": p["detail"],
        "flags": flags,
    }))
}

fn candidates(args: &Value) -> Result<Value, String> {
    let sources = [
        (
            "project_junk",
            json!({"op": "projects", "roots": args["roots"]}),
        ),
        (
            "large_old",
            json!({"op": "large_old", "min_mib": args["min_mib"], "days": args["days"]}),
        ),
        ("installers", json!({"op": "installers"})),
    ];
    let mut rows = Vec::new();
    for (name, mut req) in sources {
        // an argument the agent left out takes the engine's default
        if let Some(o) = req.as_object_mut() {
            o.retain(|_, v| !v.is_null());
        }
        let list = last(&run(req)?, "picks")?;
        rows.extend(
            list["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| candidate(name, p)),
        );
    }
    let rank = |r: &Value| match r["confidence"].as_str() {
        Some("high") => 0,
        Some("medium") => 1,
        _ => 2,
    };
    rows.sort_by_key(|r| (rank(r), std::cmp::Reverse(r["bytes"].as_u64().unwrap_or(0))));
    let mut by = json!({"high": 0u64, "medium": 0u64, "low": 0u64});
    for r in &rows {
        let k = r["confidence"].as_str().unwrap_or("low");
        by[k] = json!(by[k].as_u64().unwrap_or(0) + r["bytes"].as_u64().unwrap_or(0));
    }
    let total = rows.len();
    rows.truncate(CAP * 2);
    Ok(json!({
        "candidates": rows,
        "count": total,
        "truncated": total - rows.len(),
        "bytes_by_confidence": by,
        "note": "Nothing was removed. Confidence comes from simple engine signals; use your own judgment per row and let the user decide in OpenCleaner.",
    }))
}

/// `~` and `~/x` mean the home folder (an agent writes paths that way; the engine does not).
fn tilde(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            if !s.starts_with('~') {
                return v.clone();
            }
            let home = crate::context::Context::home_from_env().ok().and_then(|p| p.into_os_string().into_string().ok());
            match (home, s.strip_prefix('~')) {
                (Some(h), Some(rest)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                    json!(format!("{}{rest}", h.trim_end_matches(['/', '\\'])))
                }
                _ => v.clone(),
            }
        }
        Value::Array(a) => Value::Array(a.iter().map(tilde).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), tilde(v))).collect()),
        _ => v.clone(),
    }
}

fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    let args = &tilde(args);
    let given = |keys: &[&str]| {
        let mut o = serde_json::Map::new();
        for k in keys {
            if !args[*k].is_null() {
                o.insert((*k).into(), args[*k].clone());
            }
        }
        o
    };
    let with = |op: &str, keys: &[&str]| {
        let mut o = given(keys);
        o.insert("op".into(), json!(op));
        Value::Object(o)
    };
    match name {
        "disk_status" => quick(json!({"op": "status", "skip_trash": true})),
        "space_lens" => {
            let mut v = last(&run(with("space", &["path"]))?, "space")?;
            let top = args["top"].as_u64().map_or(40, |n| n as usize);
            trim_entries(&mut v, top, args["min_mib"].as_u64().unwrap_or(0) << 20);
            Ok(v)
        }
        "measure_paths" => {
            let events = run(with("size", &["paths"]))?;
            Ok(json!({"sizes": events.iter().filter(|e| e["event"] == "size").collect::<Vec<_>>()}))
        }
        "scan_system_junk" => last(&run(json!({"op": "scan", "list": true}))?, "plan"),
        "find_project_junk" => picks(with("projects", &["roots"])),
        "find_large_old" => picks(with("large_old", &["min_mib", "days"])),
        "find_duplicates" => picks(with("duplicates", &["min_mib"])),
        "find_installers" => picks(json!({"op": "installers"})),
        "find_home_items" => picks(json!({"op": "home_items"})),
        "developer_tools" => quick(json!({"op": "devtools"})),
        "processes" => quick(json!({"op": "hogs"})),
        "cleanup_history" => quick(with("history", &["limit"])),
        "installed_apps" => {
            let events = run(json!({"op": "apps"}))?;
            let mut apps = last(&events, "apps")?["apps"].clone();
            if let (Some(list), Some(sizes)) = (
                apps.as_array_mut(),
                last(&events, "sizes")
                    .ok()
                    .and_then(|s| s["sizes"].as_array().cloned()),
            ) && list.len() == sizes.len()
            {
                for (a, s) in list.iter_mut().zip(sizes) {
                    a["size"] = s;
                }
            }
            Ok(json!({"apps": apps}))
        }
        "cleanup_candidates" => candidates(args),
        _ => Err(format!("unknown tool: {name}")),
    }
}

fn reply(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn fail(id: &Value, code: i32, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

/// Answers one line of the protocol; `None` for a notification (nothing is sent back).
pub fn handle(line: &str) -> Option<String> {
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        return Some(fail(&Value::Null, -32700, "parse error"));
    };
    let id = msg.get("id")?;
    let args = &msg["params"]["arguments"];
    Some(match msg["method"].as_str().unwrap_or("") {
        "initialize" => reply(
            id,
            json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "opencleaner", "version": crate::VERSION},
                "instructions": "Read-only disk analysis. Nothing here removes anything: propose, explain, and let the user act in OpenCleaner.",
            }),
        ),
        "ping" => reply(id, json!({})),
        "tools/list" => reply(id, tools_list()),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let (text, is_error) = match call_tool(name, args) {
                Ok(mut v) => {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("event");
                        // a plan id is the handle a removal would need: the agent never gets one
                        o.remove("plan");
                    }
                    (v.to_string(), false)
                }
                Err(e) => (e, true),
            };
            reply(
                id,
                json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
            )
        }
        m => fail(id, -32601, &format!("method not found: {m}")),
    })
}

/// Serves stdin until it closes. Protocol on stdout only; nothing else may print there.
pub fn serve() {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(r) = handle(&line) {
            let _ = writeln!(out, "{r}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_means_home() {
        let home = crate::context::Context::home_from_env().unwrap().to_string_lossy().into_owned();
        let h = home.trim_end_matches(['/', '\\']);
        assert_eq!(tilde(&json!("~")), json!(h));
        assert_eq!(tilde(&json!("~/x")), json!(format!("{h}/x")));
        assert_eq!(
            tilde(&json!(["~/a", "/b", "~user/c"])),
            json!([format!("{h}/a"), "/b", "~user/c"])
        );
        assert_eq!(tilde(&json!(5)), json!(5));
        // every tool's arguments, `cleanup_candidates` roots included
        assert_eq!(
            tilde(&json!({"roots": ["~/p"]})),
            json!({"roots": [format!("{h}/p")]})
        );
    }

    fn pick(flags: &[&str], preselect: bool, action: &str) -> Value {
        json!({"path": "/p/node_modules", "group": "~/p", "bytes": 5, "detail": "npm packages",
               "flags": flags, "preselect": preselect, "action": action, "idle_days": 90})
    }

    #[test]
    fn confidence_follows_the_engine_signals() {
        let c = |f: &[&str], pre, act| candidate("x", &pick(f, pre, act)).unwrap();
        assert_eq!(c(&[], true, "delete")["confidence"], "high");
        assert_eq!(c(&["git_unknown"], false, "delete")["confidence"], "medium");
        assert_eq!(c(&["active"], false, "delete")["confidence"], "low");
        assert!(candidate("x", &pick(&["kept"], false, "trash")).is_none());
        let r = c(&[], true, "trash")["reason"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(r.contains("90 days") && r.contains("Trash"), "{r}");
    }

    #[test]
    fn listings_are_trimmed_to_the_biggest_without_losing_the_count() {
        let entry = |n: u64| json!({"name": n.to_string(), "size": n << 20});
        let mut v = json!({"entries": [entry(0), entry(5), entry(0), entry(9), entry(1)]});
        trim_entries(&mut v, 2, 0);
        assert_eq!(v["entries"].as_array().unwrap().len(), 2);
        assert_eq!(v["entries"][0]["size"], 9u64 << 20);
        // three left out: the two empty ones and the 1 MiB one
        assert_eq!(v["omitted"], json!({"entries": 3, "bytes": 1u64 << 20}));
        let mut all = json!({"entries": [entry(5), entry(9)]});
        trim_entries(&mut all, 40, 0);
        assert!(all.get("omitted").is_none());
        let mut floor = json!({"entries": [entry(5), entry(9), entry(1)]});
        trim_entries(&mut floor, 40, 4 << 20);
        assert_eq!(floor["entries"].as_array().unwrap().len(), 2);
        assert_eq!(floor["omitted"]["entries"], 1);
    }
}
