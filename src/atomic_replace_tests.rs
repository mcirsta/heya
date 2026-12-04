use super::*;

fn sharing() -> io::Error {
    io::Error::from_raw_os_error(32)
}

#[test]
fn only_windows_sharing_errors_are_transient() {
    for code in [5, 32, 33] {
        assert_eq!(
            transient(&io::Error::from_raw_os_error(code)),
            cfg!(windows)
        );
    }
    for code in [2, 80, 183] {
        assert!(!transient(&io::Error::from_raw_os_error(code)));
    }
    assert!(!transient(&io::ErrorKind::Other.into()));
}

#[test]
fn transient_failures_are_retried_a_bounded_number_of_times() {
    let mut calls = 0;
    let result = retrying("staged", |state| {
        calls += 1;
        if calls < 3 {
            Err((sharing(), state))
        } else {
            Ok(calls)
        }
    });
    if cfg!(windows) {
        assert_eq!(result.unwrap(), 3);
    } else {
        assert_eq!(result.unwrap_err().1, "staged");
        assert_eq!(calls, 1);
    }
    let mut calls = 0;
    let (error, state) = retrying("staged", |state| -> Result<(), _> {
        calls += 1;
        Err((sharing(), state))
    })
    .unwrap_err();
    assert_eq!((error.raw_os_error(), state), (Some(32), "staged"));
    assert_eq!(calls, DELAYS_MS.len() + 1);
}

#[test]
fn other_failures_are_not_retried() {
    let mut calls = 0;
    let result = retrying((), |state| -> Result<(), _> {
        calls += 1;
        Err((io::ErrorKind::NotFound.into(), state))
    });
    assert!(result.is_err());
    assert_eq!(calls, 1);
}

/// A scanner-like handle without delete sharing, released after 100 ms.
#[cfg(windows)]
fn hold_briefly(path: &Path) -> std::thread::JoinHandle<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
        .unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(held);
    })
}

#[cfg(windows)]
#[test]
fn briefly_held_destinations_and_staged_files_are_published() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("settings.json");
    std::fs::write(&destination, b"old").unwrap();
    let mut staged = NamedTempFile::new_in(dir.path()).unwrap();
    staged.write_all(b"new").unwrap();
    let holder = hold_briefly(&destination);
    persist(staged, &destination).unwrap();
    holder.join().unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"new");

    let mut staged = NamedTempFile::new_in(dir.path()).unwrap();
    staged.write_all(b"newer").unwrap();
    let holder = hold_briefly(staged.path());
    persist(staged, &destination).unwrap();
    holder.join().unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"newer");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
