use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sharebench::discovery::{self, Advert, Found};
use sharebench::{Arrival, Handler, Item, Listening, Node, Offer, Peer, Records};

use crate::store::{KdfParams, Keychain, Store, StoreError, THIS_MACHINE, Unlock};

pub const KIND: &str = "mailbench-store";
const FILE: &str = "mail.db";
const BROWSE: Duration = Duration::from_secs(3);
const ID_PREFIX: usize = 6;
const HELD: &str =
    "Copied from the other machine before it was sent. Retry to send it from this one.";

#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    #[error(
        "this store has no password, so it cannot be opened on another machine. Set a password first"
    )]
    NoPassword,
    #[error("this machine already has mail. It is only replaced when you ask for that")]
    WouldReplace,
    #[error("the mail on this machine is open in mailbench. Quit it and try again")]
    InUse,
    #[error("no copy from another machine is waiting")]
    NothingWaiting,
    #[error("{0}")]
    NoSuchMachine(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Share(#[from] sharebench::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, ShareError>;

pub fn share_dir(dir: &Path) -> PathBuf {
    dir.join("share")
}

pub fn incoming_path(dir: &Path) -> PathBuf {
    share_dir(dir).join("incoming").join(FILE)
}

fn outgoing_path(dir: &Path) -> PathBuf {
    share_dir(dir).join("outgoing").join(FILE)
}

#[derive(Default)]
pub struct Pairing(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    store: Option<Store>,
    memory: BTreeMap<String, zeroize::Zeroizing<Vec<u8>>>,
}

impl Pairing {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn keep_in(&self, store: &Store) -> Result<()> {
        let mut kept = self.kept();
        if kept.store.is_none() {
            kept.store = Some(store.try_clone()?);
            log::info!("share: the pairing is kept in the mail store");
        }
        Ok(())
    }

    pub fn release(&self) -> Result<()> {
        let mut kept = self.kept();
        if let Some(store) = kept.store.take() {
            for name in store.list(THIS_MACHINE)? {
                if let Some(data) = store.get(THIS_MACHINE, &name)? {
                    kept.memory.insert(name, data);
                }
            }
        }
        Ok(())
    }

    fn copy_into(&self, store: &Store) -> Result<()> {
        for (name, data) in &self.kept().memory {
            store.put(THIS_MACHINE, name, data)?;
        }
        Ok(())
    }
}

impl Records for Pairing {
    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let kept = self.kept();
        let held = match &kept.store {
            Some(store) => store.get(THIS_MACHINE, name).map_err(io::Error::other)?,
            None => kept.memory.get(name).cloned(),
        };
        Ok(held.map(|data| data.to_vec()))
    }

    fn replace(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let mut kept = self.kept();
        match &kept.store {
            Some(store) => store
                .put(THIS_MACHINE, name, data)
                .map_err(io::Error::other),
            None => {
                kept.memory.insert(name.into(), data.to_vec().into());
                Ok(())
            }
        }
    }

    fn create(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let mut kept = self.kept();
        match &kept.store {
            Some(store) => store
                .transaction(|| {
                    if store.get(THIS_MACHINE, name)?.is_none() {
                        store.put(THIS_MACHINE, name, data)?;
                    }
                    Ok::<_, StoreError>(())
                })
                .map_err(io::Error::other),
            None => {
                kept.memory
                    .entry(name.into())
                    .or_insert_with(|| data.to_vec().into());
                Ok(())
            }
        }
    }
}

#[derive(Debug)]
pub struct Outgoing {
    pub path: PathBuf,
    pub size: u64,
    pub reused: bool,
}

pub fn prepare(store: &Store, dir: &Path, fresh: bool) -> Result<Outgoing> {
    if !store.has_password()? {
        return Err(ShareError::NoPassword);
    }
    let path = outgoing_path(dir);
    let reused = !fresh && path.exists();
    if !reused {
        let began = Instant::now();
        std::fs::create_dir_all(share_dir(dir).join("outgoing"))?;
        forget(&path)?;
        let part = path.with_extension("part");
        forget(&part)?;
        log::info!("share: taking a snapshot of the store");
        store.export_copy(&part)?;
        std::fs::rename(&part, &path)?;
        log::info!(
            "share: snapshot taken in {} ms",
            began.elapsed().as_millis()
        );
    }
    let size = std::fs::metadata(&path)?.len();
    Ok(Outgoing { path, size, reused })
}

fn forget(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn unlock_incoming(dir: &Path, password: &str) -> Result<Store> {
    let path = incoming_path(dir);
    if !path.exists() {
        return Err(ShareError::NothingWaiting);
    }
    Ok(Store::open(&path, &[Unlock::Password(password)])?)
}

#[derive(Debug)]
pub struct Installed {
    pub kept: Option<PathBuf>,
    pub keychain_added: bool,
    pub held_sends: usize,
}

pub fn adopt(
    dir: &Path,
    incoming: Store,
    keychain: Option<&dyn Keychain>,
    replace: bool,
    pairing: &Pairing,
) -> Result<Installed> {
    pairing.release()?;
    let db = dir.join(FILE);
    let exists = db.exists();
    if exists {
        if !replace {
            return Err(ShareError::WouldReplace);
        }
        if Store::in_use(&db)? {
            return Err(ShareError::InUse);
        }
    }
    let keychain_added = match keychain.filter(|k| k.available()) {
        Some(kc) => incoming
            .enroll_keychain(kc)
            .inspect_err(|e| log::warn!("share: the keychain unlock was not added: {e}"))
            .is_ok(),
        None => false,
    };
    let held_sends = crate::real::hold_queued_sends(&incoming, HELD)?;
    pairing.copy_into(&incoming)?;
    let waiting = incoming.path().to_path_buf();
    drop(incoming);
    let kept = exists.then(|| unused_name(&db));
    if let Some(kept) = &kept {
        move_store(&db, kept)?;
        log::info!("share: the old store is kept at {}", kept.display());
        set_logs_aside(dir)?;
    }
    if let Err(e) = std::fs::rename(&waiting, &db) {
        if let Some(kept) = &kept {
            move_store(kept, &db)?;
        }
        return Err(e.into());
    }
    log::info!(
        "share: store installed, keychain unlock added: {keychain_added}, queued mail held back: {held_sends}"
    );
    Ok(Installed {
        kept,
        keychain_added,
        held_sends,
    })
}

pub fn install(
    dir: &Path,
    password: &str,
    keychain: Option<&dyn Keychain>,
    replace: bool,
) -> Result<Installed> {
    let incoming = unlock_incoming(dir, password)?;
    adopt(dir, incoming, keychain, replace, &Pairing::default())
}

fn move_store(from: &Path, to: &Path) -> io::Result<()> {
    for tail in ["-wal", "-shm"] {
        let side = |p: &Path| PathBuf::from(format!("{}{tail}", p.display()));
        if side(from).exists() {
            std::fs::rename(side(from), side(to))?;
        }
    }
    std::fs::rename(from, to)
}

fn set_logs_aside(dir: &Path) -> io::Result<()> {
    let _files = crate::log::lock_files(dir)?;
    for sealed in crate::log::sealed_files(dir) {
        if sealed.exists() {
            std::fs::rename(&sealed, unused_name(&sealed))?;
        }
    }
    Ok(())
}

fn forget_plain_pairing(dir: &Path) -> io::Result<()> {
    for name in ["identity.pem", "peers.json", "history.jsonl"] {
        forget(&share_dir(dir).join(name))?;
    }
    Ok(())
}

fn unused_name(db: &Path) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let base = format!("{}.before-{stamp}", db.display());
    let mut path = PathBuf::from(&base);
    let mut number = 1;
    while path.exists() {
        number += 1;
        path = PathBuf::from(format!("{base}-{number}"));
    }
    path
}

pub fn set_password(store: &Store, password: &str, kdf: Option<KdfParams>) -> Result<()> {
    let kdf = kdf.unwrap_or_else(|| KdfParams::calibrate(Duration::from_millis(500)));
    store.set_password(password, kdf)?;
    log::info!("share: a password was added to the store");
    Ok(())
}

pub fn machine_name() -> String {
    let host = gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_string();
    if host.is_empty() || host == "localhost" {
        "mailbench".into()
    } else {
        host
    }
}

pub trait Talk: Send + Sync + 'static {
    fn say(&self, line: String);
    fn ask(&self, question: String) -> bool;
    fn arrived(&self) {}
}

struct Sharing {
    dir: PathBuf,
    talk: Arc<dyn Talk>,
    one_at_a_time: Mutex<()>,
}

pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    format!("{mb:.1} MB")
}

impl Sharing {
    fn keep(&self, arrival: &Arrival) -> io::Result<()> {
        let [(_, staged)] = arrival.files.as_slice() else {
            return Err(io::Error::other("expected one mail store"));
        };
        if let Err(e) = Store::check_schema(staged) {
            std::fs::remove_file(staged)?;
            return Err(io::Error::other(e.to_string()));
        }
        let path = incoming_path(&self.dir);
        std::fs::create_dir_all(share_dir(&self.dir).join("incoming"))?;
        std::fs::rename(staged, path)
    }
}

impl Handler for Sharing {
    fn confirm_pair(&self, peer: &Peer, code: &str) -> bool {
        self.talk.ask(format!(
            "Pair with {:?}? Say yes only if it shows the code {code}",
            peer.name
        ))
    }

    fn accept(&self, peer: &Peer, offer: &Offer) -> bool {
        let is_a_store =
            offer.kind == KIND && matches!(offer.files.as_slice(), [f] if f.path == FILE);
        is_a_store
            && self.talk.ask(format!(
                "Take the accounts, settings and mail from {:?} ({})?",
                peer.name,
                size_text(offer.size())
            ))
    }

    fn receive(&self, arrival: Arrival) -> io::Result<()> {
        let _one = self
            .one_at_a_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match self.keep(&arrival) {
            Ok(()) => {
                log::info!("share: a store arrived from {:?}", arrival.peer.name);
                self.talk.say(format!(
                    "The copy from {:?} is here. It opens with the password of that machine.",
                    arrival.peer.name
                ));
                self.talk.arrived();
                Ok(())
            }
            Err(e) => {
                log::warn!("share: the store was refused: {e}");
                self.talk.say(format!("Refused: {e}"));
                Err(e)
            }
        }
    }
}

pub fn node(dir: &Path, name: &str, pairing: Arc<Pairing>, talk: Arc<dyn Talk>) -> Result<Node> {
    forget_plain_pairing(dir)?;
    let sharing = Sharing {
        dir: dir.to_path_buf(),
        talk,
        one_at_a_time: Mutex::default(),
    };
    let sharing = Arc::new(sharing);
    Ok(Node::open_with(&share_dir(dir), name, sharing, pairing)?)
}

pub struct Receiving {
    pub node: Node,
    pub addr: SocketAddr,
    listening: Listening,
    _advert: Option<Advert>,
}

impl Receiving {
    pub async fn wait(self) {
        self.listening.wait().await;
    }
}

pub fn local_only(listen: SocketAddr) -> bool {
    listen.ip().is_loopback()
}

pub async fn receive(
    dir: &Path,
    name: &str,
    listen: SocketAddr,
    pairing: Arc<Pairing>,
    talk: Arc<dyn Talk>,
) -> Result<Receiving> {
    let node = node(dir, name, pairing, talk)?;
    let listening = node.listen(listen).await?;
    let advert = (!local_only(listen))
        .then(|| discovery::advertise(&node, listening.addr.port()))
        .and_then(|a| {
            a.inspect_err(|e| log::warn!("share: not announced on the network: {e}"))
                .ok()
        });
    let mut addr = listening.addr;
    if addr.ip().is_unspecified()
        && let Ok(ip) = local_ip_address::local_ip()
    {
        addr.set_ip(ip);
    }
    log::info!("share: listening on {addr}");
    Ok(Receiving {
        node,
        addr,
        listening,
        _advert: advert,
    })
}

pub fn any_address() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 0))
}

pub fn look() -> Result<Vec<Found>> {
    Ok(discovery::browse(BROWSE, |_| false)?)
}

#[derive(Clone, Debug)]
pub struct Target {
    pub addrs: Vec<SocketAddr>,
    pub id: Option<String>,
}

pub fn find(wanted: &str) -> Result<Target> {
    if let Ok(addr) = wanted.parse() {
        return Ok(Target {
            addrs: vec![addr],
            id: None,
        });
    }
    let mut found = look()?;
    found.retain(|f| f.name == wanted || (wanted.len() >= ID_PREFIX && f.id.starts_with(wanted)));
    match found.as_slice() {
        [one] => Ok(Target {
            addrs: one.addrs.clone(),
            id: Some(one.id.clone()),
        }),
        [] => Err(ShareError::NoSuchMachine(format!(
            "{wanted:?} is not visible on the network"
        ))),
        _ => Err(ShareError::NoSuchMachine(format!(
            "{wanted:?} matches several machines, use its id"
        ))),
    }
}

pub async fn pair(node: &Node, target: &Target) -> Result<String> {
    Ok(node.pair(&target.addrs).await?.name)
}

pub async fn send(
    node: &Node,
    dir: &Path,
    target: &Target,
    outgoing: &Outgoing,
) -> Result<sharebench::Report> {
    let began = Instant::now();
    log::info!("share: sending {}", size_text(outgoing.size));
    let item = Item::from_path(&outgoing.path, KIND)?;
    let id = target.id.as_deref();
    let mut sent = node.send(&target.addrs, id, &item).await;
    if matches!(sent, Err(sharebench::Error::NotPaired)) {
        pair(node, target).await?;
        sent = node.send(&target.addrs, id, &item).await;
    }
    let ms = began.elapsed().as_millis();
    match &sent {
        Ok(report) => log::info!(
            "share: sent in {ms} ms, {} bytes were already there",
            report.resumed
        ),
        Err(e) => log::warn!("share: not sent after {ms} ms: {e}"),
    }
    let resumable = match &sent {
        Err(sharebench::Error::Interrupted(_)) => true,
        Err(sharebench::Error::Connect(_)) => outgoing.reused,
        _ => false,
    };
    if !resumable {
        forget(&outgoing_path(dir))?;
    }
    Ok(sent?)
}

pub fn resumable(dir: &Path) -> bool {
    outgoing_path(dir).exists()
}
