use mailbench::mailstore::MailStore;
use mailbench::real::RealStore;
use mailbench::store::{KdfParams, Store, Unlock};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn book(path: &Path, cards: &[&[(&str, &str)]]) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("CREATE TABLE properties (card TEXT, name TEXT, value TEXT)")
        .unwrap();
    for (card, properties) in cards.iter().enumerate() {
        for (name, value) in properties.iter() {
            conn.execute(
                "INSERT INTO properties VALUES (?1, ?2, ?3)",
                [format!("card-{card}").as_str(), name, value],
            )
            .unwrap();
        }
    }
}

fn mailbench(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .args(args)
        .env("MAILBENCH_DATA", data)
        .env("MAILBENCH_PASSWORD", "pw")
        .output()
        .unwrap()
}

fn ok(data: &Path, args: &[&str]) -> String {
    let out = mailbench(data, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn data_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    dir
}

fn open(data: &Path) -> RealStore {
    let store = Store::open(&data.join("mail.db"), &[Unlock::Password("pw")]).unwrap();
    RealStore::open(store, Vec::new())
}

fn suggested(real: &RealStore, text: &str) -> Vec<(String, String)> {
    let start = Instant::now();
    loop {
        let found: Vec<_> = real
            .suggest(text, 10)
            .into_iter()
            .map(|c| (c.name, c.address))
            .collect();
        if !found.is_empty() || start.elapsed() > Duration::from_secs(3) {
            return found;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn pair(name: &str, address: &str) -> (String, String) {
    (name.into(), address.into())
}

fn assert_no_plaintext(data: &Path) {
    for entry in std::fs::read_dir(data).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        for secret in [&b"example.org"[..], b"Marten"] {
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret),
                "{} holds {}",
                path.display(),
                String::from_utf8_lossy(secret)
            );
        }
    }
}

fn profile() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    book(
        &dir.path().join("history.sqlite"),
        &[
            &[
                ("PrimaryEmail", "Quill@Example.org"),
                ("DisplayName", "Quill Marten"),
                ("PopularityIndex", "7"),
            ],
            &[
                ("PrimaryEmail", "vera@example.org"),
                ("FirstName", "Vera"),
                ("LastName", "Osprey"),
            ],
            &[("DisplayName", "Nobody Atall")],
        ],
    );
    book(
        &dir.path().join("abook.sqlite"),
        &[&[
            ("PrimaryEmail", "tam@example.org"),
            ("SecondEmail", "tam@example.net"),
            ("DisplayName", "Tam Linnet"),
        ]],
    );
    dir
}

#[test]
fn thunderbird_address_books_are_offered_as_recipients() {
    let data = data_dir();
    let profile = profile();
    let out = ok(
        data.path(),
        &["contacts", "import", profile.path().to_str().unwrap()],
    );
    assert!(out.contains("added 4"), "{out}");

    let real = open(data.path());
    assert_eq!(
        suggested(&real, "quill"),
        [pair("Quill Marten", "Quill@Example.org")]
    );
    assert_eq!(
        suggested(&real, "osprey"),
        [pair("Vera Osprey", "vera@example.org")]
    );
    assert_eq!(suggested(&real, "tam linnet").len(), 2);
    drop(real);

    assert_no_plaintext(data.path());
}

#[test]
fn importing_keeps_existing_contacts_and_can_be_repeated() {
    let data = data_dir();
    let store = Store::open(&data.path().join("mail.db"), &[Unlock::Password("pw")]).unwrap();
    for (name, address) in [
        ("Q from mail", "quill@example.org"),
        ("", "vera@example.org"),
    ] {
        let record = serde_json::json!({
            "name": name,
            "address": address,
            "count": 1,
            "last": 1,
        });
        store
            .put("contact", address, record.to_string().as_bytes())
            .unwrap();
    }
    drop(store);

    let profile = profile();
    let args = [
        "contacts",
        "import",
        profile.path().to_str().unwrap(),
        "--json",
    ];
    let first: serde_json::Value = serde_json::from_str(&ok(data.path(), &args)).unwrap();
    assert_eq!(first["added"], 2);
    assert_eq!(first["updated"], 2);
    let again: serde_json::Value = serde_json::from_str(&ok(data.path(), &args)).unwrap();
    assert_eq!(again["added"], 0);
    assert_eq!(again["updated"], 0);
    assert_no_plaintext(data.path());

    let real = open(data.path());
    assert_eq!(
        suggested(&real, "quill"),
        [pair("Q from mail", "quill@example.org")]
    );
    assert_eq!(
        suggested(&real, "vera"),
        [pair("Vera Osprey", "vera@example.org")]
    );
}

#[test]
fn a_folder_without_address_books_is_refused() {
    let data = data_dir();
    let empty = tempfile::tempdir().unwrap();
    let out = mailbench(
        data.path(),
        &["contacts", "import", empty.path().to_str().unwrap()],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no address book"), "{err}");
}
