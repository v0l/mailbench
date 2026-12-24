mod common;

use common::failing::{MemKeychain, NoNet, rejecting_imap, work};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mailbench::accounts;
use mailbench::mailstore::SyncState;
use mailbench::settings_page::{Section, Tab};
use mailbench::shell::{Env, Shell};
use mailbench::store::{KdfParams, Keychain, Store};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn out_dir() -> std::path::PathBuf {
    let d = common::screens_dir();
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_at(size: egui::Vec2, prefix: &str) {
    let (port, _) = rejecting_imap();
    let dir = tempfile::tempdir().unwrap();
    let kc: Rc<dyn Keychain> = Rc::new(MemKeychain::default());
    {
        let store = Store::create(&dir.path().join("mail.db"), Some(&*kc), None).unwrap();
        accounts::save(&store, &work(port)).unwrap();
    }
    let env = Env {
        net: Arc::new(NoNet),
        opener: Arc::new(|_| {}),
    };
    let shell = Shell::new(dir.path().to_path_buf(), kc, env, Some(KdfParams::fast()));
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
    h.run_steps(3);
    h.state_mut().1.open_settings();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.run_steps(3);
        let failed = h.state().1.app().is_some_and(|a| {
            a.store.accounts().iter().any(|x| {
                x.sync == SyncState::Failed
                    && x.detail
                        .as_deref()
                        .is_some_and(|d| d.starts_with("authentication failed"))
            })
        });
        if failed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the account never failed to sign in"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    h.state_mut()
        .1
        .settings_form()
        .unwrap()
        .page
        .open_section(Section::General);
    h.run_steps(6);
    h.get_by_label("start at login").scroll_to_me();
    h.run_steps(30);
    for label in ["start at login", "close to tray"] {
        let r = h.get_by_label(label).rect();
        assert!(
            r.left() >= 0.0 && r.right() <= size.x && r.bottom() <= size.y,
            "{label}: {r:?}"
        );
    }
    h.render()
        .expect("render")
        .save(out_dir().join(format!("{prefix}startup.png")))
        .unwrap();
    {
        let f = h.state_mut().1.settings_form().unwrap();
        f.page.open_section(Section::Accounts);
        f.page.select_account(0);
        f.page.tab = Tab::Overview;
    }
    h.run_steps(6);
    h.get_by_label("sign in again");
    h.get_by_label_contains("needs you to sign in again");
    h.render()
        .expect("render")
        .save(out_dir().join(format!("{prefix}fault.png")))
        .unwrap();

    {
        let f = h.state_mut().1.settings_form().unwrap();
        f.drafts[0].signature = "Best, me".into();
        f.drafts[0].name = String::new();
    }
    h.run_steps(6);
    h.get_by_label_contains("Enter a name");
    h.get_by_label("discard");
    let apply = h.get_by_label("apply").rect();
    let bar = h.get_by_label("discard").rect();
    assert!(
        apply.right() <= size.x && bar.left() >= 0.0 && apply.bottom() <= size.y,
        "{apply:?} {bar:?}"
    );
    h.render()
        .expect("render")
        .save(out_dir().join(format!("{prefix}validation.png")))
        .unwrap();

    h.state_mut().1.settings_form().unwrap().drafts[0].name = "work".into();
    h.run_steps(6);
    h.render()
        .expect("render")
        .save(out_dir().join(format!("{prefix}unsaved.png")))
        .unwrap();
}

#[test]
fn unsaved_bar_validation_and_the_sign_in_card_fit_on_desktop() {
    run_at(egui::vec2(1280.0, 800.0), "settings-");
}

#[test]
fn unsaved_bar_validation_and_the_sign_in_card_fit_on_a_phone() {
    run_at(egui::vec2(390.0, 844.0), "settings-phone-");
}
