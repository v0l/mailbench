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

#[cfg(not(target_os = "android"))]
fn show(path: &Path) -> Result<(), String> {
    open::that(path).map_err(|e| e.kind().to_string())
}

#[cfg(target_os = "android")]
fn show(path: &Path) -> Result<(), String> {
    let path = path.to_str().ok_or("the path is not UTF-8")?;
    match crate::android_bridge::view_file(path)? {
        true => Ok(()),
        false => Err("no app accepted it".into()),
    }
}

pub fn file(path: &Path) -> bool {
    match show(path) {
        Ok(()) => {
            log::info!("handed an attachment to the system");
            true
        }
        Err(e) => {
            log::warn!("could not open an attachment: {e}");
            false
        }
    }
}
