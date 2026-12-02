use crate::store::Store;
use serde_json::{Value, json};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const KIND: &str = "mcp-audit";
pub const LEGACY_FILE: &str = "mcp-audit.jsonl";

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(LEGACY_FILE)
}

pub struct Entry<'a> {
    pub time: i64,
    pub tool: &'a str,
    pub account: &'a str,
    pub recipients: &'a [String],
    pub subject: &'a str,
    pub message_id: &'a str,
    pub result: &'a str,
}

fn key_for(nanos: u128, counter: u64) -> String {
    format!("{nanos:040}{counter:010}")
}

fn next_key() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    key_for(nanos, COUNTER.fetch_add(1, Ordering::SeqCst))
}

fn row(e: &Entry) -> Value {
    let when = chrono::DateTime::from_timestamp(e.time, 0)
        .map(|d| d.to_rfc3339())
        .unwrap_or_default();
    json!({
        "time": when,
        "unix": e.time,
        "tool": e.tool,
        "account": e.account,
        "recipients": e.recipients,
        "subject": e.subject,
        "message_id": e.message_id,
        "result": e.result,
    })
}

pub fn write(store: &Store, e: &Entry) -> Result<(), String> {
    store
        .put(KIND, &next_key(), row(e).to_string().as_bytes())
        .map_err(|e| format!("audit log: {e}"))
}

pub fn entries(store: &Store, since: i64) -> Vec<Value> {
    let Ok(rows) = store.scan_prefix(KIND, "") else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|(_, v)| serde_json::from_slice::<Value>(v).ok())
        .filter(|v| v["unix"].as_i64().unwrap_or(0) >= since)
        .collect()
}

pub fn sent_since(store: &Store, account: &str, since: i64) -> usize {
    entries(store, since)
        .iter()
        .filter(|v| v["tool"] == "send_message" && v["result"] == "sent" && v["account"] == account)
        .count()
}

pub fn import_legacy(store: &Store, dir: &Path) -> Result<usize, String> {
    let path = path_in(dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("audit file: {e}")),
    };
    let mut imported = 0;
    for (n, line) in text.lines().enumerate() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let secs = v["unix"].as_i64().unwrap_or(0).max(0) as u128;
        store
            .put(
                KIND,
                &key_for(secs * 1_000_000_000, n as u64),
                line.as_bytes(),
            )
            .map_err(|e| format!("audit log: {e}"))?;
        imported += 1;
    }
    zero_and_remove(&path);
    Ok(imported)
}

fn zero_and_remove(path: &Path) {
    if let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(path)
        && let Ok(len) = file.metadata().map(|m| m.len())
    {
        let zeros = vec![0u8; len as usize];
        let _ = file.rewind();
        let _ = file.write_all(&zeros);
        let _ = file.sync_all();
    }
    let _ = std::fs::remove_file(path);
}
