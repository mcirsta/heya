use super::*;
use std::io::{Read, Write};

/// A junction needs no privilege, unlike a symlink. Its target may be missing.
pub(crate) fn junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J");
}

/// A file symlink, or None where this account may not create one (Developer
/// Mode off and not elevated; ERROR_PRIVILEGE_NOT_HELD).
pub(crate) fn file_symlink(link: &Path, target: &Path) -> Option<()> {
    match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => Some(()),
        Err(e) if e.raw_os_error() == Some(1314) => {
            eprintln!("Skipping the symlink case: this account cannot create symlinks");
            None
        }
        Err(e) => panic!("symlink: {e}"),
    }
}

fn append() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    options
}

#[test]
fn file_ids_follow_files_not_names() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, linked) = (
        dir.path().join("a"),
        dir.path().join("b"),
        dir.path().join("linked"),
    );
    std::fs::write(&a, b"synthetic").unwrap();
    std::fs::write(&b, b"synthetic").unwrap();
    std::fs::hard_link(&a, &linked).unwrap();
    let id = |path: &Path| file_id(&File::open(path).unwrap());
    assert!(id(&a).is_some());
    assert_eq!(id(&a), id(&a));
    assert_eq!(id(&a), id(&linked));
    assert_ne!(id(&a), id(&b));
}

#[test]
fn regular_files_open_and_new_files_are_created() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("startup.log");
    open_no_final_link(&append(), &path)
        .unwrap()
        .write_all(b"one ")
        .unwrap();
    open_no_final_link(&append(), &path)
        .unwrap()
        .write_all(b"two")
        .unwrap();
    let mut read = OpenOptions::new();
    read.read(true);
    let mut text = String::new();
    open_no_final_link(&read, &path)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "one two");
}

#[test]
fn dangling_junctions_are_refused_without_creating_their_target() {
    let dir = tempfile::tempdir().unwrap();
    let (link, target) = (dir.path().join("link.log"), dir.path().join("created.log"));
    junction(&link, &target);
    assert!(open_no_final_link(&append(), &link).is_err());
    assert!(!target.exists());
}

#[test]
fn junctions_to_existing_files_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (link, target) = (dir.path().join("link.log"), dir.path().join("other"));
    junction(&link, &target);
    std::fs::write(&target, b"keep").unwrap();
    assert!(open_no_final_link(&append(), &link).is_err());
    let mut read = OpenOptions::new();
    read.read(true);
    assert!(open_no_final_link(&read, &link).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
}

#[test]
fn file_symlinks_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (link, target) = (dir.path().join("link.log"), dir.path().join("other"));
    std::fs::write(&target, b"keep").unwrap();
    if file_symlink(&link, &target).is_none() {
        return;
    }
    assert!(open_no_final_link(&append(), &link).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    let (dangling, missing) = (dir.path().join("dangling"), dir.path().join("missing"));
    file_symlink(&dangling, &missing).unwrap();
    assert!(open_no_final_link(&append(), &dangling).is_err());
    assert!(!missing.exists());
}
