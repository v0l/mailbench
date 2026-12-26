#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Sway {
    child: Child,
    root: PathBuf,
}

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn headless_sway() -> Option<Sway> {
    if Command::new("sway").arg("--version").output().is_err() {
        return None;
    }
    let mut bases: Vec<PathBuf> = Vec::new();
    bases.push(PathBuf::from("/tmp"));
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        bases.push(PathBuf::from(dir));
    }
    bases.push(std::env::temp_dir());
    bases.into_iter().find_map(|base| start_sway(&base))
}

fn start_sway(base: &Path) -> Option<Sway> {
    let root = tempfile::Builder::new()
        .prefix("mbsway")
        .tempdir_in(base)
        .ok()?
        .keep();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(
        root.join("config"),
        "xwayland disable\noutput HEADLESS-1 resolution 1280x720\ndefault_border none\n",
    )
    .unwrap();
    let child = Command::new("sway")
        .args(["-c", root.join("config").to_str().unwrap()])
        .env_clear()
        .env("HOME", std::env::var_os("HOME").unwrap_or_default())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("XDG_RUNTIME_DIR", &root)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut sway = Sway { child, root };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if sway.child.try_wait().ok().flatten().is_some() {
            return None;
        }
        let socket = std::fs::read_dir(&sway.root)
            .map(|d| {
                d.flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("sway-ipc."))
            })
            .unwrap_or(false);
        if socket && sway.root.join("wayland-1").exists() {
            return Some(sway);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Run {
    child: Child,
    lines: std::sync::mpsc::Receiver<String>,
    open_dir: PathBuf,
}

fn start(sway: &Sway, scratch: &Path, hook: &str) -> Run {
    let tmp = scratch.join("tmp");
    let data = scratch.join("data");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_mailbench"))
        .env_clear()
        .env("HOME", scratch)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("XDG_RUNTIME_DIR", &sway.root)
        .env("WAYLAND_DISPLAY", "wayland-1")
        .env("VK_ICD_FILENAMES", "/usr/share/vulkan/icd.d/lvp_icd.json")
        .env(
            "__EGL_VENDOR_LIBRARY_FILENAMES",
            "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
        )
        .env("TMPDIR", &tmp)
        .env("MAILBENCH_DATA", &data)
        .env("MAILBENCH_PASSWORD", "pw")
        .env("MAILBENCH_TEST_OPEN_HOOK", hook)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    Run {
        child,
        lines: rx,
        open_dir: tmp.join(mailbench::attach::OPEN_DIR_NAME),
    }
}

impl Run {
    fn wait_for_copy(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match self.lines.recv_timeout(Duration::from_millis(200)) {
                Ok(l) if l == "hook copy written" => return,
                Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => panic!("the app exited before writing the copy"),
            }
            assert!(Instant::now() < deadline, "app never wrote the copy");
        }
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "app did not exit");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.child.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn copies(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
}

fn signal_wipes(name: &str) {
    let Some(sway) = headless_sway() else {
        eprintln!("sway missing, skipping");
        return;
    };
    let dir = scratch();
    let mut run = start(&sway, dir.path(), "write");
    run.wait_for_copy();
    assert_eq!(copies(&run.open_dir), 1);
    run.signal(name);
    run.wait_exit();
    assert!(!run.open_dir.exists(), "open folder survived {name}");
}

#[test]
fn sigterm_wipes_the_open_folder() {
    signal_wipes("TERM");
}

#[test]
fn sigint_wipes_the_open_folder() {
    signal_wipes("INT");
}

#[test]
fn panic_wipes_the_open_folder() {
    let Some(sway) = headless_sway() else {
        eprintln!("sway missing, skipping");
        return;
    };
    let dir = scratch();
    let mut run = start(&sway, dir.path(), "panic");
    run.wait_for_copy();
    let status = run.wait_exit();
    assert!(!status.success());
    assert!(!run.open_dir.exists(), "open folder survived the panic");
}

#[test]
fn start_wipes_a_folder_left_by_a_killed_run() {
    let Some(sway) = headless_sway() else {
        eprintln!("sway missing, skipping");
        return;
    };
    let dir = scratch();
    let mut first = start(&sway, dir.path(), "write");
    first.wait_for_copy();
    first.signal("KILL");
    first.wait_exit();
    let leftover = first.open_dir.clone();
    assert_eq!(copies(&leftover), 1, "SIGKILL should leave the copy behind");
    let stale = std::fs::read_dir(&leftover)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut second = start(&sway, dir.path(), "write");
    second.wait_for_copy();
    assert_eq!(copies(&second.open_dir), 1);
    assert!(
        !stale.exists(),
        "leftover copy from the killed run survived the start"
    );
    second.signal("TERM");
    second.wait_exit();
    assert!(!second.open_dir.exists());
}
