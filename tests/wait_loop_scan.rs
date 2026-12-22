use std::path::{Path, PathBuf};

const ALLOWED: &[(&str, &str, &str)] = &[(
    "tests/chat_ui.rs",
    "settle(&mut r.h);",
    "settle steps with run_steps, which never panics on max_steps",
)];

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

fn panicking_steps_in_loops(text: &str) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    let mut loop_depths: Vec<i32> = Vec::new();
    let mut depth = 0;
    for (n, line) in text.lines().enumerate() {
        let code = line.trim();
        let opens_loop = code.starts_with("loop {")
            || code.starts_with("while ")
            || code.starts_with("} while ")
            || code.starts_with("let ") && code.contains("= loop {");
        if opens_loop {
            loop_depths.push(depth);
        }
        let in_loop = !loop_depths.is_empty();
        if in_loop
            && !code.starts_with("//")
            && (code.contains("h.run()") || code.contains("settle("))
        {
            hits.push((n + 1, code.to_string()));
        }
        depth += code.matches('{').count() as i32 - code.matches('}').count() as i32;
        while loop_depths.last().is_some_and(|d| depth <= *d) {
            loop_depths.pop();
        }
    }
    hits
}

#[test]
fn no_wait_loop_steps_the_harness_with_a_panicking_run() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("tests"), &mut files);
    let mut bad = Vec::new();
    for path in files {
        if path.ends_with("wait_loop_scan.rs") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in panicking_steps_in_loops(&text) {
            let allowed = ALLOWED
                .iter()
                .any(|(f, l, reason)| *f == rel && *l == line && !reason.is_empty());
            if !allowed {
                bad.push(format!("{rel}:{n}: {line}"));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "a wait loop must step with run_ok, Harness::run panics past max_steps while the ui animates: {bad:#?}"
    );
}

#[test]
fn the_scan_sees_a_panicking_run_in_a_loop() {
    let src = "fn w() {\n    while !done() {\n        h.run();\n    }\n    h.run();\n}\n";
    assert_eq!(panicking_steps_in_loops(src).len(), 1);
    let ok = "fn w() {\n    loop {\n        h.run_ok();\n    }\n}\n";
    assert!(panicking_steps_in_loops(ok).is_empty());
}
