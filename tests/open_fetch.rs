use mailbench::backend::*;
use mailbench::mailstore::{self as ms, BodyState, MailStore, Query};
use mailbench::prefs::BodyPolicy;
use mailbench::real::{AccountSetup, RealStore};
use mailbench::runtime::block_on;
use mailbench::store::{KdfParams, Store};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

fn dovecot_imap(user: &str) -> ImapBackend {
    let mut cfg = ImapConfig::new(
        "127.0.0.1",
        common::DC_IMAP,
        Security::StartTls,
        Auth::Password {
            user: user.into(),
            password: "secret".into(),
        },
    );
    cfg.accept_invalid_certs = true;
    ImapBackend::new(cfg)
}

fn message(n: u32) -> String {
    let text = format!("Hello number {n}, here is the news.\r\n").repeat(200);
    format!(
        "From: Sender {n} <s{n}@example.test>\r\nTo: me@example.test\r\nSubject: Fetch {n}\r\nMessage-ID: <fetch{n}@example.test>\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\n\r\n{text}"
    )
}

fn setup(id: &str, backend: Box<dyn Backend>) -> AccountSetup {
    AccountSetup {
        id: id.into(),
        name: "test".into(),
        address: "me@example.test".into(),
        sender: String::new(),
        backend,
    }
}

fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let started = Instant::now();
    while !cond() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Clone, Default)]
struct BodyConnections(Arc<Mutex<Vec<TcpStream>>>);

impl BodyConnections {
    fn hang_up(&self) -> usize {
        let open: Vec<_> = self.0.lock().unwrap().drain(..).collect();
        for stream in &open {
            stream.shutdown(Shutdown::Write).unwrap();
        }
        open.len()
    }

    fn proxy_to(&self, upstream: u16) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies = self.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let client = client.unwrap();
                let server = TcpStream::connect(("127.0.0.1", upstream)).unwrap();
                let mut answers = server.try_clone().unwrap();
                let mut back = client.try_clone().unwrap();
                std::thread::spawn(move || std::io::copy(&mut answers, &mut back));
                let bodies = bodies.clone();
                std::thread::spawn(move || bodies.forward(client, server));
            }
        });
        port
    }

    fn forward(&self, mut client: TcpStream, mut server: TcpStream) {
        let mut buf = [0u8; 4096];
        let mut listed = false;
        while let Ok(n @ 1..) = client.read(&mut buf) {
            if !listed && String::from_utf8_lossy(&buf[..n]).contains("BODY.PEEK[])") {
                listed = true;
                let mut open = self.0.lock().unwrap();
                open.push(client.try_clone().unwrap());
            }
            if server.write_all(&buf[..n]).is_err() {
                break;
            }
        }
    }
}

fn password(user: &str) -> Auth {
    Auth::Password {
        user: user.into(),
        password: "secret".into(),
    }
}

fn greenmail_imap(user: &str, port: u16) -> ImapBackend {
    ImapBackend::new(ImapConfig::new(
        "127.0.0.1",
        port,
        Security::Plain,
        password(user),
    ))
}

fn open_by_subject(real: &RealStore, folder: ms::Folder, number: u32) {
    let query = Query::new(folder);
    let subject = format!("Fetch {number}");
    let row = || {
        real.list(&query, 0, 50)
            .items
            .into_iter()
            .find(|m| m.subject == subject)
    };
    wait_for("row", || row().is_some());
    wait_for("body", || {
        let m = real.get(row().unwrap().id).unwrap();
        assert_ne!(m.body_state, BodyState::Failed, "{subject}");
        m.body_state == BodyState::Ready
            && m.paragraphs
                .iter()
                .any(|p| p.contains(&format!("Hello number {number}")))
    });
}

#[test]
fn a_new_and_a_just_sent_message_open_after_the_server_hung_up_on_the_fetch_connection() {
    if !common::greenmail() {
        return;
    }
    let user = format!("open{}", std::process::id());
    common::create_greenmail_user(&user);
    let address = format!("{user}@localhost");
    let bodies = BodyConnections::default();
    let port = bodies.proxy_to(common::GM_IMAP);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let mut account = setup(
        "acct",
        Box::new(Account {
            mail: Box::new(greenmail_imap(&user, port)),
            outbound: Box::new(SmtpBackend::new(SmtpConfig::new(
                "127.0.0.1",
                common::GM_SMTP,
                Security::Plain,
                password(&user),
            ))),
        }),
    );
    account.address = address.clone();
    let mut other = greenmail_imap(&user, common::GM_IMAP);
    block_on(other.create_folder("Sent")).unwrap();
    let mut real = RealStore::open(store, vec![account]);
    real.set_body_policy(BodyPolicy::HeadersOnly);
    real.set_send_hold(Duration::ZERO);

    block_on(other.append("INBOX", message(0).as_bytes())).unwrap();
    real.sync_now();
    open_by_subject(&real, ms::Folder::Inbox, 0);

    assert_eq!(bodies.hang_up(), 1);
    block_on(other.append("INBOX", message(1).as_bytes())).unwrap();
    real.sync_now();
    open_by_subject(&real, ms::Folder::Inbox, 1);

    assert_eq!(bodies.hang_up(), 1);
    real.append(
        ms::Folder::Sent,
        ms::Outgoing {
            account: 0,
            to: address,
            subject: "Fetch 2".into(),
            body: "Hello number 2".into(),
            ..Default::default()
        },
    )
    .unwrap();
    wait_for("send", || real.pending() == 0);
    let cycles = real.sync_cycles();
    real.sync_now();
    wait_for("sync", || real.sync_cycles() > cycles + 1 && real.settled());
    open_by_subject(&real, ms::Folder::Sent, 2);
}

#[test]
fn opening_a_message_that_needs_a_fetch_shows_headers_at_once_and_fills_in_quickly() {
    if !common::dovecot() {
        return;
    }
    let user = format!("of{}", std::process::id());
    let mut raw = dovecot_imap(&user);
    for n in 0..24 {
        block_on(raw.append("INBOX", message(n).as_bytes())).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let real = RealStore::open(store, vec![setup("acct", Box::new(dovecot_imap(&user)))]);
    let query = Query::new(ms::Folder::Inbox);
    wait_for("sync", || real.counts(&query).all >= 24);
    let mut first_get = Vec::new();
    let mut total = Vec::new();
    for row in 0..20 {
        let id = real.list(&query, row, 1).items[0].id;
        let started = Instant::now();
        let m = real.get(id).unwrap();
        first_get.push(started.elapsed());
        if m.body_state == BodyState::Loading {
            assert!(m.summary.subject.starts_with("Fetch"));
        }
        wait_for("body", || {
            real.get(id).unwrap().body_state == BodyState::Ready
        });
        total.push(started.elapsed());
    }
    first_get.sort();
    total.sort();
    eprintln!(
        "first get median {:?} worst {:?}; filled median {:?} worst {:?}",
        first_get[10], first_get[19], total[10], total[19]
    );
    assert!(
        first_get[10] < common::REFRESH_INTERVAL,
        "headers took {:?}",
        first_get[10]
    );
    assert!(
        total[10] < Duration::from_millis(250),
        "fetch open median {:?}",
        total[10]
    );
}

struct Counting {
    fetched: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Backend for Counting {
    fn kind(&self) -> &'static str {
        "counting"
    }

    fn fork(&self) -> Option<Box<dyn Backend>> {
        Some(Box::new(Counting {
            fetched: self.fetched.clone(),
        }))
    }

    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        Ok(vec![Folder {
            name: "INBOX".into(),
            delimiter: None,
            role: Some(FolderRole::Inbox),
            selectable: true,
        }])
    }

    async fn fetch(&mut self, _folder: &str, uid: u32) -> Result<Vec<u8>> {
        self.fetched.fetch_add(1, Ordering::SeqCst);
        Ok(message(uid).into_bytes())
    }
}

#[test]
fn the_app_prefetches_the_next_message_when_the_selection_lands_on_a_row() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    {
        let mut sink = StoreSink::new(&store, "acct", true);
        sink.put_folders(&[Folder {
            name: "INBOX".into(),
            delimiter: None,
            role: Some(FolderRole::Inbox),
            selectable: true,
        }])
        .unwrap();
        let messages: Vec<_> = (1..=5u32)
            .map(|uid| MessageSummary {
                uid,
                subject: Some(format!("Fetch {uid}")),
                from: vec![Address {
                    name: None,
                    address: format!("s{uid}@example.test"),
                }],
                date: Some(1_700_000_000 + uid as i64),
                ..Default::default()
            })
            .collect();
        sink.put_summaries("INBOX", &messages).unwrap();
        sink.put_token(
            "INBOX",
            &SyncToken {
                uid_validity: 7,
                uid_next: 6,
                highest_mod_seq: None,
            },
        )
        .unwrap();
    }
    let fetched = Arc::new(AtomicUsize::new(0));
    let real = RealStore::open(
        store,
        vec![setup(
            "acct",
            Box::new(Counting {
                fetched: fetched.clone(),
            }),
        )],
    );
    let app = mailbench::app::App::with_store(Box::new(real));
    let mut h = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .with_pixels_per_point(1.0)
        .build_ui_state(
            |ui, (ready, app): &mut (bool, mailbench::app::App)| {
                if !*ready {
                    mailbench::kit::setup(ui.ctx());
                    *ready = true;
                    ui.ctx().request_repaint();
                    return;
                }
                app.show(ui);
            },
            (false, app),
        );
    let started = Instant::now();
    while fetched.load(Ordering::SeqCst) < 2 {
        h.run_ok();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "only {} fetches started",
            fetched.load(Ordering::SeqCst)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn prefetch_requests_bodies_of_the_given_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    {
        let mut sink = StoreSink::new(&store, "acct", true);
        sink.put_folders(&[Folder {
            name: "INBOX".into(),
            delimiter: None,
            role: Some(FolderRole::Inbox),
            selectable: true,
        }])
        .unwrap();
        let messages: Vec<_> = (1..=5u32)
            .map(|uid| MessageSummary {
                uid,
                subject: Some(format!("Fetch {uid}")),
                from: vec![Address {
                    name: None,
                    address: format!("s{uid}@example.test"),
                }],
                date: Some(1_700_000_000 + uid as i64),
                ..Default::default()
            })
            .collect();
        sink.put_summaries("INBOX", &messages).unwrap();
        sink.put_token(
            "INBOX",
            &SyncToken {
                uid_validity: 7,
                uid_next: 6,
                highest_mod_seq: None,
            },
        )
        .unwrap();
    }
    let fetched = Arc::new(AtomicUsize::new(0));
    let real = RealStore::open(
        store,
        vec![setup(
            "acct",
            Box::new(Counting {
                fetched: fetched.clone(),
            }),
        )],
    );
    let query = Query::new(ms::Folder::Inbox);
    wait_for("list", || real.counts(&query).all == 5);
    let ids: Vec<_> = (1..=2)
        .map(|row| real.list(&query, row, 1).items[0].id)
        .collect();
    real.prefetch(&ids);
    wait_for("prefetch", || fetched.load(Ordering::SeqCst) == 2);
}
