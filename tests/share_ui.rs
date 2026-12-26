mod common;

use common::failing::{MemKeychain, NoNet, rejecting_imap, work};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use mailbench::accounts;
use mailbench::settings_page::Section;
use mailbench::shell::{Env, Shell};
use mailbench::store::{KdfParams, Keychain, Store, THIS_MACHINE, Unlock};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PASSWORD: &str = "canary-store-password";

type Ui = Harness<'static, (bool, Shell)>;

fn shell(dir: &Path, kc: Rc<dyn Keychain>) -> Shell {
    let env = Env {
        net: Arc::new(NoNet),
        opener: Arc::new(|_| {}),
    };
    let mut shell = Shell::new(dir.to_path_buf(), kc, env, Some(KdfParams::fast()));
    shell.listen_for_copies_on("127.0.0.1:0".parse().unwrap());
    shell
}

fn harness(size: egui::Vec2, shell: Shell) -> Ui {
    let mut h = Harness::builder()
        .renderer(common::quiet_renderer())
        .with_size(size)
        .with_pixels_per_point(1.0)
        .build_ui_state(
            |ui, (ready, shell): &mut (bool, Shell)| {
                if !*ready {
                    mailbench::kit::setup(ui.ctx());
                    *ready = true;
                    ui.ctx().request_repaint();
                    return;
                }
                shell.show(ui);
            },
            (false, shell),
        );
    h.run_steps(4);
    h
}

fn wait(h: &mut Ui, what: &str, mut done: impl FnMut(&mut Ui) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        h.run_steps(2);
        if done(h) {
            return;
        }
        assert!(Instant::now() < deadline, "never saw {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn shown(h: &Ui, label: &str) -> bool {
    h.query_by_label_contains(label).is_some()
}

fn click(h: &mut Ui, label: &str) {
    h.get_by_label(label).scroll_to_me();
    h.run_steps(4);
    let rect = h.get_by_label(label).rect();
    let width = h.ctx.content_rect().width();
    assert!(
        rect.left() >= 0.0 && rect.right() <= width,
        "{label} does not fit: {rect:?}"
    );
    h.get_by_label(label).click();
    h.run_steps(4);
}

fn fits(h: &mut Ui, shot: &str) {
    h.run_steps(20);
    let width = h.ctx.content_rect().width();
    for node in h.root().children_recursive() {
        if node.accesskit_node().bounding_box().is_none() {
            continue;
        }
        let rect = node.rect();
        assert!(
            rect.right() <= width + 0.5 && rect.left() >= -0.5,
            "{shot}: {:?} runs off the side: {rect:?}",
            node.accesskit_node().label()
        );
    }
    h.render()
        .expect("render")
        .save(common::screens_dir().join(format!("{shot}.png")))
        .unwrap();
}

fn type_into(h: &mut Ui, nth: usize, text: &str) {
    let fields: Vec<_> = h
        .query_all_by(|n| {
            matches!(
                n.role(),
                egui::accesskit::Role::TextInput | egui::accesskit::Role::PasswordInput
            )
        })
        .collect();
    fields[nth].focus();
    h.run_steps(2);
    let fields: Vec<_> = h
        .query_all_by(|n| {
            matches!(
                n.role(),
                egui::accesskit::Role::TextInput | egui::accesskit::Role::PasswordInput
            )
        })
        .collect();
    fields[nth].type_text(text);
    h.run_steps(4);
}

fn send_from_settings_to_a_first_run(size: egui::Vec2, prefix: &str) {
    let (port, _) = rejecting_imap();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc: Rc<dyn Keychain> = Rc::new(MemKeychain::default());

    let mut receiver = harness(size, shell(b.path(), kc.clone()));
    click(&mut receiver, "copy from another machine");
    fits(&mut receiver, &format!("{prefix}copy-first-run"));
    assert!(
        mailbench::log::path_in(b.path()).exists(),
        "a first run receive has nowhere to log"
    );
    click(&mut receiver, "receive on this machine");
    wait(&mut receiver, "the address", |h| {
        h.state_mut()
            .1
            .transfer_panel()
            .is_some_and(|p| p.listening().is_some())
    });
    let address = receiver
        .state_mut()
        .1
        .transfer_panel()
        .unwrap()
        .listening()
        .unwrap();
    fits(&mut receiver, &format!("{prefix}copy-waiting"));

    {
        let store = Store::create(&a.path().join("mail.db"), Some(&*kc), None).unwrap();
        accounts::save(&store, &work(port)).unwrap();
    }
    let mut sender = harness(size, shell(a.path(), kc.clone()));
    sender.state_mut().1.open_settings();
    sender
        .state_mut()
        .1
        .settings_form()
        .unwrap()
        .page
        .open_section(Section::Transfer);
    sender.run_steps(6);
    fits(&mut sender, &format!("{prefix}send-no-password"));
    assert!(shown(&sender, "This store has no password"));
    click(&mut sender, "set a password");
    type_into(&mut sender, 0, PASSWORD);
    type_into(&mut sender, 1, PASSWORD);
    click(&mut sender, "add password");
    sender
        .state_mut()
        .1
        .settings_form()
        .unwrap()
        .page
        .open_section(Section::Transfer);
    sender.run_steps(6);
    sender.state_mut().1.transfer_panel().unwrap().address = address.to_string();
    sender.run_steps(4);
    fits(&mut sender, &format!("{prefix}send"));
    click(&mut sender, "send");

    wait(&mut sender, "the pairing code", |h| {
        shown(h, "shows the code")
    });
    wait(&mut receiver, "the pairing code", |h| {
        shown(h, "shows the code")
    });
    fits(&mut receiver, &format!("{prefix}copy-code"));
    click(&mut sender, "yes");
    click(&mut receiver, "yes");
    wait(&mut receiver, "the offer", |h| {
        shown(h, "Take the accounts, settings and mail")
    });
    click(&mut receiver, "yes");
    wait(&mut sender, "the send to finish", |h| shown(h, "Sent."));
    fits(&mut sender, &format!("{prefix}sent"));
    wait(&mut receiver, "the copy", |h| {
        shown(h, "A copy has arrived")
    });

    type_into(&mut receiver, 0, "not the password");
    click(&mut receiver, "open the copy");
    wait(&mut receiver, "the refusal", |h| {
        shown(h, "wrong password or key")
    });
    receiver
        .state_mut()
        .1
        .transfer_panel()
        .unwrap()
        .password
        .clear();
    type_into(&mut receiver, 0, PASSWORD);
    fits(&mut receiver, &format!("{prefix}copy-arrived"));
    click(&mut receiver, "open the copy");
    wait(&mut receiver, "the move", |h| {
        shown(h, "are on this machine now")
    });
    fits(&mut receiver, &format!("{prefix}copy-done"));
    click(&mut receiver, "continue");

    assert_eq!(receiver.state().1.screen_name(), "mail");
    let store = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&*kc)]).unwrap();
    assert_eq!(accounts::mail_accounts(&store)[0].name, work(port).name);
    let theirs = Store::open(&a.path().join("mail.db"), &[Unlock::Keychain(&*kc)]).unwrap();
    for (store, dir) in [(&theirs, a.path()), (&store, b.path())] {
        let kept = store.list(THIS_MACHINE).unwrap();
        for name in ["identity.pem", "peers.json"] {
            assert!(kept.iter().any(|k| k == name), "{name} not in {kept:?}");
            assert!(!dir.join("share").join(name).exists(), "{name} is on disk");
        }
    }
}

fn replace_mail_that_is_open(size: egui::Vec2, prefix: &str) {
    let (port, _) = rejecting_imap();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kc: Rc<dyn Keychain> = Rc::new(MemKeychain::default());
    for (dir, name) in [(a.path(), "theirs"), (b.path(), "mine")] {
        let store = Store::create(
            &dir.join("mail.db"),
            Some(&*kc),
            Some((PASSWORD, KdfParams::fast())),
        )
        .unwrap();
        let mut account = work(port);
        account.name = name.into();
        accounts::save(&store, &account).unwrap();
    }
    let theirs = Store::open(&a.path().join("mail.db"), &[Unlock::Keychain(&*kc)]).unwrap();
    let outgoing = mailbench::share::prepare(&theirs, a.path(), true).unwrap();
    let waiting = mailbench::share::incoming_path(b.path());
    std::fs::create_dir_all(waiting.parent().unwrap()).unwrap();
    std::fs::copy(outgoing.path, waiting).unwrap();

    let mut h = harness(size, shell(b.path(), kc.clone()));
    h.state_mut().1.open_settings();
    h.state_mut()
        .1
        .settings_form()
        .unwrap()
        .page
        .open_section(Section::Transfer);
    h.run_steps(6);
    assert!(shown(&h, "This replaces the accounts, settings and mail"));
    type_into(&mut h, 0, PASSWORD);
    fits(&mut h, &format!("{prefix}replace"));
    click(&mut h, "replace my mail with the copy");
    wait(&mut h, "the move", |h| shown(h, "are on this machine now"));
    assert!(shown(&h, "The old store is kept at"));
    fits(&mut h, &format!("{prefix}replaced"));
    click(&mut h, "continue");

    assert_eq!(h.state().1.screen_name(), "mail");
    let store = Store::open(&b.path().join("mail.db"), &[Unlock::Keychain(&*kc)]).unwrap();
    assert_eq!(accounts::mail_accounts(&store)[0].name, "theirs");
}

#[test]
fn a_copy_is_sent_from_settings_and_opened_on_a_first_run_on_desktop() {
    send_from_settings_to_a_first_run(egui::vec2(1280.0, 800.0), "share-");
}

#[test]
fn a_copy_is_sent_from_settings_and_opened_on_a_first_run_on_a_phone() {
    send_from_settings_to_a_first_run(egui::vec2(390.0, 844.0), "share-phone-");
}

#[test]
fn a_copy_replaces_mail_that_is_open_only_after_saying_so_on_desktop() {
    replace_mail_that_is_open(egui::vec2(1280.0, 800.0), "share-");
}

#[test]
fn a_copy_replaces_mail_that_is_open_only_after_saying_so_on_a_phone() {
    replace_mail_that_is_open(egui::vec2(390.0, 844.0), "share-phone-");
}
