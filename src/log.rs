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
static KEY: OnceLock<Mutex<Option<[u8; 32]>>> = OnceLock::new();
pub const REDACTED: &str = "async_imap::imap_stream";

fn level_cell() -> &'static Mutex<Level> {
    LEVEL.get_or_init(|| Mutex::new(level_from_env().unwrap_or(Level::Info)))
}

fn key_cell() -> &'static Mutex<Option<[u8; 32]>> {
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
    let dir = crate::shell::default_data_dir();
    let Ok(appender) = rolling_appender(&dir) else {
        return;
    };
    let Ok(config) = log4rs::Config::builder()
        .appender(log4rs::config::Appender::builder().build("mailbench", Box::new(appender)))
        .build(
            log4rs::config::Root::builder()
                .appender("mailbench")
                .build(LevelFilter::max()),
        )
    else {
        return;
    };
    handle.set_config(config);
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

pub fn plain_path_for(dir: &Path) -> PathBuf {
    plain_path(dir)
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

fn seal_file(from: &Path, to: &Path, key: &[u8; 32]) -> std::io::Result<()> {
    let data = std::fs::read(from)?;
    let bytes = seal_bytes(key, &data);
    std::fs::write(to, bytes)?;
    std::fs::remove_file(from).ok();
    Ok(())
}

fn log_files(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut out = rotated_paths(dir, extension);
    out.push(plain_path(dir).with_extension(extension));
    out
}

pub fn plain_files(dir: &Path) -> Vec<PathBuf> {
    log_files(dir, "plain")
}

fn sealed_for(plain: &Path) -> PathBuf {
    plain.with_extension("sealed")
}

pub fn seal_all(dir: &Path, key: &[u8; 32]) -> std::io::Result<()> {
    for plain in plain_files(dir) {
        if plain.exists() {
            seal_file(&plain, &sealed_for(&plain), key)?;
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
        log::error!("panic at {at}: {payload}\n{backtrace}");
        previous(info);
    }));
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

pub fn init(key: [u8; 32]) {
    let dir = crate::shell::default_data_dir();
    init_with(&dir, key, current_level().to_level_filter(), Vec::new())
        .unwrap_or_else(|e| log::error!("the log could not start: {e}"));
}

pub fn init_with(
    dir: &Path,
    key: [u8; 32],
    level: LevelFilter,
    extra: Vec<log4rs::config::Appender>,
) -> Result<(), String> {
    let _ = std::fs::create_dir_all(dir);
    let appender =
        rolling_appender(dir).map_err(|e| format!("the log file could not be opened: {e}"))?;
    let mut root = log4rs::config::Root::builder()
        .appender("mailbench")
        .build(level);
    if !extra.is_empty() {
        root = log4rs::config::Root::builder()
            .appender("mailbench")
            .appender("capture")
            .build(level);
    }
    let mut builder = log4rs::Config::builder()
        .appender(log4rs::config::Appender::builder().build("mailbench", Box::new(appender)));
    for appender in extra {
        builder = builder.appender(appender);
    }
    let config = builder
        .logger(
            log4rs::config::Logger::builder()
                .additive(false)
                .build(REDACTED, log::LevelFilter::Off),
        )
        .build(root)
        .map_err(|e| format!("the log config could not be built: {e}"))?;
    match log4rs::init_config(config) {
        Ok(handle) => {
            let cell = HANDLE.get_or_init(|| Mutex::new(None));
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }
        Err(e) => return Err(format!("the log could not start: {e}")),
    }
    *key_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(key);
    Ok(())
}

pub fn seal() {
    let dir = crate::shell::default_data_dir();
    seal_in(&dir);
}

pub fn seal_in(dir: &Path) {
    let key = {
        let cell = key_cell().lock().unwrap_or_else(|e| e.into_inner());
        cell.as_ref().copied()
    };
    if let Some(key) = key
        && let Err(e) = seal_all(dir, &key)
    {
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

pub fn tail(dir: &Path, key: &[u8; 32], lines: usize) -> std::io::Result<Vec<String>> {
    let mut all: Vec<String> = Vec::new();
    for plain in plain_files(dir) {
        if plain.exists() {
            let text = std::fs::read_to_string(&plain)?;
            all.extend(text.lines().map(str::to_string));
        }
    }
    if all.is_empty() {
        for sealed in log_files(dir, "sealed") {
            if sealed.exists() {
                let blob = std::fs::read(&sealed)?;
                let text = unseal(key, &blob).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "the sealed log could not be opened",
                    )
                })?;
                all.extend(String::from_utf8_lossy(&text).lines().map(str::to_string));
            }
        }
    }
    if all.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "the log file {} does not exist yet",
                plain_path(dir).display()
            ),
        ));
    }
    Ok(last(&all, lines))
}

pub fn export(dir: &Path, dest: &Path, key: &[u8; 32]) -> std::io::Result<usize> {
    let lines = tail(dir, key, usize::MAX)?;
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::write(dest, text)?;
    Ok(lines.len())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let lines = tail(dir.path(), &key(), 10).unwrap();
        assert_eq!(lines, vec!["sync done".to_string()]);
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
