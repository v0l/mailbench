mod common;

use common::failing::{MemKeychain, NoNet, rejecting_imap, work};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mailbench::accounts;
use mailbench::app::App;
use mailbench::kit::FaultKey;
use mailbench::settings_page::{Level, Section, Tab};
use mailbench::shell::{Env, Shell};
use mailbench::store::{KdfParams, Keychain, Store};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

type State = (bool, Shell);

struct Failing {
    h: Harness<'static, State>,
    connections: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
}

fn failing(size: egui::Vec2) -> Failing {
    let (port, connections) = rejecting_imap();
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
    let h = Harness::builder()
        .renderer(common::quiet_renderer())
        .with_size(size)
        .with_pixels_per_point(1.0)
        .build_ui_state(
            |ui, (ready, shell): &mut State| {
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
    let mut f = Failing {
        h,
        connections,
        _dir: dir,
    };
    f.wait_for("the failed sign in", |(_, shell)| {
        shell
            .app()
            .is_some_and(|a| a.store.accounts()[0].needs_sign_in())
    });
    f
}

impl Failing {
    fn wait_for(&mut self, what: &str, cond: impl Fn(&State) -> bool) {
        common::run_until(&mut self.h, what, Duration::from_secs(30), cond);
        self.h.run_steps(3);
    }

    fn app(&self) -> &App {
        self.h.state().1.app().unwrap()
    }

    fn click(&mut self, key: FaultKey, size: egui::Vec2) {
        let button = self
            .h
            .get_all_by_label(key.label())
            .max_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
            .unwrap();
        let r = button.rect();
        assert!(
            r.left() >= 0.0 && r.right() <= size.x && r.bottom() <= size.y,
            "{key:?} {r:?}"
        );
        button.click();
        self.h.run_steps(4);
    }

    fn save(&mut self, name: &str) {
        self.h
            .render()
            .unwrap()
            .save(common::screens_dir().join(name))
            .unwrap();
    }
}

fn assert_stops_retrying(f: &mut Failing) {
    assert!(f.app().store.accounts()[0].offline);
    let seen = f.connections.load(Ordering::SeqCst);
    let connections = f.connections.clone();
    common::stays("server connections", Duration::from_secs(7), || {
        connections.load(Ordering::SeqCst) == seen
    });
    f.h.run_steps(3);
    f.h.get_by_label_contains("is not being synced");
}

fn press_and_check(key: FaultKey, size: egui::Vec2, width: &str) {
    let mut f = failing(size);
    f.save(&format!("fault-card-{width}.png"));
    match key {
        FaultKey::SignIn => {
            f.click(key, size);
            assert!(f.h.state().1.settings_open());
            let form = f.h.state_mut().1.settings_form().unwrap();
            assert_eq!(form.page.section, Section::Accounts);
            assert_eq!(form.page.level, Level::Account);
            assert_eq!(form.page.tab, Tab::Servers);
            f.save(&format!("fault-card-sign-in-{width}.png"));
        }
        FaultKey::WorkOffline => {
            f.click(key, size);
            assert_stops_retrying(&mut f);
            f.save(&format!("fault-card-offline-{width}.png"));
        }
        FaultKey::GoOnline => {
            f.click(FaultKey::WorkOffline, size);
            let seen = f.connections.load(Ordering::SeqCst);
            f.click(key, size);
            assert!(!f.app().store.accounts()[0].offline);
            let connections = f.connections.clone();
            f.wait_for("a new connection", |_| {
                connections.load(Ordering::SeqCst) > seen
            });
        }
        FaultKey::Settings => {
            f.click(key, size);
            assert!(f.h.state().1.settings_open());
            let form = f.h.state_mut().1.settings_form().unwrap();
            assert_eq!(form.page.section, Section::Accounts);
            assert_eq!(form.page.level, Level::Account);
            assert_eq!(form.page.tab, Tab::Overview);
        }
    }
}

#[test]
fn every_fault_card_key_does_what_it_says_at_desktop_width() {
    for key in FaultKey::ALL {
        press_and_check(key, egui::vec2(1280.0, 800.0), "desktop");
    }
}

#[test]
fn every_fault_card_key_does_what_it_says_at_phone_width() {
    for key in FaultKey::ALL {
        press_and_check(key, egui::vec2(390.0, 844.0), "phone");
    }
}
