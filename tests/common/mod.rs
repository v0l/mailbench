#![allow(dead_code)]

pub mod failing;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const IMAGES: &str = include_str!("../fixtures/images.env");

fn image(key: &str) -> &'static str {
    IMAGES
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("no image {key} in tests/fixtures/images.env"))
}

fn quiet_setup() -> eframe::egui_wgpu::WgpuSetup {
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupExisting, wgpu};
    static SHARED: OnceLock<WgpuSetupExisting> = OnceLock::new();
    let existing = SHARED.get_or_init(|| {
        let WgpuSetup::CreateNew(mut create) = egui_kittest::wgpu::default_wgpu_setup() else {
            unreachable!()
        };
        create.instance_descriptor.flags = wgpu::InstanceFlags::empty();
        if cfg!(target_os = "linux") {
            create.instance_descriptor.backends = wgpu::Backends::VULKAN;
        }
        create.native_adapter_selector = Some(std::sync::Arc::new(|adapters, _| {
            adapters
                .iter()
                .find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu)
                .or_else(|| adapters.first())
                .cloned()
                .ok_or_else(|| "no adapter".to_owned())
        }));
        let state = egui_kittest::wgpu::create_render_state(
            WgpuSetup::CreateNew(create),
            eframe::egui_wgpu::RendererOptions::PREDICTABLE,
        );
        WgpuSetupExisting {
            instance: state.instance.clone(),
            adapter: state.adapter.clone(),
            device: state.device.clone(),
            queue: state.queue.clone(),
        }
    });
    WgpuSetup::Existing(existing.clone())
}

pub fn quiet_renderer() -> egui_kittest::LazyRenderer {
    egui_kittest::LazyRenderer::new(|| {
        egui_kittest::wgpu::WgpuTestRenderer::from_setup(quiet_setup())
    })
}

pub fn screens_dir() -> std::path::PathBuf {
    let d = std::env::var_os("SCREENS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("screens"));
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub const REFRESH_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 60);

pub fn hold_window() -> Duration {
    Duration::from_secs(mailbench::mailstore::SEND_HOLD_SECS)
}

pub fn quiet_window() -> Duration {
    hold_window() / 3
}

pub fn stays(what: &str, window: Duration, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + window;
    while Instant::now() < end {
        assert!(cond(), "{what} changed within {window:?}");
        std::thread::sleep(REFRESH_INTERVAL);
    }
}

pub const GM_IMAP: u16 = 3143;
pub const GM_IMAPS: u16 = 3993;
pub const GM_SMTP: u16 = 3025;
pub const GM_SMTPS: u16 = 3465;
pub const GM_API: u16 = 8080;
pub const DC_IMAP: u16 = 3144;
pub const DC_IMAPS: u16 = 3994;

pub fn docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn require_docker() -> bool {
    std::env::var("MAILBENCH_REQUIRE_DOCKER").is_ok_and(|v| v == "1")
}

pub fn docker_missing(target: &str, required: bool) -> bool {
    assert!(
        !required,
        "docker is required for {target} tests (MAILBENCH_REQUIRE_DOCKER=1)"
    );
    eprintln!("docker missing, skipping {target} test");
    false
}

fn greenmail_ready() -> bool {
    Command::new("curl")
        .args([
            "-sf",
            "-m",
            "2",
            &format!("localhost:{GM_API}/api/service/readiness"),
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        && imap_greeting(GM_IMAP)
        && smtp_greeting(GM_SMTP)
}

fn read_greeting(port: u16, prefix: &[u8]) -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 64];
    matches!(s.read(&mut buf), Ok(n) if n >= prefix.len() && buf.starts_with(prefix))
}

fn imap_greeting(port: u16) -> bool {
    read_greeting(port, b"* OK")
}

fn smtp_greeting(port: u16) -> bool {
    read_greeting(port, b"220")
}

fn dovecot_ready() -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", DC_IMAP)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let mut buf = [0u8; 256];
    let Ok(n) = s.read(&mut buf) else {
        return false;
    };
    if !buf[..n].starts_with(b"* OK") {
        return false;
    }
    let _ = s.write_all(b"a CAPABILITY\r\n");
    let mut more = [0u8; 512];
    let m = s.read(&mut more).unwrap_or(0);
    let mut all = buf[..n].to_vec();
    all.extend_from_slice(&more[..m]);
    String::from_utf8_lossy(&all).contains("STARTTLS")
        && TcpStream::connect(("127.0.0.1", DC_IMAPS)).is_ok()
}

fn wait(what: &str, container: &str, ready: fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "{what} did not become ready\n{}",
            container_report(container)
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn clear_stopped(name: &str) {
    let _ = Command::new("docker").args(["rm", name]).output();
}

fn expect(reader: &mut BufReader<TcpStream>, code: &str) {
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with(code), "{line}");
        if line.as_bytes().get(3) != Some(&b'-') {
            return;
        }
    }
}

pub fn deliver(to: &str, raw: &[u8]) {
    let stream = TcpStream::connect(("127.0.0.1", 3025)).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    expect(&mut reader, "220");
    out.write_all(b"HELO tests\r\n").unwrap();
    expect(&mut reader, "250");
    out.write_all(b"MAIL FROM:<tests@localhost>\r\n").unwrap();
    expect(&mut reader, "250");
    out.write_all(format!("RCPT TO:<{to}@localhost>\r\n").as_bytes())
        .unwrap();
    expect(&mut reader, "250");
    out.write_all(b"DATA\r\n").unwrap();
    expect(&mut reader, "354");
    out.write_all(raw).unwrap();
    out.write_all(b"\r\n.\r\n").unwrap();
    expect(&mut reader, "250");
    out.write_all(b"QUIT\r\n").unwrap();
}

pub fn greenmail() -> bool {
    static LOCK: OnceLock<Mutex<bool>> = OnceLock::new();
    let mut ok = LOCK
        .get_or_init(|| Mutex::new(false))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *ok {
        return true;
    }
    if !greenmail_ready() {
        if !docker_available() {
            return docker_missing("greenmail", require_docker());
        }
        clear_stopped("mailbench-greenmail");
        let _ = Command::new("docker")
            .args([
                "run",
                "-d",
                "--name",
                "mailbench-greenmail",
                "-p",
                "127.0.0.1:3025:3025",
                "-p",
                "127.0.0.1:3143:3143",
                "-p",
                "127.0.0.1:3465:3465",
                "-p",
                "127.0.0.1:3993:3993",
                "-p",
                "127.0.0.1:8080:8080",
                "-e",
                "GREENMAIL_OPTS=-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0",
                image("GREENMAIL_IMAGE"),
            ])
            .output();
        wait("greenmail", "mailbench-greenmail", greenmail_ready);
    }
    *ok = true;
    true
}

pub fn dovecot() -> bool {
    static LOCK: OnceLock<Mutex<bool>> = OnceLock::new();
    let mut ok = LOCK
        .get_or_init(|| Mutex::new(false))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *ok {
        return true;
    }
    if !dovecot_ready() {
        if !docker_available() {
            return docker_missing("dovecot", require_docker());
        }
        let conf = format!(
            "{}/tests/fixtures/dovecot/dovecot.conf:/etc/dovecot/dovecot.conf:ro",
            env!("CARGO_MANIFEST_DIR")
        );
        clear_stopped("mailbench-dovecot");
        let _ = Command::new("docker")
            .args([
                "run",
                "-d",
                "--name",
                "mailbench-dovecot",
                "-p",
                "127.0.0.1:3144:143",
                "-p",
                "127.0.0.1:3994:993",
                "-v",
                &conf,
                image("DOVECOT_IMAGE"),
            ])
            .output();
        wait("dovecot", "mailbench-dovecot", dovecot_ready);
    }
    *ok = true;
    true
}

pub const SW_ADMIN: &str = "admin:adminsecret";

pub struct StalwartPorts {
    pub http: u16,
    pub imap: u16,
    pub smtp: u16,
}

static STALWART: OnceLock<Option<StalwartPorts>> = OnceLock::new();

pub fn sw_http() -> u16 {
    stalwart_ports().http
}

pub fn sw_imap() -> u16 {
    stalwart_ports().imap
}

pub fn sw_smtp() -> u16 {
    stalwart_ports().smtp
}

fn stalwart_ports() -> &'static StalwartPorts {
    STALWART
        .get()
        .and_then(|p| p.as_ref())
        .expect("call common::stalwart() first")
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub const RELAY_PORT_COLLISION_RETRIES: usize = 50;

pub async fn relay() -> nostr_relay_builder::LocalRelay {
    relay_on(free_port, RELAY_PORT_COLLISION_RETRIES).await
}

pub async fn relay_on(
    mut pick_port: impl FnMut() -> u16,
    tries: usize,
) -> nostr_relay_builder::LocalRelay {
    use nostr_relay_builder::{Error, LocalRelay, RelayBuilder};
    let mut last = None;
    for _ in 0..tries {
        let relay = LocalRelay::new(RelayBuilder::default().port(pick_port()));
        match relay.run().await {
            Ok(()) => return relay,
            Err(Error::IO(e)) if e.kind() == std::io::ErrorKind::AddrInUse => last = Some(e),
            Err(e) => panic!("relay failed to start: {e}"),
        }
    }
    panic!("no free relay port after {tries} tries: {last:?}")
}

struct ContainerGuard(String);

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

fn remove_when_process_exits(name: &str) {
    let script = format!(
        "while kill -0 {} 2>/dev/null; do sleep 1; done; docker rm -f {name} >/dev/null 2>&1",
        std::process::id()
    );
    let _ = Command::new("sh")
        .args(["-c", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn start_stalwart() -> StalwartPorts {
    let ports = StalwartPorts {
        http: free_port(),
        imap: free_port(),
        smtp: free_port(),
    };
    let name = format!("mailbench-stalwart-{}", std::process::id());
    let conf_path = std::env::temp_dir().join(format!("{name}.toml"));
    let template = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/stalwart/config.toml"
    ))
    .unwrap();
    std::fs::write(
        &conf_path,
        template.replace("[::]:8090", &format!("[::]:{}", ports.http)),
    )
    .unwrap();
    let conf = format!("{}:/opt/stalwart/etc/config.toml:ro", conf_path.display());
    let guard = ContainerGuard(name.clone());
    let out = Command::new("docker")
        .args([
            "run",
            "-d",
            "--name",
            &name,
            "-p",
            &format!("127.0.0.1:{}:{}", ports.http, ports.http),
            "-p",
            &format!("127.0.0.1:{}:143", ports.imap),
            "-p",
            &format!("127.0.0.1:{}:25", ports.smtp),
            "-v",
            &conf,
            image("STALWART_IMAGE"),
        ])
        .output()
        .expect("docker run");
    assert!(
        out.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    remove_when_process_exits(&name);
    let deadline = Instant::now() + Duration::from_secs(90);
    while !stalwart_ready(ports.http) {
        assert!(
            Instant::now() < deadline,
            "stalwart did not become ready\n{}",
            container_report(&name)
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    std::mem::forget(guard);
    ports
}

fn stalwart_ready(http: u16) -> bool {
    Command::new("curl")
        .args([
            "-sf",
            "-m",
            "2",
            "-o",
            "/dev/null",
            "-u",
            SW_ADMIN,
            &format!("127.0.0.1:{http}/api/principal?limit=1"),
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn stalwart_post(path: &str, body: &str) -> String {
    let out = Command::new("curl")
        .args([
            "-s",
            "-m",
            "5",
            "-u",
            SW_ADMIN,
            "-XPOST",
            &format!("127.0.0.1:{}{path}", sw_http()),
            "-H",
            "content-type: application/json",
            "-d",
            body,
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn stalwart() -> bool {
    let started = STALWART.get_or_init(|| {
        if !docker_available() {
            docker_missing("stalwart", require_docker());
            return None;
        }
        let ports = start_stalwart();
        Some(ports)
    });
    if started.is_none() {
        return false;
    }
    static DOMAIN: OnceLock<()> = OnceLock::new();
    DOMAIN.get_or_init(|| {
        stalwart_post(
            "/api/principal",
            r#"{"type":"domain","name":"example.org"}"#,
        );
    });
    true
}

const STRFRY_READY_DEADLINE: Duration = Duration::from_secs(30);

fn strfry_ready(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_secs(1),
    ) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let request = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    if s.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    matches!(s.read(&mut buf), Ok(n) if buf[..n].starts_with(b"HTTP/1.1 101"))
}

fn container_logs(name: &str) -> String {
    Command::new("docker")
        .args(["logs", name])
        .output()
        .map(|o| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        })
        .unwrap_or_default()
}

fn container_report(name: &str) -> String {
    let state = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{.State.Status}} {{.State.ExitCode}} {{.State.Error}}",
            name,
        ])
        .output()
        .map(|o| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        })
        .unwrap_or_default();
    format!(
        "container {name} state: {}\ndocker logs:\n{}",
        state.trim(),
        container_logs(name)
    )
}

fn start_strfry() -> String {
    let port = free_port();
    let name = format!("mailbench-strfry-{}", std::process::id());
    let guard = ContainerGuard(name.clone());
    let conf_path = std::env::temp_dir().join(format!("{name}.conf"));
    let template = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/strfry/strfry.conf"
    ))
    .unwrap();
    std::fs::write(
        &conf_path,
        template.replace("SERVICE_URL", &format!("ws://127.0.0.1:{port}")),
    )
    .unwrap();
    let conf = format!("{}:/etc/strfry.conf:ro", conf_path.display());
    let out = Command::new("docker")
        .args([
            "run",
            "-d",
            "--name",
            &name,
            "-p",
            &format!("127.0.0.1:{port}:7777"),
            "-v",
            &conf,
            image("STRFRY_IMAGE"),
            "--config=/etc/strfry.conf",
            "relay",
        ])
        .output()
        .expect("docker run");
    assert!(
        out.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    remove_when_process_exits(&name);
    let deadline = Instant::now() + STRFRY_READY_DEADLINE;
    while !strfry_ready(port) {
        assert!(
            Instant::now() < deadline,
            "strfry did not accept a websocket handshake in {STRFRY_READY_DEADLINE:?}\n{}",
            container_report(&name)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::mem::forget(guard);
    format!("ws://127.0.0.1:{port}")
}

static STRFRY: OnceLock<Option<String>> = OnceLock::new();

pub fn strfry() -> Option<String> {
    STRFRY
        .get_or_init(|| {
            if !docker_available() {
                docker_missing("strfry", require_docker());
                return None;
            }
            Some(start_strfry())
        })
        .clone()
}

pub fn create_stalwart_user(name: &str) {
    let body = format!(
        r#"{{"type":"individual","name":"{name}","secrets":["secret"],"emails":["{name}@example.org"],"quota":0,"roles":["user"]}}"#
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if stalwart_post("/api/principal", &body).contains("\"data\"") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "could not create stalwart user {name}"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub fn create_greenmail_user(name: &str) {
    create_greenmail_user_with(name, "secret")
}

pub fn create_greenmail_user_with(name: &str, password: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let out = Command::new("curl")
            .args([
                "-s",
                "-m",
                "5",
                "-XPOST",
                &format!("localhost:{GM_API}/api/user"),
                "-H",
                "content-type: application/json",
                "-d",
                &format!(
                    r#"{{"login":"{name}","email":"{name}@localhost","password":"{password}"}}"#
                ),
            ])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&out.stdout).contains(name) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "could not create greenmail user {name}"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub async fn bunker_answers(bunker_uri: &str, budget: Duration) {
    use nostr_connect::prelude::*;
    let deadline = Instant::now() + budget;
    loop {
        let uri = NostrConnectURI::parse(bunker_uri).unwrap();
        let ready = match nostr_connect::client::NostrConnect::new(
            uri,
            nostr_sdk::Keys::generate(),
            Duration::from_secs(2),
            None,
        ) {
            Ok(c) => c.get_public_key().await.is_ok(),
            Err(_) => false,
        };
        if ready {
            return;
        }
        assert!(Instant::now() < deadline, "the bunker never answered");
    }
}

pub fn wait_for_bunker(bunker_uri: &str, budget: Duration) {
    mailbench::runtime::block_on(bunker_answers(bunker_uri, budget));
}

pub fn run_until<S>(
    h: &mut egui_kittest::Harness<'static, S>,
    what: &str,
    budget: Duration,
    cond: impl Fn(&S) -> bool,
) {
    let deadline = Instant::now() + budget;
    loop {
        h.run_ok();
        if cond(h.state()) {
            h.run_ok();
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(REFRESH_INTERVAL);
    }
}

pub fn run_for<S>(h: &mut egui_kittest::Harness<'static, S>, span: Duration) {
    let end = Instant::now() + span;
    while Instant::now() < end {
        h.run_ok();
        std::thread::sleep(REFRESH_INTERVAL);
    }
    h.run();
}
