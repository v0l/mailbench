mod common;

use egui::{Event, PointerButton, TouchPhase, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mailbench::app::App;
use mailbench::fake::FakeStore;
use mailbench::mailstore::*;

type H = Harness<'static, (bool, App)>;

const URL: &str = "https://example.com/track/parcel?id=8841&token=abcdef0123456789";
const SIZES: [(f32, f32); 2] = [(1280.0, 800.0), (390.0, 844.0)];

#[derive(Clone, Copy, Debug)]
enum Body {
    Html,
    Plain,
    Quoted,
}

const BODIES: [Body; 3] = [Body::Html, Body::Plain, Body::Quoted];

fn store(body: Body, visible: &str) -> FakeStore {
    let mut store = FakeStore::concept();
    let id = store.list(&Query::new(Folder::Inbox), 0, 1).items[0].id;
    match body {
        Body::Html => store.set_html(
            id,
            &format!(
                "<body style=\"margin:0\"><p style=\"margin:0\"><a href=\"{URL}\">{visible}</a></p></body>"
            ),
        ),
        Body::Plain => store.set_paragraphs(0, vec![format!("{URL} is the tracking page")]),
        Body::Quoted => {
            store.set_paragraphs(0, vec!["See below".into()]);
            store.set_quoted(0, vec![format!("{URL} was sent earlier")]);
        }
    }
    store
}

fn settle(h: &mut H) {
    h.run_steps(4);
}

fn open(store: FakeStore, body: Body, size: (f32, f32)) -> H {
    let mut app = App::with_store(Box::new(store));
    app.selected = 0;
    let mut h = Harness::builder()
        .renderer(common::quiet_renderer())
        .with_size(vec2(size.0, size.1))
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
    settle(&mut h);
    if size.0 < 700.0 {
        h.get_by_label_contains("Tomás Rivera Rev C stencil quote")
            .click();
        settle(&mut h);
    }
    match body {
        Body::Html => common::run_until(
            &mut h,
            "the HTML page to render",
            std::time::Duration::from_secs(60),
            |(_, app)| app.html_state.page_current,
        ),
        Body::Quoted => {
            h.get_by_label("1 quoted lines hidden").click();
            settle(&mut h);
            h.get_by_label_contains("was sent earlier").scroll_to_me();
        }
        Body::Plain => {}
    }
    settle(&mut h);
    h
}

fn link_at(h: &H, body: Body) -> egui::Pos2 {
    let rect = match body {
        Body::Html => h.get_by_label("message body").rect(),
        Body::Plain => h.get_by_label_contains("message body: ").rect(),
        Body::Quoted => h.get_by_label_contains("was sent earlier").rect(),
    };
    rect.left_top() + vec2(12.0, 8.0)
}

fn button(h: &mut H, pos: egui::Pos2, button: PointerButton, pressed: bool) {
    h.event(Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Default::default(),
    });
}

fn right_click(h: &mut H, pos: egui::Pos2) {
    h.hover_at(pos);
    h.step();
    button(h, pos, PointerButton::Secondary, true);
    button(h, pos, PointerButton::Secondary, false);
    settle(h);
}

fn touch(h: &mut H, pos: egui::Pos2, phase: TouchPhase) {
    h.event(Event::Touch {
        device_id: egui::TouchDeviceId(1),
        id: egui::TouchId(1),
        phase,
        pos,
        force: None,
    });
}

fn long_press(h: &mut H, pos: egui::Pos2) {
    touch(h, pos, TouchPhase::Start);
    h.event(Event::PointerMoved(pos));
    button(h, pos, PointerButton::Primary, true);
    h.run_steps(8);
    touch(h, pos, TouchPhase::End);
    button(h, pos, PointerButton::Primary, false);
    h.event(Event::PointerGone);
    settle(h);
}

fn choose_copy(h: &mut H) -> Option<String> {
    h.get_by_label("COPY LINK").click();
    h.step();
    h.output()
        .platform_output
        .commands
        .iter()
        .find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        })
}

#[test]
fn right_click_copies_the_whole_url_from_every_body_kind() {
    for body in BODIES {
        for size in SIZES {
            let mut h = open(store(body, "Track your parcel"), body, size);
            let at = link_at(&h, body);
            right_click(&mut h, at);
            if let Ok(dir) = std::env::var("MAILBENCH_STILLS") {
                let name = format!("{dir}/{body:?}-{}.png", size.0);
                h.render().unwrap().save(name).unwrap();
            }
            assert!(h.query_by_label("OPEN LINK").is_some(), "{body:?} {size:?}");
            assert!(h.query_by_label(URL).is_some(), "{body:?} {size:?}");
            assert_eq!(
                choose_copy(&mut h).as_deref(),
                Some(URL),
                "{body:?} {size:?}"
            );
        }
    }
}

#[test]
fn long_press_copies_the_url_from_every_body_kind() {
    for body in BODIES {
        let mut h = open(store(body, "Track your parcel"), body, SIZES[1]);
        let at = link_at(&h, body);
        long_press(&mut h, at);
        assert!(h.query_by_label("COPY LINK").is_some(), "{body:?}");
        assert_eq!(choose_copy(&mut h).as_deref(), Some(URL), "{body:?}");
    }
}

#[test]
fn right_click_away_from_a_link_offers_nothing() {
    for body in BODIES {
        let mut h = open(store(body, "Go"), body, SIZES[0]);
        let at = link_at(&h, body) + vec2(520.0, 0.0);
        right_click(&mut h, at);
        assert!(h.query_by_label("COPY LINK").is_none(), "{body:?}");
    }
}

#[test]
fn a_disguised_link_shows_its_real_target_and_open_still_warns() {
    let mut h = open(store(Body::Html, "bank.com"), Body::Html, SIZES[0]);
    let at = link_at(&h, Body::Html);
    right_click(&mut h, at);
    assert!(h.query_by_label(URL).is_some());
    h.get_by_label("OPEN LINK").click();
    settle(&mut h);
    assert!(h.query_by_label("open anyway").is_some());
}
