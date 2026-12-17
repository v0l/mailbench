use mailbench::accounts::{self, AccountConfig, Credential};
use mailbench::autodetect::ServerSettings;
use mailbench::backend::*;
use mailbench::mailstore::{Folder, MailStore, Query};
use mailbench::notify::{Notice, Notifier};
use mailbench::real::{AccountSetup, RealStore};
use mailbench::runtime::block_on;
use mailbench::store::{KdfParams, Store};
use log::Record;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

const PASSWORD: &str = "canary-secret-password";
const TOKEN: &str = "ya29.canary-oauth-token";
const SUBJECT: &str = "canary-subject-zebra";
const BODY: &str = "canary body text quokka";

#[derive(Default)]
struct Capture(Mutex<Vec<(String, String)>>);

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Capture").finish()
    }
}

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Trace
    }
    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            self.0.lock().unwrap().push((
                record.target().to_string(),
                record.args().to_string(),
            ));
        }
    }
    fn flush(&self) {}
}

fn capture_appender(capture: Arc<Capture>) -> log4rs::config::Appender {
    log4rs::config::Appender::builder()
        .build("capture", Box::new(capture))
}

struct Silent;

impl Notifier for Silent {
    fn show(&self, _notice: Notice, _on_click: Box<dyn FnOnce() + Send>) {}
}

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
        credential: Credential::Password(PASSWORD.into()),
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    }
}

fn send_one(name: &str) {
    let mut smtp = SmtpBackend::new(SmtpConfig::new(
        "127.0.0.1",
        3025,
        Security::Plain,
        Auth::Password {
            user: name.into(),
            password: PASSWORD.into(),
        },
    ));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match block_on(smtp.send(&OutgoingMessage {
            from: Address {
                name: Some("Canary".into()),
                address: format!("{name}@localhost"),
            },
            to: vec![Address {
                name: None,
                address: format!("{name}@localhost"),
            }],
            subject: SUBJECT.into(),
            body: BODY.into(),
            ..Default::default()
        })) {
            Ok(()) => return,
            Err(e) if Instant::now() < deadline => {
                eprintln!("smtp send retrying: {e}");
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(e) => panic!("the canary message could not be sent: {e}"),
        }
    }
}

fn setup(name: &str, store: &Store) -> AccountSetup {
    let cfg = config(name);
    accounts::save(store, &cfg).unwrap();
    AccountSetup {
        id: "acct".into(),
        name: "test".into(),
        address: format!("{name}@localhost"),
        sender: String::new(),
        backend: Box::new(accounts::build_account(&cfg)),
    }
}

fn settled(real: &RealStore) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !real.settled() || real.pending() > 0 {
        assert!(Instant::now() < deadline, "the store did not settle");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn captured_text(capture: &Capture) -> String {
    capture
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(target, _)| target != mailbench::log::REDACTED)
        .map(|(_, line)| line.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_log_holds_no_mail_secrets_over_imap_and_smtp_traffic() {
    if !common::greenmail() {
        return;
    }
    let name = format!(
        "canary{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    );
    common::create_greenmail_user_with(&name, PASSWORD);
    send_one(&name);

    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("mail.db");
    let store = Store::create(&path, None, Some(("pw", KdfParams::fast()))).unwrap();
    let setup = setup(&name, &store);

    let capture = Arc::new(Capture::default());
    let key = mailbench::log::store_key(&store).unwrap();
    mailbench::log::init_with(
        data.path(),
        key,
        log::LevelFilter::Trace,
        vec![capture_appender(capture.clone())],
    )
    .unwrap();

    let clone = store.try_clone().unwrap();
    let real = RealStore::open(clone, vec![setup]);
    real.set_notifier(Arc::new(Silent));
    settled(&real);
    let query = Query::new(Folder::Inbox);
    real.list(&query, 0, 50);
    let deadline = Instant::now() + Duration::from_secs(30);
    while real.searching(&query) {
        assert!(Instant::now() < deadline, "the search did not finish");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(real);

    let plain_bytes = std::fs::metadata(mailbench::log::path_in(data.path()))
        .map(|m| m.len())
        .unwrap_or(0);
    println!("one sync wrote {plain_bytes} bytes of log");
    println!(
        "{}",
        std::fs::read_to_string(mailbench::log::path_in(data.path())).unwrap_or_default()
    );
    assert!(
        plain_bytes <= mailbench::log::BYTES_PER_SYNC,
        "one sync wrote {plain_bytes} bytes, more than the measured {} per sync the rotation is sized from",
        mailbench::log::BYTES_PER_SYNC
    );
    mailbench::log::seal_in(data.path());

    let mut found = String::new();
    for entry in std::fs::read_dir(data.path()).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with("log") {
            continue;
        }
        let bytes = std::fs::read(entry.path()).unwrap();
        found.push_str(&String::from_utf8_lossy(&bytes));
        found.push('\n');
    }
    let captured = captured_text(&capture);
    assert!(
        !found.is_empty() || !captured.is_empty(),
        "the log holds no lines at all"
    );
    for needle in [PASSWORD, TOKEN, SUBJECT, BODY, &format!("{name}@localhost")] {
        assert!(
            !found.contains(needle),
            "{needle} found in the sealed log"
        );
        assert!(
            !captured.contains(needle),
            "{needle} found in the captured log lines"
        );
    }
}