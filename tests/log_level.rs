use log::{Level, LevelFilter};

#[test]
fn changing_the_level_keeps_the_filters_the_log_started_with() {
    let dir = tempfile::tempdir().unwrap();
    mailbench::log::init_with(dir.path(), [0u8; 32], LevelFilter::Info, Vec::new()).unwrap();
    for level in [
        Level::Error,
        Level::Warn,
        Level::Info,
        Level::Debug,
        Level::Trace,
    ] {
        mailbench::log::set_level(level);
        log::trace!(target: "mailbench::probe", "own-trace-{level}");
        log::error!(target: "mailbench::probe", "own-error-{level}");
        log::debug!(target: "stylo::probe", "dependency-debug-{level}");
        log::error!(target: mailbench::log::REDACTED, "secret-{level}");
    }
    log::logger().flush();
    let mut text = String::new();
    let mut dirs = vec![dir.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(d).unwrap().flatten() {
            if entry.path().is_dir() {
                dirs.push(entry.path());
            } else {
                text.push_str(&String::from_utf8_lossy(
                    &std::fs::read(entry.path()).unwrap(),
                ));
            }
        }
    }
    assert!(text.contains("own-error-ERROR"), "nothing was logged");
    assert!(text.contains("own-trace-TRACE"), "trace was not turned on");
    for absent in [
        "own-trace-INFO",
        "own-trace-DEBUG",
        "dependency-debug-",
        "secret-",
    ] {
        assert!(!text.contains(absent), "{absent} reached the log:\n{text}");
    }
}
