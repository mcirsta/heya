//! Narrow FFI boundary to Apple frameworks. No Objective-C objects cross threads.
// SAFETY: all raw pointers below refer to owned, bounded buffers for the duration
// of each call; AppKit calls are dispatched exclusively to Slint's main thread.
#![allow(unsafe_code)]

use crate::downloads::{Control, Error};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CStr, CString, c_char, c_void},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::oneshot;

type Reply = Result<Vec<PathBuf>, Error>;
type Requests = Mutex<HashMap<u64, oneshot::Sender<Reply>>>;
static REQUESTS: OnceLock<Requests> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
static EMOJI_SUPPORT: OnceLock<HashSet<&'static str>> = OnceLock::new();

unsafe extern "C" {
    fn heya_window_restore(view: *mut c_void, size: *mut f64) -> u32;
    fn heya_window_save(view: *mut c_void, normal: u32, flags: u32);
    fn heya_dock_badge(count: u32);
    fn heya_defaults_forget();
    fn heya_keychain_delete(service: *const c_char, account: *const c_char) -> i32;
    fn heya_window_report(
        view: *mut c_void,
        surroundings: bool,
        output: *mut c_char,
        capacity: usize,
    );
    fn heya_startup_system_info(output: *mut c_char, capacity: usize);
    fn heya_emoji_support(catalogue: *const c_char, supported: *mut u8, count: usize);
    fn heya_panel_begin(
        id: u64,
        kind: u32,
        name: *const c_char,
        folder: *const c_char,
        reply: extern "C" fn(u64, *const *const c_char, usize),
    );
    fn heya_panel_cancel(id: u64);
    fn heya_file_reference_path(reference: *const c_char, output: *mut c_char, capacity: usize);
    fn heya_pdf_render(
        bytes: *const u8,
        length: usize,
        index: usize,
        width: u32,
        height: u32,
        upscale: i32,
        limit: usize,
        output: *mut *mut u8,
        size: *mut usize,
        pages: *mut usize,
    ) -> i32;
    fn heya_pdf_pages(bytes: *const u8, length: usize) -> usize;
    fn heya_pdf_confine() -> i32;
    fn heya_process_footprint(pid: i32) -> u64;
    fn heya_native_free(bytes: *mut c_void);
}

/// Deletes a generic password of the default keychain without reading it, so
/// macOS does not ask for the user's password. Returns the OSStatus.
pub fn delete_keychain_item(service: &str, account: &str) -> i32 {
    let (Ok(service), Ok(account)) = (CString::new(service), CString::new(account)) else {
        return -50; // errSecParam
    };
    unsafe { heya_keychain_delete(service.as_ptr(), account.as_ptr()) }
}

/// Window frames, the last folders of file panels and whatever else macOS keeps
/// in Heya's user defaults. Called before AppKit starts.
pub fn forget_defaults() {
    unsafe { heya_defaults_forget() };
}

/// Called only from Slint's main-thread event callback.
pub fn set_dock_badge(count: u32) {
    unsafe { heya_dock_badge(count) };
}

/// Fixed OS/CPU/model fields only; no hostname, username, serial or device UUID.
pub fn startup_system_info() -> String {
    bridge_text(|output, capacity| unsafe { heya_startup_system_info(output, capacity) })
}

/// The renderer in use and the window's visibility, with what may cover it if
/// `surroundings`. Main thread only.
pub fn window_report(view: std::ptr::NonNull<c_void>, surroundings: bool) -> String {
    bridge_text(|output, capacity| unsafe {
        heya_window_report(view.as_ptr(), surroundings, output, capacity)
    })
}

/// `write` fills at most the given capacity, including a terminating NUL.
fn bridge_text(write: impl FnOnce(*mut c_char, usize)) -> String {
    let mut output = [0u8; 768];
    write(output.as_mut_ptr().cast(), output.len());
    let end = output
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(output.len());
    String::from_utf8_lossy(&output[..end]).into_owned()
}

pub fn prepare_emoji_support() {
    EMOJI_SUPPORT.get_or_init(|| {
        let mut values = Vec::new();
        for emoji in emojis::iter() {
            if let Some(tones) = emoji.skin_tones() {
                values.extend(tones.map(|e| e.as_str()));
            } else {
                values.push(emoji.as_str());
            }
        }
        let catalogue = CString::new(values.join("\n")).expect("Emoji contain no NUL bytes");
        let mut supported = vec![0; values.len()];
        // Both buffers are owned here and live throughout the synchronous call.
        unsafe { heya_emoji_support(catalogue.as_ptr(), supported.as_mut_ptr(), values.len()) };
        values
            .into_iter()
            .zip(supported)
            .filter_map(|(emoji, available)| (available != 0).then_some(emoji))
            .collect()
    });
}

pub fn supports_emoji(emoji: &str) -> bool {
    prepare_emoji_support();
    EMOJI_SUPPORT.get().unwrap().contains(emoji)
}

#[cfg(test)]
mod emoji_tests {
    #[test]
    fn native_picker_coverage_retains_joined_flags_keycaps_and_skin_tones() {
        for emoji in ["😀", "👩🏽‍💻", "🫱🏻‍🫲🏼", "🇷🇴", "1️⃣", "🙂‍↔️", "👨‍👩‍👧‍👦"]
        {
            assert!(
                super::supports_emoji(emoji),
                "Missing native emoji: {emoji}"
            );
        }
    }
}

extern "C" fn panel_reply(id: u64, paths: *const *const c_char, count: usize) {
    let result = if count > 100 || (count > 0 && paths.is_null()) {
        Err(Error::Picker)
    } else {
        let mut selected = Vec::with_capacity(count);
        for i in 0..count {
            // The bridge retains all URL strings through this callback.
            let path = unsafe { *paths.add(i) };
            if path.is_null() {
                send_reply(id, Err(Error::Picker));
                return;
            }
            let bytes = unsafe { CStr::from_ptr(path) }.to_bytes().to_vec();
            let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
            if !path.is_absolute() {
                send_reply(id, Err(Error::Picker));
                return;
            }
            selected.push(path);
        }
        Ok(selected)
    };
    send_reply(id, result);
}

fn send_reply(id: u64, result: Reply) {
    if let Ok(mut requests) = REQUESTS.get_or_init(Default::default).lock()
        && let Some(reply) = requests.remove(&id)
    {
        let _ = reply.send(result);
    }
}

struct Panel(u64);
impl Drop for Panel {
    fn drop(&mut self) {
        if let Ok(mut requests) = REQUESTS.get_or_init(Default::default).lock() {
            requests.remove(&self.0);
        }
        let id = self.0;
        // Closing an already completed request is harmless. This also closes
        // the native sheet when its future is aborted during app shutdown.
        let _ = slint::invoke_from_event_loop(move || unsafe { heya_panel_cancel(id) });
    }
}

pub async fn choose(kind: u32, name: &str, folder: Option<&Path>, control: &Control) -> Reply {
    if control.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let name = CString::new(name).map_err(|_| Error::Picker)?;
    let folder = CString::new(folder.map_or(b"".as_slice(), |p| p.as_os_str().as_bytes()))
        .map_err(|_| Error::Destination)?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    REQUESTS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| Error::Picker)?
        .insert(id, tx);
    let _panel = Panel(id);
    let cancelled = control.clone();
    slint::invoke_from_event_loop(move || {
        let pending = REQUESTS
            .get_or_init(Default::default)
            .lock()
            .is_ok_and(|requests| requests.contains_key(&id));
        if !pending {
            return;
        }
        if cancelled.is_cancelled() {
            send_reply(id, Err(Error::Cancelled));
            return;
        }
        // CString storage lives through this call; AppKit copies each value.
        unsafe {
            heya_panel_begin(id, kind, name.as_ptr(), folder.as_ptr(), panel_reply);
        }
    })
    .map_err(|_| Error::Picker)?;
    tokio::select! {
        biased;
        _ = control.cancelled() => Err(Error::Cancelled),
        result = rx => result.map_err(|_| Error::Picker)?,
    }
}

/// Finder drags name files by ID (`/.file/id=…`), which only Foundation can
/// resolve. Other paths, and IDs of files that are gone, come back unchanged.
/// Reads the file system: call it from a worker.
pub fn file_path(path: PathBuf) -> PathBuf {
    if !path.as_os_str().as_bytes().starts_with(b"/.file/id=") {
        return path;
    }
    let Ok(reference) = CString::new(path.as_os_str().as_bytes()) else {
        return path;
    };
    let mut resolved = [0 as c_char; libc::PATH_MAX as usize];
    // The bridge always terminates the output, which is empty on failure.
    let resolved = unsafe {
        heya_file_reference_path(reference.as_ptr(), resolved.as_mut_ptr(), resolved.len());
        CStr::from_ptr(resolved.as_ptr())
    };
    if resolved.is_empty() {
        return path;
    }
    PathBuf::from(std::ffi::OsString::from_vec(resolved.to_bytes().to_vec()))
}

/// Permanently confines this process (Seatbelt profile and resource limits, see
/// docs/macos.md). On failure it must exit without reading a PDF.
pub fn confine_pdf_worker() -> bool {
    unsafe { heya_pdf_confine() != 0 }
}

/// Physical memory charged to a child, in bytes; 0 once it has exited.
pub fn process_footprint(pid: u32) -> u64 {
    i32::try_from(pid).map_or(0, |pid| unsafe { heya_process_footprint(pid) })
}

/// Called before UI/account initialization, in a bounded, kill-on-drop child.
/// It confines itself before reading any input.
/// `args` follow `--heya-pdf-worker`: none renders the received-card strip;
/// `page` renders page one for sending, prefixed with the page count; `count`
/// writes only the page count; `view <page> <edge>` renders one viewer page.
pub fn pdf_worker(args: &[&str]) -> ! {
    use std::io::{Read, Write};
    enum Mode {
        Strip,
        Page,
        Count,
        View(usize, u32),
    }
    let mode = match args {
        [] => Mode::Strip,
        ["page"] => Mode::Page,
        ["count"] => Mode::Count,
        ["view", page, edge] => match (page.parse(), edge.parse()) {
            (Ok(page), Ok(edge))
                if page > 0 && (1..=crate::pdf_preview::MAX_VIEW_EDGE).contains(&edge) =>
            {
                Mode::View(page, edge)
            }
            _ => std::process::exit(1),
        },
        _ => std::process::exit(1),
    };
    let input_limit = match mode {
        Mode::Strip | Mode::Page => crate::pdf_preview::MAX_PDF_BYTES,
        Mode::Count | Mode::View(..) => crate::pdf_preview::MAX_VIEW_BYTES,
    };
    if !confine_pdf_worker() {
        std::process::exit(1);
    }
    let mut bytes = Vec::new();
    let read = std::io::stdin()
        .take((input_limit + 1) as u64)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > input_limit || !bytes.starts_with(b"%PDF-") {
        std::process::exit(1);
    }
    let write = |output: &[u8]| {
        if cfg!(test) {
            std::io::stderr().write_all(output)
        } else {
            std::io::stdout().write_all(output)
        }
    };
    if let Mode::Count = mode {
        let pages = unsafe { heya_pdf_pages(bytes.as_ptr(), bytes.len()) };
        let pages = u32::try_from(pages).unwrap_or(0);
        if pages == 0 {
            std::process::exit(1);
        }
        std::process::exit(if write(&pages.to_be_bytes()).is_ok() {
            0
        } else {
            1
        });
    }
    let mut png = std::ptr::null_mut();
    let mut size = 0;
    let mut pages = 0;
    // Height 0 asks the bridge for the whole page, longest edge = width.
    let (index, width, height, upscale, limit) = match mode {
        Mode::Page => (
            1,
            crate::pdf_preview::PAGE_EDGE,
            0,
            0,
            crate::document_previews::MAX_BYTES,
        ),
        Mode::View(page, edge) => (page, edge, 0, 1, crate::pdf_preview::MAX_VIEW_PNG),
        _ => (
            1,
            crate::document_previews::WIDTH,
            crate::document_previews::HEIGHT,
            0,
            crate::document_previews::MAX_BYTES,
        ),
    };
    let ok = unsafe {
        heya_pdf_render(
            bytes.as_ptr(),
            bytes.len(),
            index,
            width,
            height,
            upscale,
            limit,
            &mut png,
            &mut size,
            &mut pages,
        )
    };
    if ok == 0 || png.is_null() {
        std::process::exit(1);
    }
    let pixels = unsafe { std::slice::from_raw_parts(png, size) };
    let mut output = Vec::with_capacity(size + 4);
    if let Mode::Page = mode {
        output.extend_from_slice(&u32::try_from(pages).unwrap_or(0).to_be_bytes());
    }
    output.extend_from_slice(pixels);
    let written = write(&output);
    unsafe {
        heya_native_free(png.cast());
    }
    std::process::exit(if written.is_ok() { 0 } else { 1 });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> (u64, oneshot::Receiver<Reply>) {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        REQUESTS
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(id, tx);
        (id, rx)
    }

    #[tokio::test]
    async fn native_paths_preserve_unicode_and_reject_invalid_results() {
        let path = CString::new("/tmp/Synthetic résumé 你好.pdf").unwrap();
        let (id, rx) = request();
        panel_reply(id, [path.as_ptr()].as_ptr(), 1);
        assert_eq!(
            rx.await.unwrap().unwrap(),
            vec![PathBuf::from("/tmp/Synthetic résumé 你好.pdf")]
        );
        assert!(!REQUESTS.get().unwrap().lock().unwrap().contains_key(&id));

        let relative = CString::new("relative.pdf").unwrap();
        let (id, rx) = request();
        panel_reply(id, [relative.as_ptr()].as_ptr(), 1);
        assert_eq!(rx.await.unwrap(), Err(Error::Picker));

        let (id, rx) = request();
        panel_reply(id, std::ptr::null(), usize::MAX);
        assert_eq!(rx.await.unwrap(), Err(Error::Picker));

        let (id, rx) = request();
        panel_reply(id, std::ptr::null(), 0);
        assert!(rx.await.unwrap().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelled_request_never_opens_a_panel() {
        let control = Control::default();
        control.cancel();
        assert_eq!(choose(1, "", None, &control).await, Err(Error::Cancelled));
    }
}

/// Borrowed NSView from the main-thread winit window; AppKit owns persistence.
pub fn restore_window(view: std::ptr::NonNull<c_void>) -> ([f64; 2], u32) {
    let mut size = [0.; 2];
    let flags = unsafe { heya_window_restore(view.as_ptr(), size.as_mut_ptr()) };
    (size, flags)
}
pub fn save_window(view: std::ptr::NonNull<c_void>, normal: u32, flags: u32) {
    unsafe { heya_window_save(view.as_ptr(), normal, flags) }
}
