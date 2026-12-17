//! Deletes everything Heya keeps on this computer. The running Heya only
//! leaves a marker and restarts. The next start deletes the data before it
//! opens its log, settings or databases. The marker goes last, so a deletion
//! that was interrupted or failed is finished by a later start.
use crate::{
    connection::Failure,
    startup,
    storage::{self, SecretVault},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The previous process may still be closing its files.
const PREVIOUS_OWNER_WAIT: Duration = Duration::from_secs(10);

struct Places {
    marker: PathBuf,
    profile: PathBuf,
    /// The pre-release profile that newer versions never open.
    old_profile: PathBuf,
    /// `settings.json` and the window state beside it.
    settings: Vec<PathBuf>,
    logs: Option<PathBuf>,
}

fn places() -> Result<Places, Failure> {
    let data = directories::ProjectDirs::from("org", "heya", "Heya")
        .ok_or(Failure::DataDirectory)?
        .data_local_dir()
        .to_path_buf();
    let settings = crate::preferences::path().ok_or(Failure::DataDirectory)?;
    Ok(Places {
        marker: data.join("delete-all-data"),
        profile: storage::profile_directory()?,
        old_profile: data.join("default"),
        settings: vec![settings.with_file_name("window-state.json"), settings],
        logs: startup::log_directory(),
    })
}

/// Asks the next start to delete everything. Blocking.
pub fn request() -> Result<(), Failure> {
    mark(&places()?.marker).map_err(|_| Failure::DataDirectory)
}

fn mark(marker: &Path) -> io::Result<()> {
    if let Some(directory) = marker.parent() {
        fs::create_dir_all(directory)?;
    }
    fs::File::create(marker)?.sync_all()
}

/// What a finished deletion could not remove without losing its purpose: a
/// key that no longer opens anything.
#[derive(Debug, PartialEq)]
pub struct Erased {
    pub key_removed: bool,
}

/// Deletes the data if that was requested. Runs before anything reads it.
pub fn run_if_requested() -> Option<Result<Erased, Failure>> {
    let places = places().ok()?;
    places.marker.try_exists().ok().filter(|exists| *exists)?;
    Some(erase(
        &places,
        &storage::EveryKey,
        PREVIOUS_OWNER_WAIT,
        &forget_desktop_state,
    ))
}

/// Start at login, and what macOS keeps in Heya's user defaults.
fn forget_desktop_state(starts_at_login: bool) {
    // macOS shares the login item with one added in System Settings, so it is
    // only removed if Heya's own setting added it.
    if starts_at_login {
        #[cfg(target_os = "linux")]
        crate::linux_login::apply_login_item(None);
        #[cfg(target_os = "macos")]
        crate::macos_tray::apply_login_item(None);
        #[cfg(windows)]
        crate::windows_tray::apply_login_item(None);
    }
    #[cfg(target_os = "macos")]
    crate::macos::forget_defaults();
}

fn erase(
    places: &Places,
    vault: &impl SecretVault,
    wait: Duration,
    forget_desktop_state: &dyn Fn(bool),
) -> Result<Erased, Failure> {
    let deadline = Instant::now() + wait;
    let retry = |error| {
        let again = Instant::now() < deadline;
        if again {
            std::thread::sleep(Duration::from_millis(50));
        }
        if again { Ok(()) } else { Err(error) }
    };
    // Held until the marker is gone: no other Heya can open the data meanwhile.
    let _lock = loop {
        match storage::lock_directory(&places.profile) {
            Ok(lock) => break lock,
            Err(Failure::AlreadyRunning) => retry(Failure::AlreadyRunning)?,
            Err(_) => return Err(Failure::Erase),
        }
    };
    if !places.marker.try_exists().map_err(|_| Failure::Erase)? {
        // Another start finished the deletion while this one waited. What is
        // there now is new.
        return Ok(Erased { key_removed: true });
    }
    // First, while the profile still tells whether it has a key: unencrypted
    // data must not bring up the key store. Without its key, encrypted data
    // cannot be read even if deleting the files fails.
    let key_removed = !storage::may_have_key(&places.profile) && !places.old_profile.exists()
        || vault.remove().is_ok();
    let starts_at_login = places
        .settings
        .iter()
        .filter(|path| path.ends_with("settings.json"))
        .any(|path| crate::preferences::load(path).is_ok_and(|p| p.start_at_login));
    forget_desktop_state(starts_at_login);
    while delete_files(places).is_err() {
        retry(Failure::Erase)?;
    }
    fs::remove_file(&places.marker).map_err(|_| Failure::Erase)?;
    Ok(Erased { key_removed })
}

fn delete_files(places: &Places) -> io::Result<()> {
    empty(&places.profile, Some(storage::LOCK_FILE))?;
    empty(&places.old_profile, None)?;
    ignore_missing(fs::remove_dir(&places.old_profile))?;
    for path in &places.settings {
        ignore_missing(fs::remove_file(path))?;
    }
    if let Some(directory) = &places.logs {
        for path in children(directory)? {
            if startup::is_startup_log(&path) {
                ignore_missing(fs::remove_file(&path))?;
            }
        }
    }
    Ok(())
}

/// Deletes what is in `directory`, also when the directory itself is a link to
/// another disk. Links inside it are removed, not followed.
fn empty(directory: &Path, keep: Option<&str>) -> io::Result<()> {
    for path in children(directory)? {
        if keep.is_some_and(|name| path.ends_with(name)) {
            continue;
        }
        ignore_missing(if fs::symlink_metadata(&path)?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        })?;
    }
    Ok(())
}

fn children(directory: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(directory) {
        Ok(entries) => entries.map(|entry| Ok(entry?.path())).collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
#[path = "erase_tests.rs"]
mod tests;
