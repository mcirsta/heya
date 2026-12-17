use super::*;
use crate::storage::{Mode, change_mode_at, prepare_at, tests::MemoryVault};
use std::cell::Cell;

struct Synthetic {
    temp: tempfile::TempDir,
    places: Places,
    vault: MemoryVault,
}

/// A profile with both databases, the old profile, settings and logs.
fn synthetic() -> Synthetic {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let config = temp.path().join("config");
    let logs = temp.path().join("logs");
    for directory in [&config, &logs, &data.join("default/data-a")] {
        fs::create_dir_all(directory).unwrap();
    }
    let places = Places {
        marker: data.join("delete-all-data"),
        profile: data.join("default-v2"),
        old_profile: data.join("default"),
        settings: vec![
            config.join("window-state.json"),
            config.join("settings.json"),
        ],
        logs: Some(logs.clone()),
    };
    let vault = MemoryVault::default();
    drop(prepare_at(&places.profile, &vault).unwrap());
    for path in [
        places.profile.join("archive.db"),
        places.profile.join("archive.db-wal"),
        places.old_profile.join("session.db"),
        places.old_profile.join("data-a/archive.db"),
        places.settings[0].clone(),
        logs.join("startup-00000000000000000001-2.log"),
        logs.join("notes of the user.txt"),
        temp.path().join("download.pdf"),
    ] {
        fs::write(path, "synthetic").unwrap();
    }
    let settings = crate::preferences::Preferences {
        start_at_login: true,
        ..Default::default()
    };
    crate::preferences::save(&places.settings[1], &settings).unwrap();
    Synthetic {
        temp,
        places,
        vault,
    }
}

impl Synthetic {
    fn erase(&self) -> Result<Erased, Failure> {
        erase(&self.places, &self.vault, Duration::ZERO, &|_| {})
    }

    fn assert_erased(&self) {
        let left: Vec<_> = children(&self.places.profile).unwrap();
        assert_eq!(left, [self.places.profile.join(storage::LOCK_FILE)]);
        assert_eq!(fs::metadata(&left[0]).unwrap().len(), 0);
        assert!(!self.places.old_profile.exists());
        assert!(self.places.settings.iter().all(|path| !path.exists()));
        assert!(!self.places.marker.exists());
    }
}

#[test]
fn a_requested_deletion_removes_heyas_data_and_nothing_else() {
    let heya = synthetic();
    mark(&heya.places.marker).unwrap();
    let login = Cell::new(None);
    let erased = erase(&heya.places, &heya.vault, Duration::ZERO, &|on| {
        login.set(Some(on))
    });
    assert_eq!(erased, Ok(Erased { key_removed: true }));
    assert_eq!(login.get(), Some(true));
    heya.assert_erased();
    assert!(heya.vault.0.borrow().is_none());
    assert_eq!(
        children(heya.places.logs.as_ref().unwrap()).unwrap().len(),
        1,
        "only Heya's own logs are removed"
    );
    assert!(heya.temp.path().join("download.pdf").exists());
    // The next launch is a first one, and its data is safe from later starts.
    assert!(!storage::status_at(&heya.places.profile).unwrap().configured);
    drop(prepare_at(&heya.places.profile, &heya.vault).unwrap());
    assert!(heya.erase().is_ok());
    assert!(heya.places.profile.join("session.db").exists());
    assert!(heya.vault.0.borrow().is_some());
}

#[test]
fn a_deletion_waits_for_the_previous_heya_and_is_kept_for_later() {
    let heya = synthetic();
    mark(&heya.places.marker).unwrap();
    let open = prepare_at(&heya.places.profile, &heya.vault).unwrap();
    assert_eq!(heya.erase(), Err(Failure::AlreadyRunning));
    assert!(heya.places.marker.exists());
    assert!(heya.places.profile.join("archive.db").exists());
    assert!(heya.vault.0.borrow().is_some());
    let closing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        drop(open);
    });
    erase(&heya.places, &heya.vault, Duration::from_secs(10), &|_| {}).unwrap();
    closing.join().unwrap();
    heya.assert_erased();
}

#[test]
fn an_interrupted_deletion_is_finished_by_the_next_start() {
    let heya = synthetic();
    mark(&heya.places.marker).unwrap();
    // A directory where a file belongs cannot be removed as one.
    let blocked = &heya.places.settings[0];
    fs::remove_file(blocked).unwrap();
    fs::create_dir(blocked).unwrap();
    assert_eq!(heya.erase(), Err(Failure::Erase));
    assert!(heya.places.marker.exists());
    fs::remove_dir(blocked).unwrap();
    assert!(heya.erase().is_ok());
    heya.assert_erased();
}

#[test]
fn unencrypted_data_does_not_bring_up_the_key_store() {
    struct Forbidden;
    impl SecretVault for Forbidden {
        fn read(&self) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, Failure> {
            panic!("read")
        }
        fn write(&self, _: &[u8]) -> Result<(), Failure> {
            panic!("write")
        }
        fn remove(&self) -> Result<(), Failure> {
            panic!("remove")
        }
    }
    let heya = synthetic();
    fs::remove_dir_all(&heya.places.old_profile).unwrap();
    for name in ["archive.db", "archive.db-wal"] {
        fs::remove_file(heya.places.profile.join(name)).unwrap();
    }
    change_mode_at(&heya.places.profile, Mode::Unencrypted, &heya.vault).unwrap();
    mark(&heya.places.marker).unwrap();
    erase(&heya.places, &Forbidden, Duration::ZERO, &|_| {}).unwrap();
    heya.assert_erased();
}

#[test]
fn a_key_store_that_refuses_does_not_keep_the_data() {
    struct Refusing;
    impl SecretVault for Refusing {
        fn read(&self) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, Failure> {
            Err(Failure::Keyring)
        }
        fn write(&self, _: &[u8]) -> Result<(), Failure> {
            Err(Failure::Keyring)
        }
        fn remove(&self) -> Result<(), Failure> {
            Err(Failure::Keyring)
        }
    }
    let heya = synthetic();
    mark(&heya.places.marker).unwrap();
    let erased = erase(&heya.places, &Refusing, Duration::ZERO, &|_| {});
    assert_eq!(erased, Ok(Erased { key_removed: false }));
    heya.assert_erased();
}

#[cfg(unix)]
#[test]
fn links_inside_the_profile_are_removed_but_not_followed() {
    let heya = synthetic();
    let outside = heya.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept"), "synthetic").unwrap();
    std::os::unix::fs::symlink(&outside, heya.places.profile.join("link")).unwrap();
    // The profile itself may live on another disk.
    let moved = heya.temp.path().join("moved");
    fs::rename(&heya.places.profile, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &heya.places.profile).unwrap();
    mark(&heya.places.marker).unwrap();
    heya.erase().unwrap();
    heya.assert_erased();
    assert_eq!(children(&moved).unwrap(), [moved.join(storage::LOCK_FILE)]);
    assert!(outside.join("kept").exists());
}
