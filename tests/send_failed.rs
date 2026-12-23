use mailbench::backend::*;
use mailbench::mailstore::{self as ms, MailStore, OutAttachment, Outgoing, Query};
use mailbench::real::{AccountSetup, RealStore};
use mailbench::store::{KdfParams, Store, Unlock};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

mod common;

const ACCEPT: u8 = 0;
const REJECT: u8 = 1;
const DOWN: u8 = 2;

struct Scripted {
    sends: Arc<AtomicUsize>,
    mode: Arc<AtomicU8>,
}

#[async_trait::async_trait]
impl Backend for Scripted {
    fn kind(&self) -> &'static str {
        "scripted"
    }

    async fn list_folders(&mut self) -> Result<Vec<Folder>> {
        Err(BackendError::Connection("offline".into()))
    }

    async fn send(&mut self, _message: &OutgoingMessage) -> Result<()> {
        self.sends.fetch_add(1, Ordering::SeqCst);
        match self.mode.load(Ordering::SeqCst) {
            REJECT => Err(BackendError::Protocol("550 no such user".into())),
            DOWN => Err(BackendError::Connection("timed out".into())),
            _ => Ok(()),
        }
    }
}

struct Rig {
    real: RealStore,
    sends: Arc<AtomicUsize>,
    mode: Arc<AtomicU8>,
    _dir: tempfile::TempDir,
}

fn rig(mode: u8) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    Store::create(&path, None, Some(("pw", KdfParams::fast()))).unwrap();
    let store = Store::open(&path, &[Unlock::Password("pw")]).unwrap();
    let sends = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicU8::new(mode));
    let real = RealStore::open(
        store,
        vec![AccountSetup {
            id: "acct".into(),
            name: "t".into(),
            address: "me@example.test".into(),
            sender: String::new(),
            backend: Box::new(Scripted {
                sends: sends.clone(),
                mode: mode.clone(),
            }),
        }],
    );
    real.set_send_hold(Duration::ZERO);
    Rig {
        real,
        sends,
        mode,
        _dir: dir,
    }
}

fn until(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn letter() -> Outgoing {
    Outgoing {
        account: 0,
        to: "typo@example.test".into(),
        cc: "copy@example.test".into(),
        bcc: "hidden@example.test".into(),
        subject: "Quarterly report".into(),
        body: "Numbers attached".into(),
        attachments: vec![OutAttachment {
            name: "q.csv".into(),
            mime: "text/csv".into(),
            data: b"a,b\n1,2\n".to_vec(),
            cid: None,
        }],
        ..Default::default()
    }
}

fn sent_rows(real: &RealStore) -> Vec<ms::Summary> {
    real.list(&Query::new(ms::Folder::Sent), 0, 10).items
}

fn failed_text(real: &RealStore) -> Option<String> {
    sent_rows(real).first().and_then(|s| s.send_error.clone())
}

fn settle(rig: &Rig) {
    let before = rig.real.sync_cycles();
    rig.real.sync_now();
    until("a sync cycle to finish", || rig.real.sync_cycles() > before);
}

#[test]
fn a_rejected_send_is_kept_as_failed_and_never_resent() {
    let mut r = rig(REJECT);
    r.real.append(ms::Folder::Sent, letter()).unwrap();
    until("the failure", || failed_text(&r.real).is_some());
    assert!(failed_text(&r.real).unwrap().contains("550 no such user"));
    assert_eq!(r.real.pending(), 0);
    assert_eq!(r.real.failed_sends(), 1);
    assert_eq!(r.sends.load(Ordering::SeqCst), 1);
    settle(&r);
    assert_eq!(r.sends.load(Ordering::SeqCst), 1);
    assert!(failed_text(&r.real).is_some());
    assert_eq!(sent_rows(&r.real).len(), 1);
}

#[test]
fn a_recipient_that_is_not_an_address_is_refused_and_nothing_is_queued() {
    let mut r = rig(ACCEPT);
    for field in 0..3 {
        for bad in ["ali", "ali@", "Ali <ali>", "a li@example.test"] {
            let mut message = letter();
            let list = [&mut message.to, &mut message.cc, &mut message.bcc];
            list.into_iter()
                .nth(field)
                .unwrap()
                .push_str(&format!(", {bad}"));
            let said = r
                .real
                .append(ms::Folder::Sent, message)
                .unwrap_err()
                .to_string();
            assert!(
                said.contains(bad.trim_start_matches("Ali ").trim_matches(['<', '>'])),
                "{said}"
            );
            assert!(said.contains("not an address"), "{said}");
        }
    }
    assert_eq!(r.real.pending(), 0);
    assert!(sent_rows(&r.real).is_empty());
    settle(&r);
    assert_eq!(r.sends.load(Ordering::SeqCst), 0);
}

#[test]
fn the_composer_keeps_the_draft_and_names_the_bad_recipient() {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    for (name, width, height) in [("desktop", 1280.0, 800.0), ("phone", 390.0, 844.0)] {
        let r = rig(ACCEPT);
        let app = mailbench::app::App::with_store(Box::new(r.real));
        let mut h = Harness::builder()
            .renderer(common::quiet_renderer())
            .with_size(egui::vec2(width, height))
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
        h.run();
        h.run();
        h.key_press(egui::Key::C);
        h.run();
        h.run();
        h.state_mut().1.draft.as_mut().unwrap().to = "ali".into();
        h.run();
        h.get_by_label("send").click();
        h.run();
        h.run();
        if let Ok(img) = h.render() {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/shots");
            std::fs::create_dir_all(&dir).unwrap();
            img.save(dir.join(format!("refused-recipient-{name}.png")))
                .unwrap();
        }
        let app = &h.state().1;
        assert_eq!(app.draft.as_ref().unwrap().to, "ali");
        h.get_by_label_contains("\"ali\" is not an address");
        assert_eq!(r.sends.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn retry_queues_one_send_and_a_success_clears_the_failure() {
    let mut r = rig(REJECT);
    let id = r.real.append(ms::Folder::Sent, letter()).unwrap();
    until("the failure", || failed_text(&r.real).is_some());
    r.mode.store(ACCEPT, Ordering::SeqCst);
    r.real.retry_send(id).unwrap();
    until("the retry", || {
        r.sends.load(Ordering::SeqCst) == 2
            && r.real.pending() == 0
            && failed_text(&r.real).is_none()
    });
    settle(&r);
    assert_eq!(r.sends.load(Ordering::SeqCst), 2);
    assert_eq!(r.real.failed_sends(), 0);
}

#[test]
fn retry_that_is_rejected_again_goes_back_to_failed() {
    let mut r = rig(REJECT);
    let id = r.real.append(ms::Folder::Sent, letter()).unwrap();
    until("the failure", || failed_text(&r.real).is_some());
    r.real.retry_send(id).unwrap();
    until("the second attempt", || {
        r.sends.load(Ordering::SeqCst) == 2 && r.real.pending() == 0
    });
    until("failed again", || failed_text(&r.real).is_some());
}

#[test]
fn edit_returns_the_same_content_and_removes_the_failed_entry() {
    let mut r = rig(REJECT);
    let id = r.real.append(ms::Folder::Sent, letter()).unwrap();
    until("the failure", || failed_text(&r.real).is_some());
    let mut real = r.real;
    let out = real.edit_send(id).unwrap();
    let want = letter();
    assert_eq!(
        (out.to, out.cc, out.bcc, out.subject, out.body),
        (want.to, want.cc, want.bcc, want.subject, want.body)
    );
    assert_eq!(out.attachments.len(), 1);
    assert_eq!(out.attachments[0].name, "q.csv");
    assert_eq!(out.attachments[0].data, want.attachments[0].data);
    until("the entry to go", || sent_rows(&real).is_empty());
    assert_eq!(real.failed_sends(), 0);
}

#[test]
fn discard_removes_the_failed_entry_without_sending() {
    let mut r = rig(REJECT);
    let id = r.real.append(ms::Folder::Sent, letter()).unwrap();
    until("the failure", || failed_text(&r.real).is_some());
    let mut real = r.real;
    real.discard_send(id).unwrap();
    until("the entry to go", || sent_rows(&real).is_empty());
    assert_eq!(r.sends.load(Ordering::SeqCst), 1);
}

#[test]
fn a_connection_error_keeps_the_send_queued_and_is_not_marked_failed() {
    let mut r = rig(DOWN);
    r.real.append(ms::Folder::Sent, letter()).unwrap();
    until("the first attempt", || r.sends.load(Ordering::SeqCst) >= 1);
    let seen = r.real.sync_cycles();
    r.real.sync_now();
    until("the attempt's sync cycle to finish", || {
        r.real.sync_cycles() > seen
    });
    assert_eq!(r.real.pending(), 1);
    assert!(failed_text(&r.real).is_none());
    assert_eq!(r.real.failed_sends(), 0);
    r.mode.store(ACCEPT, Ordering::SeqCst);
    r.real.sync_now();
    until("delivery", || r.real.pending() == 0);
    assert!(failed_text(&r.real).is_none());
}
