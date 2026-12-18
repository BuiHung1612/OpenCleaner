//! `oce mcp install` / `oce mcp uninstall`: registers (or removes) the `oce mcp` server in
//! the AI agents found on this machine, so nobody edits their config files by hand.
//!
//! An agent with a command line for it (Claude Code, Codex) is asked through that, so its
//! own format and scopes are respected. The others keep a plain JSON file with an
//! `mcpServers` object: it is edited in place, only our entry, after a one-time copy
//! (`<file>.opencleaner.bak`). A file that is not plain JSON (comments…) is left alone.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "opencleaner";

/// `text` (a JSON config, `None` if the file is missing) with our server added under
/// `mcpServers`, or removed. `Ok(None)`: already as wanted.
fn edit(text: Option<&str>, entry: &Value, remove: bool) -> Result<Option<String>, String> {
    let mut root = match text.map(str::trim).filter(|t| !t.is_empty()) {
        None => json!({}),
        Some(t) => serde_json::from_str::<Value>(t)
            .map_err(|_| "not plain JSON (comments?), left untouched".to_string())?,
    };
    let servers = root
        .as_object_mut()
        .ok_or("not a JSON object, left untouched")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("`mcpServers` is not an object, left untouched")?;
    let changed = if remove {
        servers.remove(NAME).is_some()
    } else if servers.get(NAME) == Some(entry) {
        false
    } else {
        servers.insert(NAME.into(), entry.clone());
        true
    };
    if !changed {
        return Ok(None);
    }
    if remove && servers.is_empty() && text.is_some() {
        // leave the file as it was before: no empty `mcpServers` of ours behind
        if let Some(o) = root.as_object_mut() {
            o.remove("mcpServers");
        }
    }
    let mut out = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(Some(out))
}

fn home() -> Option<PathBuf> {
    crate::context::Context::home_from_env().ok()
}

/// An executable called `name` on PATH.
fn on_path(name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) {
        &["exe", "cmd", "bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        exts.iter().find_map(|e| {
            let f = if e.is_empty() {
                dir.join(name)
            } else {
                dir.join(format!("{name}.{e}"))
            };
            f.is_file().then_some(f)
        })
    })
}

/// Agents with a plain-JSON config: (name, config file, folder whose presence means the
/// agent is installed).
fn json_agents(home: &Path) -> Vec<(&'static str, PathBuf, PathBuf)> {
    let desktop = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Claude")
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Claude")
    } else {
        home.join(".config/Claude")
    };
    vec![
        (
            "Gemini CLI",
            home.join(".gemini/settings.json"),
            home.join(".gemini"),
        ),
        (
            "Claude Desktop",
            desktop.join("claude_desktop_config.json"),
            desktop,
        ),
    ]
}

/// Runs `bin args`; `Err` carries the first line of what it said.
fn run(bin: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    });
    Err(said.lines().next().unwrap_or("failed").to_string())
}

/// Sets up (or, with `remove`, takes out) the server in every agent found. With `dry` it
/// only says what it would do. Returns how many agents it could not handle.
pub fn setup(remove: bool, dry: bool) -> usize {
    let Some(home) = home() else {
        eprintln!("cannot register agents: user home directory is unavailable");
        return 1;
    };
    let exe = match std::env::current_exe().and_then(std::fs::canonicalize) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cannot tell where oce is: {e}");
            return 1;
        }
    };
    // Windows: `canonicalize` gives the `\\?\` form, which an agent may not launch
    let exe_s = exe.to_string_lossy().into_owned();
    let exe_s = exe_s.strip_prefix(r"\\?\").map_or(exe_s.clone(), str::to_string);
    let entry = json!({"command": exe_s, "args": ["mcp"]});
    let (mut found, mut failed, mut done) = (0, 0, 0);
    let mut say = |agent: &str, outcome: Result<&str, String>| match outcome {
        Ok(msg) => {
            done += usize::from(msg == "set up");
            println!("  {agent}: {msg}");
        }
        Err(e) => {
            failed += 1;
            println!("  {agent}: {e}");
        }
    };

    println!(
        "{} the OpenCleaner MCP server ({exe_s} mcp):",
        if remove { "Removing" } else { "Setting up" }
    );
    // agents with a command line for it
    let clis: [(&str, &str, Vec<&str>, Vec<&str>); 2] = [
        (
            "Claude Code",
            "claude",
            vec!["mcp", "add", "--scope", "user", NAME, "--", &exe_s, "mcp"],
            vec!["mcp", "remove", "--scope", "user", NAME],
        ),
        (
            "Codex",
            "codex",
            vec!["mcp", "add", NAME, "--", &exe_s, "mcp"],
            vec!["mcp", "remove", NAME],
        ),
    ];
    for (agent, bin, add, rm) in &clis {
        let Some(bin) = on_path(bin) else { continue };
        found += 1;
        let args = if remove { rm } else { add };
        if dry {
            say(
                agent,
                Ok(&format!("would run: {} {}", bin.display(), args.join(" "))),
            );
            continue;
        }
        if !remove {
            let _ = run(&bin, rm); // `add` refuses a name that exists: replace it
        }
        match run(&bin, args) {
            Ok(()) => say(agent, Ok(if remove { "removed" } else { "set up" })),
            // nothing to remove is not a failure
            Err(_) if remove => say(agent, Ok("was not set up")),
            Err(e) => say(agent, Err(e)),
        }
    }
    // agents with a JSON file
    for (agent, file, folder) in json_agents(&home) {
        if !folder.is_dir() {
            continue;
        }
        found += 1;
        let text = std::fs::read_to_string(&file).ok();
        match edit(text.as_deref(), &entry, remove) {
            Err(e) => say(agent, Err(format!("{}: {e}", file.display()))),
            Ok(None) => say(
                agent,
                Ok(if remove {
                    "was not set up"
                } else {
                    "already set up"
                }),
            ),
            Ok(Some(_)) if dry => say(agent, Ok(&format!("would change {}", file.display()))),
            Ok(Some(new)) => {
                let backup = PathBuf::from(format!("{}.opencleaner.bak", file.display()));
                if text.is_some() && !backup.exists() {
                    let _ = std::fs::copy(&file, &backup);
                }
                let written = std::fs::create_dir_all(file.parent().unwrap_or(&folder))
                    .and_then(|()| std::fs::write(&file, new));
                match written {
                    Ok(()) => say(agent, Ok(if remove { "removed" } else { "set up" })),
                    Err(e) => say(agent, Err(format!("{}: {e}", file.display()))),
                }
            }
        }
    }
    if found == 0 {
        println!(
            "  no supported agent found (Claude Code, Codex, Gemini CLI, Claude Desktop)"
        );
    } else if done > 0 && !dry && !remove {
        println!("Restart the agent to load it. The tools only read: nothing is removed.");
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Value {
        json!({"command": "/x/oce", "args": ["mcp"]})
    }

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn adds_to_a_missing_or_empty_file() {
        for text in [None, Some(""), Some("  \n")] {
            let out = edit(text, &entry(), false).unwrap().unwrap();
            assert_eq!(parse(&out)["mcpServers"][NAME], entry());
        }
    }

    #[test]
    fn keeps_everything_else_and_is_idempotent() {
        let text = r#"{"theme":"dark","mcpServers":{"other":{"command":"o"}}}"#;
        let out = edit(Some(text), &entry(), false).unwrap().unwrap();
        let v = parse(&out);
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["command"], "o");
        assert_eq!(v["mcpServers"][NAME], entry());
        assert!(edit(Some(&out), &entry(), false).unwrap().is_none());
        // a moved binary updates our entry only
        let moved = json!({"command": "/y/oce", "args": ["mcp"]});
        let out2 = edit(Some(&out), &moved, false).unwrap().unwrap();
        assert_eq!(parse(&out2)["mcpServers"][NAME], moved);
        assert_eq!(parse(&out2)["mcpServers"]["other"]["command"], "o");
    }

    #[test]
    fn removes_only_ours() {
        let text = r#"{"mcpServers":{"other":{"command":"o"},"opencleaner":{"command":"c"}}}"#;
        let v = parse(&edit(Some(text), &entry(), true).unwrap().unwrap());
        assert!(v["mcpServers"].get(NAME).is_none());
        assert_eq!(v["mcpServers"]["other"]["command"], "o");
        assert!(
            edit(Some(r#"{"mcpServers":{}}"#), &entry(), true)
                .unwrap()
                .is_none()
        );
        // the last server gone: no empty `mcpServers` left in a file that had other settings
        let only = r#"{"a":1,"mcpServers":{"opencleaner":{"command":"c"}}}"#;
        assert_eq!(
            parse(&edit(Some(only), &entry(), true).unwrap().unwrap()),
            json!({"a": 1})
        );
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        assert!(edit(Some("{ // comment\n}"), &entry(), false).is_err());
        assert!(edit(Some("[1]"), &entry(), false).is_err());
        assert!(edit(Some(r#"{"mcpServers":[]}"#), &entry(), false).is_err());
    }
}
