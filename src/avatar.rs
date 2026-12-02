use crate::store::Store;
use image::{DynamicImage, ImageDecoder, ImageReader};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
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
    url.len() <= MAX_URL && url.starts_with("https://") && !url.contains(|c: char| c.is_whitespace() || c.is_control())
}

pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return public_v4(Ipv4Addr::new(a, b, c, d));
    }
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        || s[..6] == [0, 0, 0, 0, 0, 0])
}

struct PublicOnly;

impl ureq::Resolver for PublicOnly {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        let found: Vec<SocketAddr> = netloc.to_socket_addrs()?.filter(|a| is_public(a.ip())).collect();
        if found.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "address is not public"));
        }
        Ok(found)
    }
}

pub fn fetch_public(url: &str) -> Result<Vec<u8>, String> {
    if !valid_url(url) {
        return Err("only https picture addresses are fetched".into());
    }
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(3).https_only(true).resolver(PublicOnly).build();
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    resp.into_reader().take(MAX_DOWNLOAD + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > MAX_DOWNLOAD {
        return Err("the picture is larger than 1 MB".into());
    }
    Ok(out)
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
        return Err(format!("the picture is {w} by {h} pixels, over the 4 megapixel limit"));
    }
    let mut decoder = ImageReader::with_format(Cursor::new(data), format).into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let small = DynamicImage::ImageRgba8(img.thumbnail(THUMB_EDGE, THUMB_EDGE).to_rgba8());
    let mut out = Vec::new();
    small.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn key_of(url: &str) -> String {
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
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
    let Ok(all) = store.scan_prefix(KIND, "") else { return };
    let mut stamped: Vec<(u64, String)> = all
        .into_iter()
        .map(|(id, v)| (v.get(..8).and_then(|b| b.try_into().ok()).map_or(0, u64::from_be_bytes), id))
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
        Avatars { inner: Arc::default(), fetcher: Mutex::new(Arc::new(fetch_public)) }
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
        if let Some(png) = store.get(KIND, &key).ok().flatten().and_then(|r| unpack(&r).map(<[u8]>::to_vec)) {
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
            let _ = store.put(KIND, &key, &pack(&png));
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
