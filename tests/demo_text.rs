use egui_kittest::Harness;
use mailbench::app::App;
use mailbench::backend::*;
use mailbench::fake::FakeStore;
use mailbench::mailstore::{Folder, MailStore, Query, SyncState};
use mailbench::real::{AccountSetup, RealStore};
use mailbench::store::{KdfParams, Store};
use std::time::{Duration, Instant};

mod common;

type State = (bool, App);

const SIZES: [(f32, f32); 3] = [(1280.0, 800.0), (390.0, 844.0), (412.0, 900.0)];

fn setup(address: &str, port: u16, smtp_port: u16, user: &str) -> AccountSetup {
    let auth = || Auth::Password {
        user: user.to_string(),
        password: "secret".into(),
    };
    AccountSetup {
        id: "acct".into(),
        name: "work".into(),
        address: address.into(),
        sender: String::new(),
        backend: Box::new(Account {
            mail: Box::new(ImapBackend::new(ImapConfig::new(
                "127.0.0.1",
                port,
                Security::Plain,
                auth(),
            ))),
            outbound: Box::new(SmtpBackend::new(SmtpConfig::new(
                "127.0.0.1",
                smtp_port,
                Security::Plain,
                auth(),
            ))),
        }),
    }
}

fn harness(setup: AccountSetup, size: (f32, f32)) -> (tempfile::TempDir, Harness<'static, State>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap();
    let app = App::with_store(Box::new(RealStore::open(store, vec![setup])));
    let h = Harness::builder()
        .renderer(common::quiet_renderer())
        .with_size(egui::vec2(size.0, size.1))
        .with_pixels_per_point(1.0)
        .build_ui_state(
            |ui, (ready, app): &mut State| {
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
    (dir, h)
}

fn until(h: &mut Harness<'static, State>, what: &str, cond: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.run_ok();
        if cond(&h.state().1) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
    h.run_ok();
}

fn collect(shape: &egui::Shape, out: &mut Vec<String>) {
    match shape {
        egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

fn painted(h: &Harness<'static, State>) -> String {
    let mut out = Vec::new();
    for clipped in &h.output().shapes {
        collect(&clipped.shape, &mut out);
    }
    out.join("\n")
}

fn demo_strings() -> Vec<String> {
    let mut out: Vec<String> = [
        "kestrel",
        "home and lists",
        "09:41",
        "in 28 s",
        "AUTHENTICATIONFAILED",
        mailbench::data::BLOCKED_HOST,
    ]
    .map(String::from)
    .to_vec();
    let fake = FakeStore::failed();
    for a in fake.accounts() {
        out.push(a.address);
        out.extend(a.detail);
    }
    for folder in [Folder::Inbox, Folder::Drafts] {
        for m in fake.list(&Query::new(folder), 0, usize::MAX).items {
            out.push(m.from);
            out.push(m.subject);
        }
    }
    out.extend(mailbench::data::ATTACHMENTS.map(|(n, _)| n.to_string()));
    out.retain(|s| s.len() > 3);
    out
}

fn save(h: &mut Harness<'static, State>, name: &str, width: f32) {
    h.render()
        .unwrap()
        .save(common::screens_dir().join(format!("demo-text-{name}-{width}.png")))
        .unwrap();
}

fn assert_no_demo_text(screen: &str, when: &str) {
    for s in demo_strings() {
        assert!(!screen.contains(&s), "{when} shows demo {s:?}:\n{screen}");
    }
}

fn composer(h: &mut Harness<'static, State>) -> String {
    h.key_press(egui::Key::C);
    h.run_ok();
    h.run_ok();
    painted(h)
}

fn sync_of(app: &App) -> SyncState {
    app.store.accounts()[0].sync
}

#[test]
fn a_real_account_that_cannot_sync_shows_its_own_failure() {
    for size in SIZES {
        let (_dir, mut h) = harness(setup("me@example.net", 1, 1, "me"), size);
        until(&mut h, "failed sync", |a| sync_of(a) == SyncState::Failed);
        let screen = painted(&h);
        save(&mut h, "failed", size.0);
        assert_no_demo_text(&screen, &format!("failed sync at {size:?}"));
        let detail = h.state().1.store.accounts()[0].detail.clone().unwrap();
        assert!(screen.contains("me@example.net"), "{screen}");
        assert!(screen.contains(&detail), "{detail}\n{screen}");
        assert!(!screen.contains("refused the password"), "{screen}");
        assert!(!screen.contains("is read and filed"), "{screen}");
        if size.0 > 700.0 {
            let composer = composer(&mut h);
            assert_no_demo_text(&composer, "composer after a failed sync");
            assert!(composer.lines().any(|l| l == "sync failed"), "{composer}");
        }
    }
}

#[test]
fn a_real_account_with_an_empty_inbox_names_itself_and_its_sync_time() {
    if !common::greenmail() {
        return;
    }
    let name = format!("demo{}", std::process::id());
    common::create_greenmail_user(&name);
    for size in SIZES {
        let address = format!("{name}@localhost");
        let before = chrono::Local::now();
        let (_dir, mut h) = harness(setup(&address, 3143, 3025, &name), size);
        until(&mut h, "idle", |a| sync_of(a) == SyncState::Idle);
        let screen = painted(&h);
        let after = chrono::Local::now();
        save(&mut h, "empty", size.0);
        assert_no_demo_text(&screen, &format!("empty inbox at {size:?}"));
        assert!(
            screen.contains("Everything in work is read and filed"),
            "{screen}"
        );
        if size.0 > 700.0 {
            let composer = composer(&mut h);
            save(&mut h, "composer", size.0);
            assert_no_demo_text(&composer, "composer");
            let times = [before, after].map(|t| t.format("synced %H:%M").to_string());
            assert!(times.iter().any(|t| composer.contains(t)), "{composer}");
        }
    }
}
