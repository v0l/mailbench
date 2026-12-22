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

fn digits_after(line: &str, marker: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(at) = rest.find(marker) {
        rest = &rest[at + marker.len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            found.push(digits);
        }
    }
    found
}

fn is_literal_port(line: &str) -> bool {
    let nonzero = |marker: &str| digits_after(line, marker).iter().any(|d| d != "0");
    nonzero("127.0.0.1:")
        || nonzero("localhost:")
        || nonzero("0.0.0.0:")
        || (line.contains("bind(") && line.contains("\", ") && nonzero("\", "))
        || line.contains("MockRelay::run")
}

fn hits() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);
    let mut out = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "tests/literal_port_scan.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let in_src = rel.starts_with("src/");
        let lines = text.lines().map(|l| l.trim().to_string());
        let lines: Vec<String> = if in_src {
            lines.skip_while(|l| l != "#[cfg(test)]").skip(1).collect()
        } else {
            lines.collect()
        };
        for line in lines {
            if is_literal_port(&line) {
                out.push((rel.clone(), line));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn allowlist() -> std::collections::HashSet<(String, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/literal_port_allowlist.tsv");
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

#[test]
fn no_test_binds_or_dials_a_literal_port_without_a_reason() {
    let allowed = allowlist();
    let offenders: Vec<String> = hits()
        .into_iter()
        .filter(|h| !allowed.contains(h))
        .map(|(f, t)| format!("{f}\t{t}"))
        .collect();
    assert!(
        offenders.is_empty(),
        "{} unlisted literal ports, bind port 0 and read the address back:\n{}",
        offenders.len(),
        offenders.join("\n")
    );
}

#[test]
fn the_literal_port_allowlist_has_no_stale_entries() {
    let current: std::collections::HashSet<_> = hits().into_iter().collect();
    let stale: Vec<_> = allowlist()
        .into_iter()
        .filter(|e| !current.contains(e))
        .collect();
    assert!(stale.is_empty(), "{stale:#?}");
}
