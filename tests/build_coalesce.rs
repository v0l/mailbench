use mailbench::backend::*;
use mailbench::mailstore::{FlagChange, Folder as MailFolder, MailStore, MessageId, Query};
use mailbench::real::{AccountSetup, RealStore};
use mailbench::store::{KdfParams, Store, Unlock};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct Offline;

#[async_trait::async_trait]
impl Backend for Offline {
    fn kind(&self) -> &'static str {
        "offline"
    }

    async fn capabilities(&mut self) -> Result<Capabilities> {
        Ok(Capabilities {
            server_folders: true,
            server_flags: true,
            ..Default::default()
        })
    }

    async fn move_messages(&mut self, _folder: &str, _uids: &[u32], _to: &str) -> Result<()> {
        Err(BackendError::Connection("offline".into()))
    }

    async fn set_flags(&mut self, _folder: &str, _uids: &[u32], _set: &FlagUpdate) -> Result<()> {
        Err(BackendError::Connection("offline".into()))
    }

    async fn delete_messages(&mut self, _folder: &str, _uids: &[u32]) -> Result<()> {
        Err(BackendError::Connection("offline".into()))
    }

    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        Err(BackendError::Connection("offline".into()))
    }
}

fn open() -> (RealStore, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "test".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Offline),
        }],
    );
    (real, dir)
}

fn settle(real: &RealStore) -> u64 {
    let mut last = real.builds();
    let mut stable = Instant::now();
    let started = Instant::now();
    while stable.elapsed() < Duration::from_millis(1500) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "builds never settled"
        );
        std::thread::sleep(Duration::from_millis(20));
        let now = real.builds();
        if now != last {
            last = now;
            stable = Instant::now();
        }
    }
    last
}

#[test]
fn a_build_discarded_by_marking_read_is_built_again() {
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
    let mut real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "test".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Offline),
        }],
    );
    let before = settle(&real);
    let id = real.list(&Query::new(MailFolder::Inbox), 0, 1).items[0].id;
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new((entered_tx, released));
    let held = AtomicBool::new(false);
    real.on_build(Arc::new(move || {
        if !held.swap(true, Ordering::SeqCst) {
            let gate = gate.lock().unwrap();
            gate.0.send(()).unwrap();
            gate.1.recv().unwrap();
        }
    }));
    real.request_rebuild();
    entered.recv().unwrap();
    real.set_flags(
        id,
        FlagChange {
            unread: Some(false),
            flagged: None,
        },
    )
    .unwrap();
    release.send(()).unwrap();
    let after = settle(&real);
    assert!(
        after - before >= 2,
        "the discarded build was never redone: {} builds",
        after - before
    );
}

fn mailbox(uids: std::ops::RangeInclusive<u32>) -> (RealStore, Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let store = Store::create(&path, None, Some(("pw", KdfParams::fast()))).unwrap();
    let mut sink = StoreSink::new(&store, "acct", true);
    let folders = [
        ("INBOX", FolderRole::Inbox),
        ("Archive", FolderRole::Archive),
        ("Trash", FolderRole::Trash),
    ];
    sink.put_folders(&folders.map(|(name, role)| Folder {
        name: name.into(),
        delimiter: None,
        role: Some(role),
        selectable: true,
    }))
    .unwrap();
    let messages: Vec<_> = uids.map(message).collect();
    sink.put_summaries("INBOX", &messages).unwrap();
    for (name, _) in [
        ("INBOX", FolderRole::Inbox),
        ("Archive", FolderRole::Archive),
    ] {
        let token = SyncToken {
            uid_validity: 7,
            uid_next: 100,
            highest_mod_seq: None,
        };
        sink.put_token(name, &token).unwrap();
    }
    let second = Store::open(&path, &[Unlock::Password("pw")]).unwrap();
    let real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "test".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Offline),
        }],
    );
    (real, second, dir)
}

fn message(uid: u32) -> MessageSummary {
    MessageSummary {
        uid,
        message_id: Some(format!("<m{uid}@example.test>")),
        subject: Some(format!("subject {uid}")),
        date: Some(1_000_000 + i64::from(uid)),
        ..Default::default()
    }
}

#[test]
fn user_actions_finish_while_a_rebuild_is_held() {
    let (mut real, _second, _dir) = mailbox(1..=20);
    settle(&real);
    let ids: Vec<_> = real
        .list(&Query::new(MailFolder::Inbox), 0, 20)
        .items
        .iter()
        .map(|s| s.id)
        .collect();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new((entered_tx, released));
    let held = AtomicBool::new(false);
    real.on_build(Arc::new(move || {
        if !held.swap(true, Ordering::SeqCst) {
            let gate = gate.lock().unwrap();
            gate.0.send(()).unwrap();
            let _ = gate.1.recv_timeout(Duration::from_secs(60));
        }
    }));
    real.request_rebuild();
    entered.recv().unwrap();
    let builds = real.builds();
    real.bump_handle()();
    let read = FlagChange {
        unread: Some(false),
        flagged: None,
    };
    let started = Instant::now();
    real.set_flags(ids[0], read).unwrap();
    real.move_to(ids[1], MailFolder::Archive).unwrap();
    real.snooze(ids[2], i64::MAX / 2).unwrap();
    real.bulk_snooze(&ids[3..5], i64::MAX / 2).unwrap();
    real.bulk_flags(&ids[5..7], read).unwrap();
    real.bulk_move(&ids[7..9], MailFolder::Archive).unwrap();
    real.delete_forever(&ids[9..11]).unwrap();
    let before = real.snapshot(&ids[11..12]);
    real.restore(&before).unwrap();
    let took = started.elapsed();
    assert_eq!(real.builds(), builds, "the rebuild was not held");
    release.send(()).unwrap();
    assert!(
        took < Duration::from_secs(2),
        "8 actions took {took:?} while a rebuild was held"
    );
}

#[test]
fn an_action_on_a_message_the_sync_moved_reaches_it_after_the_rebuild() {
    type Act = fn(&mut RealStore, MessageId);
    let actions: [(&str, Act); 5] = [
        ("move", |r, id| r.move_to(id, MailFolder::Trash).unwrap()),
        ("bulk move", |r, id| {
            r.bulk_move(&[id], MailFolder::Trash).unwrap()
        }),
        ("delete", |r, id| r.delete_forever(&[id]).unwrap()),
        ("flags", |r, id| {
            let read = FlagChange {
                unread: Some(false),
                flagged: None,
            };
            r.bulk_flags(&[id], read).unwrap()
        }),
        ("restore", |r, id| {
            let mut before = r.snapshot(&[id]);
            before[0].unread = false;
            r.restore(&before).unwrap()
        }),
    ];
    for (name, act) in actions {
        let (mut real, second, _dir) = mailbox(1..=1);
        settle(&real);
        let id = real.list(&Query::new(MailFolder::Inbox), 0, 1).items[0].id;
        let mut sink = StoreSink::new(&second, "acct", true);
        sink.retain_uids("INBOX", &[]).unwrap();
        sink.put_summaries("Archive", &[message(7)]).unwrap();
        let moved = MessageSummary {
            uid: 9,
            ..message(1)
        };
        sink.put_summaries("Archive", &[moved]).unwrap();
        real.request_rebuild();
        act(&mut real, id);
        settle(&real);
        let queued: Vec<String> = second
            .list("outbox")
            .unwrap()
            .iter()
            .map(|k| String::from_utf8(second.get("outbox", k).unwrap().unwrap().to_vec()).unwrap())
            .collect();
        assert!(
            queued.len() == 1
                && queued[0].contains("Archive")
                && (queued[0].contains("\"uid\":9") || queued[0].contains("\"uids\":[9]")),
            "{name}: {queued:?}"
        );
    }
}

#[test]
fn a_burst_of_refreshes_causes_one_build() {
    let (real, _dir) = open();
    let before = settle(&real);
    for _ in 0..100 {
        real.request_rebuild();
        std::thread::sleep(Duration::from_millis(2));
    }
    let after = settle(&real);
    assert_eq!(
        after - before,
        1,
        "100 refreshes in 200 ms made {} builds",
        after - before
    );
}

#[test]
fn a_user_change_during_a_build_causes_exactly_one_more_build() {
    let (real, _dir) = open();
    let after_plain = settle(&real);
    let once = Arc::new(AtomicBool::new(false));
    let guard = once.clone();
    let handle = real.bump_handle();
    real.on_build(Arc::new(move || {
        if !guard.swap(true, Ordering::SeqCst) {
            handle();
        }
    }));
    real.request_rebuild();
    let after = settle(&real);
    assert_eq!(
        after - after_plain,
        2,
        "expected the build plus exactly one more, got {}",
        after - after_plain
    );
}

#[test]
fn a_refresh_during_a_running_build_causes_exactly_one_more_build() {
    let (real, _dir) = open();
    let before = settle(&real);
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (e, r) = (entered.clone(), release.clone());
    real.on_build(Arc::new(move || {
        e.store(true, Ordering::SeqCst);
        while !r.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }));
    real.request_rebuild();
    let started = Instant::now();
    while !entered.load(Ordering::SeqCst) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "build never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    real.request_rebuild();
    release.store(true, Ordering::SeqCst);
    let after = settle(&real);
    assert_eq!(
        after - before,
        2,
        "expected the running build plus exactly one more, got {}",
        after - before
    );
}

#[test]
fn an_idle_store_builds_nothing() {
    let (real, _dir) = open();
    let before = settle(&real);
    let quiet = Instant::now() + Duration::from_secs(2);
    while Instant::now() < quiet {
        assert_eq!(real.builds(), before);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(real.builds(), before);
}
