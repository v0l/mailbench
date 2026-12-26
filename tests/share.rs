mod common;

use common::failing::MemKeychain;
use mailbench::share;
use mailbench::store::{KdfParams, Store, StoreError, Unlock};
use std::path::Path;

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
    assert_eq!(&*theirs.get("settings", "greeting").unwrap().unwrap(), b"hello");
    drop(theirs);
    assert!(Store::open(&from.path(), &[Unlock::Keychain(&kc)]).is_ok());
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
    assert!(matches!(refused, share::ShareError::WouldReplace), "{refused}");
    assert!(share::incoming_path(b.path()).exists());

    let installed = share::install(b.path(), PASSWORD, Some(&kc), true).unwrap();

    let kept = installed.kept.unwrap();
    let old = Store::open(&kept, &[Unlock::Keychain(&kc)]).unwrap();
    assert_eq!(&*old.get("settings", "greeting").unwrap().unwrap(), b"old");
    let new = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&kc)]).unwrap();
    assert_eq!(&*new.get("settings", "greeting").unwrap().unwrap(), b"hello");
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
    open_elsewhere.put("settings", "after", b"still here").unwrap();
    assert!(share::incoming_path(b.path()).exists());
}

#[test]
fn a_store_without_a_password_is_not_prepared() {
    let a = tempfile::tempdir().unwrap();
    let kc = MemKeychain::default();
    let from = sender(a.path(), &kc, None);

    let refused = share::prepare(&from, a.path(), true).unwrap_err();

    assert!(matches!(refused, share::ShareError::NoPassword), "{refused}");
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
    assert_eq!(Store::schema(&b.path().join("mail.db")).unwrap(), Store::SCHEMA);
}
