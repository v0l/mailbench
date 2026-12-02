use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mailbench::app::App;
use mailbench::fake::FakeStore;
use mailbench::mailstore::Folder;
use std::path::PathBuf;

const REASON: &str = "550 5.1.1 no such user typo@example.test";

fn quiet_renderer() -> egui_kittest::LazyRenderer {
    static CREATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    egui_kittest::LazyRenderer::new(|| {
        let _guard = CREATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut setup = egui_kittest::wgpu::default_wgpu_setup();
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut setup {
            create.instance_descriptor.flags = eframe::egui_wgpu::wgpu::InstanceFlags::empty();
        }
        egui_kittest::wgpu::WgpuTestRenderer::from_setup(setup)
    })
}

fn harness(size: egui::Vec2) -> Harness<'static, (bool, App)> {
    let store = FakeStore::concept().with_failed_send(0, REASON);
    let mut app = App::with_store(Box::new(store));
    app.folder = Folder::Sent;
    app.selected = 0;
    let mut h = Harness::builder()
        .renderer(quiet_renderer())
        .with_size(size)
        .with_pixels_per_point(1.0)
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
    h.run();
    h.run();
    h
}

fn save(h: &mut Harness<'static, (bool, App)>, name: &str) {
    let dir = std::env::var_os("SCREENS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/screens"));
    std::fs::create_dir_all(&dir).unwrap();
    h.render().expect("render").save(dir.join(name)).unwrap();
}

#[test]
fn failed_send_card_is_readable_at_desktop_width() {
    let mut h = harness(egui::vec2(1280.0, 800.0));
    h.get_by_label_contains("no such user");
    for key in ["edit", "retry", "discard"] {
        let r = h.get_by_label(key).rect();
        assert!(
            r.right() <= 1280.0 && r.bottom() <= 800.0 && r.left() >= 0.0,
            "{key} {r:?}"
        );
    }
    save(&mut h, "send-failed-desktop.png");
}

#[test]
fn failed_send_keys_are_tappable_and_inside_the_screen_at_phone_width() {
    let mut h = harness(egui::vec2(390.0, 844.0));
    h.key_press(egui::Key::Enter);
    h.run();
    h.run();
    h.get_by_label_contains("no such user");
    for key in ["edit", "retry", "discard"] {
        let r = h.get_by_label(key).rect();
        assert!(r.height() >= 44.0, "{key} is {}px tall", r.height());
        assert!(
            r.left() >= 0.0 && r.right() <= 390.0 && r.bottom() <= 844.0,
            "{key} {r:?}"
        );
    }
    save(&mut h, "send-failed-phone.png");
}

#[test]
fn discarding_a_failed_send_removes_it() {
    let mut h = harness(egui::vec2(1280.0, 800.0));
    h.get_by_label("discard").click();
    h.run();
    h.run();
    assert!(h.query_by_label_contains("no such user").is_none());
}

#[test]
fn editing_a_failed_send_opens_the_composer() {
    let mut h = harness(egui::vec2(1280.0, 800.0));
    h.get_by_label("edit").click();
    h.run();
    h.run();
    assert!(h.state().1.draft.is_some());
}
