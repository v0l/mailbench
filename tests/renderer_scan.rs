use std::path::Path;

#[test]
fn every_test_that_renders_uses_the_shared_renderer_without_validation_layers() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".rs") || name == "renderer_scan.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let renders = text.contains("Harness") && text.contains(".render()");
        let shared =
            text.contains("common::quiet_renderer") || text.contains("common::quiet_setup");
        let own = text.contains("default_wgpu_setup") || text.contains(".wgpu()");
        if own || (renders && !shared) {
            offenders.push(name);
        }
    }
    offenders.sort();
    assert!(
        offenders.is_empty(),
        "use common::quiet_renderer or common::quiet_setup: {offenders:#?}"
    );
}
