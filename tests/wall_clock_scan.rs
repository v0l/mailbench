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

fn allowlist() -> std::collections::HashSet<(String, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wall_clock_allowlist.tsv");
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.splitn(3, '\t');
            let file = parts.next().unwrap().to_string();
            let text = parts.next().unwrap().to_string();
            let reason = parts.next().unwrap_or("");
            assert!(!reason.trim().is_empty(), "no reason for {file}: {text}");
            (file, text)
        })
        .collect()
}

fn test_lines(path: &Path, text: &str) -> Vec<String> {
    let in_src = path.components().any(|c| c.as_os_str() == "src");
    if !in_src {
        return text.lines().map(|l| l.trim().to_string()).collect();
    }
    text.lines()
        .skip_while(|l| l.trim() != "#[cfg(test)]")
        .skip(1)
        .map(|l| l.trim().to_string())
        .collect()
}

fn timing_hits() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut hits = Vec::new();
    for (path, text) in sources() {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for line in test_lines(&path, &text) {
            if line.contains("sleep(") || line.contains("from_millis") {
                hits.push((rel.clone(), line));
            }
        }
    }
    hits.sort();
    hits.dedup();
    hits
}

#[test]
fn every_wall_clock_wait_in_a_test_is_allowlisted_with_a_reason() {
    let allowed = allowlist();
    let offenders: Vec<String> = timing_hits()
        .into_iter()
        .filter(|h| !allowed.contains(h))
        .map(|(f, t)| format!("{f}\t{t}"))
        .collect();
    assert!(
        offenders.is_empty(),
        "{} unlisted timing lines:\n{}",
        offenders.len(),
        offenders.join("\n")
    );
}

#[test]
fn the_allowlist_has_no_stale_entries() {
    let hits: std::collections::HashSet<_> = timing_hits().into_iter().collect();
    let stale: Vec<_> = allowlist()
        .into_iter()
        .filter(|e| !hits.contains(e))
        .collect();
    assert!(stale.is_empty(), "{stale:#?}");
}
