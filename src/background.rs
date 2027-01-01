use crate::mailto::Mailto;
use crate::shell::{Env, Shell};
use crate::store::OsKeychain;
use egui_bench::gpu;
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Name, Stream};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock, PoisonError};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const WINDOW_CAN_HIDE: bool = cfg!(any(windows, target_os = "macos"));
const OPEN: &str = "open";
const QUIT: &str = "quit";
const HELLO: &str = "hello";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Open,
    Compose(Box<Mailto>),
    Quit,
}

static SIGNALS: OnceLock<Sender<Signal>> = OnceLock::new();
static WINDOW: Mutex<Option<egui::Context>> = Mutex::new(None);

fn set_window(ctx: Option<egui::Context>) {
    *WINDOW.lock().unwrap_or_else(PoisonError::into_inner) = ctx;
}

pub fn signal(signal: Signal) {
    let Some(sender) = SIGNALS.get() else { return };
    if let Err(lost) = sender.send(signal) {
        log::warn!("nothing is listening for {:?}", lost.0);
    }
    if let Some(ctx) = WINDOW
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        ctx.request_repaint();
    }
}

fn instance_name(dir: &Path) -> std::io::Result<Name<'static>> {
    let hash = Sha256::digest(dir.as_os_str().as_encoded_bytes());
    let short: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("mailbench-{short}.sock").to_ns_name::<GenericNamespaced>()
}

pub fn hand_over(dir: &Path, show: bool) -> bool {
    tell(dir, if show { OPEN } else { HELLO })
}

fn tell(dir: &Path, word: &str) -> bool {
    let Ok(name) = instance_name(dir) else {
        return false;
    };
    let Ok(mut running) = Stream::connect(name) else {
        return false;
    };
    if let Err(e) = writeln!(running, "{word}") {
        log::warn!("could not reach the running instance: {e}");
    }
    true
}

pub fn serve(dir: &Path) -> std::io::Result<()> {
    let listener = ListenerOptions::new()
        .name(instance_name(dir)?)
        .try_overwrite(true)
        .create_sync()?;
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut word = String::new();
                match stream.and_then(|s| BufReader::new(s).read_line(&mut word)) {
                    Ok(_) if word.trim() == OPEN => {
                        log::info!("a second launch asked for the window");
                        signal(Signal::Open);
                    }
                    Ok(_) if word.trim() == HELLO => {}
                    Ok(_) => match word.trim().parse::<Mailto>() {
                        Ok(link) => {
                            log::info!("a second launch handed over a mailto link");
                            signal(Signal::Compose(Box::new(link)));
                        }
                        Err(e) => log::warn!("a second launch sent something unknown: {e}"),
                    },
                    Err(e) => log::warn!("a second launch could not be read: {e}"),
                }
            }
        })?;
    Ok(())
}

fn tray() -> Result<TrayIcon, String> {
    let picture = image::load_from_memory(include_bytes!("../assets/icon-512.png"))
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let (width, height) = picture.dimensions();
    let icon = Icon::from_rgba(picture.into_raw(), width, height).map_err(|e| e.to_string())?;
    let menu = Menu::new();
    for (id, label) in [(OPEN, "Open mailbench"), (QUIT, "Quit")] {
        menu.append(&MenuItem::with_id(id, label, true, None))
            .map_err(|e| e.to_string())?;
    }
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
        match event.id.0.as_str() {
            OPEN => signal(Signal::Open),
            QUIT => signal(Signal::Quit),
            _ => {}
        }
    })));
    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        ) {
            signal(Signal::Open);
        }
    }));
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("mailbench")
        .with_icon(icon)
        .build()
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
pub fn tray_shown(bus: Option<&str>) -> bool {
    let ask = || -> zbus::Result<bool> {
        let connection = match bus {
            Some(address) => zbus::blocking::connection::Builder::address(address)?.build()?,
            None => zbus::blocking::Connection::session()?,
        };
        zbus::blocking::Proxy::new(
            &connection,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )?
        .get_property("IsStatusNotifierHostRegistered")
    };
    ask().unwrap_or_else(|e| {
        log::info!("no system tray answered: {e}");
        false
    })
}

#[cfg(not(target_os = "linux"))]
pub fn tray_shown(_bus: Option<&str>) -> bool {
    true
}

struct Host {
    shell: RefCell<Shell>,
    signals: Receiver<Signal>,
    tray: RefCell<Option<TrayIcon>>,
    closed_to_tray: Cell<bool>,
    quitting: Cell<bool>,
}

impl Host {
    fn can_stay(&self) -> bool {
        self.shell.borrow().keeps_running() && self.add_icon() && tray_shown(None)
    }

    fn add_icon(&self) -> bool {
        let mut held = self.tray.borrow_mut();
        if held.is_none() {
            match tray() {
                Ok(icon) => *held = Some(icon),
                Err(e) => log::warn!("no tray icon: {e}"),
            }
        }
        held.is_some()
    }
}

fn raise(ctx: &egui::Context) {
    use egui::ViewportCommand;
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
}

struct Window {
    host: Rc<Host>,
    hide: bool,
}

impl eframe::App for Window {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        use egui::ViewportCommand;
        let host = &self.host;
        if std::mem::take(&mut self.hide) {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        while let Ok(signal) = host.signals.try_recv() {
            match signal {
                Signal::Open => {
                    log::info!("showing the window");
                    raise(ctx);
                }
                Signal::Compose(link) => {
                    host.shell.borrow_mut().open_mailto(*link);
                    raise(ctx);
                }
                Signal::Quit => {
                    host.quitting.set(true);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !host.quitting.get() && host.can_stay()
        {
            log::info!("window closed, staying in the tray");
            if WINDOW_CAN_HIDE {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                host.closed_to_tray.set(true);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        eframe::App::ui(&mut *self.host.shell.borrow_mut(), ui, frame);
    }
}

fn open_window(host: &Rc<Host>, visible: bool) -> Result<(), gpu::Error> {
    host.closed_to_tray.set(false);
    let result = gpu::run(
        |attempt| {
            let options = eframe::NativeOptions {
                viewport: egui::ViewportBuilder::default()
                    .with_inner_size([1280.0, 800.0])
                    .with_title("mailbench")
                    .with_app_id("mailbench")
                    .with_visible(visible),
                ..Default::default()
            };
            let inner = host.clone();
            eframe::run_native(
                "mailbench",
                attempt.options(options),
                Box::new(move |cc| {
                    crate::kit::setup(&cc.egui_ctx);
                    set_window(Some(cc.egui_ctx.clone()));
                    if inner.shell.borrow().keeps_running() {
                        inner.add_icon();
                    }
                    let window = Window {
                        host: inner,
                        hide: !visible,
                    };
                    Ok(attempt.guard(cc, window))
                }),
            )
        },
        |_, _, how| {
            set_window(None);
            crate::log::recovered_from_panic();
            host.shell.borrow_mut().keep_draft();
            match how {
                gpu::Restart::Window => host.shell.borrow_mut().reopen(),
                gpu::Restart::Process => {
                    crate::attach::wipe_open_dir(&crate::attach::default_open_dir());
                    crate::log::end_run();
                }
            }
        },
    );
    set_window(None);
    result
}

pub fn run(dir: PathBuf, background: bool, link: Option<Mailto>) -> Result<(), gpu::Error> {
    let restarted = gpu::restarted();
    let background = background && link.is_none() && !restarted;
    let handed = match &link {
        _ if restarted => false,
        Some(link) => tell(&dir, link.link()),
        None => hand_over(&dir, !background),
    };
    if handed {
        log::info!("mailbench is already running");
        return Ok(());
    }
    let (sender, signals) = channel();
    if SIGNALS.set(sender).is_err() {
        log::warn!("the background signals were already set up");
    }
    if let Err(e) = serve(&dir) {
        log::warn!("a second launch will not find this one: {e}");
    }
    let host = Rc::new(Host {
        shell: RefCell::new(Shell::new(dir, Rc::new(OsKeychain), Env::live(), None)),
        signals,
        tray: RefCell::new(None),
        closed_to_tray: Cell::new(false),
        quitting: Cell::new(false),
    });
    if let Some(link) = link {
        host.shell.borrow_mut().open_mailto(link);
    }
    #[cfg(debug_assertions)]
    crate::attach::run_test_hook(&crate::attach::default_open_dir());
    let mut waiting = background && !WINDOW_CAN_HIDE && host.shell.borrow().keeps_running();
    if waiting {
        host.add_icon();
    }
    let mut visible = !(background && WINDOW_CAN_HIDE && host.shell.borrow().keeps_running());
    loop {
        if waiting {
            match host.signals.recv() {
                Ok(Signal::Open) => host.shell.borrow_mut().reopen(),
                Ok(Signal::Compose(link)) => {
                    let mut shell = host.shell.borrow_mut();
                    shell.reopen();
                    shell.open_mailto(*link);
                }
                Ok(Signal::Quit) | Err(_) => return Ok(()),
            }
        }
        if let Err(e) = open_window(&host, visible) {
            if matches!(e, gpu::Error::GaveUp(_)) {
                crate::log::recovered_from_panic();
                host.shell.borrow_mut().keep_draft();
                crate::notify::alert("mailbench cannot draw its window", &e.to_string());
            }
            return Err(e);
        }
        visible = true;
        if !host.closed_to_tray.get() {
            return Ok(());
        }
        waiting = true;
    }
}
