use super::*;

fn staging(path: PathBuf) -> (Partial, Sink, Control) {
    let control = Control::default();
    let (partial, sink) =
        Partial::create(path, control.clone(), watch::channel(Progress::default()).0).unwrap();
    (partial, sink, control)
}
fn clean(path: &Path) {
    assert!(!fs::read_dir(path).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".heya-download-")
    }));
}

#[test]
fn files_stream_past_the_preview_limit_and_publish_only_on_success() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Synthetic 你好.bin");
    let (partial, mut sink, _) = staging(destination.clone());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&partial.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let chunk = [0xa5; 64 * 1024];
    for _ in 0..512 {
        sink.write_all(&chunk).unwrap();
    }
    assert_eq!(sink.bytes, 32 * 1024 * 1024);
    assert!(!destination.exists());
    partial.publish(sink).unwrap();
    assert_eq!(fs::metadata(&destination).unwrap().len(), 32 * 1024 * 1024);
    clean(dir.path());
}
#[test]
fn cancelled_and_failed_saves_preserve_existing_files_and_unlink_partials() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("existing.txt");
    fs::write(&destination, b"original user content").unwrap();
    let (partial, mut sink, control) = staging(destination.clone());
    sink.write_all(b"unverified new content").unwrap();
    control.cancel();
    assert_eq!(
        sink.write_all(b"late write").unwrap_err().kind(),
        io::ErrorKind::Other
    );
    drop(partial);
    clean(dir.path()); // The HTTP reader can still own the sink.
    assert_eq!(fs::read(&destination).unwrap(), b"original user content");
    drop(sink);
    let (partial, mut sink, _) = staging(destination.clone());
    sink.write_all(b"verified output").unwrap();
    fs::write(&destination, b"changed while downloading").unwrap();
    assert_eq!(partial.publish(sink), Err(Error::DestinationChanged));
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"changed while downloading"
    );
    clean(dir.path());
    let fresh = dir.path().join("appeared.txt");
    let (partial, mut sink, _) = staging(fresh.clone());
    sink.write_all(b"ours").unwrap();
    fs::write(&fresh, b"somebody else's file").unwrap();
    assert_eq!(partial.publish(sink), Err(Error::DestinationChanged));
    assert_eq!(fs::read(fresh).unwrap(), b"somebody else's file");
    clean(dir.path());
}
#[test]
fn retries_truncate_stale_bytes_and_enforce_limits_without_large_allocations() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("retry.bin");
    let (partial, mut sink, _) = staging(destination.clone());
    sink.write_all(b"a longer failed transfer").unwrap();
    sink.truncate(0).unwrap();
    sink.rewind().unwrap();
    sink.write_all(b"fresh").unwrap();
    sink.seek(SeekFrom::Start(MAX_BYTES - 1)).unwrap();
    assert_eq!(
        sink.write_all(b"xx").unwrap_err().kind(),
        io::ErrorKind::FileTooLarge
    );
    sink.seek(SeekFrom::Start(5)).unwrap();
    partial.publish(sink).unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"fresh");
    clean(dir.path());
}
#[cfg(unix)]
#[test]
fn directories_and_symlinks_are_not_silently_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    fs::write(&original, b"untouched").unwrap();
    let link = dir.path().join("symlink");
    std::os::unix::fs::symlink(&original, &link).unwrap();
    for path in [
        dir.path().to_path_buf(),
        link,
        dir.path().join("missing/file"),
    ] {
        assert!(
            Partial::create(
                path,
                Control::default(),
                watch::channel(Progress::default()).0
            )
            .is_err()
        );
    }
    assert_eq!(fs::read(original).unwrap(), b"untouched");
    clean(dir.path());
}
#[cfg(target_os = "linux")]
#[test]
fn disk_write_failure_leaves_the_destination_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("existing");
    fs::write(&destination, b"original").unwrap();
    let (partial, mut sink, _) = staging(destination.clone());
    sink.file = File::options().write(true).open("/dev/full").unwrap();
    assert!(sink.write_all(b"synthetic bytes").is_err());
    drop(partial);
    drop(sink);
    assert_eq!(fs::read(destination).unwrap(), b"original");
    clean(dir.path());
}

#[test]
fn sdk_rewind_preserves_length_and_seeking_does_not_bypass_write_limits() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("synthetic.doc");
    let (partial, mut sink, _) = staging(destination.clone());
    sink.write_all(b"abcdef").unwrap();
    // The SDK returns successful, authenticated downloads rewound for reading.
    sink.rewind().unwrap();
    assert_eq!(
        sink.bytes, 6,
        "verified byte length must survive the SDK's rewind"
    );
    sink.write_all(b"xy").unwrap();
    assert_eq!(sink.bytes, 6, "overwriting is not appending");
    sink.seek(SeekFrom::End(0)).unwrap();
    sink.write_all(b"g").unwrap();
    assert_eq!(sink.bytes, 7);
    sink.truncate(3).unwrap();
    sink.rewind().unwrap();
    sink.write_all(b"z").unwrap();
    assert_eq!(sink.bytes, 3);
    sink.seek(SeekFrom::Start(MAX_BYTES - 1)).unwrap();
    assert_eq!(
        sink.write(b"xx").unwrap_err().kind(),
        io::ErrorKind::FileTooLarge
    );
    assert_eq!(sink.bytes, 3, "a seek alone cannot extend the file");
    sink.seek(SeekFrom::End(0)).unwrap();
    sink.write_all(b"!").unwrap();
    assert_eq!(sink.bytes, 4);
    partial.publish(sink).unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"zyc!");
    clean(dir.path());
}

/// Published downloads carry Mark of the Web (zone 3, nothing else), both as
/// new files and when replacing an existing one.
#[cfg(windows)]
#[test]
fn windows_downloads_are_marked_as_from_the_internet() {
    let dir = tempfile::tempdir().unwrap();
    let zone = |path: &Path| {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        fs::read(stream).ok()
    };
    for existing in [false, true] {
        let destination = dir.path().join(format!("Synthetic {existing}.docm"));
        if existing {
            fs::write(&destination, b"older local copy").unwrap();
            assert_eq!(zone(&destination), None);
        }
        let (partial, mut sink, _) = staging(destination.clone());
        sink.write_all(b"synthetic document").unwrap();
        partial.publish(sink).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"synthetic document");
        assert_eq!(
            zone(&destination).as_deref(),
            Some(b"[ZoneTransfer]\r\nZoneId=3\r\n".as_slice())
        );
    }
    clean(dir.path());
}

/// A different file with the same size and modification time renamed over the
/// destination is still seen as a change: by inode on Unix, by file ID on
/// Windows.
#[test]
fn same_size_and_time_replacements_are_detected() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("existing.txt");
    let replacement = dir.path().join("replacement.txt");
    fs::write(&destination, b"AAAA").unwrap();
    let (partial, mut sink, _) = staging(destination.clone());
    fs::write(&replacement, b"BBBB").unwrap();
    let modified = fs::metadata(&destination).unwrap().modified().unwrap();
    File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    fs::rename(&replacement, &destination).unwrap();
    let now = fs::metadata(&destination).unwrap();
    assert_eq!((now.len(), now.modified().unwrap()), (4, modified));
    sink.write_all(b"verified output").unwrap();
    assert_eq!(partial.publish(sink), Err(Error::DestinationChanged));
    assert_eq!(fs::read(&destination).unwrap(), b"BBBB");
    clean(dir.path());
}

/// Another program's handle on the destination, even one sharing nothing,
/// neither blocks the check nor, once released, the save.
#[cfg(windows)]
#[test]
fn windows_destinations_held_by_other_programs_are_checked_and_replaced() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;
    use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("existing.txt");
    fs::write(&destination, b"original").unwrap();
    let exclusive = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&destination)
        .unwrap();
    let (partial, mut sink, _) = staging(destination.clone());
    drop(exclusive);
    sink.write_all(b"verified output").unwrap();
    // A scanner holds it briefly while the save is published.
    let scanner = fs::OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(&destination)
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(scanner);
    });
    partial.publish(sink).unwrap();
    release.join().unwrap();
    assert_eq!(fs::read(&destination).unwrap(), b"verified output");

    // A program that changes the file while holding it wins: it is not replaced.
    let (partial, mut sink, _) = staging(destination.clone());
    sink.write_all(b"newer output").unwrap();
    let mut editor = fs::OpenOptions::new()
        .read(true)
        .append(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(&destination)
        .unwrap();
    let edit = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        editor.write_all(b" edited").unwrap();
        editor.sync_all().unwrap();
        std::thread::sleep(Duration::from_millis(150));
        drop(editor);
    });
    assert_eq!(partial.publish(sink), Err(Error::DestinationChanged));
    edit.join().unwrap();
    assert_eq!(fs::read(&destination).unwrap(), b"verified output edited");
    clean(dir.path());
}
