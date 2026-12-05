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

/// `path`'s access list in SDDL, such as `D:P(A;OICI;FA;;;SY)…`.
pub(crate) fn dacl(path: &Path) -> String {
    use windows::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut descriptor,
        )
    }
    .ok()
    .unwrap();
    let descriptor = Local(descriptor.0);
    let mut text = PWSTR::null();
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.descriptor(),
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            None,
        )
    }
    .unwrap();
    let _text = Local(text.0.cast());
    unsafe { text.to_string() }.unwrap()
}

/// The entries of an SDDL access list, without their parentheses.
pub(crate) fn entries(sddl: &str) -> Vec<String> {
    sddl.split('(')
        .skip(1)
        .map(|entry| entry.trim_end_matches(')').to_owned())
        .collect()
}

#[test]
fn the_storage_directory_drops_grants_from_the_profile() {
    let base = tempfile::tempdir().unwrap();
    let user = user_sid().unwrap();
    assert!(user.starts_with("S-1-5-"), "{user}");
    // A profile where other software granted the Users group read access.
    set_dacl(
        base.path(),
        &format!("D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})(A;OICI;FR;;;BU)"),
        OBJECT_SECURITY_INFORMATION(0),
    )
    .unwrap();
    let directory = base.path().join("default-v2");
    std::fs::create_dir(&directory).unwrap();
    let existing = directory.join("archive.db");
    std::fs::write(&existing, b"synthetic").unwrap();
    assert!(dacl(&existing).contains(";BU)"), "{}", dacl(&existing));

    restrict_to_user(&directory).unwrap();
    let own = dacl(&directory);
    assert!(own.starts_with("D:P"), "{own}");
    let own = entries(&own);
    assert_eq!(own.len(), 3, "{own:?}");
    assert!(own.iter().all(|e| e.starts_with("A;OICI;FA;;;")), "{own:?}");
    assert!(own.contains(&"A;OICI;FA;;;SY".to_owned()), "{own:?}");
    assert!(own.contains(&"A;OICI;FA;;;BA".to_owned()), "{own:?}");

    let created = directory.join("session.db");
    std::fs::write(&created, b"synthetic").unwrap();
    let slot = directory.join("slot-b");
    std::fs::create_dir(&slot).unwrap();
    for path in [&existing, &created, &slot] {
        let list = entries(&dacl(path));
        assert_eq!(list.len(), 3, "{path:?}: {list:?}");
        assert!(
            list.iter().all(|e| {
                e.split(';')
                    .nth(1)
                    .is_some_and(|flags| flags.contains("ID"))
                    && !e.ends_with(";BU")
            }),
            "{path:?}: {list:?}"
        );
    }

    // A list that is already protected, here without Administrators, is kept.
    set_dacl(
        &directory,
        &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user})"),
        PROTECTED_DACL_SECURITY_INFORMATION,
    )
    .unwrap();
    restrict_to_user(&directory).unwrap();
    assert_eq!(entries(&dacl(&directory)).len(), 2);
}
