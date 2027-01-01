use log::LevelFilter;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

const ROLE: &str = "MAILBENCH_TEST_ROLE";
const DIR: &str = "MAILBENCH_TEST_DIR";
const KEY: [u8; 32] = [9; 32];
const PROCESSES: [&str; 2] = ["first", "second"];
const THREADS: usize = 2;
const LINES: usize = 200;

fn write_while_sealing(dir: &Path, name: &str) {
    mailbench::log::init_with(dir, KEY, LevelFilter::Info, Vec::new()).unwrap();
    std::thread::scope(|scope| {
        let writers: Vec<_> = (0..THREADS)
            .map(|t| {
                scope.spawn(move || {
                    for n in 0..LINES {
                        log::info!(target: "mailbench", "{name} thread {t} line {n} end");
                    }
                })
            })
            .collect();
        while !writers.iter().all(|w| w.is_finished()) {
            mailbench::log::seal_in(dir);
        }
    });
    log::logger().flush();
}

#[test]
fn other_process() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
    match role.as_str() {
        "sealer" => mailbench::log::seal_all(&dir, &KEY).unwrap(),
        name => write_while_sealing(&dir, name),
    }
}

fn other(dir: &Path, role: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["other_process", "--exact"])
        .env(ROLE, role)
        .env(DIR, dir)
        .spawn()
        .unwrap()
}

fn lines_of(dir: &Path) -> Vec<String> {
    let read = mailbench::log::tail(dir, &KEY, usize::MAX).unwrap();
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    read.lines
}

#[test]
fn a_line_written_after_another_process_sealed_the_log_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    mailbench::log::init_with(dir.path(), KEY, LevelFilter::Info, Vec::new()).unwrap();
    log::info!(target: "mailbench", "before the other process sealed");
    log::logger().flush();

    assert!(other(dir.path(), "sealer").wait().unwrap().success());
    log::info!(target: "mailbench", "after the other process sealed");
    log::logger().flush();

    let lines = lines_of(dir.path());
    for text in [
        "before the other process sealed",
        "after the other process sealed",
    ] {
        assert!(lines.iter().any(|l| l.contains(text)), "{text}: {lines:?}");
    }
}

#[test]
fn sealing_loses_no_line_of_other_writing_processes() {
    let dir = tempfile::tempdir().unwrap();
    let mut others: Vec<Child> = PROCESSES.map(|name| other(dir.path(), name)).into();
    while !others.iter_mut().all(|c| c.try_wait().unwrap().is_some()) {
        mailbench::log::seal_all(dir.path(), &KEY).unwrap();
    }
    assert!(others.iter_mut().all(|c| c.wait().unwrap().success()));

    let lines = lines_of(dir.path());
    let lost = PROCESSES
        .iter()
        .flat_map(|p| (0..THREADS).map(move |t| (p, t)))
        .flat_map(|(p, t)| (0..LINES).map(move |n| format!("{p} thread {t} line {n} end")))
        .filter(|line| !lines.iter().any(|l| l.contains(line)))
        .count();
    assert_eq!(lost, 0, "of {}", PROCESSES.len() * THREADS * LINES);
}
