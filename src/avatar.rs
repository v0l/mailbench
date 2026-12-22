use crate::store::Store;
use image::{DynamicImage, ImageDecoder, ImageReader};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const KIND: &str = "avatar";
pub const MAX_DOWNLOAD: u64 = 1024 * 1024;
pub const MAX_PIXELS: u64 = 4_000_000;
pub const THUMB_EDGE: u32 = 96;
pub const MAX_CACHED: usize = 300;
const KEEP_AFTER_EVICT: usize = MAX_CACHED * 3 / 4;
const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_URL: usize = 2048;

pub type Fetcher = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

pub fn may_fetch(enabled: bool, remote_blocked: bool, offline: bool) -> bool {
    enabled && !remote_blocked && !offline
}

pub fn valid_url(url: &str) -> bool {
    url.len() <= MAX_URL
        && url.starts_with("https://")
        && !url.contains(|c: char| c.is_whitespace() || c.is_control())
}

pub use crate::net::is_public;

pub fn fetch_public(url: &str) -> Result<Vec<u8>, String> {
    if !valid_url(url) {
        return Err("only https picture addresses are fetched".into());
    }
    crate::net::get_public(url, MAX_DOWNLOAD, TIMEOUT, 3, true).map_err(|e| {
        if e.contains("larger") {
            "the picture is larger than 1 MB".into()
        } else {
            e
        }
    })
}

pub fn thumbnail_png(data: &[u8]) -> Result<Vec<u8>, String> {
    let mime = crate::inline::sniff(data).ok_or("not a PNG, JPEG, GIF or WebP picture")?;
    let format = match mime {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/gif" => image::ImageFormat::Gif,
        _ => image::ImageFormat::WebP,
    };
    let reader = ImageReader::with_format(Cursor::new(data), format);
    let (w, h) = reader.into_dimensions().map_err(|e| e.to_string())?;
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!(
            "the picture is {w} by {h} pixels, over the 4 megapixel limit"
        ));
    }
    let mut decoder = ImageReader::with_format(Cursor::new(data), format)
        .into_decoder()
        .map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let small = DynamicImage::ImageRgba8(img.thumbnail(THUMB_EDGE, THUMB_EDGE).to_rgba8());
    let mut out = Vec::new();
    small
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn key_of(url: &str) -> String {
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn pack(png: &[u8]) -> Vec<u8> {
    let mut out = now_ms().to_be_bytes().to_vec();
    out.extend_from_slice(png);
    out
}

fn unpack(record: &[u8]) -> Option<&[u8]> {
    record.get(8..).filter(|p| !p.is_empty())
}

pub fn evict(store: &Store) {
    let Ok(count) = store.count(KIND) else { return };
    if count as usize <= MAX_CACHED {
        return;
    }
    let Ok(all) = store.scan_prefix(KIND, "") else {
        return;
    };
    let mut stamped: Vec<(u64, String)> = all
        .into_iter()
        .map(|(id, v)| {
            (
                v.get(..8)
                    .and_then(|b| b.try_into().ok())
                    .map_or(0, u64::from_be_bytes),
                id,
            )
        })
        .collect();
    stamped.sort();
    let drop = stamped.len().saturating_sub(KEEP_AFTER_EVICT);
    for (_, id) in stamped.into_iter().take(drop) {
        let _ = store.delete(KIND, &id);
    }
}

enum Slot {
    Pending,
    Failed,
    Ready(Arc<Vec<u8>>),
}

#[derive(Default)]
struct Inner {
    slots: Mutex<HashMap<String, Slot>>,
    done: Mutex<Vec<(String, Vec<u8>)>>,
    ctx: Mutex<Option<egui::Context>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Avatars {
    inner: Arc<Inner>,
    fetcher: Mutex<Fetcher>,
}

impl Default for Avatars {
    fn default() -> Self {
        Avatars {
            inner: Arc::default(),
            fetcher: Mutex::new(Arc::new(fetch_public)),
        }
    }
}

impl Avatars {
    pub fn set_fetcher(&self, fetcher: Fetcher) {
        *lock(&self.fetcher) = fetcher;
    }

    pub fn attach(&self, ctx: &egui::Context) {
        *lock(&self.inner.ctx) = Some(ctx.clone());
    }

    pub fn get(&self, store: &Store, url: &str, fetch: bool) -> Option<Arc<Vec<u8>>> {
        if !valid_url(url) {
            return None;
        }
        self.persist_done(store);
        let key = key_of(url);
        match lock(&self.inner.slots).get(&key) {
            Some(Slot::Ready(png)) => return Some(png.clone()),
            Some(Slot::Pending | Slot::Failed) => return None,
            None => {}
        }
        if let Some(png) = store
            .get(KIND, &key)
            .ok()
            .flatten()
            .and_then(|r| unpack(&r).map(<[u8]>::to_vec))
        {
            let png = Arc::new(png);
            lock(&self.inner.slots).insert(key, Slot::Ready(png.clone()));
            return Some(png);
        }
        if fetch {
            lock(&self.inner.slots).insert(key.clone(), Slot::Pending);
            self.spawn(url.to_string(), key);
        }
        None
    }

    fn persist_done(&self, store: &Store) {
        let done: Vec<_> = std::mem::take(&mut *lock(&self.inner.done));
        if done.is_empty() {
            return;
        }
        for (key, png) in done {
            if store.put(KIND, &key, &pack(&png)).is_err() {
                lock(&self.inner.done).push((key, png));
            }
        }
        evict(store);
    }

    fn spawn(&self, url: String, key: String) {
        let inner = self.inner.clone();
        let fetcher = lock(&self.fetcher).clone();
        crate::runtime::handle().spawn_blocking(move || {
            let png = fetcher(&url).and_then(|raw| thumbnail_png(&raw));
            match png {
                Ok(png) => {
                    lock(&inner.slots).insert(key.clone(), Slot::Ready(Arc::new(png.clone())));
                    lock(&inner.done).push((key, png));
                }
                Err(_) => {
                    lock(&inner.slots).insert(key, Slot::Failed);
                }
            }
            if let Some(ctx) = lock(&inner.ctx).as_ref() {
                ctx.request_repaint();
            }
        });
    }
}
