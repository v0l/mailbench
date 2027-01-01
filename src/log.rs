use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use log::{Level, LevelFilter};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const LEVEL_ENV: &str = "MAILBENCH_LOG";
pub const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];
const NONCE_LEN: usize = 24;
const SEAL_AAD: &[u8] = b"mailbench log v1";
const PATTERN: &str = "{d(%Y-%m-%dT%H:%M:%S%.3fZ)} {h({l})} {f}:{L} {m}{n}";
const KEY_KIND: &str = "settings";
const KEY_ID: &str = "log-key";
pub const BYTES_PER_SYNC: u64 = 128 * 1024;
const SYNCS_PER_FILE: u64 = 8;
const SYNCS_RETAINED: u64 = 32;

static KEEP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn default_keep() -> u32 {
    let per_file = max_bytes_from_env();
    (SYNCS_RETAINED * BYTES_PER_SYNC).div_ceil(per_file).max(1) as u32
}

pub fn keep_from_env() -> u32 {
    let stored = KEEP.load(std::sync::atomic::Ordering::Relaxed);
    std::env::var("MAILBENCH_LOG_KEEP")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .or(Some(stored).filter(|v| *v > 0))
        .unwrap_or_else(default_keep)
}

pub fn keep_from_store(store: &crate::store::Store) -> Option<u32> {
    let raw = store
        .get(crate::prefs::SETTINGS_KIND, "log")
        .ok()
        .flatten()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    value
        .get("log_keep")?
        .as_u64()?
        .try_into()
        .ok()
        .filter(|v| *v > 0)
}

pub fn save_setting(
    store: &crate::store::Store,
    key: &str,
    value: serde_json::Value,
) -> Result<(), String> {
    let mut current: serde_json::Value = store
        .get(crate::prefs::SETTINGS_KIND, "log")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    current[key] = value;
    let raw = serde_json::to_vec(&current).map_err(|e| e.to_string())?;
    store
        .put(crate::prefs::SETTINGS_KIND, "log", &raw)
        .map_err(|e| format!("{e:?}"))
}

pub fn save_level(store: &crate::store::Store, level: Level) -> Result<(), String> {
    save_setting(store, "log_level", serde_json::json!(level_name(level)))
}

pub fn save_keep(store: &crate::store::Store, keep: u32) -> Result<(), String> {
    save_setting(store, "log_keep", serde_json::json!(keep))
}

pub fn apply_settings(store: &crate::store::Store) {
    if let Some(keep) = keep_from_store(store) {
        set_keep(keep);
    }
    set_level(level_from_store(store).unwrap_or_else(current_level));
}

pub fn set_keep(keep: u32) {
    KEEP.store(keep, std::sync::atomic::Ordering::Relaxed);
}

pub fn max_bytes_from_env() -> u64 {
    std::env::var("MAILBENCH_LOG_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(BYTES_PER_SYNC * SYNCS_PER_FILE)
}

static LEVEL: OnceLock<Mutex<Level>> = OnceLock::new();
static HANDLE: OnceLock<Mutex<Option<log4rs::Handle>>> = OnceLock::new();
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
type DirKey = (PathBuf, [u8; 32]);
static KEY: OnceLock<Mutex<Option<DirKey>>> = OnceLock::new();
pub const REDACTED: &str = "async_imap::imap_stream";

fn level_cell() -> &'static Mutex<Level> {
    LEVEL.get_or_init(|| Mutex::new(level_from_env().unwrap_or(Level::Info)))
}

fn key_cell() -> &'static Mutex<Option<DirKey>> {
    KEY.get_or_init(|| Mutex::new(None))
}

fn level_index(level: Level) -> usize {
    match level {
        Level::Error => 0,
        Level::Warn => 1,
        Level::Info => 2,
        Level::Debug => 3,
        Level::Trace => 4,
    }
}

pub fn level_from_name(name: &str) -> Option<Level> {
    LEVELS
        .iter()
        .position(|n| *n == name.trim().to_lowercase())
        .map(|i| match i {
            0 => Level::Error,
            1 => Level::Warn,
            2 => Level::Info,
            3 => Level::Debug,
            _ => Level::Trace,
        })
}

pub fn level_from_env() -> Option<Level> {
    level_from_name(&std::env::var(LEVEL_ENV).ok()?)
}

pub fn level_from_store(store: &crate::store::Store) -> Option<Level> {
    let raw = store
        .get(crate::prefs::SETTINGS_KIND, "log")
        .ok()
        .flatten()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    level_from_name(value.get("log_level")?.as_str()?)
}

pub fn current_level() -> Level {
    *level_cell().lock().unwrap_or_else(|e| e.into_inner())
}

pub fn level_name(level: Level) -> &'static str {
    LEVELS[level_index(level)]
}

pub fn set_level(level: Level) {
    *level_cell().lock().unwrap_or_else(|e| e.into_inner()) = level;
    let cell = HANDLE.get_or_init(|| Mutex::new(None));
    let handle = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(handle) = handle.as_ref() else {
        return;
    };
    let Some(dir) = LOG_DIR.get() else {
        return;
    };
    match config(dir, level.to_level_filter(), Vec::new()) {
        Ok(config) => handle.set_config(config),
        Err(e) => log::warn!("the log level could not be changed: {e}"),
    }
}

fn config(
    dir: &Path,
    level: LevelFilter,
    extra: Vec<log4rs::config::Appender>,
) -> Result<log4rs::Config, String> {
    let appender = shared_log(dir).map_err(|e| format!("the log file could not be opened: {e}"))?;
    let mut root = log4rs::config::Root::builder().appender("mailbench");
    if !extra.is_empty() {
        root = root.appender("capture");
    }
    let mut builder = log4rs::Config::builder()
        .appender(log4rs::config::Appender::builder().build("mailbench", Box::new(appender)));
    for appender in extra {
        builder = builder.appender(appender);
    }
    builder
        .logger(log4rs::config::Logger::builder().build(env!("CARGO_CRATE_NAME"), level))
        .logger(
            log4rs::config::Logger::builder()
                .additive(false)
                .build(REDACTED, LevelFilter::Off),
        )
        .build(root.build(level.min(LevelFilter::Info)))
        .map_err(|e| format!("the log config could not be built: {e}"))
}

fn plain_path(dir: &Path) -> PathBuf {
    dir.join("log.plain")
}

const ROTATED_NAME: &str = "log.{}.plain";

fn rotated_plain_pattern(dir: &Path) -> String {
    dir.join(ROTATED_NAME).to_string_lossy().into_owned()
}

fn rotation_index(name: &str, extension: &str) -> Option<u32> {
    let (head, tail) = ROTATED_NAME.split_once("{}")?;
    let tail = tail.replace(".plain", &format!(".{extension}"));
    name.strip_prefix(head)?
        .strip_suffix(tail.as_str())?
        .parse()
        .ok()
}

fn rotated_paths(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let index = rotation_index(entry.file_name().to_str()?, extension)?;
            Some((index, entry.path()))
        })
        .collect();
    found.sort_by_key(|(index, _)| std::cmp::Reverse(*index));
    found.into_iter().map(|(_, path)| path).collect()
}

fn random_nonce() -> [u8; NONCE_LEN] {
    use rand::RngCore;
    let mut n = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut n);
    n
}

fn seal_bytes(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = random_nonce();
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain,
                    aad: SEAL_AAD,
                },
            )
            .expect("encryption cannot fail"),
    );
    out
}

fn unseal(key: &[u8; 32], blob: &[u8]) -> Option<Vec<u8>> {
    if blob.len() < NONCE_LEN {
        return None;
    }
    let (nonce, ct) = blob.split_at(NONCE_LEN);
    XChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: SEAL_AAD,
            },
        )
        .ok()
}

pub fn derive_key(secret: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("any key length");
    mac.update(b"mailbench log key v1");
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

fn seal_file(from: &Path, dir: &Path, key: &[u8; 32]) -> std::io::Result<()> {
    let data = std::fs::read(from)?;
    if !data.is_empty() {
        let newest = sealed_for(&plain_path(dir));
        let mut text = Vec::new();
        if newest.exists() {
            let room = max_bytes_from_env().saturating_sub(data.len() as u64);
            match unseal(key, &std::fs::read(&newest)?) {
                Some(held) if held.len() as u64 <= room => text = held,
                _ => shift_sealed(dir)?,
            }
        }
        text.extend(data);
        let partial = newest.with_extension("sealing");
        std::fs::write(&partial, seal_bytes(key, &text))?;
        std::fs::rename(&partial, &newest)?;
    }
    std::fs::remove_file(from)
}

fn shift_sealed(dir: &Path) -> std::io::Result<()> {
    let rotated =
        |index: u32| sealed_for(&dir.join(ROTATED_NAME.replace("{}", &index.to_string())));
    for index in (0..keep_from_env()).rev() {
        let from = match index {
            0 => sealed_for(&plain_path(dir)),
            _ => rotated(index - 1),
        };
        if from.exists() {
            std::fs::rename(from, rotated(index))?;
        }
    }
    Ok(())
}

fn log_files(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut out = rotated_paths(dir, extension);
    out.push(plain_path(dir).with_extension(extension));
    out
}

pub fn sealed_files(dir: &Path) -> Vec<PathBuf> {
    log_files(dir, "sealed")
}

pub fn plain_files(dir: &Path) -> Vec<PathBuf> {
    log_files(dir, "plain")
}

fn sealed_for(plain: &Path) -> PathBuf {
    plain.with_extension("sealed")
}

static FILES: Mutex<()> = Mutex::new(());
const LOCK_NAME: &str = "log.lock";

pub(crate) struct FilesLock {
    _processes: Option<std::fs::File>,
    _threads: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn lock_files(dir: &Path) -> std::io::Result<FilesLock> {
    let threads = FILES.lock().unwrap_or_else(|e| e.into_inner());
    Ok(FilesLock {
        _processes: lock_across_processes(dir)?,
        _threads: threads,
    })
}

fn lock_across_processes(dir: &Path) -> std::io::Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(dir.join(LOCK_NAME))?;
    match file.lock() {
        Ok(()) => Ok(Some(file)),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn seal_all(dir: &Path, key: &[u8; 32]) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let _files = lock_files(dir)?;
    for plain in plain_files(dir) {
        if plain.exists() {
            seal_file(&plain, dir, key)?;
        }
    }
    Ok(())
}

pub fn store_key(store: &crate::store::Store) -> Result<[u8; 32], String> {
    if let Some(raw) = store.get(KEY_KIND, KEY_ID).map_err(|e| format!("{e:?}"))?
        && raw.len() == 32
    {
        let mut out = [0u8; 32];
        out.copy_from_slice(&raw);
        return Ok(out);
    }
    use rand::RngCore;
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    store
        .put(KEY_KIND, KEY_ID, &key)
        .map_err(|e| format!("{e:?}"))?;
    Ok(key)
}

static PANICKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MARKER: Mutex<Option<RunMarker>> = Mutex::new(None);
const MARKER_PREFIX: &str = "run.";
const MARKER_SUFFIX: &str = ".marker";
const UNCLEAN: &str = "ended uncleanly";
const PANIC_MARK: &str = " panic at ";
const CRASH_CONTEXT_LINES: usize = 60;

pub struct RunMarker {
    file: std::fs::File,
    path: PathBuf,
}

impl RunMarker {
    fn remove(self) {
        let _ = std::fs::remove_file(&self.path);
        drop(self.file);
    }
}

fn marker_path(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{MARKER_PREFIX}{pid}{MARKER_SUFFIX}"))
}

fn marker_paths(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(MARKER_PREFIX) && n.ends_with(MARKER_SUFFIX))
        })
        .collect();
    out.sort();
    out
}

pub fn stale_markers(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    for path in marker_paths(dir) {
        let Ok(mut file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        else {
            continue;
        };
        if file.try_lock().is_ok() {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut file, &mut text);
            out.push((path, text.trim().to_string()));
        }
    }
    out
}

pub fn start_run(dir: &Path) {
    let ours = marker_path(dir, std::process::id());
    if MARKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|m| m.path == ours)
    {
        return;
    }
    for (path, info) in stale_markers(dir) {
        log::warn!("the previous run {UNCLEAN}: {info}");
        let _ = std::fs::remove_file(path);
    }
    let path = ours;
    let opened = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&path);
    let Ok(file) = opened else {
        log::warn!("the run marker {} could not be written", path.display());
        return;
    };
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let info = format!(
        "pid {} version {} started {started}",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    );
    let _ = std::fs::write(&path, info);
    if let Err(e) = file.lock() {
        log::warn!("the run marker could not be locked: {e}");
    }
    *MARKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(RunMarker { file, path });
}

pub fn end_run() {
    if PANICKED.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let marker = MARKER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(marker) = marker {
        marker.remove();
    }
}

pub fn startup_block(dir: &Path) {
    log::info!(
        "mailbench {} pid {} {} {} data {} level {}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        dir.display(),
        level_name(current_level())
    );
}

#[cfg(target_os = "linux")]
fn proc_field(status: &str, key: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

#[cfg(target_os = "linux")]
pub fn resource_line() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let rss_kb = proc_field(&status, "VmRSS:")?;
    let threads = proc_field(&status, "Threads:")?;
    let fds = std::fs::read_dir("/proc/self/fd").ok()?.count();
    let limits = std::fs::read_to_string("/proc/self/limits").unwrap_or_default();
    let fd_limit = limits
        .lines()
        .find(|l| l.starts_with("Max open files"))
        .and_then(|l| l.split_whitespace().nth(3))
        .unwrap_or("?");
    Some(format!(
        "resources rss_kb={rss_kb} threads={threads} fds={fds} fd_limit={fd_limit}"
    ))
}

#[cfg(not(target_os = "linux"))]
pub fn resource_line() -> Option<String> {
    None
}

pub fn start_resource_log(interval: std::time::Duration) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| spawn_resource_log(interval));
}

fn spawn_resource_log(interval: std::time::Duration) {
    let spawned = std::thread::Builder::new()
        .name("resource-log".into())
        .spawn(move || {
            loop {
                if let Some(line) = resource_line() {
                    log::info!("{line}");
                }
                std::thread::sleep(interval);
            }
        });
    if let Err(e) = spawned {
        log::warn!("the resource log could not start: {e}");
    }
}

pub fn since_crash(dir: &Path, key: &[u8; 32]) -> std::io::Result<Tail> {
    let mut out: Vec<String> = stale_markers(dir)
        .into_iter()
        .map(|(_, info)| format!("run marker left behind, the process {UNCLEAN}: {info}"))
        .collect();
    let Tail { lines, skipped } = match tail(dir, key, usize::MAX) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Tail::default(),
        Err(e) => return Err(e),
    };
    let at = lines
        .iter()
        .rposition(|l| l.contains(PANIC_MARK) || l.contains(UNCLEAN));
    match at {
        Some(i) => out.extend(lines[i..].iter().take(CRASH_CONTEXT_LINES).cloned()),
        None if out.is_empty() => {}
        None => out.extend(last(&lines, CRASH_CONTEXT_LINES)),
    }
    Ok(Tail {
        lines: out,
        skipped,
    })
}

pub fn recovered_from_panic() {
    PANICKED.store(false, std::sync::atomic::Ordering::SeqCst);
}

pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "?".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic".into()
        };
        let backtrace = std::backtrace::Backtrace::force_capture();
        PANICKED.store(true, std::sync::atomic::Ordering::SeqCst);
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        log::error!("panic at {at}: {payload} (thread {name})\n{backtrace}");
        log::logger().flush();
        previous(info);
    }));
}

#[derive(Debug)]
struct SharedLog {
    dir: PathBuf,
}

impl log4rs::append::Append for SharedLog {
    fn append(&self, record: &log::Record) -> anyhow::Result<()> {
        let _files = lock_files(&self.dir)?;
        rolling_appender(&self.dir)?.append(record)
    }

    fn flush(&self) {}
}

fn shared_log(dir: &Path) -> std::io::Result<SharedLog> {
    rolling_appender(dir)?;
    Ok(SharedLog {
        dir: dir.to_path_buf(),
    })
}

fn rolling_appender(
    dir: &Path,
) -> std::io::Result<log4rs::append::rolling_file::RollingFileAppender> {
    let plain = plain_path(dir);
    let keep = keep_from_env();
    let pattern = log4rs::encode::pattern::PatternEncoder::new(PATTERN);
    let roller = log4rs::append::rolling_file::policy::compound::roll::fixed_window::FixedWindowRoller::builder()
        .build(&rotated_plain_pattern(dir), keep)
        .expect("the rotation pattern is valid");
    let trigger = log4rs::append::rolling_file::policy::compound::trigger::size::SizeTrigger::new(
        max_bytes_from_env(),
    );
    let policy = log4rs::append::rolling_file::policy::compound::CompoundPolicy::new(
        Box::new(trigger),
        Box::new(roller),
    );
    log4rs::append::rolling_file::RollingFileAppender::builder()
        .encoder(Box::new(pattern))
        .append(true)
        .build(plain, Box::new(policy))
}

pub fn init(dir: &Path, key: [u8; 32]) {
    if LOG_DIR.get().is_some_and(|started| started == dir) {
        set_key(dir, key);
        return;
    }
    init_with(dir, key, current_level().to_level_filter(), Vec::new())
        .unwrap_or_else(|e| log::error!("the log in {} is not sealed: {e}", dir.display()));
}

fn set_key(dir: &Path, key: [u8; 32]) {
    *key_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some((dir.to_path_buf(), key));
}

pub fn init_with(
    dir: &Path,
    key: [u8; 32],
    level: LevelFilter,
    extra: Vec<log4rs::config::Appender>,
) -> Result<(), String> {
    start(dir, level, extra)?;
    set_key(dir, key);
    Ok(())
}

pub fn start(
    dir: &Path,
    level: LevelFilter,
    extra: Vec<log4rs::config::Appender>,
) -> Result<(), String> {
    let _ = std::fs::create_dir_all(dir);
    match log4rs::init_config(config(dir, level, extra)?) {
        Ok(handle) => {
            let cell = HANDLE.get_or_init(|| Mutex::new(None));
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            let _ = LOG_DIR.set(dir.to_path_buf());
        }
        Err(e) => return Err(format!("the log could not start: {e}")),
    }
    Ok(())
}

pub fn seal_in(dir: &Path) {
    let key = {
        let cell = key_cell().lock().unwrap_or_else(|e| e.into_inner());
        cell.as_ref()
            .filter(|(owned, _)| owned == dir)
            .map(|(_, key)| *key)
    };
    let Some(key) = key else {
        return;
    };
    log::logger().flush();
    if let Err(e) = seal_all(dir, &key) {
        log::error!("the log could not be sealed: {e}");
    }
}

pub fn path() -> PathBuf {
    plain_path(&crate::shell::default_data_dir())
}

pub fn path_in(dir: &Path) -> PathBuf {
    plain_path(dir)
}

fn last(items: &[String], lines: usize) -> Vec<String> {
    let start = items.len().saturating_sub(lines);
    items[start..].to_vec()
}

#[derive(Debug, Default)]
pub struct Tail {
    pub lines: Vec<String>,
    pub skipped: Vec<String>,
}

pub fn tail(dir: &Path, key: &[u8; 32], lines: usize) -> std::io::Result<Tail> {
    let mut all: Vec<String> = Vec::new();
    let mut skipped = Vec::new();
    let _files = dir.exists().then(|| lock_files(dir)).transpose()?;
    let sealed = sealed_files(dir).into_iter().map(|path| (path, true));
    let plain = plain_files(dir).into_iter().map(|path| (path, false));
    for (path, is_sealed) in sealed.chain(plain) {
        if !path.exists() {
            continue;
        }
        let text =
            std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| match is_sealed {
                    true => unseal(key, &bytes)
                        .ok_or_else(|| "it does not open with this store's log key".to_string()),
                    false => Ok(bytes),
                });
        match text {
            Ok(text) => all.extend(String::from_utf8_lossy(&text).lines().map(str::to_string)),
            Err(why) => skipped.push(format!("skipped {}: {why}", path.display())),
        }
    }
    if all.is_empty() && skipped.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "the log file {} does not exist yet",
                plain_path(dir).display()
            ),
        ));
    }
    Ok(Tail {
        lines: last(&all, lines),
        skipped,
    })
}

pub fn export(dir: &Path, dest: &Path, key: &[u8; 32]) -> std::io::Result<Tail> {
    let read = tail(dir, key, usize::MAX)?;
    let mut text = read.lines.join("\n");
    text.push('\n');
    std::fs::write(dest, text)?;
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    static PROCESS_GLOBALS: Mutex<()> = Mutex::new(());

    fn own_process_globals() -> std::sync::MutexGuard<'static, ()> {
        PROCESS_GLOBALS.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn a_panic_on_a_worker_thread_leaves_its_line_in_the_log() {
        let _globals = own_process_globals();
        let dir = tempfile::tempdir().unwrap();
        init_with(dir.path(), key(), LevelFilter::Info, Vec::new()).unwrap();
        install_panic_hook();
        let joined = std::thread::Builder::new()
            .name("sync-worker".into())
            .spawn(|| {
                let data: Vec<u8> = Vec::new();
                let _ = data[3];
            })
            .unwrap()
            .join();
        assert!(joined.is_err());
        let _ = std::panic::take_hook();
        PANICKED.store(false, std::sync::atomic::Ordering::SeqCst);
        let text = std::fs::read_to_string(plain_path(dir.path())).unwrap();
        assert!(text.contains("panic at"), "{text}");
        assert!(text.contains("thread sync-worker"), "{text}");
        assert!(
            text.contains("stack backtrace") || text.contains("0:"),
            "{text}"
        );
    }

    #[test]
    fn a_marker_without_a_live_process_is_reported_as_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let dead = child.id();
        child.wait().unwrap();
        std::fs::write(
            marker_path(dir.path(), dead),
            format!("pid {dead} version 0 started 1"),
        )
        .unwrap();
        let lines = since_crash(dir.path(), &key()).unwrap().lines;
        assert!(lines[0].contains("ended uncleanly"), "{lines:?}");
        assert!(lines[0].contains(&format!("pid {dead}")), "{lines:?}");
    }

    #[test]
    fn a_live_run_and_a_clean_end_leave_no_crash_record() {
        let _globals = own_process_globals();
        let dir = tempfile::tempdir().unwrap();
        start_run(dir.path());
        assert!(stale_markers(dir.path()).is_empty());
        assert_eq!(marker_paths(dir.path()).len(), 1);
        end_run();
        assert!(marker_paths(dir.path()).is_empty());
        assert!(since_crash(dir.path(), &key()).unwrap().lines.is_empty());
    }

    #[test]
    fn starting_the_same_run_again_does_not_wait_on_its_own_marker() {
        let _globals = own_process_globals();
        let dir = tempfile::tempdir().unwrap();
        start_run(dir.path());
        let (done, finished) = std::sync::mpsc::channel();
        let again = dir.path().to_path_buf();
        std::thread::spawn(move || {
            start_run(&again);
            let _ = done.send(());
        });
        finished
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the second start blocked on the marker it already holds");
        assert_eq!(marker_paths(dir.path()).len(), 1);
        end_run();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_resource_line_reads_this_process() {
        let line = resource_line().unwrap();
        assert!(line.contains("rss_kb=") && line.contains("threads=") && line.contains("fds="));
        assert!(!line.contains("fd_limit=?"), "{line}");
    }

    fn key() -> [u8; 32] {
        derive_key(b"test-secret")
    }

    #[test]
    fn the_plain_log_is_sealed_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(plain_path(dir.path()), b"sync done\n").unwrap();
        seal_all(dir.path(), &key()).unwrap();
        assert!(!plain_path(dir.path()).exists());
        let sealed = std::fs::read(sealed_for(&plain_path(dir.path()))).unwrap();
        assert!(!sealed.windows(4).any(|w| w == b"sync"));
        let lines = tail(dir.path(), &key(), 10).unwrap().lines;
        assert_eq!(lines, vec!["sync done".to_string()]);
    }

    #[test]
    fn sealing_again_keeps_the_earlier_lines() {
        let dir = tempfile::tempdir().unwrap();
        for line in ["panic at noon\n", "started again\n"] {
            std::fs::write(plain_path(dir.path()), line).unwrap();
            seal_all(dir.path(), &key()).unwrap();
        }
        let lines = tail(dir.path(), &key(), 10).unwrap().lines;
        assert_eq!(lines, ["panic at noon", "started again"]);
    }

    #[test]
    fn one_unreadable_file_does_not_hide_the_others() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("log.0.sealed"),
            b"not sealed with this key at all",
        )
        .unwrap();
        std::fs::write(plain_path(dir.path()), b"sync done\n").unwrap();
        let read = tail(dir.path(), &key(), 10).unwrap();
        assert_eq!(read.lines, ["sync done"]);
        assert!(read.skipped[0].contains("log.0.sealed"));
        assert_eq!(
            since_crash(dir.path(), &key()).unwrap().skipped,
            read.skipped
        );
    }

    #[test]
    fn levels_come_from_the_name_and_the_environment() {
        assert_eq!(level_from_name("DEBUG"), Some(Level::Debug));
        assert_eq!(level_from_name("nope"), None);
        assert_eq!(level_name(Level::Warn), "warn");
    }

    #[test]
    fn rotated_files_are_listed_from_the_directory_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "log.1.plain",
            "log.3.plain",
            "log.2.plain",
            "log.1.sealed",
            "other.plain",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let names: Vec<String> = plain_files(dir.path())
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["log.3.plain", "log.2.plain", "log.1.plain", "log.plain"]
        );
        assert_eq!(rotated_paths(dir.path(), "sealed").len(), 1);
    }

    #[test]
    fn the_cap_and_kept_count_come_from_the_measured_sync() {
        assert_eq!(max_bytes_from_env(), BYTES_PER_SYNC * SYNCS_PER_FILE);
        assert_eq!(
            default_keep() as u64 * max_bytes_from_env(),
            SYNCS_RETAINED * BYTES_PER_SYNC
        );
        assert_eq!(keep_from_env(), default_keep());
        set_keep(9);
        assert_eq!(keep_from_env(), 9);
        set_keep(0);
    }
}
