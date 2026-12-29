use std::path::Path;

#[cfg(not(target_os = "android"))]
fn hand_over(url: &str) -> Result<(), String> {
    open::that(url).map_err(|e| e.kind().to_string())
}

#[cfg(target_os = "android")]
fn hand_over(url: &str) -> Result<(), String> {
    use egui_bench::system::{System, android::Android};
    Android.open(url)
}

pub fn link(url: &str) -> bool {
    let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
    match hand_over(url) {
        Ok(()) => {
            log::info!("handed a {scheme} link to the system");
            true
        }
        Err(e) => {
            log::warn!("could not open a {scheme} link: {e}");
            false
        }
    }
}

pub fn file(path: &Path) -> bool {
    open::that(path).is_ok()
}
