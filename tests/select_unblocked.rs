use mailbench::backend::*;
use mailbench::mailstore::{BodyState, FlagChange, Folder as MailFolder, MailStore, Query};
use mailbench::real::{AccountSetup, RealStore};
use mailbench::store::{KdfParams, Store};
use std::time::Duration;

struct Offline {
    server_flags: bool,
}

#[async_trait::async_trait]
impl Backend for Offline {
    fn kind(&self) -> &'static str {
        "offline"
    }

    async fn capabilities(&mut self) -> Result<Capabilities> {
        Ok(Capabilities {
            server_flags: self.server_flags,
            ..Default::default()
        })
    }

    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        Err(BackendError::Connection("offline".into()))
    }
}

#[test]
fn selecting_does_not_wait_for_a_sync_that_holds_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let mut sink = StoreSink::new(&store, "acct", true);
    sink.put_folders(&[Folder {
        name: "INBOX".into(),
        delimiter: None,
        role: Some(FolderRole::Inbox),
        selectable: true,
    }])
    .unwrap();
    sink.put_summaries(
        "INBOX",
        &[MessageSummary {
            uid: 1,
            ..Default::default()
        }],
    )
    .unwrap();
    sink.put_body("INBOX", 1, b"Subject: hi\r\n\r\nbody\r\n")
        .unwrap();
    let mut real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "test".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Offline { server_flags: true }),
        }],
    );
    let query = Query::new(MailFolder::Inbox);
    while real.list(&query, 0, 1).items.is_empty() || !real.settled() {
        std::thread::yield_now();
    }
    let id = real.list(&query, 0, 1).items[0].id;

    let (release, released) = std::sync::mpsc::channel();
    let holder = real.occupy_store(released, Duration::from_secs(20));
    real.prefetch(&[id]);
    while real.get(id).unwrap().body_state == BodyState::Loading {
        std::thread::yield_now();
    }
    real.attachments(id).unwrap();
    real.set_flags(
        id,
        FlagChange {
            unread: Some(false),
            flagged: None,
        },
    )
    .unwrap();
    let _ = release.send(());
    assert!(
        holder.join().unwrap(),
        "selecting a message waited for the store lock"
    );
}

#[test]
fn marking_read_does_not_wait_for_another_process_writing_the_database() {
    for server_flags in [true, false] {
        mark_read_while_locked(server_flags);
    }
}

fn mark_read_while_locked(server_flags: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let store = Store::create(&path, None, Some(("pw", KdfParams::fast()))).unwrap();
    let mut sink = StoreSink::new(&store, "acct", true);
    sink.put_folders(&[Folder {
        name: "INBOX".into(),
        delimiter: None,
        role: Some(FolderRole::Inbox),
        selectable: true,
    }])
    .unwrap();
    sink.put_summaries(
        "INBOX",
        &[MessageSummary {
            uid: 1,
            ..Default::default()
        }],
    )
    .unwrap();
    let watch = store.try_clone().unwrap();
    let mut real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "test".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Offline { server_flags }),
        }],
    );
    let query = Query::new(MailFolder::Inbox);
    while real.list(&query, 0, 1).items.is_empty() || !real.settled() {
        std::thread::yield_now();
    }
    let id = real.list(&query, 0, 1).items[0].id;

    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let marked = real.set_flags(
        id,
        FlagChange {
            unread: Some(false),
            flagged: None,
        },
    );
    assert!(
        marked.is_ok(),
        "marking read waited on the lock: {marked:?}"
    );
    assert!(!real.list(&query, 0, 1).items[0].unread);
    other.execute_batch("COMMIT").unwrap();

    drop(real);
    let stored = StoreSink::new(&watch, "acct", true)
        .messages("INBOX")
        .unwrap();
    let outbox = watch.list("outbox").unwrap();
    assert!(
        stored[0].flags.seen || !outbox.is_empty(),
        "the read mark was lost, server_flags={server_flags}"
    );
}
