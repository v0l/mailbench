use std::fs;
use std::path::PathBuf;

fn workflows() -> Vec<(PathBuf, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "yml" || ext == "yaml" {
            let text = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            out.push((path, text));
        }
    }
    out
}

#[test]
fn no_checkout_ref_comes_from_the_tag_input() {
    let mut checkouts = 0;
    for (path, text) in workflows() {
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("ref:") {
                checkouts += 1;
                assert!(
                    !line.contains("inputs.tag"),
                    "{}: checkout {line}",
                    path.display()
                );
            }
        }
    }
    assert!(checkouts >= 3);
}

#[test]
fn release_keeps_the_tag_label() {
    let release = workflows()
        .into_iter()
        .find(|(p, _)| p.ends_with("release.yml"))
        .unwrap()
        .1;
    assert!(release.contains("tag=\"${{ github.event.inputs.tag || github.ref_name }}\""));
}
