//! Publishing a finished file by rename. On Windows an antivirus scanner or
//! the search indexer can hold either file open for a moment, which fails the
//! rename with a sharing or access error. A short, bounded retry rides that
//! out. It blocks for up to about one second: never call it from the Slint
//! event loop. Unix renames are never retried.
use std::{fs::File, io, path::Path, time::Duration};
use tempfile::NamedTempFile;

#[cfg(test)]
#[path = "atomic_replace_tests.rs"]
mod tests;

/// About 0.96 s in all, starting short for the common brief scan.
#[cfg(windows)]
const DELAYS_MS: &[u64] = &[5, 10, 20, 40, 80, 100, 100, 100, 100, 100, 100, 100, 100];
#[cfg(not(windows))]
const DELAYS_MS: &[u64] = &[];

/// ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
/// Windows only: on Unix the same numbers mean other errors.
fn transient(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Calls `attempt`, and again after each delay while it fails transiently.
/// Each failure hands `state` back, so the staged file is reused, not rewritten.
pub fn retrying<S, T>(
    mut state: S,
    mut attempt: impl FnMut(S) -> Result<T, (io::Error, S)>,
) -> Result<T, (io::Error, S)> {
    let mut delays = DELAYS_MS.iter();
    loop {
        match attempt(state) {
            Ok(value) => return Ok(value),
            Err((error, back)) => match delays.next() {
                Some(ms) if transient(&error) => {
                    std::thread::sleep(Duration::from_millis(*ms));
                    state = back;
                }
                _ => return Err((error, back)),
            },
        }
    }
}

/// `NamedTempFile::persist`, retried as above.
pub fn persist(file: NamedTempFile, to: &Path) -> io::Result<File> {
    retrying(file, |file| {
        file.persist(to).map_err(|error| (error.error, error.file))
    })
    .map_err(|(error, _)| error)
}
