use mailbench::accounts::{self, AccountConfig, Credential};
use mailbench::autodetect::ServerSettings;
use mailbench::backend::*;
use mailbench::runtime::block_on;
use mailbench::store::{KdfParams, Store};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};

mod common;

fn config(name: &str) -> AccountConfig {
    AccountConfig {
        id: "acct".into(),
        name: "test".into(),
        display_name: String::new(),
        signature: String::new(),
        address: format!("{name}@localhost"),
        username: name.to_string(),
        imap: ServerSettings::new("127.0.0.1", 3143, Security::Plain),
        smtp: ServerSettings::new("127.0.0.1", 3025, Security::Plain),
        credential: Credential::Password("secret".into()),
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    }
}

fn mailbench(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", dir)
        .env("MAILBENCH_PASSWORD", "pw")
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = mailbench(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn seeded(prefix: &str) -> (String, tempfile::TempDir) {
    let name = format!("{prefix}{}", std::process::id());
    common::create_greenmail_user(&name);
    let mut smtp = SmtpBackend::new(SmtpConfig::new(
        "127.0.0.1",
        3025,
        Security::Plain,
        Auth::Password {
            user: name.clone(),
            password: "secret".into(),
        },
    ));
    block_on(smtp.send(&OutgoingMessage {
        from: Address {
            name: Some("Zed".into()),
            address: "zed@localhost".into(),
        },
        to: vec![Address {
            name: None,
            address: format!("{name}@localhost"),
        }],
        subject: "Quarterly pineapple report".into(),
        body: "The pineapples are ripe.".into(),
        ..Default::default()
    }))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    accounts::save(&store, &config(&name)).unwrap();
    (name, dir)
}

fn json_of(dir: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&ok(dir, args)).unwrap()
}

fn shape(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.insert("id".into(), json!("<id>"));
    }
    v
}

#[test]
fn list_read_search_and_flags_work_end_to_end_with_json() {
    if !common::greenmail() {
        return;
    }
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("cl");
    let d = dir.path();

    let accounts = json_of(d, &["accounts", "--json"]);
    assert_eq!(
        accounts,
        json!([{"id": "acct", "name": "test", "address": format!("{name}@localhost"), "imap": "127.0.0.1", "smtp": "127.0.0.1"}])
    );

    let list = json_of(d, &["list", "--json"]);
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        shape(&items[0]),
        json!({"id": "<id>", "from": "Zed", "subject": "Quarterly pineapple report", "when": items[0]["when"], "unread": true, "flagged": false, "attachments": false, "account": 0, "thread": 1})
    );
    let id = items[0]["id"].as_str().unwrap().to_string();

    let read = json_of(d, &["read", &id, "--json"]);
    assert_eq!(read["subject"], "Quarterly pineapple report");
    assert_eq!(read["from_address"], "zed@localhost");
    assert!(
        read["body"]
            .as_str()
            .unwrap()
            .contains("pineapples are ripe")
    );

    let text = ok(d, &["read", &id, "--text"]);
    assert_eq!(text.trim(), "The pineapples are ripe.");
    let raw = ok(d, &["read", &id, "--raw"]);
    assert!(raw.contains("Subject: Quarterly pineapple report"));

    let found = json_of(d, &["search", "pineapple", "--json"]);
    assert_eq!(found.as_array().unwrap().len(), 1);
    assert_eq!(found[0]["id"], id.as_str());
    assert_eq!(json_of(d, &["search", "zebra", "--json"]), json!([]));

    ok(d, &["mark-read", &id]);
    assert_eq!(json_of(d, &["list", "--unread", "--json"]), json!([]));
    ok(d, &["flag", &id]);
    assert_eq!(json_of(d, &["list", "--json"])[0]["flagged"], true);

    ok(d, &["archive", &id]);
    assert_eq!(json_of(d, &["list", "--json"]), json!([]));
    assert_eq!(
        json_of(d, &["list", "--folder", "archive", "--json"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rules_and_server_junk_flags_file_new_mail() {
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("rl");
    let d = dir.path();
    ok(d, &["sync"]);

    ok(
        d,
        &[
            "rules",
            "add",
            "--subject",
            "invoice",
            "--move",
            "bills",
            "--mark-read",
        ],
    );
    ok(d, &["rules", "add", "--from", "boss@", "--flag"]);
    ok(
        d,
        &[
            "rules",
            "add",
            "--to",
            "nobody@",
            "--subject",
            "x",
            "--flag",
        ],
    );
    ok(d, &["rules", "remove", "3"]);
    assert_eq!(
        json_of(d, &["rules", "list", "--json"])
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let mut server = ImapBackend::new(ImapConfig::new(
        "127.0.0.1",
        3143,
        Security::Plain,
        Auth::Password {
            user: name.clone(),
            password: "secret".into(),
        },
    ));
    for (from, subject, keywords) in [
        ("shop", "Invoice 7", vec![]),
        ("boss", "Plan", vec![]),
        ("spam", "Win big", vec!["$Junk".to_string()]),
        ("pal", "Lunch", vec![]),
    ] {
        let raw = format!(
            "From: {from}@localhost\r\nTo: {name}@localhost\r\nSubject: {subject}\r\nMessage-ID: <{from}-{name}@localhost>\r\nDate: Mon, 6 Jan 2025 10:00:00 +0000\r\n\r\nhi\r\n"
        );
        let flags = Flags {
            keywords,
            ..Default::default()
        };
        block_on(server.append_flagged("INBOX", &flags, raw.as_bytes())).unwrap();
    }
    ok(d, &["sync"]);
    ok(d, &["sync"]);

    let subjects = |folder: &str| {
        let list = json_of(d, &["list", "--folder", folder, "--json"]);
        let mut out: Vec<(String, bool, bool)> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["subject"].as_str().unwrap().to_string(),
                    m["unread"].as_bool().unwrap(),
                    m["flagged"].as_bool().unwrap(),
                )
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        subjects("inbox"),
        [
            ("Lunch".to_string(), true, false),
            ("Plan".to_string(), true, true),
            ("Quarterly pineapple report".to_string(), true, false),
        ]
    );
    assert_eq!(subjects("bills"), [("Invoice 7".to_string(), false, false)]);
    assert_eq!(subjects("junk"), [("Win big".to_string(), true, false)]);

    let id_in = |folder: &str, subject: &str| {
        let list = json_of(d, &["list", "--folder", folder, "--json"]);
        list.as_array()
            .unwrap()
            .iter()
            .find(|m| m["subject"] == subject)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let mut keywords = |folder: &str, subject: &str| -> Vec<String> {
        block_on(async {
            let state = server.open_folder(folder).await.unwrap();
            let found = server.fetch_summaries(folder, &state.uids).await.unwrap();
            let mut out = found
                .into_iter()
                .find(|m| m.subject.as_deref() == Some(subject))
                .unwrap()
                .flags
                .keywords;
            out.sort();
            out
        })
    };

    ok(d, &["junk", &id_in("inbox", "Lunch")]);
    ok(d, &["sync"]);
    assert_eq!(keywords("Junk", "Lunch"), ["$Junk"]);

    ok(d, &["not-junk", &id_in("junk", "Win big")]);
    ok(d, &["sync"]);
    ok(d, &["sync"]);
    assert_eq!(keywords("INBOX", "Win big"), ["$NotJunk"]);
    assert!(subjects("inbox").iter().any(|m| m.0 == "Win big"));
}

#[test]
fn send_delivers_through_smtp_and_a_second_account_run_sees_it() {
    if !common::greenmail() {
        return;
    }
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("cs");
    let d = dir.path();
    let body = d.join("body.txt");
    std::fs::write(&body, "Sent from the terminal.").unwrap();
    let to = format!("{name}@localhost");
    let out = mailbench(
        d,
        &[
            "send",
            "--to",
            &to,
            "--subject",
            "From the CLI",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut seen = false;
    for _ in 0..30 {
        let list = json_of(d, &["list", "--json"]);
        if list
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["subject"] == "From the CLI")
        {
            seen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(seen, "the sent mail never reached the inbox");
}

#[test]
fn a_jmap_account_sends_and_lists_through_the_cli() {
    if !common::stalwart() {
        return;
    }
    let name = format!("cj{}", std::process::id());
    common::create_stalwart_user(&name);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let address = format!("{name}@example.org");
    let mut cfg = accounts::jmap_config(
        &format!("http://127.0.0.1:{}", common::sw_http()),
        &address,
        &name,
        "secret",
    );
    cfg.id = "acct".into();
    accounts::save(&store, &cfg).unwrap();
    drop(store);
    let d = dir.path();
    let body = d.join("body.txt");
    std::fs::write(&body, "Sent from the terminal over JMAP.").unwrap();
    let out = mailbench(
        d,
        &[
            "send",
            "--to",
            &address,
            "--subject",
            "JMAP from the CLI",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut seen = false;
    for _ in 0..30 {
        let list = json_of(d, &["list", "--json"]);
        if list
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["subject"] == "JMAP from the CLI")
        {
            seen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(seen, "the sent mail never reached the inbox");
}

#[test]
fn read_png_paints_an_html_mail_without_a_window() {
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("png");
    let d = dir.path();
    let png = d.join("report.png");
    common::deliver(&name, b"Subject: Plain one\r\n\r\ntext only");
    let id = arrived(d, "Plain one");
    let out = mailbench(d, &["read", &id, "--png", png.to_str().unwrap()]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("has no HTML part"), "{error}");

    common::deliver(
        &name,
        b"Subject: Table one\r\nContent-Type: text/html\r\n\r\n<table width=600><tr><td>cell</td></tr></table>",
    );
    let id = arrived(d, "Table one");
    let said = ok(
        d,
        &[
            "read",
            &id,
            "--png",
            png.to_str().unwrap(),
            "--width",
            "390",
        ],
    );
    assert!(said.contains("page="), "{said}");
    assert!(image::open(&png).unwrap().width() >= 390);
}

#[test]
fn send_dry_run_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    accounts::save(&store, &config("nobody")).unwrap();
    drop(store);
    let out = ok(
        dir.path(),
        &["send", "--to", "a@b.c", "--subject", "Hi", "--dry-run"],
    );
    assert!(out.contains("To: a@b.c") && out.contains("Subject: Hi"));
}

#[test]
fn the_password_is_never_an_argument() {
    let out = Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(["list", "--password", "pw"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn two_connections_write_the_same_store_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let first = Store::create(&path, None, Some(("pw", KdfParams::fast()))).unwrap();
    let second = first.try_clone().unwrap();
    let mode: String = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let writer = std::thread::spawn(move || {
        for i in 0..200 {
            second.put("k", &format!("b{i}"), b"x").unwrap();
        }
    });
    for i in 0..200 {
        first.put("k", &format!("a{i}"), b"x").unwrap();
        first.list("k").unwrap();
    }
    writer.join().unwrap();
    assert_eq!(first.list("k").unwrap().len(), 400);
}

#[test]
fn snooze_and_mark_all_read_use_the_bulk_paths() {
    if !common::greenmail() {
        return;
    }
    if !common::greenmail() {
        return;
    }
    let (_name, dir) = seeded("cb");
    let d = dir.path();
    let id = json_of(d, &["list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ok(d, &["mark-all-read"]).contains("marked 1 read"));
    assert_eq!(json_of(d, &["list", "--unread", "--json"]), json!([]));
    ok(d, &["snooze", &id, "--hours", "2"]);
    assert_eq!(json_of(d, &["list", "--json"]), json!([]));
    assert_eq!(
        json_of(d, &["list", "--folder", "snoozed", "--json"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn subjects(dir: &Path, folder: &str) -> Vec<(String, String)> {
    json_of(dir, &["list", "--folder", folder, "--json"])
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["id"].as_str().unwrap().to_string(),
                m["subject"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn only_id(dir: &Path, folder: &str) -> String {
    let found = subjects(dir, folder);
    assert_eq!(found.len(), 1, "{folder}: {found:?}");
    found[0].0.clone()
}

fn refused(dir: &Path, args: &[&str], why: &str) {
    let out = mailbench(dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{args:?} succeeded");
    assert!(err.contains(why), "{args:?}: {err}");
}

#[test]
fn delete_moves_to_trash_and_only_forever_removes_from_there() {
    if !common::greenmail() {
        return;
    }
    let (_name, dir) = seeded("cd");
    let d = dir.path();
    let id = only_id(d, "inbox");
    refused(d, &["delete", "--forever", &id], "not in trash");
    ok(d, &["delete", &id]);
    assert_eq!(subjects(d, "inbox"), []);
    let trashed = only_id(d, "trash");
    ok(d, &["delete", "--forever", &trashed]);
    assert_eq!(subjects(d, "trash"), []);
    assert_eq!(subjects(d, "inbox"), []);
    refused(d, &["delete", "--forever", &trashed], "no message");
}

#[test]
fn mail_deleted_by_another_client_is_gone_from_the_first_list() {
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("cx");
    let d = dir.path();
    only_id(d, "inbox");
    let mut other = ImapBackend::new(ImapConfig::new(
        "127.0.0.1",
        3143,
        Security::Plain,
        Auth::Password {
            user: name,
            password: "secret".into(),
        },
    ));
    let state = block_on(other.open_folder("INBOX")).unwrap();
    block_on(other.delete_messages("INBOX", &state.uids)).unwrap();
    assert_eq!(subjects(d, "inbox"), []);
}

#[test]
fn move_puts_a_message_into_the_named_folder() {
    if !common::greenmail() {
        return;
    }
    let (_name, dir) = seeded("cm");
    let d = dir.path();
    let id = only_id(d, "inbox");
    refused(
        d,
        &["move", &id, "--to", "nowhere"],
        "no folder named nowhere",
    );
    refused(
        d,
        &["move", &id, "--to", "drafts"],
        "cannot be moved into drafts",
    );
    ok(d, &["move", &id, "--to", "Archive"]);
    assert_eq!(subjects(d, "inbox"), []);
    let archived = only_id(d, "archive");
    ok(d, &["move", &archived, "--to", "inbox"]);
    assert_eq!(subjects(d, "archive"), []);
    only_id(d, "inbox");
}

#[test]
fn junk_moves_a_message_to_junk() {
    if !common::greenmail() {
        return;
    }
    let (_name, dir) = seeded("cj2");
    let d = dir.path();
    ok(d, &["junk", &only_id(d, "inbox")]);
    assert_eq!(subjects(d, "inbox"), []);
    only_id(d, "junk");
}

fn arrived(dir: &Path, subject: &str) -> String {
    for _ in 0..60 {
        if let Some(found) = subjects(dir, "inbox")
            .into_iter()
            .find(|(_, s)| s == subject)
        {
            return found.0;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    panic!("{subject} never arrived");
}

#[test]
fn send_reply_quotes_the_message_and_threads_on_it() {
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("cr");
    let d = dir.path();
    let id = only_id(d, "inbox");
    let body = d.join("body.txt");
    std::fs::write(&body, "Save me one.").unwrap();
    let body = body.to_str().unwrap();
    for flag in ["--reply", "--reply-all"] {
        let out = ok(d, &["send", flag, &id, "--body-file", body, "--dry-run"]);
        assert!(out.contains("To: Zed <zed@localhost>"), "{out}");
        assert!(
            out.contains("Subject: Re: Quarterly pineapple report"),
            "{out}"
        );
    }
    let me = format!("{name}@localhost");
    ok(
        d,
        &["send", "--reply", &id, "--to", &me, "--body-file", body],
    );
    let got = arrived(d, "Re: Quarterly pineapple report");
    let text = ok(d, &["read", &got, "--raw"]);
    assert!(text.contains("In-Reply-To: <"), "{text}");
    assert!(text.contains("Save me one."), "{text}");
    assert!(text.contains("> The pineapples are ripe."), "{text}");
}

fn send_with_file(dir: &Path, to: &str, file: &Path) -> String {
    ok(
        dir,
        &[
            "send",
            "--to",
            to,
            "--subject",
            "Numbers",
            "--attach",
            file.to_str().unwrap(),
        ],
    );
    arrived(dir, "Numbers")
}

#[test]
fn send_forward_carries_the_attachments_to_the_new_recipient() {
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("cf");
    let d = dir.path();
    let me = format!("{name}@localhost");
    let file = d.join("numbers.txt");
    std::fs::write(&file, "1 2 3").unwrap();
    let id = send_with_file(d, &me, &file);
    refused(d, &["send", "--forward", &id], "--to");
    ok(d, &["send", "--forward", &id, "--to", &me]);
    let got = arrived(d, "Fwd: Numbers");
    let read = json_of(d, &["read", &got, "--json"]);
    assert_eq!(read["attachments"][0]["name"], "numbers.txt");
    assert!(read.to_string().contains("Forwarded message"), "{read}");
}

#[test]
fn save_attachments_writes_the_files_and_never_overwrites() {
    if !common::greenmail() {
        return;
    }
    let (name, dir) = seeded("cv");
    let d = dir.path();
    let file = d.join("numbers.txt");
    std::fs::write(&file, "1 2 3").unwrap();
    let id = send_with_file(d, &format!("{name}@localhost"), &file);
    let out = d.join("saved");
    let to = out.to_str().unwrap();
    let printed = ok(d, &["save-attachments", &id, "--dir", to]);
    assert!(printed.contains("numbers.txt"), "{printed}");
    assert_eq!(
        std::fs::read_to_string(out.join("numbers.txt")).unwrap(),
        "1 2 3"
    );
    std::fs::write(out.join("numbers.txt"), "mine").unwrap();
    refused(d, &["save-attachments", &id, "--dir", to], "numbers.txt");
    assert_eq!(
        std::fs::read_to_string(out.join("numbers.txt")).unwrap(),
        "mine"
    );
    let plain = subjects(d, "inbox")
        .into_iter()
        .find(|(_, s)| s == "Quarterly pineapple report")
        .unwrap()
        .0;
    refused(
        d,
        &["save-attachments", &plain, "--dir", to],
        "no attachments",
    );
}

fn nostr_config(secret: &str, relay: &str) -> AccountConfig {
    accounts::nostr_config(secret, vec![relay.to_string()]).unwrap()
}

#[test]
fn send_works_for_a_nostr_account_and_refuses_attachments() {
    let relay = block_on(common::relay());
    let url = block_on(relay.url()).to_string();
    let alice = "01".repeat(32);
    let bob_secret = "02".repeat(32);
    let mut bob = NostrBackend::new(NostrConfig::new(&bob_secret, vec![url.clone()])).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    accounts::save(&store, &nostr_config(&alice, &url)).unwrap();
    drop(store);

    let body = dir.path().join("body.txt");
    std::fs::write(&body, "hello from the shell").unwrap();
    let file = dir.path().join("f.bin");
    std::fs::write(&file, b"x").unwrap();
    let to = bob.address();
    let refused = mailbench(
        dir.path(),
        &[
            "send",
            "--to",
            &to,
            "--subject",
            "Hi",
            "--body-file",
            body.to_str().unwrap(),
            "--attach",
            file.to_str().unwrap(),
        ],
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("cannot send attachments"));

    let out = mailbench(
        dir.path(),
        &[
            "send",
            "--to",
            &to,
            "--subject",
            "Hi Bob",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let state = block_on(bob.open_folder("Inbox")).unwrap();
    let got = block_on(bob.fetch_summaries("Inbox", &state.uids)).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].subject.as_deref(), Some("Hi Bob"));
}

struct ApproveAll;

impl nostr_connect::prelude::NostrConnectSignerActions for ApproveAll {
    fn approve(
        &self,
        _: &nostr_sdk::PublicKey,
        _: &nostr_connect::prelude::NostrConnectRequest,
    ) -> bool {
        true
    }
}

#[test]
fn send_works_for_a_bunker_account_and_refuses_attachments() {
    use nostr_connect::prelude::*;
    let relay = block_on(common::relay());
    let url = block_on(relay.url()).to_string();
    let alice = nostr_sdk::Keys::parse(&"01".repeat(32)).unwrap();
    let signer = NostrConnectRemoteSigner::new(
        NostrConnectKeys {
            signer: nostr_sdk::Keys::generate(),
            user: alice.clone(),
        },
        [url.as_str()],
        None,
        None,
    )
    .unwrap();
    let bunker = signer.bunker_uri().to_string();
    mailbench::runtime::spawn(async move {
        let _ = signer.serve(ApproveAll).await;
    });
    common::wait_for_bunker(&bunker, std::time::Duration::from_secs(30));
    let mut bob = NostrBackend::new(NostrConfig::new(&"02".repeat(32), vec![url.clone()])).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let cfg = block_on(accounts::nostr_bunker_config(&bunker, vec![url.clone()])).unwrap();
    accounts::save(&store, &cfg).unwrap();
    drop(store);

    let body = dir.path().join("body.txt");
    std::fs::write(&body, "hello via bunker").unwrap();
    let file = dir.path().join("f.bin");
    std::fs::write(&file, b"x").unwrap();
    let to = bob.address();
    let refused = mailbench(
        dir.path(),
        &[
            "send",
            "--to",
            &to,
            "--subject",
            "Hi",
            "--body-file",
            body.to_str().unwrap(),
            "--attach",
            file.to_str().unwrap(),
        ],
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("cannot send attachments"));

    let out = mailbench(
        dir.path(),
        &[
            "send",
            "--to",
            &to,
            "--subject",
            "Hi Bob",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let state = block_on(bob.open_folder("Inbox")).unwrap();
    let got = block_on(bob.fetch_summaries("Inbox", &state.uids)).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].subject.as_deref(), Some("Hi Bob"));
    assert_eq!(got[0].from[0].address, cfg.address);
}
