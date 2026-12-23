use crate::prefs::Prefs;
use crate::store::Store;

pub const BACKGROUND_FLAG: &str = "--background";

#[cfg(not(target_os = "android"))]
pub fn set(on: bool) -> Result<(), String> {
    let path = match std::env::var("APPIMAGE") {
        Ok(path) => path,
        Err(_) => std::env::current_exe()
            .map_err(|e| format!("cannot find the program: {e}"))?
            .to_str()
            .ok_or("the program path is not valid text")?
            .to_string(),
    };
    let entry = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("mailbench")
        .set_app_path(&path)
        .set_args(&[BACKGROUND_FLAG])
        .build()
        .map_err(|e| e.to_string())?;
    let done = if on {
        entry.enable()
    } else if entry.is_enabled().map_err(|e| e.to_string())? {
        entry.disable()
    } else {
        Ok(())
    };
    done.map_err(|e| e.to_string())?;
    log::info!("start at login set to {on} for {path}");
    Ok(())
}

#[cfg(target_os = "android")]
pub fn set(_on: bool) -> Result<(), String> {
    Err("start at login is not available on Android".into())
}

pub fn save_prefs(store: &Store, prefs: &Prefs) -> Result<(), String> {
    if crate::prefs::load(store).start_at_login != prefs.start_at_login {
        set(prefs.start_at_login).map_err(|e| {
            log::error!("could not change start at login: {e}");
            e
        })?;
    }
    crate::prefs::save(store, prefs)
}
