use std::path::{Path, PathBuf};

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn every_open_goes_through_the_module_that_reaches_android() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files(&src, &mut files);
    let strays: Vec<_> = files
        .iter()
        .filter(|p| **p != src.join("opener.rs"))
        .filter(|p| std::fs::read_to_string(p).unwrap().contains("open::that"))
        .collect();
    assert!(strays.is_empty(), "{strays:?}");
}

#[test]
fn android_copy_paste_and_links_are_bridged_to_the_system() {
    let android = include_str!("../src/android.rs");
    assert!(android.contains("egui_bench::system::android::attach(&cc.egui_ctx)"));
}
