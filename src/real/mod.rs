mod backfill;
pub mod display;
mod filing;
mod headers;
mod later;
mod letter;
mod mirror;
mod model;
mod search;
pub(crate) mod threads;
mod worker;

use crate::backend::Folder as Remote;
use crate::backend::*;
use crate::mailstore::{self as ms, *};
use crate::notify::{Batcher, Incoming, Notifier, NotifyPrefs};
use crate::snooze::{Clock, Snooze, SnoozeTable, SystemClock, key_of};
use crate::store::Store;
use model::*;
use std::collections::{BTreeSet, HashMap};
use std::result::Result;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const OUTBOX: &str = "outbox";
const QUICK_PAGE: usize = 500;
const BUILD_PAGE: usize = 200;
pub fn sync_interval() -> Duration {
    worker::POLL
}

const FETCH_RETRY: Duration = Duration::from_secs(5);
const LOCAL: &str = "local";
const ATTACH: &str = "attach";
const CONTACT: &str = "contact";
const LOCAL_MOVE: &str = "localmove";
const DEFAULT_HOLD: Duration = Duration::from_secs(SEND_HOLD_SECS);

pub struct AccountSetup {
    pub id: String,
    pub name: String,
    pub address: String,
    pub sender: String,
    pub backend: Box<dyn Backend>,
}

pub(crate) struct AccountMeta {
    pub id: String,
    pub name: String,
    pub address: String,
    pub sender: String,
    pub recipient_check: fn(&str) -> bool,
}

#[derive(Clone)]
struct Entry {
    id: u64,
    account: usize,
    folder: ms::Folder,
    server_folder: String,
    uid: u32,
    validity: u32,
    local: Option<String>,
    letter: Arc<letter::Letter>,
    date: i64,
    unread: bool,
    flagged: bool,
    labels: Vec<String>,
    attachments: bool,
    thread: u64,
    head: bool,
    count: u32,
    thread_unread: bool,
    thread_flagged: bool,
    wake: Option<i64>,
    send_error: Option<String>,
}

impl std::ops::Deref for Entry {
    type Target = letter::Letter;

    fn deref(&self) -> &letter::Letter {
        &self.letter
    }
}

fn people_key(to: &[Address], cc: &[Address]) -> String {
    to.iter()
        .chain(cc)
        .map(|a| format!("{} {}", a.name.as_deref().unwrap_or_default(), a.address))
        .collect::<Vec<_>>()
        .join(" ")
}

fn save_contact(store: &Store, record: &ContactRecord) -> crate::store::Result<()> {
    let id = store.hidden_id(&record.address.to_lowercase());
    match serde_json::to_vec(record) {
        Ok(raw) => store.put(CONTACT, &id, &raw),
        Err(_) => Ok(()),
    }
}

fn load_contacts(store: &Store) -> crate::store::Result<HashMap<String, ContactRecord>> {
    let mut contacts: HashMap<String, ContactRecord> = HashMap::new();
    let mut exposed = Vec::new();
    for id in store.list(CONTACT)? {
        let Some(record) = store
            .get(CONTACT, &id)?
            .and_then(|r| serde_json::from_slice::<ContactRecord>(&r).ok())
        else {
            continue;
        };
        let key = record.address.to_lowercase();
        if id != store.hidden_id(&key) {
            exposed.push((id, key.clone()));
        }
        if contacts.get(&key).is_none_or(|c| c.last <= record.last) {
            contacts.insert(key, record);
        }
    }
    if !exposed.is_empty() {
        for (id, key) in &exposed {
            if let Some(record) = contacts.get(key) {
                save_contact(store, record)?;
                store.delete(CONTACT, id)?;
            }
        }
        if let Err(e) = store.vacuum() {
            log::warn!("old contact ids not yet scrubbed from disk: {e:?}");
        }
        log::info!("contacts rekeyed count={}", exposed.len());
    }
    Ok(contacts)
}

fn note_seen(seen: &mut HashMap<String, SeenAddress>, a: &Address) {
    note_seen_n(seen, a.name.as_deref().unwrap_or_default(), &a.address, 1);
}

fn note_seen_n(seen: &mut HashMap<String, SeenAddress>, name: &str, address: &str, count: u32) {
    if !address.contains('@') {
        return;
    }
    let key = address.to_lowercase();
    let e = seen.entry(key).or_insert_with(|| SeenAddress {
        name: name.trim().to_string(),
        address: address.to_string(),
        count: 0,
        key: String::new(),
    });
    e.count += count;
    if e.name.is_empty() && !name.trim().is_empty() {
        e.name = name.trim().to_string();
    }
    if e.key.is_empty() || e.key.len() < e.address.len() + e.name.len() {
        e.key = format!("{} {}", e.name, e.address).to_lowercase();
    }
}

fn search_key(from: &str, address: &str, subject: &str) -> String {
    format!("{from}\0{address}\0{subject}").to_lowercase()
}

impl Cache {
    fn index(&mut self) {
        self.by_id = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id, i))
            .collect();
        self.by_thread.clear();
        for (i, e) in self.entries.iter().enumerate() {
            self.by_thread.entry(e.thread).or_default().push(i);
        }
        let threads: Vec<u64> = self.by_thread.keys().copied().collect();
        for t in threads {
            self.reindex(t);
        }
        self.index_folders();
    }

    fn reindex(&mut self, thread: u64) {
        let Some(members) = self.by_thread.get(&thread) else {
            return;
        };
        let unread = members.iter().any(|i| self.entries[*i].unread);
        let flagged = members.iter().any(|i| self.entries[*i].flagged);
        let live = members
            .iter()
            .filter(|i| {
                !matches!(
                    self.entries[**i].folder,
                    ms::Folder::Drafts | ms::Folder::Trash
                )
            })
            .count() as u32;
        let trashed = members
            .iter()
            .filter(|i| self.entries[**i].folder == ms::Folder::Trash)
            .count() as u32;
        let mut folders: Vec<ms::Folder> = Vec::new();
        for i in members.clone() {
            let e = &mut self.entries[i];
            e.head = !folders.contains(&e.folder);
            if e.head {
                folders.push(e.folder.clone());
            }
            let count = match e.folder {
                ms::Folder::Drafts => 1,
                ms::Folder::Trash => trashed.max(1),
                _ => live.max(1),
            };
            e.count = count;
            e.thread_unread = unread;
            e.thread_flagged = flagged;
        }
    }
}

#[derive(Default, Clone)]
struct Cache {
    entries: Vec<Entry>,
    by_id: HashMap<u64, usize>,
    by_thread: HashMap<u64, Vec<usize>>,
    by_folder: HashMap<ms::Folder, Vec<usize>>,
    folder_counts: HashMap<ms::Folder, Counts>,
    account_counts: HashMap<(usize, ms::Folder), Counts>,
    roles: Vec<(usize, ms::Folder)>,
    inbox_unread: Vec<usize>,
    shape: Vec<TreeFolder>,
    validity: HashMap<(usize, String), u32>,
    seen: HashMap<String, SeenAddress>,
    familiar: Arc<crate::spoof::Familiarity>,
}

fn history_item<'a>(e: &'a Entry, own: &[String]) -> crate::spoof::HistoryItem<'a> {
    crate::spoof::HistoryItem {
        from: e.sender_address(),
        to: e
            .to_key
            .split_whitespace()
            .map(|t| t.trim_matches(|c: char| matches!(c, '<' | '>' | ',' | ';' | '(' | ')' | '"')))
            .filter(|t| t.contains('@'))
            .collect(),
        written_by_user: e.folder == ms::Folder::Sent
            || own.contains(&e.sender_address().trim().to_lowercase()),
        opened: !e.unread,
        flagged: e.flagged,
        date: e.date,
    }
}

#[derive(Clone)]
struct SeenAddress {
    name: String,
    address: String,
    count: u32,
    key: String,
}

#[allow(clippy::large_enum_variant)]
pub enum Outbound {
    Gone,
    Held,
    Ready(OutgoingMessage),
}

impl Cache {
    fn index_folders(&mut self) {
        self.by_id = HashMap::with_capacity(self.entries.len());
        self.by_folder.clear();
        self.folder_counts.clear();
        self.account_counts.clear();
        self.inbox_unread.clear();
        for (i, e) in self.entries.iter().enumerate() {
            self.by_id.insert(e.id, i);
            if e.folder == ms::Folder::Inbox && e.unread {
                if self.inbox_unread.len() <= e.account {
                    self.inbox_unread.resize(e.account + 1, 0);
                }
                self.inbox_unread[e.account] += 1;
            }
            if !e.head {
                continue;
            }
            self.by_folder.entry(e.folder.clone()).or_default().push(i);
            let counts = self.folder_counts.entry(e.folder.clone()).or_default();
            counts.all += 1;
            counts.unread += e.thread_unread as usize;
            counts.flagged += e.thread_flagged as usize;
            let counts = self
                .account_counts
                .entry((e.account, e.folder.clone()))
                .or_default();
            counts.all += 1;
            counts.unread += e.thread_unread as usize;
            counts.flagged += e.thread_flagged as usize;
        }
    }

    fn labels(&self) -> Vec<LabelInfo> {
        let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
        for e in &self.entries {
            for l in &e.labels {
                *counts.entry(l.as_str()).or_default() += e.unread as usize;
            }
        }
        counts
            .into_iter()
            .map(|(name, unread)| LabelInfo {
                name: name.to_string(),
                unread,
            })
            .collect()
    }

    fn tree(&self) -> Vec<TreeFolder> {
        let mut out = self.shape.clone();
        let mut carried: Vec<usize> = Vec::new();
        let mut totals: Vec<usize> = Vec::new();
        for node in out.iter_mut().rev() {
            let own = self
                .folder_counts
                .get(&node.folder)
                .copied()
                .unwrap_or_default();
            let depth = node.depth;
            if carried.len() < depth + 2 {
                carried.resize(depth + 2, 0);
                totals.resize(depth + 2, 0);
            }
            node.unread = own.unread + std::mem::take(&mut carried[depth + 1]);
            node.total = own.all + std::mem::take(&mut totals[depth + 1]);
            carried[depth] += node.unread;
            totals[depth] += node.total;
        }
        out
    }
}

fn tree_shape(account: usize, folders: &[Remote]) -> Vec<TreeFolder> {
    let delimiter = folders
        .iter()
        .find_map(|f| f.delimiter.clone())
        .unwrap_or_else(|| DEFAULT_DELIMITER.to_string());
    let delimiter_of = |f: &Remote| f.delimiter.clone().unwrap_or_else(|| delimiter.clone());
    let mut nodes: std::collections::BTreeMap<Vec<String>, (String, String, bool)> =
        Default::default();
    for f in folders.iter().filter(|f| ui_folder(f).is_none()) {
        let d = delimiter_of(f);
        let parts: Vec<String> = f.name.split(d.as_str()).map(str::to_string).collect();
        for n in 1..=parts.len() {
            let path = parts[..n].join(&d);
            let exists = folders.iter().find(|x| x.name == path);
            if exists.is_some_and(|x| ui_folder(x).is_some()) {
                continue;
            }
            let selectable = exists.is_some_and(|x| x.selectable);
            let entry = nodes
                .entry(parts[..n].to_vec())
                .or_insert((path, d.clone(), selectable));
            entry.2 |= selectable;
        }
    }
    let paths: std::collections::HashSet<Vec<String>> = nodes.keys().cloned().collect();
    nodes
        .iter()
        .map(|(parts, (path, d, selectable))| {
            let depth = (1..parts.len())
                .filter(|n| paths.contains(&parts[..*n]))
                .count();
            let children = nodes
                .keys()
                .any(|k| k.len() > parts.len() && k[..parts.len()] == parts[..]);
            TreeFolder {
                folder: ms::Folder::Other(account, path.clone()),
                account,
                path: path.clone(),
                delimiter: d.clone(),
                leaf: parts.last().cloned().unwrap_or_default(),
                depth,
                selectable: *selectable,
                unread: 0,
                total: 0,
                children,
            }
        })
        .collect()
}

pub(crate) struct Shared {
    store: Mutex<Store>,
    reader: Option<Mutex<Store>>,
    pub accounts: Vec<AccountMeta>,
    states: Mutex<Vec<(SyncState, Option<String>)>>,
    synced_at: Mutex<Vec<Option<i64>>>,
    ctx: Mutex<Option<egui::Context>>,
    pub stop: AtomicBool,
    generation: AtomicU64,
    cycles: AtomicU64,
    user_gen: AtomicU64,
    body_reads: AtomicU64,
    messages_read: AtomicU64,
    later: Mutex<Vec<later::Later>>,
    cache: Mutex<Arc<Cache>>,
    known_attachments: Mutex<HashMap<u64, bool>>,
    fetch_state: Mutex<HashMap<u64, Option<std::time::Instant>>>,
    opened: Mutex<Vec<(u64, Message)>>,
    parse_pending: Mutex<std::collections::HashSet<u64>>,
    parser: Mutex<Option<std::sync::mpsc::Sender<Entry>>>,
    fetchers: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<worker::FetchRequest>>>,
    searchers: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<worker::SearchRequest>>>,
    search: Mutex<search::SearchState>,
    search_tx: Mutex<Option<std::sync::mpsc::Sender<search::SearchJob>>>,
    index_epoch: AtomicU64,
    policies: Mutex<Vec<crate::search::BackfillPolicy>>,
    body_policy: Mutex<crate::prefs::BodyPolicy>,
    send_html: std::sync::atomic::AtomicBool,
    sync_opts: Mutex<Vec<crate::accounts::SyncOptions>>,
    progress: Mutex<Vec<Option<(usize, usize)>>>,
    backfill_wake: Mutex<Vec<Arc<tokio::sync::Notify>>>,
    wake: Condvar,
    wake_lock: Mutex<()>,
    seq: AtomicU64,
    kicks: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<()>>>,
    offline: Mutex<std::collections::HashSet<usize>>,
    contacts: Mutex<HashMap<String, ContactRecord>>,
    hold: Mutex<Duration>,
    signatures: Mutex<HashMap<String, String>>,
    caps: Mutex<Vec<Option<Capabilities>>>,
    clock: Mutex<Arc<dyn Clock>>,
    prefs: Mutex<Vec<NotifyPrefs>>,
    batchers: Mutex<Vec<Batcher>>,
    notifier: Mutex<Option<Arc<dyn Notifier>>>,
    focus: Mutex<Option<u64>>,
    built: AtomicU64,
    builds: AtomicU64,
    pending: Mutex<Option<Pending>>,
    pictures: Mutex<Vec<Option<String>>>,
    avatars: crate::avatar::Avatars,
    build_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    deferred: Mutex<std::collections::VecDeque<FlagWrite>>,
    deferred_wake: Condvar,
}

#[derive(Clone)]
struct FlagWrite {
    index: usize,
    account: String,
    folder: String,
    uid: u32,
    validity: u32,
    seen: Option<bool>,
    flagged: Option<bool>,
    server: bool,
}

fn flag_writer(shared: Arc<Shared>) {
    loop {
        let next = lock(&shared.deferred).front().cloned();
        let stopping = shared.stop.load(Ordering::SeqCst);
        let Some(write) = next else {
            if stopping {
                return;
            }
            let queue = lock(&shared.deferred);
            let _ = shared
                .deferred_wake
                .wait_timeout(queue, Duration::from_millis(250));
            continue;
        };
        let done = {
            let store = shared.lock_store();
            let Some(write) = lock(&shared.deferred).front().cloned() else {
                continue;
            };
            let done = if stopping {
                shared.write_flags(&store, &write)
            } else {
                store.without_waiting(|| shared.write_flags(&store, &write))
            };
            if done.is_ok() || stopping {
                lock(&shared.deferred).pop_front();
            }
            done
        };
        match done {
            Ok(()) => shared.kick(write.index),
            Err(e) if stopping => log::error!("a read or flag mark was not saved: {e:?}"),
            Err(e) => {
                log::debug!("select stage=flag_write_retry cause={e:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

struct Pending {
    first: std::time::Instant,
    last: std::time::Instant,
    reason: &'static std::panic::Location<'static>,
}

const QUIET: Duration = Duration::from_millis(500);
const STARVATION: Duration = Duration::from_secs(5);

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn address_of(c: &Contact) -> Address {
    Address {
        name: Some(c.name.clone()).filter(|n| !n.trim().is_empty()),
        address: c.address.clone(),
    }
}

fn recipients(list: &str, lenient: bool) -> Vec<Address> {
    split_recipients(list)
        .iter()
        .map(|r| Contact::parse(r))
        .filter(|c| !lenient || (c.address.contains('@') && !c.address.contains(' ')))
        .map(|c| address_of(&c))
        .collect()
}

fn check_recipients(message: &Outgoing, accepts: fn(&str) -> bool) -> Result<(), StoreError> {
    let bad = [&message.to, &message.cc, &message.bcc]
        .into_iter()
        .flat_map(|list| recipients(list, false))
        .find(|r| !accepts(&r.address));
    match bad {
        None => Ok(()),
        Some(r) => {
            log::warn!("send refused: a recipient is not an address");
            Err(StoreError::Backend(format!(
                "\"{}\" is not an address",
                r.address
            )))
        }
    }
}

fn draft_key(message_id: &str) -> String {
    format!("d{:x}", stable_id(message_id))
}

fn attachment_key(local: &str, n: usize) -> String {
    format!("{local}\0{n:04}")
}

fn fresh_message_id(address: &str) -> String {
    new_message_id_for(address)
        .trim_matches(['<', '>'])
        .to_string()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn folder_for(account: usize, folders: &[crate::backend::Folder], name: &str) -> ms::Folder {
    folders
        .iter()
        .find(|f| f.name == name)
        .and_then(ui_folder)
        .or_else(|| {
            [
                ms::Folder::Archive,
                ms::Folder::Trash,
                ms::Folder::Junk,
                ms::Folder::Sent,
                ms::Folder::Drafts,
                ms::Folder::Inbox,
            ]
            .into_iter()
            .find(|f| default_name(f) == name)
        })
        .unwrap_or_else(|| ms::Folder::Other(account, name.to_string()))
}

fn backend_err(e: impl std::fmt::Display) -> StoreError {
    StoreError::Backend(e.to_string())
}

fn stable_id(key: &str) -> u64 {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(key.as_bytes());
    u64::from_be_bytes(digest[..8].try_into().expect("8 bytes")) & (u64::MAX >> 1)
}

impl Shared {
    fn lock_reader(&self) -> MutexGuard<'_, Store> {
        lock(self.reader.as_ref().unwrap_or(&self.store))
    }

    pub fn lock_store(&self) -> MutexGuard<'_, Store> {
        lock(&self.store)
    }

    pub fn caps_of(&self, index: usize) -> Capabilities {
        lock(&self.caps)
            .get(index)
            .cloned()
            .flatten()
            .unwrap_or(Capabilities {
                server_folders: true,
                server_search: true,
                server_flags: true,
                ..Default::default()
            })
    }

    pub fn set_picture(&self, index: usize, picture: Option<String>) -> bool {
        let mut pictures = lock(&self.pictures);
        let changed = pictures[index] != picture;
        pictures[index] = picture;
        changed
    }

    pub fn set_caps(&self, index: usize, caps: Capabilities) {
        lock(&self.caps)[index] = Some(caps);
    }

    pub fn set_state(&self, index: usize, state: SyncState, detail: Option<String>) {
        if state == SyncState::Idle {
            lock(&self.synced_at)[index] = Some(now());
        }
        lock(&self.states)[index] = (state, detail);
    }

    pub fn signal(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_all();
        if let Some(ctx) = lock(&self.ctx).as_ref() {
            ctx.request_repaint();
        }
    }

    #[track_caller]
    pub fn refresh(&self) {
        let at = std::time::Instant::now();
        let reason = std::panic::Location::caller();
        {
            let mut pending = lock(&self.pending);
            match pending.as_mut() {
                Some(p) => {
                    p.last = at;
                    p.reason = reason;
                }
                None => {
                    *pending = Some(Pending {
                        first: at,
                        last: at,
                        reason,
                    })
                }
            }
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_all();
        if let Some(ctx) = lock(&self.ctx).as_ref() {
            ctx.request_repaint();
        }
    }

    fn patch(&self, id: u64, f: impl FnOnce(&mut Entry)) {
        let own = self.own_addresses();
        let mut guard = lock(&self.cache);
        let cache = Arc::make_mut(&mut guard);
        if let Some(i) = cache.by_id.get(&id).copied() {
            let (was_unread, was_flagged) = (cache.entries[i].unread, cache.entries[i].flagged);
            f(&mut cache.entries[i]);
            let e = &cache.entries[i];
            if (was_unread && !e.unread) || (!was_flagged && e.flagged) {
                let mut item = history_item(e, &own);
                item.opened = was_unread && !e.unread;
                item.flagged = !was_flagged && e.flagged;
                Arc::make_mut(&mut cache.familiar).add(&item);
            }
            let thread = cache.entries[i].thread;
            cache.reindex(thread);
            cache.index_folders();
        }
    }

    fn patch_many(&self, ids: &[u64], f: impl Fn(&mut Entry)) {
        let mut guard = lock(&self.cache);
        let cache = Arc::make_mut(&mut guard);
        let mut threads = std::collections::HashSet::new();
        for id in ids {
            if let Some(i) = cache.by_id.get(id).copied() {
                f(&mut cache.entries[i]);
                threads.insert(cache.entries[i].thread);
            }
        }
        for t in threads {
            cache.reindex(t);
        }
        cache.index_folders();
    }

    fn cancel_pending(&self, account: &str, folder: &str, wanted: u32, moves: bool) -> bool {
        let store = self.lock_store();
        let mut cancelled = false;
        for (key, op) in Self::outbox_in(&store) {
            if op.account() != account {
                continue;
            }
            match op {
                Op::Move { folder: f, uid, .. } if moves && f == folder && uid == wanted => {
                    let _ = store.delete(OUTBOX, &key);
                    cancelled = true;
                }
                Op::Flags { folder: f, uid, .. } if !moves && f == folder && uid == wanted => {
                    let _ = store.delete(OUTBOX, &key);
                    cancelled = true;
                }
                Op::MoveSet {
                    folder: f,
                    mut uids,
                    uid_validity,
                    to,
                    account,
                } if moves && f == folder && uids.contains(&wanted) => {
                    uids.retain(|u| *u != wanted);
                    cancelled = true;
                    let _ = store.delete(OUTBOX, &key);
                    if !uids.is_empty()
                        && let Ok(raw) = serde_json::to_vec(&Op::MoveSet {
                            account,
                            folder: f,
                            uids,
                            uid_validity,
                            to,
                        })
                    {
                        let _ = store.put(OUTBOX, &key, &raw);
                    }
                }
                Op::FlagsSet {
                    folder: f,
                    mut uids,
                    uid_validity,
                    seen,
                    flagged,
                    account,
                } if !moves && f == folder && uids.contains(&wanted) => {
                    uids.retain(|u| *u != wanted);
                    cancelled = true;
                    let _ = store.delete(OUTBOX, &key);
                    if !uids.is_empty()
                        && let Ok(raw) = serde_json::to_vec(&Op::FlagsSet {
                            account,
                            folder: f,
                            uids,
                            uid_validity,
                            seen,
                            flagged,
                        })
                    {
                        let _ = store.put(OUTBOX, &key, &raw);
                    }
                }
                _ => {}
            }
        }
        cancelled
    }

    fn insert(&self, entry: Entry) {
        let own = self.own_addresses();
        let mut guard = lock(&self.cache);
        let cache = Arc::make_mut(&mut guard);
        Arc::make_mut(&mut cache.familiar).add(&history_item(&entry, &own));
        let at = cache
            .entries
            .partition_point(|x| (x.date, x.id) > (entry.date, entry.id));
        cache.entries.insert(at, entry);
        cache.index();
    }

    fn request_body(&self, e: &Entry) -> BodyState {
        let mut state = lock(&self.fetch_state);
        match state.get(&e.id) {
            Some(None) => return BodyState::Loading,
            Some(Some(at)) if at.elapsed() < FETCH_RETRY => return BodyState::Failed,
            _ => {}
        }
        let sent = lock(&self.fetchers).get(e.account).is_some_and(|tx| {
            tx.send(worker::FetchRequest {
                id: e.id,
                folder: e.server_folder.clone(),
                uid: e.uid,
                queued: std::time::Instant::now(),
            })
            .is_ok()
        });
        if sent {
            state.insert(e.id, None);
            BodyState::Loading
        } else {
            BodyState::Failed
        }
    }

    fn body_failed(&self, id: u64) -> bool {
        lock(&self.fetch_state)
            .get(&id)
            .is_some_and(|s| s.is_some_and(|at| at.elapsed() < FETCH_RETRY))
    }

    pub fn finish_fetch(&self, id: u64, has_attachments: Option<bool>) {
        {
            let mut state = lock(&self.fetch_state);
            match has_attachments {
                Some(_) => {
                    state.remove(&id);
                }
                None => {
                    state.insert(id, Some(std::time::Instant::now()));
                }
            }
        }
        lock(&self.parse_pending).remove(&id);
        if let Some(a) = has_attachments {
            self.index_epoch.fetch_add(1, Ordering::SeqCst);
            lock(&self.known_attachments).insert(id, a);
            self.patch(id, |e| e.attachments = a);
            let entry = {
                let cache = lock(&self.cache);
                cache.by_id.get(&id).map(|i| cache.entries[*i].clone())
            };
            if let Some(e) = entry {
                self.queue_parse(&e);
            }
        }
        self.repaint();
    }

    fn familiarity(&self) -> Arc<crate::spoof::Familiarity> {
        lock(&self.cache).familiar.clone()
    }

    fn own_addresses(&self) -> Vec<String> {
        self.accounts
            .iter()
            .map(|a| a.address.trim().to_lowercase())
            .collect()
    }

    fn build_familiarity(&self, entries: &[Entry]) -> crate::spoof::Familiarity {
        let own = self.own_addresses();
        let items: Vec<crate::spoof::HistoryItem> =
            entries.iter().map(|e| history_item(e, &own)).collect();
        let contacts: Vec<String> = lock(&self.contacts)
            .values()
            .map(|c| c.address.clone())
            .collect();
        crate::spoof::Familiarity::build(&items, &contacts)
    }

    fn queue_parse(&self, e: &Entry) {
        if lock(&self.parse_pending).insert(e.id)
            && let Some(tx) = lock(&self.parser).as_ref()
        {
            let _ = tx.send(e.clone());
        }
    }

    fn open_body(
        &self,
        raw: &[u8],
    ) -> (
        display::Body,
        Option<crate::crypt::SmimeVerdict>,
        Option<(bool, String)>,
    ) {
        use crate::crypt::{self, Opened};
        let mut note = None;
        let mut inner: Option<Vec<u8>> = None;
        let opened = crypt::encrypted_kind(raw).map(|_| {
            let store = self.lock_reader();
            crypt::open_encrypted(&store, raw, "")
        });
        match opened.flatten() {
            Some(Opened::Plain(p)) => {
                note = Some((true, "decrypted with an imported key".to_string()));
                inner = Some(crypt::as_entity(&p));
            }
            Some(Opened::Failed(why)) => note = Some((false, format!("could not decrypt: {why}"))),
            None => {}
        }
        let source: &[u8] = inner.as_deref().unwrap_or(raw);
        let mut body = display::parse_body(source);
        let mut smime = None;
        if crypt::signed_smime(source).is_some()
            && let Ok(verdict) = crypt::smime_verify_default(source)
        {
            if body.paragraphs.is_empty()
                && body.html.is_empty()
                && let Some(content) = &verdict.content
            {
                body = display::parse_body(&crypt::as_entity(content));
            }
            smime = Some(verdict);
        }
        (body, smime, note)
    }

    fn parse_one(&self, e: &Entry) {
        let started = std::time::Instant::now();
        self.body_reads.fetch_add(1, Ordering::Relaxed);
        let raw = {
            let store = self.lock_reader();
            StoreSink::new(&store, &self.accounts[e.account].id, true)
                .body(&e.server_folder, e.uid)
                .ok()
                .flatten()
        };
        let Some(raw) = raw else {
            if self.request_body(e) == BodyState::Failed {
                lock(&self.parse_pending).remove(&e.id);
            }
            self.repaint();
            return;
        };
        let read = started.elapsed();
        let (body, smime, decrypt_note) = self.open_body(&raw);
        let parsed = started.elapsed();
        let mut headers = headers::parse_headers(&raw);
        headers.smime = smime;
        headers.decrypt_note = decrypt_note;
        let known: Vec<String> = lock(&self.contacts)
            .values()
            .map(|c| c.address.clone())
            .collect();
        let familiar = self.familiarity();
        headers.spoof = crate::spoof::assess_with(
            &headers::from_name(&headers.all),
            e.sender_address(),
            &known,
            Some(&*familiar),
            e.date,
        );
        let spoofed = started.elapsed();
        headers.pgp = if crate::openpgp::maybe_signed(&raw) {
            crate::openpgp::verify(&raw, &[])
        } else {
            None
        };
        let end = started.elapsed();
        log::debug!(
            "select stage=parse id={} store_read={:?} open_body={:?} headers_spoof={:?} pgp={:?} total={:?}",
            e.id,
            read,
            parsed - read,
            spoofed - parsed,
            end - spoofed,
            end
        );
        let envelope = display::envelope(&raw);
        let message = Message {
            summary: summary(e, now()),
            folder: e.folder.clone(),
            from_address: e.sender_address().to_string(),
            to: e.to(),
            cc: e.cc(),
            sent: display::sent(e.date),
            paragraphs: body.paragraphs,
            html: body.html,
            quoted: body.quoted,
            attachments: body.attachments,
            remote_images: body
                .remote_images
                .or_else(|| display::avatar_host(&headers.all)),
            headers,
            body_state: BodyState::Ready,
            message_id: e.message_id.clone().or(envelope.message_id),
            references: if e.refs.is_empty() {
                envelope.references
            } else {
                e.refs.to_vec()
            },
            to_full: envelope.to,
            cc_full: envelope.cc,
        };
        {
            let mut opened = lock(&self.opened);
            opened.retain(|(i, _)| *i != e.id);
            opened.push((e.id, message));
            if opened.len() > 16 {
                opened.remove(0);
            }
        }
        lock(&self.parse_pending).remove(&e.id);
        self.repaint();
    }

    pub fn repaint(&self) {
        if let Some(ctx) = lock(&self.ctx).as_ref() {
            ctx.request_repaint();
        }
    }

    fn entry_id(&self, index: usize, folder: &str, uid: u32) -> Option<u64> {
        self.with_cache(|c| {
            c.entries
                .iter()
                .find(|e| e.account == index && e.uid == uid && e.server_folder == folder)
                .map(|e| e.id)
        })
    }

    pub fn note_attachments(&self, id: u64, has: bool) {
        lock(&self.known_attachments).insert(id, has);
        self.patch(id, |e| e.attachments = has);
    }

    pub fn is_offline(&self, account: usize) -> bool {
        lock(&self.offline).contains(&account)
    }

    fn set_offline(&self, account: usize, offline: bool) {
        log::info!("account {account} offline={offline}");
        if offline {
            lock(&self.offline).insert(account);
        } else {
            lock(&self.offline).remove(&account);
        }
        self.kick(account);
        self.signal();
    }

    fn kick(&self, account: usize) {
        if let Some(k) = lock(&self.kicks).get(account) {
            let _ = k.send(());
        }
    }

    fn index_of(&self, account: &str) -> Option<usize> {
        self.accounts.iter().position(|a| a.id == account)
    }

    pub fn validity(&self, account: &str, folder: &str) -> Option<u32> {
        let store = self.lock_store();
        StoreSink::new(&store, account, true)
            .sync_token(folder)
            .ok()
            .flatten()
            .map(|t| t.uid_validity)
    }

    pub fn stored_flags(&self, account: &str, folder: &str, uid: u32) -> Option<Flags> {
        let store = self.lock_store();
        StoreSink::new(&store, account, true)
            .summary(folder, uid)
            .ok()
            .flatten()
            .map(|m| m.flags)
    }

    pub fn apply_flags(
        &self,
        account: &str,
        folder: &str,
        uid: u32,
        seen: Option<bool>,
        flagged: Option<bool>,
    ) {
        let store = self.lock_store();
        let mut sink = StoreSink::new(&store, account, true);
        let Ok(Some(m)) = sink.summary(folder, uid) else {
            return;
        };
        let mut flags = m.flags;
        if let Some(s) = seen {
            flags.seen = s;
        }
        if let Some(f) = flagged {
            flags.flagged = f;
        }
        let _ = sink.put_flags(folder, &[(uid, flags)]);
    }

    pub fn folders_of(&self, account: &str) -> Vec<crate::backend::Folder> {
        let store = self.lock_store();
        StoreSink::new(&store, account, true)
            .folders()
            .unwrap_or_default()
    }

    fn outbox_in(store: &Store) -> Vec<(String, Op)> {
        let mut out = Vec::new();
        for key in store.list(OUTBOX).unwrap_or_default() {
            if let Ok(Some(raw)) = store.get(OUTBOX, &key)
                && let Ok(op) = serde_json::from_slice::<Op>(&raw)
            {
                out.push((key, op));
            }
        }
        out
    }

    pub fn outbox(&self, account: &str) -> Vec<(String, Op)> {
        Self::outbox_in(&self.lock_store())
            .into_iter()
            .filter(|(_, op)| op.account() == account)
            .collect()
    }

    pub fn now_secs(&self) -> i64 {
        lock(&self.clock).now()
    }

    pub fn snooze_due(&self, account: &str) -> Vec<Snooze> {
        let clock = lock(&self.clock).clone();
        SnoozeTable::new(&self.lock_store(), &*clock).due(account)
    }

    pub fn next_wake(&self, account: &str) -> Option<i64> {
        let clock = lock(&self.clock).clone();
        SnoozeTable::new(&self.lock_store(), &*clock).next_due(account)
    }

    pub fn forget_snooze(&self, account: &str, key: &str) {
        let _ = self.lock_store().delete(crate::snooze::KIND, key);
        let _ = account;
    }

    pub fn arm_notifications(&self, index: usize) {
        lock(&self.batchers)[index].arm();
    }

    pub fn note_incoming(
        &self,
        index: usize,
        folder: &str,
        validity: u32,
        messages: &[MessageSummary],
    ) {
        let account = &self.accounts[index].id;
        let mut fresh: Vec<&MessageSummary> = messages
            .iter()
            .filter(|m| !m.flags.seen && !m.flags.deleted)
            .collect();
        fresh.sort_by_key(|m| (m.date.unwrap_or(0), m.uid));
        let items: Vec<Incoming> = fresh
            .into_iter()
            .map(|m| Incoming {
                id: stable_id(&format!("r\0{account}\0{folder}\0{validity}\0{}", m.uid)),
                from: m
                    .from
                    .first()
                    .map(display::person)
                    .unwrap_or_default()
                    .into(),
                subject: m.subject.clone().unwrap_or_default(),
            })
            .collect();
        lock(&self.batchers)[index].note(items);
    }

    pub fn flush_notifications(self: &Arc<Self>, index: usize) {
        use chrono::Timelike;
        let prefs = lock(&self.prefs)[index];
        let now = chrono::Local::now();
        let minute = (now.hour() * 60 + now.minute()) as u16;
        let Some(mut notice) = lock(&self.batchers)[index].take(&prefs, minute) else {
            return;
        };
        notice.account = index;
        let Some(notifier) = lock(&self.notifier).clone() else {
            return;
        };
        let shared = self.clone();
        let focus = notice.focus;
        notifier.show(
            notice,
            Box::new(move || {
                *lock(&shared.focus) = Some(focus);
                #[cfg(not(target_os = "android"))]
                crate::background::signal(crate::background::Signal::Open);
                if let Some(ctx) = lock(&shared.ctx).as_ref() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    ctx.request_repaint();
                }
            }),
        );
    }

    pub fn remove_ops(&self, keys: &[String]) {
        let store = self.lock_store();
        for k in keys {
            let _ = store.delete(OUTBOX, k);
        }
        drop(store);
        if !keys.is_empty() {
            self.refresh();
        }
    }

    fn enqueue(&self, store: &Store, op: &Op) -> Result<(), StoreError> {
        self.flush_deferred(store);
        self.put_op(store, op)
    }

    fn put_op(&self, store: &Store, op: &Op) -> Result<(), StoreError> {
        let n = self.seq.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let key = format!("{nanos:030}{n:06}");
        let raw = serde_json::to_vec(op).map_err(backend_err)?;
        store.put(OUTBOX, &key, &raw).map_err(backend_err)
    }

    pub fn enqueue_op(&self, op: &Op) -> Result<(), StoreError> {
        let store = self.lock_store();
        self.enqueue(&store, op)
    }

    pub fn find_stored(
        &self,
        account: &str,
        folder: &str,
        pick: impl Fn(&MessageSummary) -> bool,
    ) -> Option<u32> {
        let store = self.lock_store();
        let sink = StoreSink::new(&store, account, true);
        sink.messages(folder)
            .ok()?
            .into_iter()
            .find(|m| pick(m))
            .map(|m| m.uid)
    }

    fn queue_folder_op(&self, account: usize, op: Op) -> Result<(), StoreError> {
        {
            let store = self.lock_store();
            self.enqueue(&store, &op)?;
        }
        self.user_gen.fetch_add(1, Ordering::SeqCst);
        self.refresh();
        self.kick(account);
        Ok(())
    }

    pub fn outgoing(&self, local: &str, lenient: bool, ignore_hold: bool) -> Outbound {
        let Some((msg, attachments)) = self.local_with_attachments(local) else {
            return Outbound::Gone;
        };
        if !ignore_hold && msg.hold_until_ms > now_ms() {
            return Outbound::Held;
        }
        let Some(account) = self.accounts.iter().find(|a| a.id == msg.account) else {
            return Outbound::Gone;
        };
        Outbound::Ready(OutgoingMessage {
            from: Address {
                name: Some(if account.sender.is_empty() {
                    account.name.clone()
                } else {
                    account.sender.clone()
                }),
                address: account.address.clone(),
            },
            to: recipients(&msg.to, lenient),
            cc: recipients(&msg.cc, lenient),
            bcc: recipients(&msg.bcc, lenient),
            subject: msg.subject,
            body: msg.body,
            in_reply_to: msg.in_reply_to,
            references: msg.references,
            message_id: msg.message_id,
            html_alternative: self.send_html.load(Ordering::Relaxed),
            agent: msg.agent && msg.folder == ms::Folder::Drafts.name(),
            attachments,
        })
    }

    fn write_local(
        &self,
        key: &str,
        account: &str,
        folder: ms::Folder,
        message: &Outgoing,
        message_id: Option<String>,
        hold: Duration,
    ) -> Result<LocalMsg, StoreError> {
        let message_id = message_id
            .or_else(|| message.message_id.clone())
            .or_else(|| {
                self.accounts
                    .get(message.account)
                    .map(|a| fresh_message_id(&a.address))
            });
        let attachments = message
            .attachments
            .iter()
            .map(|a| AttMeta {
                name: a.name.clone(),
                mime: a.mime.clone(),
                size: a.data.len(),
                cid: a.cid.clone(),
            })
            .collect();
        let msg = LocalMsg {
            account: account.to_string(),
            folder: folder.name().to_string(),
            to: message.to.clone(),
            cc: message.cc.clone(),
            subject: message.subject.clone(),
            body: message.body.clone(),
            date: now(),
            attachments,
            in_reply_to: message.in_reply_to.clone(),
            references: message.references.clone(),
            message_id,
            hold_until_ms: if hold.is_zero() {
                0
            } else {
                now_ms() + hold.as_millis() as i64
            },
            rev: self.seq.fetch_add(1, Ordering::SeqCst) + 1,
            dirty: true,
            sent_ok: false,
            bcc: message.bcc.clone(),
            agent: message.agent,
            send_error: None,
        };
        let store = self.lock_store();
        store
            .delete_prefix(ATTACH, &format!("{key}\0"))
            .map_err(backend_err)?;
        for (n, a) in message.attachments.iter().enumerate() {
            store
                .put(ATTACH, &attachment_key(key, n), &a.data)
                .map_err(backend_err)?;
        }
        store
            .put(LOCAL, key, &serde_json::to_vec(&msg).map_err(backend_err)?)
            .map_err(backend_err)?;
        Ok(msg)
    }

    fn local_entry(
        &self,
        id: u64,
        index: usize,
        folder: ms::Folder,
        key: &str,
        msg: &LocalMsg,
    ) -> Entry {
        Entry {
            id,
            account: index,
            folder,
            server_folder: String::new(),
            uid: 0,
            validity: 0,
            local: Some(key.to_string()),
            letter: letter::Letter::new(letter::Text {
                from: vec![Address {
                    name: Some("me".into()),
                    address: self.accounts[index].address.clone(),
                }],
                to: display::local_addresses(&msg.to),
                cc: display::local_addresses(&msg.cc),
                bcc: Vec::new(),
                subject: msg.subject.clone(),
                message_id: msg.message_id.clone(),
                refs: msg.references.clone(),
                to_key: Some(format!("{} {}", msg.to, msg.cc)),
                cc_stands_in: false,
            }),
            date: msg.date,
            unread: false,
            flagged: false,
            labels: Vec::new(),
            attachments: !msg.attachments.is_empty(),
            thread: id,
            head: true,
            count: 1,
            thread_unread: false,
            thread_flagged: false,
            wake: None,
            send_error: msg.send_error.clone(),
        }
    }

    fn remove_entry(&self, id: u64) {
        let mut guard = lock(&self.cache);
        let cache = Arc::make_mut(&mut guard);
        cache.entries.retain(|e| e.id != id);
        cache.index();
    }

    fn local_outgoing(&self, local: &str, index: usize) -> Option<Outgoing> {
        let (msg, attachments) = self.local_with_attachments(local)?;
        Some(Outgoing {
            account: index,
            to: msg.to,
            cc: msg.cc,
            subject: msg.subject,
            body: msg.body,
            attachments,
            in_reply_to: msg.in_reply_to,
            references: msg.references,
            message_id: msg.message_id,
            bcc: msg.bcc,
            agent: msg.agent,
        })
    }

    fn local_with_attachments(&self, local: &str) -> Option<(LocalMsg, Vec<Attachment>)> {
        let store = self.lock_reader();
        let raw = store.get(LOCAL, local).ok().flatten()?;
        let msg: LocalMsg = serde_json::from_slice(&raw).ok()?;
        let mut attachments = Vec::new();
        for (n, meta) in msg.attachments.iter().enumerate() {
            let data = store
                .get(ATTACH, &attachment_key(local, n))
                .ok()
                .flatten()?;
            attachments.push(Attachment {
                name: meta.name.clone(),
                mime: meta.mime.clone(),
                data: data.to_vec(),
                cid: meta.cid.clone(),
            });
        }
        Some((msg, attachments))
    }

    pub fn is_held(&self, local: &str) -> bool {
        self.local_with_attachments_meta(local)
            .is_some_and(|m| m.hold_until_ms > now_ms() && !m.sent_ok)
    }

    pub fn already_sent(&self, local: &str) -> bool {
        self.local_with_attachments_meta(local)
            .is_some_and(|m| m.sent_ok)
    }

    fn local_with_attachments_meta(&self, local: &str) -> Option<LocalMsg> {
        let store = self.lock_store();
        let raw = store.get(LOCAL, local).ok().flatten()?;
        serde_json::from_slice(&raw).ok()
    }

    pub fn local_rev(&self, local: &str) -> Option<u64> {
        let store = self.lock_store();
        let raw = store.get(LOCAL, local).ok().flatten()?;
        serde_json::from_slice::<LocalMsg>(&raw).ok().map(|m| m.rev)
    }

    pub fn drop_local(&self, local: &str, id: u64) {
        {
            let store = self.lock_store();
            for (k, op) in Self::outbox_in(&store) {
                if matches!(&op, Op::Send { local: l, .. } if l == local) {
                    let _ = store.delete(OUTBOX, &k);
                }
            }
            let _ = store.delete(LOCAL, local);
            let _ = store.delete_prefix(ATTACH, &format!("{local}\0"));
        }
        self.user_gen.fetch_add(1, Ordering::SeqCst);
        self.remove_entry(id);
        self.refresh();
    }

    pub fn mark_send_failed(&self, key: &str, local: &str, reason: &str) {
        {
            let store = self.lock_store();
            let Some(raw) = store.get(LOCAL, local).ok().flatten() else {
                return;
            };
            let Ok(mut msg) = serde_json::from_slice::<LocalMsg>(&raw) else {
                return;
            };
            msg.send_error = Some(reason.to_string());
            if let Ok(raw) = serde_json::to_vec(&msg) {
                let _ = store.put(LOCAL, local, &raw);
            }
            let _ = store.delete(OUTBOX, key);
        }
        self.patch(stable_id(&format!("l\0{local}")), |e| {
            e.send_error = Some(reason.to_string())
        });
        self.user_gen.fetch_add(1, Ordering::SeqCst);
        self.refresh();
    }

    pub fn mark_pushed(&self, local: &str, rev: u64) {
        let store = self.lock_store();
        let Some(raw) = store.get(LOCAL, local).ok().flatten() else {
            return;
        };
        let Ok(mut msg) = serde_json::from_slice::<LocalMsg>(&raw) else {
            return;
        };
        if msg.rev == rev {
            msg.dirty = false;
            if let Ok(raw) = serde_json::to_vec(&msg) {
                let _ = store.put(LOCAL, local, &raw);
            }
        }
    }

    pub fn mark_sent(&self, local: &str, message: &OutgoingMessage) {
        {
            let store = self.lock_store();
            if let Some(raw) = store.get(LOCAL, local).ok().flatten()
                && let Ok(mut msg) = serde_json::from_slice::<LocalMsg>(&raw)
            {
                msg.sent_ok = true;
                msg.dirty = false;
                if let Ok(raw) = serde_json::to_vec(&msg) {
                    let _ = store.put(LOCAL, local, &raw);
                }
            }
        }
        for a in message.to.iter().chain(&message.cc).chain(&message.bcc) {
            self.remember_contact(&a.address, a.name.as_deref().unwrap_or_default());
        }
        self.refresh();
    }

    pub fn remember_contact(&self, address: &str, name: &str) {
        let key = address.trim().to_lowercase();
        if key.is_empty() {
            return;
        }
        let record = {
            let mut contacts = lock(&self.contacts);
            let r = contacts
                .entry(key.clone())
                .or_insert_with(|| ContactRecord {
                    name: name.to_string(),
                    address: address.trim().to_string(),
                    count: 0,
                    last: 0,
                });
            if !name.trim().is_empty() {
                r.name = name.trim().to_string();
            }
            r.count += 1;
            r.last = now();
            r.clone()
        };
        if let Err(e) = save_contact(&self.lock_store(), &record) {
            log::error!("contact not saved: {e:?}");
        }
        Arc::make_mut(&mut Arc::make_mut(&mut lock(&self.cache)).familiar).add_contact(&key);
    }

    pub fn drafts_folder(&self, account: &str) -> String {
        self.server_name(account, &ms::Folder::Drafts)
    }

    pub fn server_name(&self, account: &str, folder: &ms::Folder) -> String {
        server_folder(&self.folders_of(account), folder)
            .unwrap_or_else(|| default_name(folder).to_string())
    }

    pub fn local_folder(&self, local: &str) -> Option<ms::Folder> {
        self.local_with_attachments_meta(local)
            .and_then(|m| folder_from_name(&m.folder))
    }

    pub fn sent_folder(&self, account: &str) -> String {
        server_folder(&self.folders_of(account), &ms::Folder::Sent)
            .unwrap_or_else(|| default_name(&ms::Folder::Sent).to_string())
    }

    fn write_or_defer(&self, write: FlagWrite) {
        let mut queue = lock(&self.deferred);
        if queue.is_empty()
            && let Ok(store) = self.store.try_lock()
            && store
                .without_waiting(|| self.write_flags(&store, &write))
                .is_ok()
        {
            drop(store);
            self.kick(write.index);
            return;
        }
        queue.push_back(write);
        self.deferred_wake.notify_all();
    }

    fn flush_deferred(&self, store: &Store) {
        let mut queue = lock(&self.deferred);
        while let Some(write) = queue.front() {
            if let Err(e) = self.write_flags(store, write) {
                log::error!("a read or flag mark was not saved: {e:?}");
                return;
            }
            queue.pop_front();
        }
    }

    fn write_flags(&self, store: &Store, write: &FlagWrite) -> Result<(), StoreError> {
        let mut sink = StoreSink::new(store, &write.account, true);
        let found = sink
            .summary(&write.folder, write.uid)
            .map_err(backend_err)?;
        let Some(base) = found.map(|m| m.flags) else {
            return Ok(());
        };
        if write.server {
            let uid_validity = sink
                .sync_token(&write.folder)
                .map_err(backend_err)?
                .map_or(write.validity, |t| t.uid_validity);
            return self.put_op(
                store,
                &Op::Flags {
                    account: write.account.clone(),
                    folder: write.folder.clone(),
                    uid: write.uid,
                    uid_validity,
                    seen: write.seen,
                    flagged: write.flagged,
                    base_seen: base.seen,
                    base_flagged: base.flagged,
                },
            );
        }
        let mut flags = base;
        flags.seen = write.seen.unwrap_or(flags.seen);
        flags.flagged = write.flagged.unwrap_or(flags.flagged);
        sink.put_flags(&write.folder, &[(write.uid, flags)])
            .map(|_| ())
            .map_err(backend_err)
    }

    fn build(&self, quick: bool, mirror: &mut mirror::Mirror) -> Cache {
        if !quick {
            let read = mirror.catch_up(&self.store);
            self.messages_read.fetch_add(read, Ordering::Relaxed);
        }
        let unwritten: Vec<FlagWrite> = lock(&self.deferred).iter().cloned().collect();
        let mut ops = Self::outbox_in(&self.lock_store());
        ops.extend(unwritten.into_iter().map(|w| {
            let op = Op::Flags {
                account: w.account,
                folder: w.folder,
                uid: w.uid,
                uid_validity: w.validity,
                seen: w.seen,
                flagged: w.flagged,
                base_seen: false,
                base_flagged: false,
            };
            (String::new(), op)
        }));
        let known = lock(&self.known_attachments).clone();
        let mut cache = Cache::default();
        let mut server_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let local_drafts: std::collections::HashSet<String> = {
            let store = self.lock_store();
            store
                .list(LOCAL)
                .unwrap_or_default()
                .iter()
                .filter_map(|k| store.get(LOCAL, k).ok().flatten())
                .filter_map(|r| serde_json::from_slice::<LocalMsg>(&r).ok())
                .filter(|m| {
                    (m.folder == ms::Folder::Drafts.name() || m.folder == ms::Folder::Trash.name())
                        && m.dirty
                })
                .filter_map(|m| m.message_id.map(|id| id.to_lowercase()))
                .collect()
        };
        for (index, account) in self.accounts.iter().enumerate() {
            let stored = {
                let store = self.lock_store();
                StoreSink::new(&store, &account.id, true)
                    .folders()
                    .unwrap_or_default()
            };
            let account_ops: Vec<&Op> = ops
                .iter()
                .map(|(_, op)| op)
                .filter(|op| op.account() == account.id)
                .collect();
            let shown_folders = with_pending(stored, &account_ops);
            let folders: Vec<Remote> = shown_folders.iter().map(|(_, f)| f.clone()).collect();
            cache.shape.extend(tree_shape(index, &folders));
            cache
                .roles
                .extend(folders.iter().filter_map(ui_folder).map(|f| (index, f)));
            let mut pending: HashMap<(String, u32), String> = HashMap::new();
            let mut dropped: std::collections::HashSet<(String, u32)> =
                std::collections::HashSet::new();
            let mut flag_ops: HashMap<(String, u32), (Option<bool>, Option<bool>)> = HashMap::new();
            for (_, op) in &ops {
                if let Op::Flags {
                    account: a,
                    folder,
                    uid,
                    seen,
                    flagged,
                    ..
                } = op
                    && *a == account.id
                {
                    let e = flag_ops.entry((folder.clone(), *uid)).or_default();
                    e.0 = seen.or(e.0);
                    e.1 = flagged.or(e.1);
                }
            }
            {
                let store = self.lock_store();
                let prefix = format!("{}\0", account.id);
                for key in store.list_prefix(LOCAL_MOVE, &prefix).unwrap_or_default() {
                    let Some((folder, uid)) = key[prefix.len()..].split_once('\0') else {
                        continue;
                    };
                    let Ok(uid) = uid.parse::<u32>() else {
                        continue;
                    };
                    if let Some(to) = store.get(LOCAL_MOVE, &key).ok().flatten() {
                        pending.insert(
                            (folder.to_string(), uid),
                            String::from_utf8_lossy(&to).into_owned(),
                        );
                    }
                }
            }
            for (_, op) in &ops {
                match op {
                    Op::FlagsSet {
                        account: a,
                        folder,
                        uids,
                        seen,
                        flagged,
                        ..
                    } if *a == account.id => {
                        for uid in uids {
                            let e = flag_ops.entry((folder.clone(), *uid)).or_default();
                            e.0 = seen.or(e.0);
                            e.1 = flagged.or(e.1);
                        }
                    }
                    Op::MoveSet {
                        account: a,
                        folder,
                        uids,
                        to,
                        ..
                    } if *a == account.id => {
                        for uid in uids {
                            pending.insert((folder.clone(), *uid), to.clone());
                        }
                    }
                    Op::DeleteSet {
                        account: a,
                        folder,
                        uids,
                        ..
                    } if *a == account.id => {
                        for uid in uids {
                            dropped.insert((folder.clone(), *uid));
                        }
                    }
                    Op::Move {
                        account: a,
                        folder,
                        uid,
                        to,
                        ..
                    } if *a == account.id => {
                        pending.insert((folder.clone(), *uid), to.clone());
                    }
                    Op::Wake {
                        account: a,
                        folder,
                        uid,
                        to,
                        ..
                    } if *a == account.id => {
                        pending.insert((folder.clone(), *uid), to.clone());
                        flag_ops.entry((folder.clone(), *uid)).or_default().0 = Some(false);
                    }
                    _ => {}
                }
            }
            let wakes = {
                let clock = lock(&self.clock).clone();
                SnoozeTable::new(&self.lock_store(), &*clock).wake_times(&account.id)
            };
            for (stored_name, folder) in shown_folders.iter().filter(|(_, f)| f.selectable) {
                let Some(stored_name) = stored_name else {
                    continue;
                };
                let ui = ui_folder(folder)
                    .unwrap_or_else(|| ms::Folder::Other(index, folder.name.clone()));
                let validity = {
                    let store = self.lock_store();
                    StoreSink::new(&store, &account.id, true)
                        .sync_token(stored_name)
                        .ok()
                        .flatten()
                        .map(|t| t.uid_validity)
                        .unwrap_or(0)
                };
                cache
                    .validity
                    .insert((index, folder.name.clone()), validity);
                {
                    let newest = if quick {
                        let store = self.lock_store();
                        StoreSink::new(&store, &account.id, true)
                            .newest_page(stored_name, None, QUICK_PAGE)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(_, m)| letter::Stored::from(m))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let (prefix, read) = if quick {
                        (String::new(), newest.len() as u64)
                    } else {
                        mirror.load(&self.store, &account.id, stored_name)
                    };
                    self.messages_read.fetch_add(read, Ordering::Relaxed);
                    for m in newest.into_iter().chain(mirror.folder(&prefix).cloned()) {
                        if m.deleted || dropped.contains(&(stored_name.clone(), m.uid)) {
                            continue;
                        }
                        if ui == ms::Folder::Drafts
                            && m.letter
                                .message_id
                                .as_ref()
                                .is_some_and(|id| local_drafts.contains(&id.to_lowercase()))
                        {
                            continue;
                        }
                        let id = stable_id(&format!(
                            "r\0{}\0{}\0{}\0{}",
                            account.id, stored_name, validity, m.uid
                        ));
                        let shown = pending
                            .get(&(stored_name.clone(), m.uid))
                            .map(|to| folder_for(index, &folders, to))
                            .unwrap_or_else(|| ui.clone());
                        let attachments = known.get(&id).copied().unwrap_or(false);
                        let wake = (shown == ms::Folder::Snoozed)
                            .then(|| {
                                wakes
                                    .get(&key_of(
                                        &account.id,
                                        m.letter.message_id.as_deref(),
                                        m.date,
                                        &m.letter.subject,
                                    ))
                                    .copied()
                            })
                            .flatten();
                        for a in m.letter.seen_people() {
                            note_seen(&mut cache.seen, a);
                        }
                        if let Some(id) = &m.letter.message_id {
                            server_ids.insert(id.to_lowercase());
                        }
                        cache.entries.push(Entry {
                            id,
                            account: index,
                            folder: shown,
                            server_folder: stored_name.clone(),
                            uid: m.uid,
                            validity,
                            local: None,
                            date: m.date,
                            unread: flag_ops
                                .get(&(stored_name.clone(), m.uid))
                                .and_then(|f| f.0)
                                .map(|s| !s)
                                .unwrap_or(!m.seen),
                            flagged: flag_ops
                                .get(&(stored_name.clone(), m.uid))
                                .and_then(|f| f.1)
                                .unwrap_or(m.flagged),
                            labels: m.labels,
                            letter: m.letter,
                            attachments,
                            thread: id,
                            head: true,
                            count: 1,
                            thread_unread: false,
                            thread_flagged: false,
                            wake,
                            send_error: None,
                        });
                    }
                }
            }
        }
        let store = self.lock_store();
        for key in store.list(LOCAL).unwrap_or_default() {
            let Some(raw) = store.get(LOCAL, &key).ok().flatten() else {
                continue;
            };
            let Ok(msg) = serde_json::from_slice::<LocalMsg>(&raw) else {
                continue;
            };
            let Some(index) = self.index_of(&msg.account) else {
                continue;
            };
            let Some(folder) = folder_from_name(&msg.folder) else {
                continue;
            };
            let on_server = msg
                .message_id
                .as_ref()
                .is_some_and(|id| server_ids.contains(&id.to_lowercase()));
            if on_server
                && (msg.sent_ok
                    || (matches!(folder, ms::Folder::Drafts | ms::Folder::Trash) && !msg.dirty))
            {
                if !quick {
                    let _ = store.delete(LOCAL, &key);
                    let _ = store.delete_prefix(ATTACH, &format!("{key}\0"));
                }
                continue;
            }
            let local_id = stable_id(&format!("l\0{key}"));
            cache
                .entries
                .push(self.local_entry(local_id, index, folder, &key, &msg));
        }
        drop(store);
        let hook = lock(&self.build_hook).clone();
        if let Some(hook) = hook {
            hook();
        }
        let inputs: Vec<threads::Input> = cache
            .entries
            .iter()
            .map(|e| threads::Input {
                message_id: e.message_id.as_deref(),
                refs: &e.refs,
                subject: &e.subject,
                date: e.date,
            })
            .collect();
        let ids: Vec<u64> = cache.entries.iter().map(|e| e.id).collect();
        let assigned = threads::assign(&inputs, &ids);
        drop(inputs);
        for (e, t) in cache.entries.iter_mut().zip(assigned) {
            e.thread = t;
        }
        for (key, c) in lock(&self.contacts).iter() {
            note_seen_n(&mut cache.seen, &c.name, &c.address, c.count + 1);
            let _ = key;
        }
        cache
            .entries
            .sort_by(|a, b| b.date.cmp(&a.date).then(b.id.cmp(&a.id)));
        cache.familiar = Arc::new(self.build_familiarity(&cache.entries));
        cache.index();
        cache
    }

    fn with_cache<T>(&self, f: impl FnOnce(&Cache) -> T) -> T {
        let cache = lock(&self.cache).clone();
        f(&cache)
    }
}

fn quiet_left(shared: &Shared, user_seen: u64) -> Option<Duration> {
    if shared.action_waits_for_build() || shared.user_gen.load(Ordering::SeqCst) != user_seen {
        return None;
    }
    let pending = lock(&shared.pending);
    let p = pending.as_ref()?;
    let quiet = QUIET.saturating_sub(p.last.elapsed());
    let starved = STARVATION.saturating_sub(p.first.elapsed());
    Some(quiet.min(starved)).filter(|d| !d.is_zero())
}

fn builder(shared: Arc<Shared>) {
    let mut seen = 0;
    let mut first = true;
    let mut owe_full = false;
    let mut user_seen = 0;
    let mut mirror = mirror::Mirror::default();
    let log = std::env::var_os("MAILBENCH_BUILD_LOG").is_some_and(|v| v == "1");
    let mut window = (std::time::Instant::now(), 0u32);
    while !shared.stop.load(Ordering::Relaxed) {
        later::run_due(&shared);
        let generation = shared.generation.load(Ordering::SeqCst);
        if generation == seen {
            let guard = lock(&shared.wake_lock);
            let _ = shared.wake.wait_timeout(guard, Duration::from_millis(250));
            continue;
        }
        if !first && !owe_full && lock(&shared.pending).is_none() {
            seen = generation;
            shared.built.store(generation, Ordering::SeqCst);
            continue;
        }
        if !first && let Some(wait) = quiet_left(&shared, user_seen) {
            let guard = lock(&shared.wake_lock);
            let _ = shared.wake.wait_timeout(guard, wait);
            continue;
        }
        let user = shared.user_gen.load(Ordering::SeqCst);
        let was_first = first;
        let read_before = shared.messages_read.load(Ordering::Relaxed);
        let reason = lock(&shared.pending).take().map(|p| p.reason);
        let started = std::time::Instant::now();
        let fresh = Arc::new(shared.build(first, &mut mirror));
        shared.builds.fetch_add(1, Ordering::SeqCst);
        log::debug!(
            "select stage=cache_build took={:?} full={} messages_read={}",
            started.elapsed(),
            was_first,
            shared.messages_read.load(Ordering::Relaxed) - read_before
        );
        if log {
            if window.0.elapsed() >= Duration::from_secs(60) {
                window = (std::time::Instant::now(), 0);
            }
            window.1 += 1;
            log::debug!(
                "mailbench build #{} in window {} took {:?} reason {}",
                shared.builds.load(Ordering::SeqCst),
                window.1,
                started.elapsed(),
                reason
                    .map(|r| format!("{}:{}", r.file(), r.line()))
                    .unwrap_or_else(|| "initial".into())
            );
        }
        {
            let mut current = lock(&shared.cache);
            if shared.user_gen.load(Ordering::SeqCst) != user {
                drop(current);
                shared.refresh();
                continue;
            }
            *current = fresh;
        }
        user_seen = user;
        if !first {
            seen = generation;
            shared.built.store(generation, Ordering::SeqCst);
        }
        first = false;
        owe_full = was_first;
        if let Some(ctx) = lock(&shared.ctx).as_ref() {
            ctx.request_repaint();
        }
    }
}

pub fn purge_account(store: &Store, account: &str) -> Result<(), StoreError> {
    StoreSink::purge(store, account).map_err(backend_err)?;
    for (key, op) in Shared::outbox_in(store) {
        if op.account() == account {
            let _ = store.delete(OUTBOX, &key);
        }
    }
    for key in store.list(LOCAL).unwrap_or_default() {
        let raw = store.get(LOCAL, &key).ok().flatten();
        if let Some(msg) = raw.and_then(|r| serde_json::from_slice::<LocalMsg>(&r).ok())
            && msg.account == account
        {
            let _ = store.delete(LOCAL, &key);
        }
    }
    Ok(())
}

pub struct RealStore {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

pub fn hold_queued_sends(store: &Store, reason: &str) -> Result<usize, crate::store::StoreError> {
    let mut held = 0;
    for (key, op) in Shared::outbox_in(store) {
        let Op::Send { local, .. } = op else { continue };
        if let Some(raw) = store.get(LOCAL, &local)?
            && let Ok(mut msg) = serde_json::from_slice::<LocalMsg>(&raw)
            && !msg.sent_ok
        {
            msg.send_error = Some(reason.to_string());
            if let Ok(raw) = serde_json::to_vec(&msg) {
                store.put(LOCAL, &local, &raw)?;
                held += 1;
            }
        }
        store.delete(OUTBOX, &key)?;
    }
    Ok(held)
}

fn summary(e: &Entry, now: i64) -> Summary {
    summary_from(e, now, false)
}

fn summary_from(e: &Entry, now: i64, remote: bool) -> Summary {
    Summary {
        remote,
        id: MessageId(e.id),
        from: e.sender().to_string(),
        subject: e.subject.clone(),
        when: match (&e.folder, e.wake) {
            (ms::Folder::Snoozed, Some(at)) => display::wake(at),
            _ => display::when(e.date, now),
        },
        unread: e.unread,
        flagged: e.flagged,
        new: e.unread,
        attachments: e.attachments,
        account: e.account,
        thread: e.count,
        date: Some(e.date).filter(|d| *d > 0),
        send_error: e.send_error.clone(),
    }
}

fn row(e: &Entry, now: i64, remote: bool) -> Summary {
    Summary {
        unread: e.thread_unread,
        new: e.thread_unread,
        flagged: e.thread_flagged,
        ..summary_from(e, now, remote)
    }
}

impl RealStore {
    pub fn open(store: Store, accounts: Vec<AccountSetup>) -> RealStore {
        let metas = accounts
            .iter()
            .map(|a| AccountMeta {
                id: a.id.clone(),
                name: a.name.clone(),
                address: a.address.clone(),
                sender: a.sender.clone(),
                recipient_check: a.backend.recipient_check(),
            })
            .collect::<Vec<_>>();
        let reader = store
            .try_clone()
            .inspect_err(|e| log::error!("no second store connection, reads will wait: {e:?}"))
            .ok()
            .map(Mutex::new);
        let shared = Arc::new(Shared {
            reader,
            store: Mutex::new(store),
            states: Mutex::new(vec![(SyncState::Syncing, None); metas.len()]),
            synced_at: Mutex::new(vec![None; metas.len()]),
            accounts: metas,
            ctx: Mutex::new(None),
            stop: AtomicBool::new(false),
            generation: AtomicU64::new(1),
            cycles: AtomicU64::new(0),
            user_gen: AtomicU64::new(0),
            body_reads: AtomicU64::new(0),
            messages_read: AtomicU64::new(0),
            later: Mutex::new(Vec::new()),
            cache: Mutex::new(Arc::new(Cache::default())),
            known_attachments: Mutex::new(HashMap::new()),
            fetch_state: Mutex::new(HashMap::new()),
            opened: Mutex::new(Vec::new()),
            parse_pending: Mutex::new(std::collections::HashSet::new()),
            parser: Mutex::new(None),
            fetchers: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            wake_lock: Mutex::new(()),
            seq: AtomicU64::new(0),
            kicks: Mutex::new(Vec::new()),
            offline: Default::default(),
            searchers: Mutex::new(Vec::new()),
            search: Mutex::new(search::SearchState::default()),
            search_tx: Mutex::new(None),
            index_epoch: AtomicU64::new(0),
            policies: Mutex::new(vec![Default::default(); accounts.len()]),
            body_policy: Mutex::new(Default::default()),
            send_html: std::sync::atomic::AtomicBool::new(true),
            sync_opts: Mutex::new(vec![Default::default(); accounts.len()]),
            progress: Mutex::new(vec![None; accounts.len()]),
            backfill_wake: Mutex::new(Vec::new()),
            contacts: Mutex::new(HashMap::new()),
            hold: Mutex::new(DEFAULT_HOLD),
            signatures: Mutex::new(HashMap::new()),
            caps: Mutex::new(vec![None; accounts.len()]),
            clock: Mutex::new(Arc::new(SystemClock)),
            prefs: Mutex::new(vec![NotifyPrefs::default(); accounts.len()]),
            batchers: Mutex::new((0..accounts.len()).map(|_| Batcher::default()).collect()),
            notifier: Mutex::new(None),
            focus: Mutex::new(None),
            built: AtomicU64::new(0),
            builds: AtomicU64::new(0),
            pending: Mutex::new(None),
            pictures: Mutex::new(vec![None; accounts.len()]),
            avatars: Default::default(),
            build_hook: Mutex::new(None),
            deferred: Mutex::default(),
            deferred_wake: Condvar::new(),
        });
        match load_contacts(&shared.lock_store()) {
            Ok(found) => *lock(&shared.contacts) = found,
            Err(e) => log::error!("contacts not loaded: {e:?}"),
        }
        let mut threads = Vec::new();
        let mut tasks = Vec::new();
        let background = shared.clone();
        threads.push(std::thread::spawn(move || builder(background)));
        let writer = shared.clone();
        threads.push(std::thread::spawn(move || flag_writer(writer)));
        let (parse_tx, parse_rx) = channel();
        *lock(&shared.parser) = Some(parse_tx);
        let parsing = shared.clone();
        threads.push(std::thread::spawn(move || {
            while let Ok(first) = parse_rx.recv() {
                let mut batch = vec![first];
                batch.extend(parse_rx.try_iter());
                for e in batch.into_iter().rev() {
                    if parsing.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    parsing.parse_one(&e);
                }
            }
        }));
        let (job_tx, job_rx) = channel();
        *lock(&shared.search_tx) = Some(job_tx);
        let searching = shared.clone();
        threads.push(std::thread::spawn(move || search::serve(searching, job_rx)));
        for (index, setup) in accounts.into_iter().enumerate() {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            lock(&shared.kicks).push(tx);
            let (fetch_tx, fetch_rx) = tokio::sync::mpsc::unbounded_channel();
            lock(&shared.fetchers).push(fetch_tx);
            let wake = Arc::new(tokio::sync::Notify::new());
            lock(&shared.backfill_wake).push(wake.clone());
            if let Some(reader) = setup.backend.fork() {
                tasks.push(crate::runtime::spawn(worker::serve_fetches(
                    shared.clone(),
                    index,
                    reader,
                    fetch_rx,
                )));
            }
            let (remote_tx, remote_rx) = tokio::sync::mpsc::unbounded_channel();
            lock(&shared.searchers).push(remote_tx);
            if let Some(seeker) = setup.backend.fork() {
                tasks.push(crate::runtime::spawn(worker::serve_searches(
                    shared.clone(),
                    index,
                    seeker,
                    remote_rx,
                )));
            }
            if let Some(filler) = setup.backend.fork() {
                tasks.push(crate::runtime::spawn(backfill::run(
                    shared.clone(),
                    index,
                    filler,
                    wake,
                )));
            }
            tasks.push(crate::runtime::spawn(worker::run(
                shared.clone(),
                index,
                setup.backend,
                rx,
            )));
        }
        RealStore {
            shared,
            threads,
            tasks,
        }
    }

    pub fn set_backfill(&self, account: &str, policy: crate::search::BackfillPolicy) {
        let Some(i) = self.shared.index_of(account) else {
            return;
        };
        lock(&self.shared.policies)[i] = policy;
        if let Some(w) = lock(&self.shared.backfill_wake).get(i) {
            w.notify_one();
        }
    }

    pub fn set_body_policy(&self, policy: crate::prefs::BodyPolicy) {
        *lock(&self.shared.body_policy) = policy;
    }

    pub fn set_sync_options(&self, account: &str, options: crate::accounts::SyncOptions) {
        let Some(i) = self.shared.index_of(account) else {
            return;
        };
        lock(&self.shared.sync_opts)[i] = options;
        self.shared.kick(i);
    }

    pub fn attach(&self, ctx: &egui::Context) {
        *lock(&self.shared.ctx) = Some(ctx.clone());
        self.shared.avatars.attach(ctx);
        ctx.request_repaint();
    }

    pub fn set_avatar_fetcher(&self, fetcher: crate::avatar::Fetcher) {
        self.shared.avatars.set_fetcher(fetcher);
    }

    pub fn set_signature(&self, account: &str, signature: &str) {
        lock(&self.shared.signatures).insert(account.to_string(), signature.to_string());
        self.shared.repaint();
    }

    pub fn set_notify(&self, account: &str, prefs: NotifyPrefs) {
        let Some(i) = self.shared.index_of(account) else {
            return;
        };
        lock(&self.shared.prefs)[i] = prefs;
    }

    pub fn set_notifier(&self, notifier: Arc<dyn Notifier>) {
        *lock(&self.shared.notifier) = Some(notifier);
    }

    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        *lock(&self.shared.clock) = clock;
        self.sync_now();
    }

    pub fn sent_drafts(&self, account: usize) -> Vec<String> {
        self.shared.with_cache(|c| worker::sent_drafts(c, account))
    }

    pub fn set_send_hold(&self, hold: Duration) {
        *lock(&self.shared.hold) = hold;
    }

    pub fn import_contacts(
        &self,
        entries: &[crate::thunderbird::Entry],
    ) -> crate::store::Result<(usize, usize)> {
        let store = self.shared.lock_store();
        let mut contacts = lock(&self.shared.contacts);
        let mut added = BTreeSet::new();
        let mut updated = BTreeSet::new();
        for entry in entries {
            let key = entry.address.to_lowercase();
            let old = contacts.get(&key);
            let mut record = old.cloned().unwrap_or_else(|| ContactRecord {
                name: String::new(),
                address: entry.address.clone(),
                count: 0,
                last: 0,
            });
            if record.name.is_empty() {
                record.name.clone_from(&entry.name);
            }
            record.count = record.count.max(entry.popularity);
            if old.is_some_and(|o| o.name == record.name && o.count == record.count) {
                continue;
            }
            if old.is_none() {
                added.insert(key.clone());
            } else if !added.contains(&key) {
                updated.insert(key.clone());
            }
            save_contact(&store, &record)?;
            contacts.insert(key, record);
        }
        Ok((added.len(), updated.len()))
    }

    #[doc(hidden)]
    pub fn builds(&self) -> u64 {
        self.shared.builds.load(Ordering::SeqCst)
    }

    #[doc(hidden)]
    pub fn occupy_store(
        &self,
        release: std::sync::mpsc::Receiver<()>,
        limit: Duration,
    ) -> JoinHandle<bool> {
        let shared = self.shared.clone();
        let (held_tx, held) = channel();
        let holder = std::thread::spawn(move || {
            let _store = shared.lock_store();
            let _ = held_tx.send(());
            release.recv_timeout(limit).is_ok()
        });
        let _ = held.recv();
        holder
    }

    #[doc(hidden)]
    pub fn request_rebuild(&self) {
        self.shared.refresh();
    }

    #[doc(hidden)]
    pub fn bump_handle(&self) -> Arc<dyn Fn() + Send + Sync> {
        let shared = self.shared.clone();
        Arc::new(move || {
            shared.user_gen.fetch_add(1, Ordering::SeqCst);
            shared.refresh();
        })
    }

    #[doc(hidden)]
    pub fn on_build(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.build_hook) = Some(hook);
    }

    pub fn pending(&self) -> usize {
        let unwritten = lock(&self.shared.deferred).len() + lock(&self.shared.later).len();
        unwritten + Shared::outbox_in(&self.shared.lock_store()).len()
    }

    pub fn failed_sends(&self) -> usize {
        MailStore::failed_sends(self)
    }

    pub fn sync_now(&self) {
        for i in 0..self.shared.accounts.len() {
            self.shared.kick(i);
        }
    }

    pub fn sync_cycles(&self) -> u64 {
        self.shared.cycles.load(Ordering::SeqCst)
    }

    pub fn settled(&self) -> bool {
        let idle = lock(&self.shared.states)
            .iter()
            .all(|(s, _)| *s != SyncState::Syncing);
        idle && self.shared.built.load(Ordering::SeqCst)
            >= self.shared.generation.load(Ordering::SeqCst)
    }

    pub fn messages_read(&self) -> u64 {
        self.shared.messages_read.load(Ordering::Relaxed)
    }

    pub fn body_reads(&self) -> u64 {
        self.shared.body_reads.load(Ordering::Relaxed)
    }

    pub fn raw(&self, id: MessageId) -> Result<Option<Vec<u8>>, StoreError> {
        let e = self.entry(id)?;
        if e.local.is_some() {
            return Ok(None);
        }
        let store = self.shared.lock_reader();
        StoreSink::new(&store, &self.shared.accounts[e.account].id, true)
            .body(&e.server_folder, e.uid)
            .map_err(backend_err)
    }

    fn entry(&self, id: MessageId) -> Result<Entry, StoreError> {
        self.shared
            .with_cache(|c| c.by_id.get(&id.0).map(|i| c.entries[*i].clone()))
            .ok_or(StoreError::NotFound)
    }
}

impl Drop for RealStore {
    fn drop(&mut self) {
        if self.threads.is_empty() {
            return;
        }
        let lost = lock(&self.shared.later).len();
        if lost > 0 {
            log::error!("closed before {lost} actions on moved messages were applied");
        }
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        lock(&self.shared.kicks).clear();
        lock(&self.shared.fetchers).clear();
        lock(&self.shared.searchers).clear();
        *lock(&self.shared.parser) = None;
        *lock(&self.shared.search_tx) = None;
        for t in self.tasks.drain(..) {
            t.abort();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl MailStore for RealStore {
    fn attach(&self, ctx: &egui::Context) {
        RealStore::attach(self, ctx);
    }

    fn avatar(&self, url: &str, fetch: bool) -> Option<Arc<Vec<u8>>> {
        let store = self.shared.lock_reader();
        store.without_waiting(|| self.shared.avatars.get(&store, url, fetch))
    }

    fn set_offline(&mut self, account: usize, offline: bool) {
        self.shared.set_offline(account, offline);
    }

    fn accounts(&self) -> Vec<AccountInfo> {
        let states = lock(&self.shared.states).clone();
        self.shared.with_cache(|c| {
            self.shared
                .accounts
                .iter()
                .enumerate()
                .map(|(i, a)| AccountInfo {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    address: a.address.clone(),
                    unread: c.inbox_unread.get(i).copied().unwrap_or(0),
                    sync: states[i].0,
                    offline: self.shared.is_offline(i),
                    synced_at: lock(&self.shared.synced_at)[i],
                    detail: states[i].1.clone(),
                    send_failed: c
                        .entries
                        .iter()
                        .filter(|e| e.account == i && e.send_error.is_some())
                        .count(),
                    indexed: lock(&self.shared.progress)[i],
                    signature: lock(&self.shared.signatures)
                        .get(&a.id)
                        .cloned()
                        .unwrap_or_default(),
                    server_folders: self.shared.caps_of(i).server_folders,
                    server_search: self.shared.caps_of(i).server_search,
                    server_flags: self.shared.caps_of(i).server_flags,
                    picture: lock(&self.shared.pictures)[i].clone(),
                })
                .collect()
        })
    }

    fn folders(&self) -> Vec<FolderInfo> {
        self.shared.with_cache(|c| {
            ms::Folder::UNIFIED
                .iter()
                .chain(std::iter::once(&ms::Folder::Snoozed))
                .map(|f| {
                    let counts = c.folder_counts.get(f).copied().unwrap_or_default();
                    FolderInfo {
                        folder: f.clone(),
                        unread: counts.unread,
                        total: counts.all,
                    }
                })
                .collect()
        })
    }

    fn labels(&self) -> Vec<LabelInfo> {
        self.shared.with_cache(|c| c.labels())
    }

    fn tree(&self) -> Vec<TreeFolder> {
        self.shared.with_cache(|c| c.tree())
    }

    fn account_folders(&self, account: usize) -> Vec<FolderInfo> {
        self.shared.with_cache(|c| {
            ms::Folder::UNIFIED
                .iter()
                .filter_map(|f| {
                    let counts = c
                        .account_counts
                        .get(&(account, f.clone()))
                        .copied()
                        .unwrap_or_default();
                    let present =
                        counts.all > 0 || c.roles.iter().any(|(a, r)| *a == account && r == f);
                    present.then(|| FolderInfo {
                        folder: f.clone(),
                        unread: counts.unread,
                        total: counts.all,
                    })
                })
                .collect()
        })
    }

    fn counts(&self, query: &Query) -> Counts {
        let view = self.shared.search_view(query);
        self.shared.with_cache(|c| {
            if view.is_plain() && query.account.is_none() {
                return c
                    .folder_counts
                    .get(&query.folder)
                    .copied()
                    .unwrap_or_default();
            }
            let base = Query {
                filter: Filter::All,
                ..query.clone()
            };
            let mut out = Counts::default();
            for e in
                search::scope(c, &base, &view).filter(|e| search::matches_row(c, e, &base, &view))
            {
                out.all += 1;
                out.unread += e.thread_unread as usize;
                out.flagged += e.thread_flagged as usize;
            }
            out
        })
    }

    fn list(&self, query: &Query, offset: usize, limit: usize) -> Page {
        let now = now();
        let view = self.shared.search_view(query);
        self.shared.with_cache(|c| {
            if view.is_plain() && query.filter == Filter::All && query.account.is_none() {
                let Some(index) = c.by_folder.get(&query.folder) else {
                    return Page {
                        offset,
                        total: 0,
                        items: Vec::new(),
                    };
                };
                let items = index
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|i| row(&c.entries[*i], now, false))
                    .collect();
                return Page {
                    offset,
                    total: index.len(),
                    items,
                };
            }
            let mut total = 0;
            let mut items = Vec::new();
            for e in
                search::scope(c, query, &view).filter(|e| search::matches_row(c, e, query, &view))
            {
                if total >= offset && items.len() < limit {
                    items.push(row(e, now, view.is_remote(e.id)));
                }
                total += 1;
            }
            Page {
                offset,
                total,
                items,
            }
        })
    }

    fn thread(&self, id: MessageId) -> Vec<ThreadItem> {
        let now = now();
        self.shared.with_cache(|c| {
            let Some(i) = c.by_id.get(&id.0) else {
                return Vec::new();
            };
            let Some(members) = c.by_thread.get(&c.entries[*i].thread) else {
                return Vec::new();
            };
            let asked = &c.entries[*i];
            let sent_ids: std::collections::HashSet<String> = members
                .iter()
                .map(|m| &c.entries[*m])
                .filter(|e| !matches!(e.folder, ms::Folder::Drafts | ms::Folder::Trash))
                .filter_map(|e| e.message_id.as_deref().map(threads::clean))
                .collect();
            let newest_draft = members
                .iter()
                .find(|m| {
                    let e = &c.entries[**m];
                    e.folder == ms::Folder::Drafts
                        && !e
                            .message_id
                            .as_deref()
                            .is_some_and(|id| sent_ids.contains(&threads::clean(id)))
                })
                .copied();
            members
                .iter()
                .copied()
                .filter(|m| {
                    let e = &c.entries[*m];
                    match e.folder {
                        ms::Folder::Drafts => Some(*m) == newest_draft || e.id == asked.id,
                        ms::Folder::Trash => asked.folder == ms::Folder::Trash,
                        _ => true,
                    }
                })
                .rev()
                .map(|m| {
                    let e = &c.entries[m];
                    let own = self
                        .shared
                        .accounts
                        .get(e.account)
                        .map(|a| a.address.as_str())
                        .unwrap_or_default();
                    let mine = e.folder == ms::Folder::Sent
                        || (!own.is_empty() && e.sender_address().eq_ignore_ascii_case(own));
                    let to = e
                        .to()
                        .iter()
                        .map(|t| {
                            if !own.is_empty() && t.eq_ignore_ascii_case(own) {
                                "me".to_string()
                            } else {
                                t.clone()
                            }
                        })
                        .collect();
                    ThreadItem {
                        summary: summary(e, now),
                        folder: e.folder.clone(),
                        from_address: e.sender_address().to_string(),
                        to,
                        sent: display::sent(e.date),
                        mine,
                        draft: e.folder == ms::Folder::Drafts,
                        send_error: e.send_error.clone(),
                    }
                })
                .collect()
        })
    }

    fn searching(&self, query: &Query) -> bool {
        self.shared.searching(query)
    }

    fn prefetch(&self, ids: &[MessageId]) {
        for id in ids {
            let Ok(e) = self.entry(*id) else { continue };
            if e.local.is_some() {
                continue;
            }
            let stored = {
                let store = self.shared.lock_reader();
                StoreSink::new(&store, &self.shared.accounts[e.account].id, true)
                    .body_size(&e.server_folder, e.uid)
                    .unwrap_or(0)
                    > 0
            };
            if !stored {
                self.shared.request_body(&e);
            }
        }
    }

    fn get(&self, id: MessageId) -> Result<Message, StoreError> {
        let e = self.entry(id)?;
        let mut local_meta = (None, Vec::new());
        let body = if let Some(local) = &e.local {
            let store = self.shared.lock_reader();
            let msg = store
                .get(LOCAL, local)
                .ok()
                .flatten()
                .and_then(|r| serde_json::from_slice::<LocalMsg>(&r).ok())
                .ok_or(StoreError::NotFound)?;
            local_meta = (msg.message_id.clone(), msg.references.clone());
            (
                display::Body {
                    paragraphs: msg.body.split("\n\n").map(|p| p.to_string()).collect(),
                    attachments: msg
                        .attachments
                        .iter()
                        .map(|a| AttachmentInfo {
                            name: a.name.clone(),
                            size: display::size(a.size),
                            mime: a.mime.clone(),
                        })
                        .collect(),
                    ..Default::default()
                },
                Headers {
                    all: if msg.agent {
                        vec![(ms::AGENT_HEADER.to_string(), "1".to_string())]
                    } else {
                        Vec::new()
                    },
                    ..Headers::default()
                },
                BodyState::Ready,
            )
        } else {
            let cached = lock(&self.shared.opened)
                .iter()
                .find(|(i, _)| *i == id.0)
                .map(|(_, m)| m.clone());
            if let Some(mut m) = cached {
                m.summary = summary(&e, now());
                m.folder = e.folder.clone();
                return Ok(m);
            }
            let state = if self.shared.body_failed(id.0) {
                BodyState::Failed
            } else {
                self.shared.queue_parse(&e);
                BodyState::Loading
            };
            (display::Body::default(), Headers::default(), state)
        };
        let (body, headers, body_state) = body;
        Ok(Message {
            summary: summary(&e, now()),
            folder: e.folder.clone(),
            from_address: e.sender_address().to_string(),
            to: e.to(),
            cc: e.cc(),
            sent: display::sent(e.date),
            paragraphs: body.paragraphs,
            html: body.html,
            quoted: body.quoted,
            attachments: body.attachments,
            remote_images: body
                .remote_images
                .or_else(|| display::avatar_host(&headers.all)),
            headers,
            body_state,
            message_id: local_meta.0.or_else(|| e.message_id.clone()),
            references: if local_meta.1.is_empty() {
                e.refs.to_vec()
            } else {
                local_meta.1
            },
            to_full: Vec::new(),
            cc_full: Vec::new(),
        })
    }

    fn attachments(&self, id: MessageId) -> Result<Vec<AttachmentData>, StoreError> {
        let e = self.entry(id)?;
        if let Some(local) = &e.local {
            return Ok(self
                .shared
                .local_with_attachments(local)
                .map(|(_, a)| {
                    a.into_iter()
                        .map(|a| AttachmentData {
                            name: a.name,
                            mime: a.mime,
                            data: Arc::new(a.data),
                        })
                        .collect()
                })
                .unwrap_or_default());
        }
        let raw = {
            let store = self.shared.lock_reader();
            StoreSink::new(&store, &self.shared.accounts[e.account].id, true)
                .body(&e.server_folder, e.uid)
                .map_err(backend_err)?
        };
        Ok(raw
            .map(|r| display::extract_attachments(&r))
            .unwrap_or_default())
    }

    fn set_flags(&mut self, id: MessageId, change: FlagChange) -> Result<(), StoreError> {
        let e = self.entry(id)?;
        if e.local.is_some() {
            return Ok(());
        }
        let seen = change.unread.map(|u| !u).filter(|s| *s == e.unread);
        let flagged = change.flagged.filter(|f| *f != e.flagged);
        if seen.is_none() && flagged.is_none() {
            return Ok(());
        }
        let account = self.shared.accounts[e.account].id.clone();
        self.shared.write_or_defer(FlagWrite {
            index: e.account,
            account,
            folder: e.server_folder.clone(),
            uid: e.uid,
            validity: e.validity,
            seen,
            flagged,
            server: self.shared.caps_of(e.account).server_flags,
        });
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.patch(e.id, |x| {
            if let Some(s) = seen {
                x.unread = !s;
            }
            if let Some(f) = flagged {
                x.flagged = f;
            }
        });
        self.shared.repaint();
        Ok(())
    }

    fn move_to(&mut self, id: MessageId, folder: ms::Folder) -> Result<(), StoreError> {
        if self
            .defer_moved(&[id], later::Action::Move(folder.clone()))
            .is_empty()
        {
            return Ok(());
        }
        let e = self.entry(id)?;
        if e.folder == folder {
            return Ok(());
        }
        if matches!(&folder, ms::Folder::Other(a, _) if *a != e.account) {
            return Err(StoreError::Backend(
                "a message cannot move to another account".into(),
            ));
        }
        let account = self.shared.accounts[e.account].id.clone();
        if folder == ms::Folder::Inbox {
            let known: Vec<String> = e.message_id.iter().cloned().collect();
            self.shared.never_rule(&account, &known);
        }
        if let Some(local) = &e.local {
            let draft_move = e.folder == ms::Folder::Drafts || folder == ms::Folder::Drafts;
            {
                let store = self.shared.lock_store();
                let raw = store
                    .get(LOCAL, local)
                    .map_err(backend_err)?
                    .ok_or(StoreError::NotFound)?;
                let mut msg: LocalMsg = serde_json::from_slice(&raw).map_err(backend_err)?;
                msg.folder = folder.name().to_string();
                if draft_move && msg.message_id.is_some() {
                    msg.dirty = true;
                    msg.rev = self.shared.seq.fetch_add(1, Ordering::SeqCst) + 1;
                    for (k, op) in Shared::outbox_in(&store) {
                        if matches!(&op, Op::Draft { local: l, .. } if l == local) {
                            let _ = store.delete(OUTBOX, &k);
                        }
                    }
                    self.shared.enqueue(
                        &store,
                        &Op::Draft {
                            account: account.clone(),
                            local: local.clone(),
                        },
                    )?;
                }
                store
                    .put(
                        LOCAL,
                        local,
                        &serde_json::to_vec(&msg).map_err(backend_err)?,
                    )
                    .map_err(backend_err)?;
            }
            self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
            self.shared.patch(e.id, |x| x.folder = folder);
            self.shared.refresh();
            self.shared.kick(e.account);
            return Ok(());
        }
        let folders = self.shared.folders_of(&account);
        let validity = self
            .shared
            .validity(&account, &e.server_folder)
            .unwrap_or(e.validity);
        let to = match &folder {
            ms::Folder::Other(_, name) => name.clone(),
            _ => server_folder(&folders, &folder)
                .unwrap_or_else(|| default_name(&folder).to_string()),
        };
        if !self.shared.caps_of(e.account).server_folders {
            self.shared.put_local_move(
                &self.shared.lock_store(),
                &account,
                &e.server_folder,
                e.uid,
                &to,
            )?;
            self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
            self.shared.patch(e.id, |x| x.folder = folder);
            self.shared.refresh();
            return Ok(());
        }
        {
            let store = self.shared.lock_store();
            self.shared.enqueue(
                &store,
                &Op::Move {
                    account,
                    folder: e.server_folder.clone(),
                    uid: e.uid,
                    uid_validity: validity,
                    to,
                },
            )?;
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.patch(e.id, |x| x.folder = folder);
        self.shared.refresh();
        self.shared.kick(e.account);
        Ok(())
    }

    fn snooze(&mut self, id: MessageId, wake_at: i64) -> Result<(), StoreError> {
        let e = self.entry(id)?;
        if e.local.is_some() {
            return self.move_to(id, ms::Folder::Snoozed);
        }
        let account = self.shared.accounts[e.account].id.clone();
        let record = Snooze {
            account,
            message_id: e.message_id.clone(),
            subject: e.subject.clone(),
            date: e.date,
            wake_at,
        };
        {
            let clock = lock(&self.shared.clock).clone();
            SnoozeTable::new(&self.shared.lock_store(), &*clock)
                .add(&record)
                .map_err(backend_err)?;
        }
        self.move_to(id, ms::Folder::Snoozed)
    }

    fn bulk_snooze(&mut self, ids: &[MessageId], wake_at: i64) -> Result<(), StoreError> {
        let mut moving = Vec::new();
        for id in ids {
            let e = self.entry(*id)?;
            if e.folder == ms::Folder::Snoozed {
                continue;
            }
            if e.local.is_none() {
                let account = self.shared.accounts[e.account].id.clone();
                let record = Snooze {
                    account,
                    message_id: e.message_id.clone(),
                    subject: e.subject.clone(),
                    date: e.date,
                    wake_at,
                };
                let clock = lock(&self.shared.clock).clone();
                SnoozeTable::new(&self.shared.lock_store(), &*clock)
                    .add(&record)
                    .map_err(backend_err)?;
            }
            moving.push(*id);
        }
        self.bulk_move(&moving, ms::Folder::Snoozed)
    }

    fn take_focus(&mut self) -> Option<MessageId> {
        #[cfg(target_os = "android")]
        if let Some(id) = crate::android_bridge::take_focus() {
            return Some(MessageId(id));
        }
        lock(&self.shared.focus).take().map(MessageId)
    }

    fn create_folder(&mut self, account: usize, name: &str) -> Result<(), StoreError> {
        let id = self
            .shared
            .accounts
            .get(account)
            .ok_or(StoreError::NotFound)?
            .id
            .clone();
        self.shared.queue_folder_op(
            account,
            Op::CreateFolder {
                account: id,
                name: name.to_string(),
            },
        )
    }

    fn bulk_flags(&mut self, ids: &[MessageId], change: FlagChange) -> Result<(), StoreError> {
        let ids = &self.defer_moved(ids, later::Action::Flags(change));
        let mut groups: HashMap<(usize, String), (u32, Vec<u32>)> = HashMap::new();
        let mut touched = Vec::new();
        for id in ids {
            let Ok(e) = self.entry(*id) else { continue };
            if e.local.is_some() {
                continue;
            }
            let differs = change.unread.is_some_and(|u| u != e.unread)
                || change.flagged.is_some_and(|f| f != e.flagged);
            if !differs {
                continue;
            }
            let account = self.shared.accounts[e.account].id.clone();
            let validity = self
                .shared
                .validity(&account, &e.server_folder)
                .unwrap_or(e.validity);
            groups
                .entry((e.account, e.server_folder.clone()))
                .or_insert((validity, Vec::new()))
                .1
                .push(e.uid);
            touched.push(e.id);
        }
        if touched.is_empty() {
            return Ok(());
        }
        let seen = change.unread.map(|u| !u);
        {
            let store = self.shared.lock_store();
            for ((account, folder), (uid_validity, uids)) in groups.iter() {
                self.shared.enqueue(
                    &store,
                    &Op::FlagsSet {
                        account: self.shared.accounts[*account].id.clone(),
                        folder: folder.clone(),
                        uids: uids.clone(),
                        uid_validity: *uid_validity,
                        seen,
                        flagged: change.flagged,
                    },
                )?;
            }
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.patch_many(&touched, |x| {
            if let Some(u) = change.unread {
                x.unread = u;
            }
            if let Some(f) = change.flagged {
                x.flagged = f;
            }
        });
        self.shared.refresh();
        for (account, _) in groups.keys() {
            self.shared.kick(*account);
        }
        Ok(())
    }

    fn bulk_move(&mut self, ids: &[MessageId], folder: ms::Folder) -> Result<(), StoreError> {
        let ids = &self.defer_moved(ids, later::Action::Move(folder.clone()));
        let mut groups: HashMap<(usize, String), (u32, Vec<u32>)> = HashMap::new();
        let mut touched = Vec::new();
        for id in ids {
            let Ok(e) = self.entry(*id) else { continue };
            if e.folder == folder {
                continue;
            }
            if matches!(&folder, ms::Folder::Other(a, _) if *a != e.account) {
                return Err(StoreError::Backend(
                    "a message cannot move to another account".into(),
                ));
            }
            if e.local.is_some() {
                self.move_to(*id, folder.clone())?;
                continue;
            }
            let account = self.shared.accounts[e.account].id.clone();
            if folder == ms::Folder::Inbox {
                let known: Vec<String> = e.message_id.iter().cloned().collect();
                self.shared.never_rule(&account, &known);
            }
            let validity = self
                .shared
                .validity(&account, &e.server_folder)
                .unwrap_or(e.validity);
            groups
                .entry((e.account, e.server_folder.clone()))
                .or_insert((validity, Vec::new()))
                .1
                .push(e.uid);
            touched.push(e.id);
        }
        if touched.is_empty() {
            return Ok(());
        }
        let mut ops = Vec::new();
        for ((account, server), (uid_validity, uids)) in groups.iter() {
            let account_id = self.shared.accounts[*account].id.clone();
            let folders = self.shared.folders_of(&account_id);
            let to = match &folder {
                ms::Folder::Other(_, name) => name.clone(),
                _ => server_folder(&folders, &folder)
                    .unwrap_or_else(|| default_name(&folder).to_string()),
            };
            ops.push(Op::MoveSet {
                account: account_id,
                folder: server.clone(),
                uids: uids.clone(),
                uid_validity: *uid_validity,
                to,
            });
        }
        {
            let store = self.shared.lock_store();
            for op in &ops {
                self.shared.enqueue(&store, op)?;
            }
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared
            .patch_many(&touched, |x| x.folder = folder.clone());
        self.shared.refresh();
        for (account, _) in groups.keys() {
            self.shared.kick(*account);
        }
        Ok(())
    }

    fn mark_all_read_in(
        &mut self,
        folder: &ms::Folder,
        account: Option<usize>,
    ) -> Result<Vec<Restore>, StoreError> {
        let ids: Vec<MessageId> = self.shared.with_cache(|c| {
            c.entries
                .iter()
                .filter(|e| {
                    e.folder == *folder
                        && e.unread
                        && e.local.is_none()
                        && account.is_none_or(|a| a == e.account)
                })
                .map(|e| MessageId(e.id))
                .collect()
        });
        let before = self.snapshot(&ids);
        self.bulk_flags(
            &ids,
            FlagChange {
                unread: Some(false),
                flagged: None,
            },
        )?;
        Ok(before)
    }

    fn delete_forever(&mut self, ids: &[MessageId]) -> Result<(), StoreError> {
        let ids = &self.defer_moved(ids, later::Action::Delete);
        let mut groups: HashMap<(usize, String), (u32, Vec<u32>)> = HashMap::new();
        let mut gone = Vec::new();
        for id in ids {
            let Ok(e) = self.entry(*id) else { continue };
            let account = self.shared.accounts[e.account].id.clone();
            if let Some(local) = &e.local {
                let store = self.shared.lock_store();
                let held = store
                    .get(LOCAL, local)
                    .ok()
                    .flatten()
                    .and_then(|r| serde_json::from_slice::<LocalMsg>(&r).ok());
                for (k, op) in Shared::outbox_in(&store) {
                    if matches!(&op, Op::Draft { local: l, .. } | Op::Send { local: l, .. } if l == local)
                    {
                        let _ = store.delete(OUTBOX, &k);
                    }
                }
                let _ = store.delete(LOCAL, local);
                let _ = store.delete_prefix(ATTACH, &format!("{local}\0"));
                if let Some(mid) = held.and_then(|m| m.message_id) {
                    self.shared.enqueue(
                        &store,
                        &Op::DropDraft {
                            account,
                            message_id: mid,
                        },
                    )?;
                }
            } else {
                let validity = self
                    .shared
                    .validity(&account, &e.server_folder)
                    .unwrap_or(e.validity);
                groups
                    .entry((e.account, e.server_folder.clone()))
                    .or_insert((validity, Vec::new()))
                    .1
                    .push(e.uid);
            }
            gone.push(e.id);
        }
        {
            let store = self.shared.lock_store();
            for ((account, folder), (uid_validity, uids)) in &groups {
                self.shared.enqueue(
                    &store,
                    &Op::DeleteSet {
                        account: self.shared.accounts[*account].id.clone(),
                        folder: folder.clone(),
                        uids: uids.clone(),
                        uid_validity: *uid_validity,
                    },
                )?;
            }
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        for id in gone {
            self.shared.remove_entry(id);
        }
        self.shared.refresh();
        for (account, _) in groups.keys() {
            self.shared.kick(*account);
        }
        for account in 0..self.shared.accounts.len() {
            self.shared.kick(account);
        }
        Ok(())
    }

    fn restore(&mut self, items: &[Restore]) -> Result<(), StoreError> {
        let items = &self.defer_restore(items);
        let mut reverse: Vec<MessageId> = Vec::new();
        let mut back_to: Option<ms::Folder> = None;
        let mut flag_groups: HashMap<(bool, bool), Vec<MessageId>> = HashMap::new();
        for r in items {
            let found = self
                .entry(r.id)
                .ok()
                .filter(|e| r.moved_to.as_ref().is_none_or(|t| e.folder == *t))
                .or_else(|| {
                    let wanted = r.message_id.as_ref()?.to_lowercase();
                    let target = r.moved_to.clone().unwrap_or_else(|| r.folder.clone());
                    self.shared.with_cache(|c| {
                        c.entries
                            .iter()
                            .find(|e| {
                                e.account == r.account
                                    && e.folder == target
                                    && e.message_id
                                        .as_ref()
                                        .is_some_and(|m| m.to_lowercase() == wanted)
                            })
                            .cloned()
                    })
                });
            let Some(e) = found else { continue };
            let account = self.shared.accounts[e.account].id.clone();
            if r.moved_to.is_some() {
                if r.moved_to == Some(ms::Folder::Snoozed) && e.local.is_none() {
                    let record = Snooze {
                        account: account.clone(),
                        message_id: e.message_id.clone(),
                        subject: e.subject.clone(),
                        date: e.date,
                        wake_at: 0,
                    };
                    let clock = lock(&self.shared.clock).clone();
                    let _ = SnoozeTable::new(&self.shared.lock_store(), &*clock).remove(&record);
                }
                if e.local.is_none()
                    && self
                        .shared
                        .cancel_pending(&account, &e.server_folder, e.uid, true)
                {
                    self.shared.patch(e.id, |x| x.folder = r.folder.clone());
                } else {
                    reverse.push(MessageId(e.id));
                    back_to = Some(r.folder.clone());
                }
                continue;
            }
            if e.local.is_some() {
                continue;
            }
            if e.unread == r.unread && e.flagged == r.flagged {
                continue;
            }
            if self
                .shared
                .cancel_pending(&account, &e.server_folder, e.uid, false)
            {
                let stored = self
                    .shared
                    .stored_flags(&account, &e.server_folder, e.uid)
                    .unwrap_or_default();
                self.shared.patch(e.id, |x| {
                    x.unread = !stored.seen;
                    x.flagged = stored.flagged;
                });
            }
            flag_groups
                .entry((r.unread, r.flagged))
                .or_default()
                .push(MessageId(e.id));
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.refresh();
        for ((unread, flagged), ids) in flag_groups {
            self.bulk_flags(
                &ids,
                FlagChange {
                    unread: Some(unread),
                    flagged: Some(flagged),
                },
            )?;
        }
        if let Some(folder) = back_to {
            self.bulk_move(&reverse, folder)?;
        }
        Ok(())
    }

    fn pending_ops(&self) -> usize {
        self.pending()
    }

    fn rename_folder(&mut self, folder: &ms::Folder, name: &str) -> Result<(), StoreError> {
        let ms::Folder::Other(account, from) = folder else {
            return Err(StoreError::Backend(
                "only your own folders can be renamed".into(),
            ));
        };
        let id = self
            .shared
            .accounts
            .get(*account)
            .ok_or(StoreError::NotFound)?
            .id
            .clone();
        self.shared.queue_folder_op(
            *account,
            Op::RenameFolder {
                account: id,
                from: from.clone(),
                to: name.to_string(),
            },
        )
    }

    fn delete_folder(&mut self, folder: &ms::Folder) -> Result<(), StoreError> {
        let ms::Folder::Other(account, name) = folder else {
            return Err(StoreError::Backend(
                "only your own folders can be deleted".into(),
            ));
        };
        let id = self
            .shared
            .accounts
            .get(*account)
            .ok_or(StoreError::NotFound)?
            .id
            .clone();
        self.shared.queue_folder_op(
            *account,
            Op::DeleteFolder {
                account: id,
                name: name.clone(),
            },
        )
    }

    fn append(&mut self, folder: ms::Folder, message: Outgoing) -> Result<MessageId, StoreError> {
        if folder == ms::Folder::Drafts {
            let mid = self.save_draft(message)?;
            return Ok(MessageId(stable_id(&format!("l\0{}", draft_key(&mid)))));
        }
        let meta = self
            .shared
            .accounts
            .get(message.account)
            .ok_or(StoreError::NotFound)?;
        if folder == ms::Folder::Sent {
            check_recipients(&message, meta.recipient_check)?;
        }
        let account = meta.id.clone();
        let n = self.shared.seq.fetch_add(1, Ordering::SeqCst);
        let key = format!(
            "{:x}{n:x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let hold = if folder == ms::Folder::Sent {
            *lock(&self.shared.hold)
        } else {
            Duration::ZERO
        };
        let msg = self
            .shared
            .write_local(&key, &account, folder.clone(), &message, None, hold)?;
        let id = {
            let store = self.shared.lock_store();
            if folder == ms::Folder::Sent {
                self.shared.enqueue(
                    &store,
                    &Op::Send {
                        account,
                        local: key.clone(),
                    },
                )?;
            }
            stable_id(&format!("l\0{key}"))
        };
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        let mut entry = self
            .shared
            .local_entry(id, message.account, folder.clone(), &key, &msg);
        entry.thread = id;
        self.shared.insert(entry);
        self.shared.refresh();
        self.shared.kick(message.account);
        if !hold.is_zero() {
            let shared = self.shared.clone();
            let index = message.account;
            crate::runtime::spawn(async move {
                tokio::time::sleep(hold + Duration::from_millis(100)).await;
                shared.kick(index);
            });
        }
        Ok(MessageId(id))
    }

    fn save_draft(&mut self, message: Outgoing) -> Result<String, StoreError> {
        let account = self
            .shared
            .accounts
            .get(message.account)
            .ok_or(StoreError::NotFound)?
            .id
            .clone();
        let mid = message
            .message_id
            .clone()
            .unwrap_or_else(|| fresh_message_id(&self.shared.accounts[message.account].address));
        let key = draft_key(&mid);
        let msg = self.shared.write_local(
            &key,
            &account,
            ms::Folder::Drafts,
            &message,
            Some(mid.clone()),
            Duration::ZERO,
        )?;
        {
            let store = self.shared.lock_store();
            for (k, op) in Shared::outbox_in(&store) {
                if matches!(&op, Op::Draft { local, .. } if *local == key) {
                    let _ = store.delete(OUTBOX, &k);
                }
            }
            self.shared.enqueue(
                &store,
                &Op::Draft {
                    account,
                    local: key.clone(),
                },
            )?;
        }
        let id = stable_id(&format!("l\0{key}"));
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.remove_entry(id);
        self.shared.insert(self.shared.local_entry(
            id,
            message.account,
            ms::Folder::Drafts,
            &key,
            &msg,
        ));
        self.shared.refresh();
        self.shared.kick(message.account);
        Ok(mid)
    }

    fn open_draft(&mut self, id: MessageId) -> Result<Outgoing, StoreError> {
        let e = self.entry(id)?;
        if let Some(local) = &e.local {
            return self
                .shared
                .local_outgoing(local, e.account)
                .ok_or(StoreError::NotFound);
        }
        let account = self.shared.accounts[e.account].id.clone();
        let raw = {
            let store = self.shared.lock_store();
            StoreSink::new(&store, &account, true)
                .body(&e.server_folder, e.uid)
                .ok()
                .flatten()
        };
        let Some(raw) = raw else {
            self.shared.queue_parse(&e);
            return Err(StoreError::NotFound);
        };
        let env = display::envelope(&raw);
        let join = |list: &[Contact]| {
            list.iter()
                .map(Contact::formatted)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let subject = e.subject.clone();
        Ok(Outgoing {
            account: e.account,
            to: join(&env.to),
            cc: join(&env.cc),
            subject,
            body: display::plain_text(&raw).trim_end().to_string(),
            attachments: display::extract_attachments(&raw)
                .into_iter()
                .map(|a| OutAttachment {
                    name: a.name,
                    mime: a.mime,
                    data: a.data.to_vec(),
                    cid: None,
                })
                .collect(),
            in_reply_to: env.in_reply_to,
            references: env.references,
            message_id: env.message_id,
            bcc: String::new(),
            agent: false,
        })
    }

    fn discard_draft(&mut self, account: usize, message_id: &str) {
        let Some(meta) = self.shared.accounts.get(account) else {
            return;
        };
        let account_id = meta.id.clone();
        let key = draft_key(message_id);
        {
            let store = self.shared.lock_store();
            for (k, op) in Shared::outbox_in(&store) {
                if matches!(&op, Op::Draft { local, .. } if *local == key) {
                    let _ = store.delete(OUTBOX, &k);
                }
            }
            let _ = store.delete(LOCAL, &key);
            let _ = store.delete_prefix(ATTACH, &format!("{key}\0"));
            let _ = self.shared.enqueue(
                &store,
                &Op::DropDraft {
                    account: account_id,
                    message_id: message_id.to_string(),
                },
            );
        }
        let id = stable_id(&format!("l\0{key}"));
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.remove_entry(id);
        self.shared.refresh();
        self.shared.kick(account);
    }

    fn undo_send(&mut self, id: MessageId) -> Result<Option<Outgoing>, StoreError> {
        let e = self.entry(id)?;
        let Some(local) = e.local.clone() else {
            return Ok(None);
        };
        let held = {
            let store = self.shared.lock_store();
            store
                .get(LOCAL, &local)
                .ok()
                .flatten()
                .and_then(|r| serde_json::from_slice::<LocalMsg>(&r).ok())
                .is_some_and(|m| m.hold_until_ms > now_ms() && !m.sent_ok)
        };
        if !held {
            return Ok(None);
        }
        let Some(out) = self.shared.local_outgoing(&local, e.account) else {
            return Ok(None);
        };
        {
            let store = self.shared.lock_store();
            for (k, op) in Shared::outbox_in(&store) {
                if matches!(&op, Op::Send { local: l, .. } if *l == local) {
                    let _ = store.delete(OUTBOX, &k);
                }
            }
            let _ = store.delete(LOCAL, &local);
            let _ = store.delete_prefix(ATTACH, &format!("{local}\0"));
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.remove_entry(id.0);
        self.shared.refresh();
        Ok(Some(out))
    }

    fn retry_send(&mut self, id: MessageId) -> Result<(), StoreError> {
        let e = self.entry(id)?;
        let local = e
            .local
            .clone()
            .filter(|_| e.send_error.is_some())
            .ok_or(StoreError::NotFound)?;
        let account = self.shared.accounts[e.account].id.clone();
        {
            let store = self.shared.lock_store();
            let raw = store
                .get(LOCAL, &local)
                .map_err(backend_err)?
                .ok_or(StoreError::NotFound)?;
            let mut msg: LocalMsg = serde_json::from_slice(&raw).map_err(backend_err)?;
            msg.send_error = None;
            msg.hold_until_ms = 0;
            store
                .put(
                    LOCAL,
                    &local,
                    &serde_json::to_vec(&msg).map_err(backend_err)?,
                )
                .map_err(backend_err)?;
            let queued = Shared::outbox_in(&store)
                .iter()
                .any(|(_, op)| matches!(op, Op::Send { local: l, .. } if *l == local));
            if !queued {
                self.shared.enqueue(
                    &store,
                    &Op::Send {
                        account,
                        local: local.clone(),
                    },
                )?;
            }
        }
        self.shared.user_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.patch(id.0, |x| x.send_error = None);
        self.shared.refresh();
        self.shared.kick(e.account);
        Ok(())
    }

    fn edit_send(&mut self, id: MessageId) -> Result<Outgoing, StoreError> {
        let e = self.entry(id)?;
        let local = e
            .local
            .clone()
            .filter(|_| e.send_error.is_some())
            .ok_or(StoreError::NotFound)?;
        let out = self
            .shared
            .local_outgoing(&local, e.account)
            .ok_or(StoreError::NotFound)?;
        self.shared.drop_local(&local, id.0);
        Ok(out)
    }

    fn discard_send(&mut self, id: MessageId) -> Result<(), StoreError> {
        let e = self.entry(id)?;
        let local = e
            .local
            .clone()
            .filter(|_| e.send_error.is_some())
            .ok_or(StoreError::NotFound)?;
        self.shared.drop_local(&local, id.0);
        Ok(())
    }

    fn failed_sends(&self) -> usize {
        self.shared
            .with_cache(|c| c.entries.iter().filter(|e| e.send_error.is_some()).count())
    }

    fn suggest(&self, text: &str, limit: usize) -> Vec<Contact> {
        let needle = text.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<SeenAddress> = self.shared.with_cache(|c| {
            c.seen
                .values()
                .filter(|s| s.key.contains(&needle))
                .cloned()
                .collect()
        });
        hits.sort_by(|a, b| {
            let starts = |s: &SeenAddress| {
                s.address.to_lowercase().starts_with(&needle)
                    || s.name.to_lowercase().starts_with(&needle)
            };
            starts(b)
                .cmp(&starts(a))
                .then(b.count.cmp(&a.count))
                .then(a.address.cmp(&b.address))
        });
        hits.into_iter()
            .take(limit)
            .map(|s| Contact {
                name: s.name,
                address: s.address,
            })
            .collect()
    }

    fn send_hold(&self) -> Duration {
        *lock(&self.shared.hold)
    }

    fn set_send_html(&self, on: bool) {
        self.shared.send_html.store(on, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod label_tests {
    use super::*;

    fn entry(labels: &[&str], unread: bool) -> Entry {
        Entry {
            id: 0,
            account: 0,
            folder: ms::Folder::Inbox,
            server_folder: String::new(),
            uid: 0,
            validity: 0,
            local: None,
            letter: Default::default(),
            date: 0,
            unread,
            flagged: false,
            labels: labels.iter().map(|l| l.to_string()).collect(),
            attachments: false,
            thread: 0,
            head: true,
            count: 1,
            thread_unread: false,
            thread_flagged: false,
            wake: None,
            send_error: None,
        }
    }

    #[test]
    fn labels_lists_one_entry_per_label_with_unread_counts() {
        let cache = Cache {
            entries: vec![
                entry(&["Receipts", "Bench Night"], true),
                entry(&["Receipts"], false),
                entry(&["Receipts"], true),
                entry(&[], true),
            ],
            ..Default::default()
        };
        let got: Vec<(String, usize)> = cache
            .labels()
            .into_iter()
            .map(|l| (l.name, l.unread))
            .collect();
        assert_eq!(
            got,
            [("Bench Night".to_string(), 1), ("Receipts".to_string(), 2)]
        );
    }
}
