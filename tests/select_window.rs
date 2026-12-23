use egui_kittest::Harness;
use mailbench::app::App;
use mailbench::backend::*;
use mailbench::mailstore::{Folder as MailFolder, MailStore, Query};
use mailbench::real::{AccountSetup, RealStore};
use mailbench::store::{KdfParams, Store};
use std::sync::mpsc::channel;
use std::time::Duration;

mod common;

const UNREAD: u32 = 6;

struct Offline;

#[async_trait::async_trait]
impl Backend for Offline {
    fn kind(&self) -> &'static str {
        "offline"
    }

    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        Err(BackendError::Connection("offline".into()))
    }
}

fn mailbox(dir: &std::path::Path) -> Store {
    let store = Store::create(&dir.join("mail.db"), None, Some(("pw", KdfParams::fast()))).unwrap();
    let mut sink = StoreSink::new(&store, "acct", true);
    sink.put_folders(&[Folder {
        name: "INBOX".into(),
        delimiter: None,
        role: Some(FolderRole::Inbox),
        selectable: true,
    }])
    .unwrap();
    for uid in 1..=UNREAD {
        sink.put_summaries(
            "INBOX",
            &[MessageSummary {
                uid,
                subject: Some(format!("Unread number {uid}")),
                from: vec![Address {
                    name: Some(format!("Sender {uid}")),
                    address: format!("s{uid}@example.test"),
                }],
                date: Some(1_700_000_000 + uid as i64),
                ..Default::default()
            }],
        )
        .unwrap();
        let raw = format!("Subject: Unread number {uid}\r\n\r\nBody of message {uid}.\r\n");
        sink.put_body("INBOX", uid, raw.as_bytes()).unwrap();
    }
    store
}

fn walk(size: egui::Vec2, shot: &str) {
    let dir = tempfile::tempdir().unwrap();
    let store = mailbox(dir.path());
    let watch = store.try_clone().unwrap();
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
    let query = Query::new(MailFolder::Inbox);
    while real.counts(&query).all < UNREAD as usize || !real.settled() {
        std::thread::yield_now();
    }
    let (release, released) = channel();
    let holder = real.occupy_store(released, Duration::from_secs(60));
    let mut app = App::with_store(Box::new(real));
    app.selected = 0;
    let mut h = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(1.0)
        .renderer(common::quiet_renderer())
        .build_ui_state(
            |ui, (ready, app): &mut (bool, App)| {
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
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    for _ in 1..UNREAD {
        h.key_press(egui::Key::J);
        h.run_steps(3);
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
    }
    assert_eq!(h.state().1.selected, UNREAD as usize - 1);
    let out = std::env::var_os("SCREENS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    h.render().expect("render").save(out.join(shot)).unwrap();
    let _ = release.send(());
    assert!(
        holder.join().unwrap(),
        "walking unread mail waited for the store lock"
    );
    drop(h);
    let stored = StoreSink::new(&watch, "acct", true)
        .messages("INBOX")
        .unwrap();
    let seen = stored.iter().filter(|m| m.flags.seen).count();
    let queued = watch.list("outbox").unwrap().len();
    assert_eq!(seen.max(queued), UNREAD as usize, "a read mark was lost");
}

#[test]
fn walking_unread_mail_in_the_window_never_waits_for_the_store_at_desktop_width() {
    walk(egui::vec2(1280.0, 800.0), "select-desktop.png");
}

#[test]
fn walking_unread_mail_in_the_window_never_waits_for_the_store_at_phone_width() {
    walk(egui::vec2(390.0, 844.0), "select-phone.png");
}
