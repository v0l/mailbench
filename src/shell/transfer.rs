use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use egui::Ui;
use egui_bench::prelude::*;
use sharebench::discovery::Found;

use crate::kit::tap_key;
use crate::share::{self, Pairing, Talk};
use crate::store::Store;

pub struct Question {
    pub text: String,
    answer: Sender<bool>,
}

#[derive(Default)]
struct Desk {
    lines: Vec<(bool, String)>,
    question: Option<Question>,
    listening: Option<SocketAddr>,
    found: Option<Vec<Found>>,
    looking: bool,
    sending: bool,
}

#[derive(Clone)]
struct Voice {
    desk: Arc<Mutex<Desk>>,
    ctx: egui::Context,
}

impl Voice {
    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, ok: bool, line: String) {
        self.desk().lines.push((ok, line));
        self.ctx.request_repaint();
    }
}

impl Talk for Voice {
    fn say(&self, line: String) {
        self.tell(true, line);
    }

    fn ask(&self, question: String) -> bool {
        let (answer, heard) = channel();
        self.desk().question = Some(Question {
            text: question,
            answer,
        });
        self.ctx.request_repaint();
        let said = heard.recv().unwrap_or(false);
        log::info!("share: asked a yes or no question, answered {said}");
        said
    }

    fn arrived(&self) {
        self.ctx.request_repaint();
    }
}

struct Listener {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

pub enum TransferEvent {
    None,
    Install {
        incoming: Box<Store>,
        replace: bool,
        pairing: Arc<Pairing>,
    },
    SetPassword,
}

pub struct TransferPanel {
    dir: PathBuf,
    listen: SocketAddr,
    voice: Voice,
    listener: Option<Listener>,
    pairing: Arc<Pairing>,
    pub address: String,
    pub password: String,
    unlocking: Option<Receiver<share::Result<Store>>>,
}

impl TransferPanel {
    pub fn new(dir: PathBuf, listen: SocketAddr, ctx: egui::Context) -> Self {
        TransferPanel {
            dir,
            listen,
            voice: Voice {
                desk: Arc::default(),
                ctx,
            },
            listener: None,
            pairing: Arc::default(),
            address: String::new(),
            password: String::new(),
            unlocking: None,
        }
    }

    pub fn listening(&self) -> Option<SocketAddr> {
        self.voice.desk().listening
    }

    pub fn report(&mut self, ok: bool, line: String) {
        self.voice.tell(ok, line);
    }

    fn start_receiving(&mut self) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (dir, listen, voice) = (self.dir.clone(), self.listen, self.voice.clone());
        let pairing = self.pairing.clone();
        self.listener = Some(Listener { stop: Some(stop) });
        crate::runtime::spawn(async move {
            let talk = Arc::new(voice.clone());
            match share::receive(&dir, &share::machine_name(), listen, pairing, talk).await {
                Ok(receiving) => {
                    voice.desk().listening = Some(receiving.addr);
                    voice.ctx.request_repaint();
                    let _ = stopped.await;
                    drop(receiving);
                    log::info!("share: stopped listening");
                }
                Err(e) => {
                    log::warn!("share: cannot listen: {e}");
                    voice.tell(false, format!("Cannot receive: {e}"));
                }
            }
        });
    }

    fn stop_receiving(&mut self) {
        if let Some(mut listener) = self.listener.take()
            && let Some(stop) = listener.stop.take()
        {
            let _ = stop.send(());
        }
        let mut desk = self.voice.desk();
        desk.listening = None;
        desk.question = None;
    }

    fn look(&mut self) {
        self.voice.desk().looking = true;
        let voice = self.voice.clone();
        std::thread::spawn(move || {
            let found = share::look();
            let mut desk = voice.desk();
            desk.looking = false;
            match found {
                Ok(found) => desk.found = Some(found),
                Err(e) => {
                    log::warn!("share: cannot look for machines: {e}");
                    desk.lines
                        .push((false, format!("Cannot look for machines: {e}")));
                }
            }
            drop(desk);
            voice.ctx.request_repaint();
        });
    }

    fn send_to(&mut self, store: &Store, wanted: String) {
        let Ok(store) = store.try_clone() else {
            return self.report(false, "Cannot read the store".into());
        };
        self.voice.desk().sending = true;
        let (dir, voice) = (self.dir.clone(), self.voice.clone());
        let pairing = self.pairing.clone();
        std::thread::spawn(move || {
            let sent = send_now(&store, &dir, &wanted, pairing, &voice);
            let mut desk = voice.desk();
            desk.sending = false;
            desk.question = None;
            desk.lines.push(match sent {
                Ok(()) => (
                    true,
                    "Sent. Type your password on the other machine to open it.".into(),
                ),
                Err(e) => {
                    log::warn!("share: not sent: {e}");
                    (false, format!("Not sent: {e}"))
                }
            });
            drop(desk);
            voice.ctx.request_repaint();
        });
    }

    fn poll_unlock(&mut self, replace: bool) -> TransferEvent {
        let Some(rx) = &self.unlocking else {
            return TransferEvent::None;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return TransferEvent::None,
            Err(TryRecvError::Disconnected) => Err(share::ShareError::NothingWaiting),
        };
        self.unlocking = None;
        match result {
            Ok(store) => {
                self.password.clear();
                self.stop_receiving();
                TransferEvent::Install {
                    incoming: Box::new(store),
                    replace,
                    pairing: self.pairing.clone(),
                }
            }
            Err(e) => {
                log::warn!("share: the copy was not opened: {e}");
                self.report(false, format!("Could not open the copy: {e}"));
                TransferEvent::None
            }
        }
    }

    fn open_copy(&mut self) {
        let (tx, rx) = channel();
        let (dir, ctx) = (self.dir.clone(), self.voice.ctx.clone());
        let password = zeroize::Zeroizing::new(self.password.clone());
        std::thread::spawn(move || {
            let _ = tx.send(share::unlock_incoming(&dir, &password));
            ctx.request_repaint();
        });
        self.unlocking = Some(rx);
    }

    fn question(&mut self, ui: &mut Ui, narrow: bool) {
        let Some(text) = self.voice.desk().question.as_ref().map(|q| q.text.clone()) else {
            return;
        };
        let mut said = None;
        ui.add_space(8.0);
        note(ui, text, VALUE);
        ui.horizontal_wrapped(|ui| {
            if tap_key(ui, narrow, Key::new("yes").solid(READOUT)).clicked() {
                said = Some(true);
            }
            if tap_key(ui, narrow, Key::new("no").outline(VALUE)).clicked() {
                said = Some(false);
            }
        });
        if let Some(said) = said
            && let Some(question) = self.voice.desk().question.take()
        {
            let _ = question.answer.send(said);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, store: Option<&Store>, narrow: bool) -> TransferEvent {
        let has_mail = self.dir.join("mail.db").exists();
        if let Some(store) = store
            && let Err(e) = self.pairing.keep_in(store)
        {
            log::warn!("share: the pairing is not remembered: {e}");
        }
        let mut event = self.poll_unlock(has_mail);
        section(
            ui,
            "copy from another machine",
            "accounts, settings and mail",
            |ui| self.receiving(ui, has_mail, narrow),
        );
        if let Some(store) = store {
            ui.add_space(8.0);
            section(
                ui,
                "send to another machine",
                "this machine keeps everything",
                |ui| {
                    if store.has_password().unwrap_or(false) {
                        self.sending(ui, store, narrow);
                    } else {
                        note(
                            ui,
                            "This store has no password, so it cannot be opened on another machine. Set a password first.",
                            WARN,
                        );
                        if tap_key(ui, narrow, Key::new("set a password").solid(READOUT)).clicked()
                        {
                            event = TransferEvent::SetPassword;
                        }
                    }
                },
            );
        }
        self.question(ui, narrow);
        let lines = self.voice.desk().lines.clone();
        for (ok, line) in lines.iter().rev().take(3).rev() {
            status(ui, *ok, line);
        }
        event
    }

    fn receiving(&mut self, ui: &mut Ui, has_mail: bool, narrow: bool) {
        if share::incoming_path(&self.dir).exists() {
            note(
                ui,
                "A copy has arrived. It opens with the password of the machine that sent it.",
                VALUE,
            );
            row(ui, "password", |ui| {
                secret(ui, &mut self.password);
            });
            if has_mail {
                note(
                    ui,
                    "This replaces the accounts, settings and mail on this machine. The old store is kept beside it.",
                    WARN,
                );
            }
            let label = if has_mail {
                "replace my mail with the copy"
            } else {
                "open the copy"
            };
            let ready = !self.password.is_empty() && self.unlocking.is_none();
            let mut drop_it = false;
            ui.horizontal_wrapped(|ui| {
                if tap_key(ui, narrow, Key::new(label).solid(READOUT).enabled(ready)).clicked() {
                    self.open_copy();
                }
                drop_it = tap_key(ui, narrow, Key::new("delete the copy").outline(FAULT)).clicked();
            });
            if drop_it && let Err(e) = std::fs::remove_file(share::incoming_path(&self.dir)) {
                self.report(false, format!("Could not delete the copy: {e}"));
            }
            return;
        }
        if self.listener.is_none() {
            hint(
                ui,
                "Start this, then send from mailbench on the other machine. It asks before taking anything.",
            );
            if tap_key(
                ui,
                narrow,
                Key::new("receive on this machine").solid(READOUT),
            )
            .clicked()
            {
                self.start_receiving();
            }
            return;
        }
        match self.listening() {
            Some(addr) => {
                reading(ui, "this machine", share::machine_name());
                reading(ui, "address", addr.to_string());
                hint(ui, "Waiting for the other machine.");
            }
            None => hint(ui, "Starting"),
        }
        if tap_key(ui, narrow, Key::new("stop receiving").outline(VALUE)).clicked() {
            self.stop_receiving();
        }
    }

    fn sending(&mut self, ui: &mut Ui, store: &Store, narrow: bool) {
        let (sending, looking, found) = {
            let desk = self.voice.desk();
            (desk.sending, desk.looking, desk.found.clone())
        };
        hint(
            ui,
            "Choose receive on the other machine first. The copy travels encrypted and opens there with your password.",
        );
        if sending {
            hint(ui, "Sending");
            return;
        }
        if share::resumable(&self.dir) {
            hint(
                ui,
                "A copy that was cut off is carried on where it stopped.",
            );
        }
        let mut wanted = None;
        row(ui, "address", |ui| {
            field(ui, &mut self.address, "name or address:port");
        });
        ui.horizontal_wrapped(|ui| {
            let ready = !self.address.trim().is_empty();
            if tap_key(ui, narrow, Key::new("send").solid(READOUT).enabled(ready)).clicked() {
                wanted = Some(self.address.trim().to_string());
            }
            if tap_key(
                ui,
                narrow,
                Key::new("look for machines")
                    .outline(VALUE)
                    .enabled(!looking),
            )
            .clicked()
            {
                self.look();
            }
        });
        if looking {
            hint(ui, "Looking on this network");
        }
        if let Some(found) = found {
            if found.is_empty() {
                hint(ui, "No machine is waiting on this network.");
            }
            for machine in found {
                let label = format!("send to {}", machine.name);
                if tap_key(ui, narrow, Key::new(&label).outline(VALUE)).clicked() {
                    wanted = Some(machine.id.clone());
                }
            }
        }
        if let Some(wanted) = wanted {
            self.send_to(store, wanted);
        }
    }
}

fn send_now(
    store: &Store,
    dir: &std::path::Path,
    wanted: &str,
    pairing: Arc<Pairing>,
    voice: &Voice,
) -> share::Result<()> {
    let target = share::find(wanted)?;
    let outgoing = share::prepare(store, dir, false)?;
    let talk = Arc::new(voice.clone());
    let node = share::node(dir, &share::machine_name(), pairing, talk)?;
    voice.say(format!("Sending {}", share::size_text(outgoing.size)));
    crate::runtime::block_on(share::send(&node, dir, &target, &outgoing))?;
    Ok(())
}

impl Drop for TransferPanel {
    fn drop(&mut self) {
        self.stop_receiving();
    }
}
