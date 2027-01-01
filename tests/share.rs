mod common;

use common::failing::MemKeychain;
use mailbench::share;
use mailbench::store::{KdfParams, Store, StoreError, THIS_MACHINE, Unlock};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::AsyncReadExt;

const PASSWORD: &str = "canary-store-password";

fn sender(dir: &Path, kc: &MemKeychain, password: Option<&str>) -> Store {
    let store = Store::create(
        &dir.join("mail.db"),
        Some(kc),
        password.map(|p| (p, KdfParams::fast())),
    )
    .unwrap();
    store.put("settings", "greeting", b"hello").unwrap();
    store
}

fn arrive(from: &Store, to: &Path) {
    let outgoing = share::prepare(from, from.path().parent().unwrap(), true).unwrap();
    let waiting = share::incoming_path(to);
    std::fs::create_dir_all(waiting.parent().unwrap()).unwrap();
    std::fs::copy(&outgoing.path, waiting).unwrap();
}

#[test]
fn a_sent_store_opens_with_the_password_and_not_with_the_senders_keychain() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    arrive(&from, b.path());
    let waiting = share::incoming_path(b.path());

    assert!(matches!(
        Store::open(&waiting, &[Unlock::Keychain(&kc)]),
        Err(StoreError::NoSuchWrap)
    ));
    assert!(matches!(
        Store::open(&waiting, &[Unlock::Password("wrong password")]),
        Err(StoreError::WrongKey)
    ));
    let theirs = Store::open(&waiting, &[Unlock::Password(PASSWORD)]).unwrap();
    assert_eq!(
        &*theirs.get("settings", "greeting").unwrap().unwrap(),
        b"hello"
    );
    drop(theirs);
    assert!(Store::open(from.path(), &[Unlock::Keychain(&kc)]).is_ok());
}

#[test]
fn installing_adds_this_machines_keychain_and_leaves_the_senders_alone() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    arrive(&from, b.path());

    let installed = share::install(b.path(), PASSWORD, Some(&kc), false).unwrap();

    assert_eq!(installed.kept, None);
    assert!(installed.keychain_added);
    let mine = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&kc)]).unwrap();
    assert_ne!(mine.store_id(), from.store_id());
    assert!(Store::open(from.path(), &[Unlock::Keychain(&kc)]).is_ok());
    assert!(!share::incoming_path(b.path()).exists());
}

#[test]
fn an_existing_store_is_only_replaced_when_asked_and_is_kept() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let old = sender(b.path(), &kc, Some("old password here"));
    old.put("settings", "greeting", b"old").unwrap();
    drop(old);
    arrive(&from, b.path());

    let refused = share::install(b.path(), PASSWORD, Some(&kc), false).unwrap_err();
    assert!(
        matches!(refused, share::ShareError::WouldReplace),
        "{refused}"
    );
    assert!(share::incoming_path(b.path()).exists());

    let installed = share::install(b.path(), PASSWORD, Some(&kc), true).unwrap();

    let kept = installed.kept.unwrap();
    let old = Store::open(&kept, &[Unlock::Keychain(&kc)]).unwrap();
    assert_eq!(&*old.get("settings", "greeting").unwrap().unwrap(), b"old");
    let new = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&kc)]).unwrap();
    assert_eq!(
        &*new.get("settings", "greeting").unwrap().unwrap(),
        b"hello"
    );
}

#[test]
fn a_store_in_use_is_not_replaced() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let open_elsewhere = sender(b.path(), &kc, Some(PASSWORD));
    arrive(&from, b.path());

    let refused = share::install(b.path(), PASSWORD, Some(&kc), true).unwrap_err();

    assert!(matches!(refused, share::ShareError::InUse), "{refused}");
    open_elsewhere
        .put("settings", "after", b"still here")
        .unwrap();
    assert!(share::incoming_path(b.path()).exists());
}

#[test]
fn a_store_without_a_password_is_not_prepared() {
    let a = tempfile::tempdir().unwrap();
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, None);

    let refused = share::prepare(&from, a.path(), true).unwrap_err();

    assert!(
        matches!(refused, share::ShareError::NoPassword),
        "{refused}"
    );
}

#[test]
fn mail_still_waiting_to_be_sent_is_held_back_so_it_is_not_sent_twice() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let message = serde_json::json!({
        "account": "a", "folder": "Sent", "to": "b@example.com", "cc": "",
        "subject": "s", "body": "t", "date": 1
    });
    let op = serde_json::json!({"Send": {"account": "a", "local": "one"}});
    from.put("local", "one", message.to_string().as_bytes())
        .unwrap();
    from.put("outbox", "1", op.to_string().as_bytes()).unwrap();
    arrive(&from, b.path());

    let installed = share::install(b.path(), PASSWORD, Some(&kc), false).unwrap();

    assert_eq!(installed.held_sends, 1);
    let mine = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&kc)]).unwrap();
    assert!(mine.list("outbox").unwrap().is_empty());
    let held: serde_json::Value =
        serde_json::from_slice(&mine.get("local", "one").unwrap().unwrap()).unwrap();
    assert!(held["send_error"].as_str().unwrap().contains("Retry"));
    assert_eq!(from.list("outbox").unwrap(), ["1"]);
}

#[test]
fn the_log_still_reads_after_a_store_with_another_key_replaces_this_one() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let old = sender(b.path(), &kc, Some(PASSWORD));
    let old_key = mailbench::log::store_key(&old).unwrap();
    drop(old);
    let plain = mailbench::log::path_in(b.path());
    std::fs::write(plain.with_file_name("log.1.plain"), "rotated line\n").unwrap();
    std::fs::write(&plain, "current line\n").unwrap();
    mailbench::log::seal_all(b.path(), &old_key).unwrap();
    arrive(&from, b.path());

    share::install(b.path(), PASSWORD, Some(&kc), true).unwrap();

    let mine = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&kc)]).unwrap();
    let new_key = mailbench::log::store_key(&mine).unwrap();
    assert_ne!(new_key, old_key);
    std::fs::write(&plain, "written since\n").unwrap();
    let left = mailbench::log::tail(b.path(), &new_key, 10);
    assert_eq!(left.unwrap().lines, ["written since"]);
}

struct Silent;

impl share::Talk for Silent {
    fn say(&self, _: String) {}
    fn ask(&self, _: String) -> bool {
        false
    }
}

#[test]
fn an_unreachable_machine_leaves_no_copy_to_go_stale() {
    let a = tempfile::tempdir().unwrap();
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let unreachable = share::find("127.0.0.1:1").unwrap();
    let node = share::node(a.path(), "desk", Arc::default(), Arc::new(Silent)).unwrap();

    let outgoing = share::prepare(&from, a.path(), false).unwrap();
    assert!(!outgoing.reused);
    let sent = mailbench::runtime::block_on(share::send(&node, a.path(), &unreachable, &outgoing));

    assert!(sent.is_err());
    assert!(!share::resumable(a.path()), "a stale copy was left behind");
    assert!(
        !share::share_dir(a.path()).join("identity.pem").exists(),
        "a failed send left the pairing key behind"
    );
}

struct Agrees;

impl share::Talk for Agrees {
    fn say(&self, _: String) {}
    fn ask(&self, _: String) -> bool {
        true
    }
}

async fn relay(to: std::net::SocketAddr, cut_after: Arc<AtomicUsize>) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (near, _) = listener.accept().await.unwrap();
            let far = tokio::net::TcpStream::connect(to).await.unwrap();
            let (mut from_near, mut to_near) = near.into_split();
            let (mut from_far, mut to_far) = far.into_split();
            let budget = cut_after.load(Ordering::SeqCst) as u64;
            let (cut, severed) = tokio::sync::oneshot::channel::<()>();
            let back = tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::io::copy(&mut from_far, &mut to_near) => {}
                    Ok(()) = severed => {
                        let _ = tokio::io::copy(&mut from_far, &mut tokio::io::sink()).await;
                    }
                }
            });
            tokio::spawn(async move {
                let mut limited = (&mut from_near).take(budget);
                let _ = tokio::io::copy(&mut limited, &mut to_far).await;
                if limited.limit() == 0 {
                    let _ = cut.send(());
                    drop(to_far);
                    let _ = back.await;
                }
            });
        }
    });
    addr
}

#[test]
fn a_store_backed_pairing_is_sealed_outlives_its_owner_and_is_not_copied_to_another_machine() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let pairing = Arc::new(share::Pairing::default());
    pairing.keep_in(&from).unwrap();
    let open = |pairing: Arc<share::Pairing>| {
        share::node(a.path(), "desk", pairing, Arc::new(Silent)).unwrap()
    };
    let id = open(pairing).id().to_string();

    let again = Arc::new(share::Pairing::default());
    again.keep_in(&from).unwrap();
    assert_eq!(open(again).id(), id);
    for entry in std::fs::read_dir(a.path()).unwrap().flatten() {
        if entry.path().is_file() {
            let bytes = std::fs::read(entry.path()).unwrap();
            assert!(!bytes.windows(11).any(|w| w == b"PRIVATE KEY"));
        }
    }
    arrive(&from, b.path());
    let theirs = share::unlock_incoming(b.path(), PASSWORD).unwrap();
    assert!(theirs.list(THIS_MACHINE).unwrap().is_empty());
}

#[test]
fn installing_a_copy_keeps_the_receivers_pairing_in_the_new_store() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    let pairing = Arc::new(share::Pairing::default());
    let id = share::node(b.path(), "new", pairing.clone(), Arc::new(Silent))
        .unwrap()
        .id()
        .to_string();
    arrive(&from, b.path());
    let incoming = share::unlock_incoming(b.path(), PASSWORD).unwrap();

    share::adopt(b.path(), incoming, Some(&kc), false, &pairing).unwrap();

    let mine = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&kc)]).unwrap();
    let after = Arc::new(share::Pairing::default());
    after.keep_in(&mine).unwrap();
    let node = share::node(b.path(), "new", after, Arc::new(Silent)).unwrap();
    assert_eq!(node.id(), id);
}

#[test]
fn pairing_files_left_in_plain_text_are_removed() {
    let a = tempfile::tempdir().unwrap();
    let share_dir = share::share_dir(a.path());
    std::fs::create_dir_all(&share_dir).unwrap();
    let names = ["identity.pem", "peers.json", "history.jsonl"];
    for name in names {
        std::fs::write(share_dir.join(name), "old").unwrap();
    }

    share::node(a.path(), "desk", Arc::default(), Arc::new(Silent)).unwrap();

    for name in names {
        assert!(!share_dir.join(name).exists(), "{name} stayed");
    }
}

#[test]
fn a_cut_transfer_carries_on_where_it_stopped() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    from.put("local", "big", &vec![7u8; 4_000_000]).unwrap();
    let cut_after = Arc::new(AtomicUsize::new(usize::MAX));
    mailbench::runtime::block_on(async {
        let listen = "127.0.0.1:0".parse().unwrap();
        let receiving = share::receive(b.path(), "there", listen, Arc::default(), Arc::new(Agrees))
            .await
            .unwrap();
        let through = relay(receiving.addr, cut_after.clone()).await;
        let target = share::find(&through.to_string()).unwrap();
        let node = share::node(a.path(), "here", Arc::default(), Arc::new(Agrees)).unwrap();
        share::pair(&node, &target).await.unwrap();
        let outgoing = share::prepare(&from, a.path(), false).unwrap();

        cut_after.store(1_500_000, Ordering::SeqCst);
        let cut = share::send(&node, a.path(), &target, &outgoing).await;
        assert!(cut.is_err(), "the relay did not cut the transfer");
        assert!(share::resumable(a.path()));

        cut_after.store(usize::MAX, Ordering::SeqCst);
        drop(receiving);
        let restarted = share::receive(b.path(), "there", listen, Arc::default(), Arc::new(Agrees))
            .await
            .unwrap();
        let target = share::find(&restarted.addr.to_string()).unwrap();
        let again = share::prepare(&from, a.path(), false).unwrap();
        assert!(again.reused);
        let report = share::send(&node, a.path(), &target, &again).await.unwrap();
        assert!(report.resumed > 0, "it started over: {report:?}");
        assert!(!share::resumable(a.path()));
    });
    let theirs = share::unlock_incoming(b.path(), PASSWORD).unwrap();
    assert_eq!(
        theirs.get("local", "big").unwrap().unwrap().len(),
        4_000_000
    );
}

#[test]
fn a_newer_schema_is_refused_with_the_reason_and_an_unstamped_one_is_migrated() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, Some(PASSWORD));
    arrive(&from, b.path());
    let waiting = share::incoming_path(b.path());
    let stamp = |version: u32| {
        rusqlite::Connection::open(&waiting)
            .unwrap()
            .pragma_update(None, "user_version", version)
            .unwrap()
    };

    stamp(Store::SCHEMA + 1);
    let refused = share::install(b.path(), PASSWORD, Some(&kc), false).unwrap_err();
    assert!(refused.to_string().contains("newer mailbench"), "{refused}");
    assert!(!b.path().join("mail.db").exists());

    stamp(0);
    share::install(b.path(), PASSWORD, Some(&kc), false).unwrap();
    assert_eq!(
        Store::schema(&b.path().join("mail.db")).unwrap(),
        Store::SCHEMA
    );
}
