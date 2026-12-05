//! Windows file identity and link-refusing opens. Unix refuses a symlink at
//! the final path component with `O_NOFOLLOW`; Windows has no such flag, so a
//! name-surrogate reparse point (symlink, junction, mount point) is refused
//! here instead. Other reparse points, such as OneDrive Files On-Demand
//! placeholders, deduplicated or compressed files, are ordinary files to Heya.
//! This is defense in depth against a same-user process or a synced folder
//! planting links, as on Unix, not a sandbox boundary. The storage directory's
//! access list stands in for Unix `0700`.
// SAFETY: handles are borrowed from live `File`s for the duration of each call,
// and every output structure outlives the call that fills it, with its size
// passed alongside. Buffers the system allocates are freed by `Local` after
// their last use.
#![allow(unsafe_code)]

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
        Security::{
            ACL,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
            },
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
            GetTokenInformation, OBJECT_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, SECURITY_MAX_SID_SIZE, TOKEN_QUERY,
            TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FileIdInfo,
            GetFileInformationByHandle, GetFileInformationByHandleEx,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{BOOL, HSTRING, PWSTR},
};

#[cfg(test)]
#[path = "windows_files_tests.rs"]
pub(crate) mod tests;

/// A file's volume and file ID: the same for every name and handle of one
/// file, different for another file with the same contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    volume: u64,
    file: u128,
}

/// The 128-bit ID from FileIdInfo (NTFS, ReFS), else the older 64-bit file
/// index (FAT32, exFAT, some network redirectors). None when neither is known.
pub fn file_id(file: &File) -> Option<FileId> {
    let handle = HANDLE(file.as_raw_handle());
    let mut info = FILE_ID_INFO::default();
    let extended = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if extended.is_ok() {
        let id = u128::from_le_bytes(info.FileId.Identifier);
        if id != 0 {
            return Some(FileId {
                volume: info.VolumeSerialNumber,
                file: id,
            });
        }
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    let id = (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow);
    (id != 0).then_some(FileId {
        volume: u64::from(info.dwVolumeSerialNumber),
        file: id,
    })
}

/// Opens `path` with `options` unless its final component is a symlink,
/// junction or other name surrogate. Parent directories are followed, as with
/// `O_NOFOLLOW`. With `create`, a new file is created at the name itself,
/// never at a link's target.
///
/// The name is opened first without following reparse points and checked,
/// then opened normally, which lets a cloud placeholder hydrate. Both handles
/// must be the same file, so a link swapped in between is refused too.
pub fn open_no_final_link(options: &OpenOptions, path: &Path) -> io::Result<File> {
    let refused = || io::Error::new(io::ErrorKind::InvalidInput, "not a regular file");
    let mut probe = options.clone();
    probe.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let link = probe.open(path)?;
    let metadata = link.metadata()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(refused());
    }
    let mut follow = options.clone();
    follow.create(false).create_new(false);
    let file = follow.open(path)?;
    match (file_id(&link), file_id(&file)) {
        (Some(a), Some(b)) if a == b => Ok(file),
        // Neither handle reports an ID: nothing more can be checked, as before.
        (None, None) => Ok(file),
        _ => Err(refused()),
    }
}

/// Gives `directory` the access list Windows gives the user's DPAPI keys and
/// saved credentials: full control for the user, SYSTEM and Administrators,
/// protected from the profile's own list and inherited by everything inside.
/// Other software can add grants to the profile, such as an AppContainer
/// package's access to all of `AppData\Local`; those no longer reach Heya's
/// data. As with Unix `0700`, administrators keep access.
///
/// A list that is already protected is kept, so only the first call rewrites
/// the lists of existing files; later calls just read.
pub fn restrict_to_user(directory: &Path) -> io::Result<()> {
    let mut current = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(directory),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut current,
        )
    }
    .ok()?;
    let current = Local(current.0);
    let (mut control, mut revision) = (0u16, 0u32);
    unsafe { GetSecurityDescriptorControl(current.descriptor(), &mut control, &mut revision) }?;
    if control & SE_DACL_PROTECTED.0 != 0 {
        return Ok(());
    }
    let user = user_sid()?;
    set_dacl(
        directory,
        &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})"),
        PROTECTED_DACL_SECURITY_INFORMATION,
    )
}

/// Replaces `path`'s access list with the one in `sddl`, propagating
/// inheritable entries to existing children.
fn set_dacl(path: &Path, sddl: &str, flags: OBJECT_SECURITY_INFORMATION) -> io::Result<()> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }?;
    let descriptor = Local(descriptor.0);
    let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
    let mut dacl: *mut ACL = std::ptr::null_mut();
    unsafe {
        GetSecurityDescriptorDacl(
            descriptor.descriptor(),
            &mut present,
            &mut dacl,
            &mut defaulted,
        )
    }?;
    unsafe {
        SetNamedSecurityInfoW(
            &HSTRING::from(path),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | flags,
            None,
            None,
            Some(dacl),
            None,
        )
    }
    .ok()?;
    Ok(())
}

/// The process user's SID in string form, such as `S-1-5-21-…-1001`.
fn user_sid() -> io::Result<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
    // TOKEN_USER is followed by the SID it points to; u64 storage aligns both.
    let mut buffer = [0u64; (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(8)];
    let mut length = 0;
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut length,
        )
    };
    let _ = unsafe { CloseHandle(token) };
    result?;
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut text = PWSTR::null();
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }?;
    let _text = Local(text.0.cast());
    unsafe { text.to_string() }.map_err(io::Error::other)
}

/// A buffer the system allocated with LocalAlloc.
struct Local(*mut core::ffi::c_void);

impl Local {
    fn descriptor(&self) -> PSECURITY_DESCRIPTOR {
        PSECURITY_DESCRIPTOR(self.0)
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(Some(HLOCAL(self.0))) };
        }
    }
}
