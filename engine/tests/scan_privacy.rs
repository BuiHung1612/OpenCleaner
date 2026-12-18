//! Exercise the same entry points as the app and a long-lived MCP client, with an
//! isolated profile. No scan or removal targets the account running the test.
mod common;

use common::{TempDir, write};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn oce(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oce"));
    cmd.current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home.join("AppData/Roaming"))
        .env("LOCALAPPDATA", home.join("AppData/Local"));
    if !cfg!(windows) {
        cmd.env_remove("LOCALAPPDATA");
    }
    cmd
}

fn settings(home: &Path) -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/OpenCleaner")
    } else if cfg!(windows) {
        home.join("AppData/Local/OpenCleaner")
    } else {
        home.join(".local/share/opencleaner")
    }
}

fn set(home: &Path, paths: Value) -> Value {
    let req = json!({"op":"set_exclusions","paths":paths});
    let r = oce(home).arg("call").arg(req.to_string()).output().unwrap();
    assert!(r.status.success(), "{r:?}");
    serde_json::from_slice(&r.stdout).unwrap()
}

#[test]
fn a_live_mcp_process_applies_settings_before_reading_cached_or_nested_rows() {
    let t = TempDir::new();
    let dir = t.path().join("files");
    let allowed = dir.join("group/visible");
    let secret = dir.join("group/excluded-fixture-data");
    write(&allowed, 8192);
    write(&secret.join("deep/secret-file"), 1024 * 1024);
    let direct = dir.join("hidden-first-level");
    write(&direct.join("name"), 4096);

    let mut child = oce(t.path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |tool: &str, args: Value| {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":tool,"arguments":args}});
        writeln!(input, "{req}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let msg: Value = serde_json::from_str(&line).unwrap();
        let text = msg["result"]["content"][0]["text"].as_str().unwrap();
        (
            msg["result"]["isError"] == true,
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!(text)),
        )
    };
    // Fresh directory mtimes are deliberately not cacheable. Age the fixture enough
    // for an actual previously unfiltered on-disk cache to participate in this test.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let (err, before) = ask("space_lens", json!({"path":dir}));
    assert!(!err, "{before}");
    assert_eq!(before["total_files"], 3);
    let cache = settings(t.path()).join("space-dirs-v6.bin");
    let warm = std::fs::read(&cache).unwrap();
    assert!(!warm.is_empty(), "test needs real unfiltered cache records");
    assert_eq!(set(t.path(), json!([secret, direct]))["ok"], true);

    let (err, after) = ask("space_lens", json!({"path":dir}));
    assert!(!err, "{after}");
    assert_eq!(after["total_files"], 1);
    assert!(!after.to_string().contains("hidden-first-level"));
    let (err, group) = ask("space_lens", json!({"path":dir.join("group")}));
    assert!(!err, "{group}");
    assert!(!group.to_string().contains("excluded-fixture-data"));
    assert!(ask("space_lens", json!({"path":secret})).0);

    let (err, mixed) = ask("measure_paths", json!({"paths":[dir,secret,allowed]}));
    assert!(!err, "{mixed}");
    assert_eq!(mixed["sizes"][0]["report"]["files"], 1);
    assert!(mixed["sizes"][1]["error"].is_string());
    assert_eq!(mixed["sizes"][2]["report"]["files"], 1);
    let direct_size = oce(t.path())
        .args(["size", "--json"])
        .arg(&dir)
        .output()
        .unwrap();
    let row: Value = serde_json::from_slice(&direct_size.stdout).unwrap();
    assert!(direct_size.status.success() && row["report"]["files"] == 1);
    assert!(
        !oce(t.path())
            .arg("size")
            .arg(&secret)
            .output()
            .unwrap()
            .status
            .success()
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, t.path().join("alias")).unwrap();
        assert!(ask("space_lens", json!({"path":t.path().join("alias/deep")})).0);
    }
    assert_eq!(set(t.path(), json!(["relative-entry"]))["ok"], false);
    assert!(ask("space_lens", json!({"path":secret})).0);
    assert_eq!(
        std::fs::read(&cache).unwrap(),
        warm,
        "filtered scans must not publish unfiltered or partial records"
    );
    assert_eq!(set(t.path(), json!([]))["ok"], true);
    assert!(!ask("space_lens", json!({"path":secret})).0);
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn invalid_home_blocks_data_requests_before_access_but_version_still_works() {
    let t = TempDir::new();
    let homevar = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let key = t.path().ancestors().last().unwrap().to_owned();
    let candidates = [
        None,
        Some(Path::new("")),
        Some(Path::new("relative")),
        Some(key.as_path()),
        Some(Path::new("not/thrown/../out")),
    ];
    for candidate in candidates {
        for req in [
            json!({"op":"set_exclusions","paths":[]}),
            json!({"op":"space","path":t.path()}),
            json!({"op":"home_items"}),
        ] {
            let mut cmd = oce(t.path());
            cmd.env_remove(homevar);
            if let Some(bad) = candidate {
                cmd.env(homevar, bad);
            }
            let out = cmd.arg("call").arg(req.to_string()).output().unwrap();
            let body: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(body["ok"], false, "{candidate:?} {req} {body}");
            assert!(body["error"].as_str().unwrap().contains("home"));
        }
    }
    let r = oce(t.path())
        .env_remove(homevar)
        .arg("call")
        .arg(r#"{"op":"version"}"#)
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&r.stdout).unwrap()["ok"],
        true
    );
    assert!(!t.path().join("Library").exists());
    assert!(!t.path().join("AppData").exists());
}

#[test]
fn invalid_policy_fails_closed_without_producing_a_listing() {
    let t = TempDir::new();
    assert_eq!(set(t.path(), json!([]))["ok"], true);
    let settings = settings(t.path());
    std::fs::write(settings.join("exclusions.json"), b"[malformed").unwrap();
    let tree = t.path().join("tree");
    write(&tree.join("excluded-fixture-data"), 500);
    for req in [
        json!({"op":"space","path":tree}),
        json!({"op":"size","paths":[tree]}),
    ] {
        let res = oce(t.path())
            .arg("run")
            .arg(req.to_string())
            .output()
            .unwrap();
        let text = String::from_utf8(res.stdout).unwrap();
        assert!(
            text.contains("exclusions could not be read")
                && !text.contains("excluded-fixture-data")
                && !text.contains("\"report\""),
            "{text}"
        );
    }
}

#[test]
fn a_disjoint_subtree_keeps_prefix_siblings_visible_but_still_checks_file_identity() {
    let t = TempDir::new();
    let tree = t.path().join("cursor-fixture");
    let skip = tree.join("keep");
    let visible = tree.join("keeper/visible");
    let hardlink = tree.join("keeper/same-identity");
    let private = t.path().join("unrelated/private");
    write(&skip.join("bytes"), 4096);
    write(&visible, 4096);
    write(&private, 4096);
    std::fs::hard_link(&private, &hardlink).unwrap();
    assert_eq!(set(t.path(), json!([skip, private]))["ok"], true);
    let r = oce(t.path())
        .args(["size", "--json"])
        .arg(&tree)
        .output()
        .unwrap();
    assert!(r.status.success(), "{r:?}");
    let row: Value = serde_json::from_slice(&r.stdout).unwrap();
    assert_eq!(row["report"]["files"], 1);
    let req = json!({"op":"space","path":tree.join("keeper")});
    let r = oce(t.path())
        .arg("run")
        .arg(req.to_string())
        .output()
        .unwrap();
    let text = String::from_utf8(r.stdout).unwrap();
    assert!(
        r.status.success() && text.contains("visible") && !text.contains("same-identity"),
        "{text}"
    );
}
