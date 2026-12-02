use mailbench::mcp::audit;
use mailbench::store::{KdfParams, Store};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", "pw")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn seeded() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    for (time, subject, result) in [
        (1_700_000_000, "Old one", "sent"),
        (1_700_005_000, "New one", "queued"),
    ] {
        let to = vec!["pat@example.test".to_string()];
        audit::write(
            &store,
            &audit::Entry {
                time,
                tool: "send_message",
                account: "a",
                recipients: &to,
                subject,
                message_id: "m@x",
                result,
            },
        )
        .unwrap();
    }
    dir
}

#[test]
fn mcp_audit_json_prints_the_rows_from_the_encrypted_store() {
    let dir = seeded();
    let rows: Vec<Value> =
        serde_json::from_str(&run(dir.path(), &["mcp", "audit", "--json"])).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["subject"], "Old one");
    assert_eq!(rows[1]["result"], "queued");
    assert_eq!(rows[1]["recipients"][0], "pat@example.test");
}

#[test]
fn mcp_audit_since_filters_by_unix_time() {
    let dir = seeded();
    let rows: Vec<Value> = serde_json::from_str(&run(
        dir.path(),
        &["mcp", "audit", "--json", "--since", "1700002000"],
    ))
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["subject"], "New one");
}

#[test]
fn mcp_audit_imports_and_removes_a_legacy_file() {
    let dir = seeded();
    let line = r#"{"time":"x","unix":1699999999,"tool":"send_message","account":"a","recipients":["z@example.test"],"subject":"Legacy","message_id":"m","result":"sent"}"#;
    std::fs::write(audit::path_in(dir.path()), format!("{line}\n")).unwrap();
    let rows: Vec<Value> =
        serde_json::from_str(&run(dir.path(), &["mcp", "audit", "--json"])).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["subject"], "Legacy");
    assert!(!audit::path_in(dir.path()).exists());
}
