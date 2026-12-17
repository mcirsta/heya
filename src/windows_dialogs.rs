//! Native open, save and folder dialogs (IFileOpenDialog/IFileSaveDialog).
//! Each dialog runs modal to Heya's window on its own single-threaded COM
//! thread, so the Slint event loop keeps running. Cancelling the request
//! dismisses the dialog as if the user had chosen Cancel.
// SAFETY: COM objects are created, used and released on the dialog thread;
// strings passed to COM outlive each call, and every string COM allocates is
// freed with CoTaskMemFree after it is copied.
#![allow(unsafe_code)]

use crate::downloads::{Control, Error};
use std::{
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND, LPARAM, WPARAM},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
            },
            Threading::GetCurrentThreadId,
        },
        UI::{
            Shell::{
                Common::COMDLG_FILTERSPEC, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
                FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_NOREADONLYRETURN, FOS_OVERWRITEPROMPT,
                FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog,
                IFileOpenDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName,
                SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{
                EnumThreadWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IDCANCEL, IDNO,
                IsWindowVisible, PostMessageW, WM_COMMAND,
            },
        },
    },
    core::{BOOL, HRESULT, PCWSTR, PWSTR},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dialog {
    /// One file to save, with a suggested name.
    Save,
    /// Any number of existing files.
    Documents,
    /// Any number of JPEG or PNG photos.
    Photos,
    /// One existing folder.
    Folder,
}
impl Dialog {
    fn title(self) -> &'static str {
        match self {
            Dialog::Save => "Save attachment",
            Dialog::Documents => "Choose files",
            Dialog::Photos => "Choose photos and videos",
            Dialog::Folder => "Choose download folder",
        }
    }
}

/// Shared between the waiting task and the dialog thread.
#[derive(Default)]
struct Shared {
    thread: AtomicU32,
    cancelled: AtomicBool,
    finished: AtomicBool,
}

/// Dismisses the dialog when the request is cancelled or dropped. The dialog
/// window may not exist yet (Show can be slow on network folders), so a
/// helper thread keeps retrying until the dialog thread has finished.
struct Dismiss(Arc<Shared>);
impl Drop for Dismiss {
    fn drop(&mut self) {
        let shared = self.0.clone();
        shared.cancelled.store(true, Ordering::SeqCst);
        if shared.finished.load(Ordering::SeqCst) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("heya-dialog-dismiss".into())
            .spawn(move || {
                while !shared.finished.load(Ordering::SeqCst) {
                    let thread = shared.thread.load(Ordering::SeqCst);
                    if thread != 0 {
                        unsafe {
                            let _ = EnumThreadWindows(
                                thread,
                                Some(cancel_window),
                                LPARAM(thread as isize),
                            );
                        }
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
    }
}

/// The dialog thread's visible top-level windows are the file dialog, owned by
/// Heya's window, and boxes the dialog itself owns, such as the Yes/No
/// "Confirm Save As" prompt, which ignores Cancel: those are answered No, after
/// which the file dialog accepts Cancel.
unsafe extern "system" fn cancel_window(window: HWND, thread: LPARAM) -> BOOL {
    unsafe {
        if IsWindowVisible(window).as_bool() {
            let owner = GetWindow(window, GW_OWNER).unwrap_or_default();
            let secondary =
                !owner.is_invalid() && GetWindowThreadProcessId(owner, None) == thread.0 as u32;
            let command = if secondary { IDNO } else { IDCANCEL };
            let _ = PostMessageW(
                Some(window),
                WM_COMMAND,
                WPARAM(command.0 as usize),
                LPARAM(0),
            );
        }
    }
    BOOL(1)
}

/// `parent` is `presentation_downloads::parent`'s `win32:` identifier, or
/// empty. A user cancel returns no paths; cancelling `control` returns
/// `Error::Cancelled`.
pub async fn choose(
    dialog: Dialog,
    name: &str,
    folder: Option<&Path>,
    parent: &str,
    control: &Control,
) -> Result<Vec<PathBuf>, Error> {
    if control.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let owner = parent
        .strip_prefix("win32:")
        .and_then(|hex| usize::from_str_radix(hex, 16).ok())
        .map(|hwnd| hwnd as isize)
        .filter(|hwnd| *hwnd != 0);
    let name = wide(name.as_ref());
    let folder = folder.map(|f| wide(f.as_os_str()));
    let shared = Arc::new(Shared::default());
    let _dismiss = Dismiss(shared.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    let worker = shared.clone();
    std::thread::Builder::new()
        .name("heya-file-dialog".into())
        .spawn(move || {
            worker
                .thread
                .store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
            let result = unsafe { run(dialog, &name, folder.as_deref(), owner, &worker) };
            worker.finished.store(true, Ordering::SeqCst);
            let _ = tx.send(result);
        })
        .map_err(|_| Error::Picker)?;
    tokio::select! {
        biased;
        _ = control.cancelled() => Err(Error::Cancelled),
        result = rx => result.map_err(|_| Error::Picker)?,
    }
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

unsafe fn run(
    dialog: Dialog,
    name: &[u16],
    folder: Option<&[u16]>,
    owner: Option<isize>,
    shared: &Shared,
) -> Result<Vec<PathBuf>, Error> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|_| Error::Picker)?;
        let result = show(dialog, name, folder, owner, shared);
        CoUninitialize();
        result
    }
}

unsafe fn show(
    dialog: Dialog,
    name: &[u16],
    folder: Option<&[u16]>,
    owner: Option<isize>,
    shared: &Shared,
) -> Result<Vec<PathBuf>, Error> {
    unsafe {
        let save = dialog == Dialog::Save;
        let (file, open): (IFileDialog, Option<IFileOpenDialog>) = if save {
            let file: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)
                    .map_err(|_| Error::Picker)?;
            (
                windows::core::Interface::cast(&file).map_err(|_| Error::Picker)?,
                None,
            )
        } else {
            let open: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                    .map_err(|_| Error::Picker)?;
            (
                windows::core::Interface::cast(&open).map_err(|_| Error::Picker)?,
                Some(open),
            )
        };
        let mut options =
            file.GetOptions().map_err(|_| Error::Picker)? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
        options |= match dialog {
            Dialog::Save => FOS_OVERWRITEPROMPT | FOS_NOREADONLYRETURN | FOS_PATHMUSTEXIST,
            Dialog::Documents | Dialog::Photos => {
                FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST
            }
            Dialog::Folder => FOS_PICKFOLDERS | FOS_PATHMUSTEXIST,
        };
        file.SetOptions(options).map_err(|_| Error::Picker)?;
        let title: Vec<u16> = dialog.title().encode_utf16().chain(Some(0)).collect();
        file.SetTitle(PCWSTR(title.as_ptr()))
            .map_err(|_| Error::Picker)?;
        // Kept alive until Show returns: the dialog keeps these pointers.
        let photos: Vec<u16> = "Photos and videos\0".encode_utf16().collect();
        let pattern: Vec<u16> = "*.jpg;*.jpeg;*.png;*.mp4;*.m4v;*.mov\0"
            .encode_utf16()
            .collect();
        if dialog == Dialog::Photos {
            file.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: PCWSTR(photos.as_ptr()),
                pszSpec: PCWSTR(pattern.as_ptr()),
            }])
            .map_err(|_| Error::Picker)?;
        }
        if let Some(folder) = folder {
            // A missing or inaccessible folder falls back to the dialog's default.
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder.as_ptr()), None)
            {
                let _ = file.SetFolder(&item);
            }
        }
        if save {
            file.SetFileName(PCWSTR(name.as_ptr()))
                .map_err(|_| Error::Picker)?;
        }
        if shared.cancelled.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        if let Err(error) = file.Show(owner.map(|hwnd| HWND(hwnd as _))) {
            return if shared.cancelled.load(Ordering::SeqCst) {
                Err(Error::Cancelled)
            } else if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(Vec::new())
            } else {
                Err(Error::Picker)
            };
        }
        if shared.cancelled.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        match open {
            Some(open) if dialog != Dialog::Folder => {
                let items = open.GetResults().map_err(|_| Error::Picker)?;
                let count = items.GetCount().map_err(|_| Error::Picker)?;
                (0..count)
                    .map(|i| path(&items.GetItemAt(i).map_err(|_| Error::Picker)?))
                    .collect()
            }
            _ => Ok(vec![path(&file.GetResult().map_err(|_| Error::Picker)?)?]),
        }
    }
}

unsafe fn path(item: &IShellItem) -> Result<PathBuf, Error> {
    unsafe {
        let name: PWSTR = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|_| Error::Picker)?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

    /// Opens each real dialog, unowned, then cancels the request: the request
    /// ends as Cancelled and the dialog window closes. Shows windows on the
    /// desktop for about two seconds each, so it runs only when asked:
    /// `cargo test --locked -- --ignored cancelling_closes_real_dialogs`.
    #[tokio::test]
    #[ignore = "opens real file dialogs on the desktop"]
    async fn cancelling_closes_real_dialogs() {
        for dialog in [
            Dialog::Documents,
            Dialog::Photos,
            Dialog::Folder,
            Dialog::Save,
        ] {
            let control = Control::default();
            let cancel = control.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                cancel.cancel();
            });
            let folder = std::env::temp_dir();
            let result = choose(dialog, "Synthetic.pdf", Some(&folder), "", &control).await;
            assert!(matches!(result, Err(Error::Cancelled)), "{dialog:?}");
            let title: Vec<u16> = dialog.title().encode_utf16().chain(Some(0)).collect();
            let started = std::time::Instant::now();
            while unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) }.is_ok() {
                assert!(
                    started.elapsed() < Duration::from_secs(3),
                    "{dialog:?} stayed open"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}
