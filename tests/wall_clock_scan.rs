use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn sources() -> Vec<(PathBuf, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);
    files
        .into_iter()
        .filter(|p| !p.ends_with("wall_clock_scan.rs"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            (p, text)
        })
        .collect()
}

#[test]
fn no_test_uses_a_literal_pid() {
    let needles = ["999_999", "999999", "99999,", "4_000_000"];
    let mut hits = Vec::new();
    for (path, text) in sources() {
        for (n, line) in text.lines().enumerate() {
            if line.contains("pid") && needles.iter().any(|x| line.contains(x)) {
                hits.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "derive a dead pid from a reaped child: {hits:#?}"
    );
}

#[test]
fn the_chat_dwell_tests_never_wait_on_the_wall_clock() {
    let (_, text) = sources()
        .into_iter()
        .find(|(p, _)| p.ends_with("tests/chat_ui.rs"))
        .unwrap();
    let sleeps: Vec<&str> = text.lines().filter(|l| l.contains("sleep(")).collect();
    assert_eq!(sleeps.len(), 1, "only settle may sleep: {sleeps:#?}");
    assert!(sleeps[0].contains("from_millis(25)"), "{sleeps:#?}");
}
