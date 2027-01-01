use log::LevelFilter;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

const WRITER_DIR: &str = "MAILBENCH_TEST_WRITER_DIR";
const WRITER_NAME: &str = "MAILBENCH_TEST_WRITER_NAME";
const KEY: [u8; 32] = [9; 32];
const PROCESSES: [&str; 2] = ["first", "second"];
const THREADS: usize = 2;
const LINES: usize = 400;

fn write_lines(dir: &Path, name: &str) {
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
fn writer_process() {
    let Some(dir) = std::env::var_os(WRITER_DIR) else {
        return;
    };
    write_lines(&PathBuf::from(dir), &std::env::var(WRITER_NAME).unwrap());
}

fn writer(dir: &Path, name: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["writer_process", "--exact"])
        .env(WRITER_DIR, dir)
        .env(WRITER_NAME, name)
        .spawn()
        .unwrap()
}

#[test]
fn sealing_loses_no_line_of_another_writing_process() {
    let dir = tempfile::tempdir().unwrap();
    let mut others: Vec<Child> = PROCESSES.map(|name| writer(dir.path(), name)).into();
    while !others.iter_mut().all(|c| c.try_wait().unwrap().is_some()) {
        mailbench::log::seal_all(dir.path(), &KEY).unwrap();
    }
    assert!(others.iter_mut().all(|c| c.wait().unwrap().success()));

    let read = mailbench::log::tail(dir.path(), &KEY, usize::MAX).unwrap();
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    let lost = PROCESSES
        .iter()
        .flat_map(|p| (0..THREADS).map(move |t| (p, t)))
        .flat_map(|(p, t)| (0..LINES).map(move |n| format!("{p} thread {t} line {n} end")))
        .filter(|line| !read.lines.iter().any(|l| l.contains(line)))
        .count();
    assert_eq!(lost, 0, "of {}", PROCESSES.len() * THREADS * LINES);
}
