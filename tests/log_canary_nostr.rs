use log::Record;
use mailbench::backend::*;
use mailbench::runtime::block_on;
use mailbench::store::{KdfParams, Store};
use nostr_relay_builder::MockRelay;
use std::sync::{Arc, Mutex};

const SUBJECT: &str = "canary-subject-zebra";
const BODY: &str = "canary body text quokka";

#[derive(Default)]
struct Capture(Mutex<Vec<String>>);

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Capture").finish()
    }
}

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &Record) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", record.target(), record.args()));
    }
    fn flush(&self) {}
}

#[test]
fn the_log_holds_no_mail_secrets_over_nostr_traffic() {
    let relay = block_on(MockRelay::run()).unwrap();
    let url = block_on(relay.url()).to_string();
    let alice_secret = "01".repeat(32);
    let bob_secret = "02".repeat(32);
    let mut alice = NostrBackend::new(NostrConfig::new(&alice_secret, vec![url.clone()])).unwrap();
    let mut bob = NostrBackend::new(NostrConfig::new(&bob_secret, vec![url])).unwrap();

    let data = tempfile::tempdir().unwrap();
    let store = Store::create(
        &data.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let key = mailbench::log::store_key(&store).unwrap();
    let capture = Arc::new(Capture::default());
    mailbench::log::init_with(
        data.path(),
        key,
        log::LevelFilter::Trace,
        vec![log4rs::config::Appender::builder().build("capture", Box::new(capture.clone()))],
    )
    .unwrap();

    let to = bob.address();
    let from = alice.address();
    block_on(alice.send(&OutgoingMessage {
        from: Address {
            name: Some("Canary".into()),
            address: from.clone(),
        },
        to: vec![Address {
            name: None,
            address: to.clone(),
        }],
        subject: SUBJECT.into(),
        body: BODY.into(),
        ..Default::default()
    }))
    .unwrap();
    let state = block_on(bob.open_folder("Inbox")).unwrap();
    let got = block_on(bob.fetch_summaries("Inbox", &state.uids)).unwrap();
    assert_eq!(got.len(), 1);
    block_on(bob.check()).unwrap();

    mailbench::log::seal_in(data.path());
    let mut found = capture.0.lock().unwrap().join("\n");
    for entry in std::fs::read_dir(data.path()).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with("log") {
            found.push_str(&String::from_utf8_lossy(
                &std::fs::read(entry.path()).unwrap(),
            ));
        }
    }
    assert!(!found.is_empty(), "the log holds no lines at all");
    for needle in [SUBJECT, BODY, &alice_secret, &bob_secret, &to, &from] {
        assert!(!found.contains(needle), "{needle} found in the log");
    }
}
