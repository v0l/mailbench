use mailbench::attach::OPEN_DIR_NAME;

const MANIFEST: &str = include_str!("../packaging/android/AndroidManifest.xml");
const ACTIVITY: &str = include_str!("../packaging/android/kotlin/io/v0l/mailbench/MainActivity.kt");
const BRIDGE: &str = include_str!("../src/android_bridge.rs");
const OPENER: &str = include_str!("../src/opener.rs");

fn provider_source() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/packaging/android/kotlin/io/v0l/mailbench/AttachmentProvider.kt"
    ))
    .expect("the attachment provider exists")
}

#[test]
fn attachments_reach_other_apps_through_a_private_provider() {
    let provider = MANIFEST
        .split("<provider")
        .nth(1)
        .and_then(|rest| rest.split("/>").next())
        .expect("the manifest declares a provider");
    assert!(provider.contains("android:name=\".AttachmentProvider\""));
    assert!(provider.contains("android:authorities=\"io.v0l.mailbench.attachments\""));
    assert!(provider.contains("android:exported=\"false\""));
    assert!(provider.contains("android:grantUriPermissions=\"true\""));

    let source = provider_source();
    assert!(source.contains("\"io.v0l.mailbench.attachments\""));
    assert!(source.contains(&format!("\"{OPEN_DIR_NAME}\"")));

    assert!(ACTIVITY.contains("fun viewFile(path: String): Boolean"));
    assert!(ACTIVITY.contains("setenv(\"TMPDIR\", cacheDir.path"));
    assert!(source.contains("context.cacheDir"));
    assert!(ACTIVITY.contains("Intent.ACTION_VIEW"));
    assert!(ACTIVITY.contains("Intent.FLAG_GRANT_READ_URI_PERMISSION"));
    assert!(BRIDGE.contains("\"viewFile\""));
    assert!(OPENER.contains("android_bridge::view_file"));
}
