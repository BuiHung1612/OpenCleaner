mod common;

use common::{TempDir, write};
use oc_engine::mcp::handle;
use serde_json::{Value, json};

fn ask(method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    serde_json::from_str(&handle(&line).expect("a reply")).unwrap()
}

fn call(name: &str, args: Value) -> (bool, Value) {
    let r = ask("tools/call", json!({"name": name, "arguments": args}));
    let text = r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let is_error = r["result"]["isError"] == true;
    (
        is_error,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

#[test]
fn handshake_and_notifications() {
    let r = ask("initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(r["result"]["serverInfo"]["name"], "opencleaner");
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    // a notification gets no reply, an unknown method an error
    assert!(handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    assert_eq!(ask("nope", json!({}))["error"]["code"], -32601);
    let bad: Value = serde_json::from_str(&handle("{").unwrap()).unwrap();
    assert_eq!(bad["error"]["code"], -32700);
}

/// Every tool is declared read-only, and none is named for an action.
#[test]
fn every_tool_is_read_only() {
    let list = ask("tools/list", json!({}))["result"]["tools"].clone();
    let list = list.as_array().unwrap();
    assert!(list.len() >= 10);
    for t in list {
        let name = t["name"].as_str().unwrap();
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{name}");
        for word in [
            "clean_",
            "remove",
            "delete",
            "trash",
            "uninstall",
            "quit",
            "kill",
            "put_back",
        ] {
            assert!(!name.contains(word), "{name}");
        }
    }
}

#[test]
fn unknown_tool_is_an_error_result() {
    let (is_error, text) = call("remove_everything", json!({}));
    assert!(is_error);
    assert!(text.as_str().unwrap().contains("unknown tool"));
}

#[test]
fn measure_paths_reports_sizes_and_removes_nothing() {
    let t = TempDir::new();
    let f = t.path().join("a/b.bin");
    write(&f, 50_000);
    let (is_error, v) = call("measure_paths", json!({"paths": [t.path()]}));
    assert!(!is_error, "{v}");
    assert!(v["sizes"][0]["report"].is_object(), "{v}");
    assert!(f.exists());
}

/// A list tool hands over the items, never the plan id that a removal would need.
#[test]
fn pick_lists_carry_no_plan_id() {
    let (is_error, v) = call("find_installers", json!({}));
    assert!(!is_error, "{v}");
    assert!(v["items"].is_array() && v.get("plan").is_none(), "{v}");
}

/// The system junk scan also stores a plan; its id must not reach the agent either.
#[test]
fn system_junk_scan_carries_no_plan_id() {
    let (is_error, v) = call("scan_system_junk", json!({}));
    assert!(!is_error, "{v}");
    assert!(v["groups"].is_array() && v.get("plan").is_none(), "{v}");
}
