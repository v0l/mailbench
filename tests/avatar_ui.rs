use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mailbench::app::App;
use mailbench::fake::FakeStore;
use mailbench::mailstore::*;
use mailbench::prefs::RemoteImages;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

const PINK: [u8; 3] = [230, 20, 140];
const URL: &str = "https://img.example/mara.png";

fn face() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(64, 64, image::Rgba([PINK[0], PINK[1], PINK[2], 255]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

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

fn harness(
    store: FakeStore,
    size: egui::Vec2,
    avatars: bool,
    policy: RemoteImages,
) -> Harness<'static, (bool, App)> {
    let mut app = App::with_store(Box::new(store));
    app.prefs.reading.avatars = avatars;
    app.prefs.reading.remote_images = policy;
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

fn pink_pixels(h: &mut Harness<'static, (bool, App)>, name: &str) -> usize {
    let img = h.render().expect("render");
    let dir = std::env::var_os("SCREENS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/screens"));
    std::fs::create_dir_all(&dir).unwrap();
    img.save(dir.join(name)).unwrap();
    img.pixels()
        .filter(|p| (0..3).all(|i| (p.0[i] as i32 - PINK[i] as i32).abs() < 6))
        .count()
}

fn store() -> FakeStore {
    FakeStore::concept().with_face(Some(0), URL, face())
}

#[test]
fn account_avatar_is_drawn_in_the_sidebar_at_desktop_width() {
    let mut h = harness(store(), egui::vec2(1280.0, 800.0), true, RemoteImages::Ask);
    h.run();
    assert!(pink_pixels(&mut h, "avatar-desktop.png") > 300);
}

#[test]
fn account_avatar_is_drawn_in_the_folders_list_at_phone_width() {
    let mut h = harness(store(), egui::vec2(390.0, 844.0), true, RemoteImages::Ask);
    h.get_by_label_contains("folders").click();
    h.run();
    assert!(pink_pixels(&mut h, "avatar-phone.png") > 300);
}

#[test]
fn avatars_are_off_by_default_and_draw_nothing() {
    let s = store();
    let fetches = s.fetches.clone();
    let mut h = harness(s, egui::vec2(1280.0, 800.0), false, RemoteImages::Ask);
    h.run();
    assert_eq!(pink_pixels(&mut h, "avatar-off.png"), 0);
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
    assert!(!mailbench::prefs::Prefs::default().reading.avatars);
}

#[test]
fn never_policy_blocks_fetching_for_a_sender() {
    let mut s = FakeStore::concept();
    let mut headers = Headers::default();
    headers.all.push(("X-Nostr-Picture".into(), URL.into()));
    s.set_headers(0, headers);
    let s = s.with_face(None, URL, face());
    let fetches = s.fetches.clone();
    let mut h = harness(s, egui::vec2(1280.0, 800.0), true, RemoteImages::Never);
    h.run();
    h.run();
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
}

#[test]
fn ask_policy_does_not_fetch_a_sender_picture_until_images_are_loaded() {
    let mut s = FakeStore::concept();
    let mut headers = Headers::default();
    headers.all.push(("X-Nostr-Picture".into(), URL.into()));
    s.set_headers(0, headers);
    let s = s.with_face(None, URL, face());
    let fetches = s.fetches.clone();
    let mut h = harness(s, egui::vec2(1280.0, 800.0), true, RemoteImages::Ask);
    h.run();
    h.run();
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
}
