use mailbench::avatar::*;
use mailbench::store::{KdfParams, Store};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 90, 255]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn store(dir: &tempfile::TempDir) -> Store {
    Store::create(
        &dir.path().join("mail.db"),
        None,
        Some(("pw", KdfParams::fast())),
    )
    .unwrap()
}

fn counting(bytes: Vec<u8>) -> (Fetcher, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let fetcher: Fetcher = Arc::new(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Ok(bytes.clone())
    });
    (fetcher, calls)
}

fn wait_for(a: &Avatars, s: &Store, url: &str) -> Option<Arc<Vec<u8>>> {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(p) = a.get(s, url, true) {
            return Some(p);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn nothing_is_fetched_when_offline_or_remote_content_is_blocked() {
    assert!(may_fetch(true, false, false));
    assert!(!may_fetch(true, false, true));
    assert!(!may_fetch(true, true, false));
    assert!(!may_fetch(false, false, false));
}

#[test]
fn a_lookup_that_may_not_fetch_never_calls_the_fetcher() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir);
    let a = Avatars::default();
    let (fetcher, calls) = counting(png(8, 8));
    a.set_fetcher(fetcher);
    for _ in 0..5 {
        assert!(a.get(&s, "https://img.example/a.png", false).is_none());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn private_loopback_and_link_local_addresses_are_refused() {
    for ip in [
        "127.0.0.1",
        "10.0.0.5",
        "192.168.1.20",
        "172.16.4.4",
        "169.254.169.254",
        "0.0.0.0",
        "100.64.0.1",
        "::1",
        "fe80::1",
        "fd00::1",
        "::ffff:127.0.0.1",
        "::ffff:10.1.2.3",
    ] {
        assert!(!is_public(ip.parse::<IpAddr>().unwrap()), "{ip}");
    }
    for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
        assert!(is_public(ip.parse::<IpAddr>().unwrap()), "{ip}");
    }
}

#[test]
fn fetching_a_loopback_or_plain_http_picture_fails_before_any_request() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(fetch_public(&format!("https://127.0.0.1:{port}/a.png")).is_err());
    assert!(fetch_public(&format!("https://localhost:{port}/a.png")).is_err());
    assert!(fetch_public(&format!("http://127.0.0.1:{port}/a.png")).is_err());
    assert!(listener.accept().is_err());
}

#[test]
fn only_https_urls_are_valid() {
    assert!(valid_url("https://img.example/a.png"));
    assert!(!valid_url("http://img.example/a.png"));
    assert!(!valid_url("file:///etc/passwd"));
    assert!(!valid_url("https://img.example/a b.png"));
    assert!(!valid_url(&format!(
        "https://img.example/{}",
        "a".repeat(3000)
    )));
}

#[test]
fn a_picture_over_four_megapixels_is_refused() {
    assert!(thumbnail_png(&png(2001, 2001)).is_err());
    assert!(thumbnail_png(&png(2000, 2000)).is_ok());
}

#[test]
fn something_that_is_not_a_picture_is_refused() {
    assert!(thumbnail_png(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>").is_err());
    assert!(thumbnail_png(b"not an image").is_err());
}

#[test]
fn the_thumbnail_is_small_and_carries_no_metadata() {
    let mut with_text = png(300, 200);
    let text = b"tEXtComment\0secret-location";
    let at = 33;
    let mut chunk = (text.len() as u32 - 4 + 4).to_be_bytes().to_vec();
    chunk.clear();
    chunk.extend_from_slice(&(text.len() as u32 - 4).to_be_bytes());
    chunk.extend_from_slice(text);
    chunk.extend_from_slice(&[0, 0, 0, 0]);
    with_text.splice(at..at, chunk);
    let thumb = thumbnail_png(&with_text).unwrap();
    let img = image::load_from_memory(&thumb).unwrap();
    assert!(img.width().max(img.height()) <= THUMB_EDGE);
    assert!(!thumb.windows(15).any(|w| w == b"secret-location"));
}

#[test]
fn the_cached_thumbnail_is_encrypted_in_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir);
    let a = Avatars::default();
    let (fetcher, calls) = counting(png(64, 64));
    a.set_fetcher(fetcher);
    let url = "https://img.example/a.png";
    let shown = wait_for(&a, &s, url).expect("fetched");
    assert!(shown.starts_with(b"\x89PNG"));
    assert_eq!(s.count(KIND).unwrap(), 1);
    let raw = std::fs::read(dir.path().join("mail.db")).unwrap();
    let wal = std::fs::read(dir.path().join("mail.db-wal")).unwrap_or_default();
    for bytes in [&raw, &wal] {
        assert!(!bytes.windows(4).any(|w| w == b"IHDR"));
        assert!(!bytes.windows(url.len()).any(|w| w == url.as_bytes()));
    }
    let again = Avatars::default();
    let (fetcher, calls_again) = counting(Vec::new());
    again.set_fetcher(fetcher);
    assert!(again.get(&s, url, false).is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(calls_again.load(Ordering::SeqCst), 0);
}

#[test]
fn a_failed_fetch_is_not_retried_every_frame() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir);
    let a = Avatars::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    a.set_fetcher(Arc::new(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Err("down".into())
    }));
    for _ in 0..20 {
        assert!(a.get(&s, "https://img.example/a.png", true).is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_cache_is_evicted_to_its_limit_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir);
    let a = Avatars::default();
    let (fetcher, _) = counting(png(16, 16));
    a.set_fetcher(fetcher);
    for i in 0..MAX_CACHED + 10 {
        let url = format!("https://img.example/{i}.png");
        wait_for(&a, &s, &url).expect("fetched");
        std::thread::sleep(Duration::from_millis(2));
    }
    a.get(&s, "https://img.example/none.png", false);
    assert!(s.count(KIND).unwrap() as usize <= MAX_CACHED);
    assert!(
        s.get(
            KIND,
            &key_of(&format!("https://img.example/{}.png", MAX_CACHED + 9))
        )
        .unwrap()
        .is_some()
    );
}
