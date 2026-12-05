//! Narrow boundary to Windows platform services. PDF pages are rendered by the
//! built-in Windows PDF engine in a disposable, confined helper process.
// SAFETY: every handle below is created, checked and closed by this module;
// structures passed by pointer outlive the calls that read them, and mapped
// bitmap memory is read only within its pitch and height while mapped.
#![allow(unsafe_code)]

use crate::document_previews::{HEIGHT, MAX_BYTES, WIDTH};
use image::{ImageFormat, RgbImage};
use windows::{
    Data::Pdf::{PdfDocument, PdfPage},
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::{
        Foundation::{CloseHandle, HANDLE, HMODULE},
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_COLOR_F, D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED,
                    D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
                },
                D2D1_BITMAP_OPTIONS, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ,
                D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
                D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_MAP_OPTIONS_READ, D2D1CreateFactory, ID2D1Factory1,
            },
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device,
            },
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIAdapter, IDXGIDevice},
        },
        Security::{
            CreateWellKnownSid, GetLengthSid, PSID, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
            SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
            TokenIntegrityLevel, WinLowLabelSid,
        },
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
                JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
                JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
                JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
                JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
                JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
            WinRT::Pdf::{PDF_RENDER_PARAMS, PdfCreateRenderer},
        },
    },
    core::{IUnknown, Interface, PCWSTR},
};

#[cfg(test)]
#[path = "windows_native_tests.rs"]
mod tests;

/// SE_GROUP_INTEGRITY: the label attribute required for TokenIntegrityLevel.
const SE_GROUP_INTEGRITY: u32 = 0x20;

/// Closing the job terminates the helper, including after a parent crash.
pub struct PdfJob(HANDLE);
// A job handle is a kernel object handle, valid on any thread.
unsafe impl Send for PdfJob {}
impl Drop for PdfJob {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// One kill-on-close job for every media, audio, video and call helper. Its
/// handle is never closed by Heya: when Heya ends, however it ends, Windows
/// closes it and ends the helpers. It is not inheritable, so no helper keeps it
/// open. It sets no UI limits, which would stop it nesting inside a terminal's
/// or cargo's own job. The storage restart's successor is never added: it
/// must outlive Heya.
static HELPER_JOB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();

fn helper_job() -> Option<HANDLE> {
    let job = *HELPER_JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
        .is_err()
        {
            let _ = CloseHandle(job);
            return None;
        }
        Some(job.0 as usize)
    });
    job.map(|job| HANDLE(job as *mut core::ffi::c_void))
}

/// Ends the helper with Heya, including after a crash. Called right after the
/// spawn, before anything is written to the helper, which until then only
/// waits on stdin. Best effort: a helper also exits when its stdin closes.
pub fn tie_helper_to_heya(child: &tokio::process::Child) {
    if let (Some(job), Some(process)) = (helper_job(), child.raw_handle()) {
        let _ = unsafe { AssignProcessToJobObject(job, HANDLE(process)) };
    }
}

/// The Linux sandbox's limits (512 MiB, 5 s CPU), no child processes and no
/// access to the desktop, clipboard or other processes' windows. Called before
/// any PDF bytes are written: the helper parses nothing until stdin arrives.
pub fn confine_pdf_worker(child: &tokio::process::Child) -> Option<PdfJob> {
    let process = HANDLE(child.raw_handle()?);
    unsafe {
        let job = PdfJob(CreateJobObjectW(None, PCWSTR::null()).ok()?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_PROCESS_TIME;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        // User-mode CPU time in 100 ns units.
        limits.BasicLimitInformation.PerProcessUserTimeLimit = 5 * 10_000_000;
        limits.ProcessMemoryLimit = 512 * 1024 * 1024;
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
        .ok()?;
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
        };
        SetInformationJobObject(
            job.0,
            JobObjectBasicUIRestrictions,
            (&raw const ui).cast(),
            size_of_val(&ui) as u32,
        )
        .ok()?;
        AssignProcessToJobObject(job.0, process).ok()?;
        Some(job)
    }
}

/// Lowers this process to Low integrity. A compromised parser can then no
/// longer write the user's files, registry or medium-integrity processes.
pub(crate) fn lower_integrity() -> windows::core::Result<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_DEFAULT | TOKEN_QUERY,
            &mut token,
        )?;
        // u32 storage keeps the SID 4-byte aligned.
        let mut sid = [0u32; SECURITY_MAX_SID_SIZE.div_ceil(4) as usize];
        let mut size = SECURITY_MAX_SID_SIZE;
        let psid = PSID(sid.as_mut_ptr().cast());
        let result =
            CreateWellKnownSid(WinLowLabelSid, None, Some(psid), &mut size).and_then(|()| {
                let label = TOKEN_MANDATORY_LABEL {
                    Label: SID_AND_ATTRIBUTES {
                        Sid: psid,
                        Attributes: SE_GROUP_INTEGRITY,
                    },
                };
                SetTokenInformation(
                    token,
                    TokenIntegrityLevel,
                    (&raw const label).cast(),
                    size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(psid),
                )
            });
        let _ = CloseHandle(token);
        result
    }
}

/// Called before UI/account initialization, in a bounded, kill-on-drop child.
/// `args` follow `--heya-pdf-worker`, with the macOS worker's modes and output:
/// none for the received-card strip; `page` for an outgoing thumbnail (the
/// big-endian page count, then the PNG); `count` (the count alone); and
/// `view PAGE EDGE` for one viewer page.
pub fn pdf_worker(args: &[&str]) -> ! {
    use crate::pdf_preview::{
        MAX_PDF_BYTES, MAX_VIEW_BYTES, MAX_VIEW_EDGE, MAX_VIEW_PNG, PAGE_EDGE,
    };
    use std::io::{Read, Write};
    enum Mode {
        Strip,
        Page,
        Count,
        View(u32, u32),
    }
    let mode = match args {
        [] => Mode::Strip,
        ["page"] => Mode::Page,
        ["count"] => Mode::Count,
        ["view", page, edge] => match (page.parse(), edge.parse()) {
            (Ok(page), Ok(edge)) if page > 0 && (1..=MAX_VIEW_EDGE).contains(&edge) => {
                Mode::View(page, edge)
            }
            _ => std::process::exit(1),
        },
        _ => std::process::exit(1),
    };
    if lower_integrity().is_err() {
        std::process::exit(1);
    }
    let input_limit = match mode {
        Mode::Strip | Mode::Page => MAX_PDF_BYTES,
        Mode::Count | Mode::View(..) => MAX_VIEW_BYTES,
    };
    let mut bytes = Vec::new();
    let read = std::io::stdin()
        .take((input_limit + 1) as u64)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > input_limit || !bytes.starts_with(b"%PDF-") {
        std::process::exit(1);
    }
    let Ok(document) = load(&bytes) else {
        std::process::exit(1);
    };
    // The engine's stream holds its own copy; a viewer PDF need not stay twice.
    drop(bytes);
    let output = match mode {
        Mode::Strip => render_strip(&document),
        Mode::Page => render_page(&document, 0, PAGE_EDGE, MAX_BYTES).map(|png| {
            let pages = document.PageCount().unwrap_or(0);
            [&pages.to_be_bytes()[..], &png[..]].concat()
        }),
        Mode::Count => document
            .PageCount()
            .ok()
            .filter(|pages| *pages > 0)
            .map(|pages| pages.to_be_bytes().to_vec()),
        Mode::View(page, edge) => render_page(&document, page - 1, edge, MAX_VIEW_PNG),
    };
    let Some(output) = output else {
        std::process::exit(1);
    };
    // The libtest child writes to stderr so its stdout banners stay out of the image.
    let written = if cfg!(test) {
        std::io::stderr().write_all(&output)
    } else {
        let mut stdout = std::io::stdout();
        stdout.write_all(&output).and_then(|()| stdout.flush())
    };
    std::process::exit(if written.is_ok() { 0 } else { 1 });
}

/// The PDF stays in memory: no plaintext file ever reaches the PDF engine.
fn load(bytes: &[u8]) -> windows::core::Result<PdfDocument> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    PdfDocument::LoadFromStreamAsync(&stream)?.join()
}

/// The page as displayed, after its crop box and rotation, in 96 DPI pixels.
fn page_size(page: &PdfPage) -> Option<(f64, f64)> {
    let size = page.Size().ok()?;
    let (width, height) = (f64::from(size.Width), f64::from(size.Height));
    (width.is_finite() && height.is_finite() && width > 0. && height > 0.)
        .then_some((width, height))
}

/// The top of page one at full strip width on white, as on Linux and macOS.
fn render_strip(document: &PdfDocument) -> Option<Vec<u8>> {
    let page = document.GetPage(0).ok()?;
    let (page_width, page_height) = page_size(&page)?;
    let (width, height) = (f64::from(WIDTH), f64::from(HEIGHT));
    let source_height = (page_width * height / width).min(page_height);
    let rows = (width * source_height / page_width)
        .round()
        .clamp(1., height) as u32;
    let source = (page_width as f32, source_height as f32);
    let rgb = unsafe { render_on_warp(&page, source, (WIDTH, HEIGHT), rows) }.ok()?;
    png(WIDTH, HEIGHT, rgb, MAX_BYTES)
}

/// Page `index` (from 0) whole, its longest edge `edge` pixels. Like Poppler's
/// `-scale-to`, small pages are scaled up, which keeps the viewer sharp.
fn render_page(document: &PdfDocument, index: u32, edge: u32, limit: usize) -> Option<Vec<u8>> {
    if index >= document.PageCount().ok()? {
        return None;
    }
    let page = document.GetPage(index).ok()?;
    let (page_width, page_height) = page_size(&page)?;
    let scale = f64::from(edge) / page_width.max(page_height);
    let pixels = |length: f64| (length * scale).round().clamp(1., f64::from(edge)) as u32;
    let (width, height) = (pixels(page_width), pixels(page_height));
    let source = (page_width as f32, page_height as f32);
    let rgb = unsafe { render_on_warp(&page, source, (width, height), height) }.ok()?;
    png(width, height, rgb, limit)
}

/// Opaque RGB PNG, as Poppler and Quartz produce, of at most `limit` bytes.
fn png(width: u32, height: u32, rgb: Vec<u8>, limit: usize) -> Option<Vec<u8>> {
    let image = RgbImage::from_raw(width, height, rgb)?;
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    (png.len() <= limit).then_some(png)
}

/// Renders the page's `source` rectangle (from its top left, in page pixels)
/// into the top `rows` of a white `size` bitmap and returns it as RGB. Drawing
/// goes through IPdfRendererNative onto WARP, Windows' software rasterizer.
/// No GPU driver is loaded into the process that parses untrusted PDFs, the
/// context is 96 DPI so sizes are exact pixels, and every object is released
/// before exit. (PdfPage::RenderToStreamAsync creates its own hardware device:
/// on this development machine the AMD D3D11 driver then faults at process exit.)
unsafe fn render_on_warp(
    page: &PdfPage,
    source: (f32, f32),
    size: (u32, u32),
    rows: u32,
) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let dxgi: IDXGIDevice = device.ok_or_else(windows::core::Error::empty)?.cast()?;
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let context = factory
            .CreateDevice(&dxgi)?
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        context.SetDpi(96., 96.);
        let renderer = PdfCreateRenderer(&dxgi)?;
        let properties = |options: D2D1_BITMAP_OPTIONS| D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
            bitmapOptions: options,
            ..Default::default()
        };
        let (width, height) = size;
        let bitmap = D2D_SIZE_U { width, height };
        let target =
            context.CreateBitmap(bitmap, None, 0, &properties(D2D1_BITMAP_OPTIONS_TARGET))?;
        let readback = context.CreateBitmap(
            bitmap,
            None,
            0,
            &properties(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW),
        )?;
        let white = D2D1_COLOR_F {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        };
        let params = PDF_RENDER_PARAMS {
            SourceRect: D2D_RECT_F {
                left: 0.,
                top: 0.,
                right: source.0,
                bottom: source.1,
            },
            DestinationWidth: width,
            DestinationHeight: rows,
            BackgroundColor: D2D_COLOR_F {
                r: 1.,
                g: 1.,
                b: 1.,
                a: 1.,
            },
            // Previews show the document's own colors, not a high-contrast theme.
            IgnoreHighContrast: true,
        };
        let page: IUnknown = page.cast()?;
        context.SetTarget(&target);
        context.BeginDraw();
        context.Clear(Some(&white));
        let rendered = renderer.RenderPageToDeviceContext(&page, &context, Some(&params));
        context.EndDraw(None, None)?;
        rendered?;
        readback.CopyFromBitmap(None, &target, None)?;
        let mapped = readback.Map(D2D1_MAP_OPTIONS_READ)?;
        // Drawn over opaque white, so every pixel's alpha is 1.
        let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
        for row in 0..height as usize {
            let line = std::slice::from_raw_parts(
                mapped.bits.add(row * mapped.pitch as usize),
                width as usize * 4,
            );
            for bgra in line.as_chunks::<4>().0 {
                rgb.extend_from_slice(&[bgra[2], bgra[1], bgra[0]]);
            }
        }
        readback.Unmap()?;
        Ok(rgb)
    }
}

/// Release builds use the GUI subsystem, so Explorer opens no console and a
/// terminal gets no output by default. Paths that must print (help, option
/// errors, a failed run and the demo automation modes) call this first: it
/// keeps stdout and stderr that are pipes, files or NUL, and otherwise attaches
/// to the parent process's console, if there is one. A normal GUI run never
/// attaches, so closing that terminal cannot end Heya. Debug and test builds
/// are console programs and are left alone.
///
/// cmd.exe and PowerShell do not wait for GUI programs: they print their
/// prompt at once and do not see the exit code. Automation from those shells
/// uses `Start-Process -Wait -PassThru` or `cargo run --release`.
pub fn attach_console_for_output() {
    use windows::Win32::{
        Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
        System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, GetConsoleMode, GetStdHandle,
            STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        },
    };
    if !crate::GUI_SUBSYSTEM {
        return;
    }
    let handle = |which: STD_HANDLE| unsafe {
        GetStdHandle(which)
            .ok()
            .filter(|handle| !handle.is_invalid() && !handle.0.is_null())
    };
    // A character device is NUL or a console handle passed down by a console
    // parent such as cargo; only the console needs replacing, which is known
    // once attached.
    let kind = |which: STD_HANDLE| handle(which).map(|handle| unsafe { GetFileType(handle) });
    let candidates = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .into_iter()
        .filter(|which| !matches!(kind(*which), Some(FILE_TYPE_PIPE | FILE_TYPE_DISK)))
        .collect::<Vec<_>>();
    if candidates.is_empty() || unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return;
    }
    let missing = candidates
        .into_iter()
        .filter(|which| match handle(*which) {
            None => true,
            Some(current) => {
                let mut mode = CONSOLE_MODE::default();
                unsafe {
                    GetFileType(current) == FILE_TYPE_CHAR
                        && GetConsoleMode(current, &mut mode).is_ok()
                }
            }
        })
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return;
    }
    let Ok(console) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
    else {
        return;
    };
    // Kept open for the rest of the process: std looks the handle up per write.
    let console = HANDLE(std::os::windows::io::IntoRawHandle::into_raw_handle(
        console,
    ));
    for which in &missing {
        let _ = unsafe { SetStdHandle(*which, console) };
    }
    // The shell has already printed its prompt; start on a fresh line.
    if missing.contains(&STD_ERROR_HANDLE) {
        eprintln!();
    }
}

/// Windows shows the "app starting" cursor for a few seconds after it starts
/// a GUI-subsystem process, until that process waits for input. The release
/// helpers are heya.exe too but never open a window, so each one reports itself
/// idle at once. A zero-timeout wait for input on a thread with a message queue
/// does that; PeekMessage alone, which creates the queue, does not.
pub fn end_startup_feedback() {
    use windows::Win32::UI::WindowsAndMessaging::{
        MSG, MsgWaitForMultipleObjects, PM_NOREMOVE, PeekMessageW, QS_ALLINPUT,
    };
    if !crate::GUI_SUBSYSTEM {
        return;
    }
    let mut message = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        MsgWaitForMultipleObjects(None, false, 0, QS_ALLINPUT);
    }
}

/// The identity Heya's window shares with its Start-menu shortcut, so pinning
/// and notifications attach to the installed app.
pub const APP_ID: &str = "org.heya.Heya";

/// Marks a GUI process: the AppUserModelID for its windows, and a named mutex
/// the installer checks to ask that Heya be closed first. Both last until exit.
pub fn mark_running() {
    use windows::{
        Win32::{
            System::Threading::CreateMutexW, UI::Shell::SetCurrentProcessExplicitAppUserModelID,
        },
        core::HSTRING,
    };
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID));
        // Never closed: the process owns it until it exits.
        let _ = CreateMutexW(None, false, &HSTRING::from("org.heya.Heya.running"));
    }
}
