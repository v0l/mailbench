use mailbench::attach;
use mailbench::fake::FakeStore;
use mailbench::mcp::prefs::AgentPrefs;
use mailbench::mcp::tools::Tools;
use mailbench::mcp::{AccountRef, MailTools};
use mailbench::store::{KdfParams, Store};
use serde_json::json;

#[path = "mcp_tools.rs"]
#[allow(dead_code)]
mod base;

const SUBJECT: &str = "Quarterly zebracorn budget";
const RECIPIENT: &str = "recipient-quokka@example.test";

fn allowed(name: &str) -> bool {
    matches!(name, "mail.db" | "mail.db-wal" | "mail.db-shm")
        || name.ends_with(".sealed")
        || name.starts_with("log")
        || name == "mcp.lock"
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[test]
fn a_full_session_leaves_only_the_encrypted_files_in_the_data_dir() {
    let data = tempfile::tempdir().unwrap();
    let open_root = tempfile::tempdir().unwrap();
    let open_dir = open_root.path().join(attach::OPEN_DIR_NAME);
    let store = Store::create(
        &data.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    std::fs::write(data.path().join("mcp.lock"), b"").unwrap();

    let mut prefs: AgentPrefs = base::allow(&["kestrel"]);
    prefs.set_send("id-kestrel", true);
    let accounts: Vec<AccountRef> = base::account_refs();
    let t = MailTools::new(
        Box::new(FakeStore::from_messages(base::seeded())),
        accounts,
        Box::new(move || prefs.clone()),
        Some(store),
    );
    let v = t.call(
        "create_draft",
        &json!({"account": "kestrel", "to": [RECIPIENT], "subject": SUBJECT, "body": "hello"}),
    );
    let id = base::ok(&v)["draft_id"].as_str().unwrap().to_string();
    assert_eq!(
        base::ok(&t.call("send_message", &json!({"draft_id": id})))["status"],
        "sent"
    );
    drop(t);

    attach::write_private(&open_dir, "report.txt", b"attachment bytes").unwrap();
    attach::wipe_open_dir(&open_dir);
    assert!(!open_dir.exists());

    for entry in std::fs::read_dir(data.path()).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(allowed(&name), "unexpected file {name} in the data dir");
        let bytes = std::fs::read(entry.path()).unwrap();
        if name == "mcp.lock" {
            assert!(bytes.is_empty());
        }
        for needle in [SUBJECT, "zebracorn", RECIPIENT, "quokka"] {
            assert!(!contains(&bytes, needle), "{needle} found in {name}");
        }
    }
}
