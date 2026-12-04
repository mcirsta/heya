//! Windows file identity and link-refusing opens. Unix refuses a symlink at
//! the final path component with `O_NOFOLLOW`; Windows has no such flag, so a
//! name-surrogate reparse point (symlink, junction, mount point) is refused
//! here instead. Other reparse points, such as OneDrive Files On-Demand
//! placeholders, deduplicated or compressed files, are ordinary files to Heya.
//! This is defense in depth against a same-user process or a synced folder
//! planting links, as on Unix, not a sandbox boundary.
// SAFETY: handles are borrowed from live `File`s for the duration of each call,
// and every output structure outlives the call that fills it, with its size
// passed alongside.
#![allow(unsafe_code)]

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FileIdInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx,
    },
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
