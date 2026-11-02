//! Narrow boundary to Windows platform services. PDF strips are rendered by the
//! built-in Windows PDF engine in a disposable, confined helper process.
// SAFETY: every handle below is created, checked and closed by this module;
// structures passed by pointer outlive the calls that read them, and mapped
// bitmap memory is read only within its pitch and height while mapped.
#![allow(unsafe_code)]

use crate::document_previews::{HEIGHT, MAX_BYTES, WIDTH};
use image::{ImageFormat, RgbaImage};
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
/// `args` follow `--heya-pdf-worker`; only the received-card strip (no
/// arguments) is rendered so far.
pub fn pdf_worker(args: &[&str]) -> ! {
    use std::io::{Read, Write};
    if !args.is_empty() || lower_integrity().is_err() {
        std::process::exit(1);
    }
    let mut bytes = Vec::new();
    let read = std::io::stdin()
        .take((crate::pdf_preview::MAX_PDF_BYTES + 1) as u64)
        .read_to_end(&mut bytes);
    if read.is_err()
        || bytes.len() > crate::pdf_preview::MAX_PDF_BYTES
        || !bytes.starts_with(b"%PDF-")
    {
        std::process::exit(1);
    }
    let Some(png) = render_strip(&bytes) else {
        std::process::exit(1);
    };
    // The libtest child writes to stderr so its stdout banners stay out of the image.
    let written = if cfg!(test) {
        std::io::stderr().write_all(&png)
    } else {
        let mut stdout = std::io::stdout();
        stdout.write_all(&png).and_then(|()| stdout.flush())
    };
    std::process::exit(if written.is_ok() { 0 } else { 1 });
}

/// The top of page one at full strip width on white, as on Linux and macOS.
fn render_strip(bytes: &[u8]) -> Option<Vec<u8>> {
    let page = first_page(bytes).ok()?;
    let size = page.Size().ok()?;
    let (page_width, page_height) = (f64::from(size.Width), f64::from(size.Height));
    if !(page_width.is_finite() && page_height.is_finite() && page_width > 0. && page_height > 0.) {
        return None;
    }
    let (width, height) = (f64::from(WIDTH), f64::from(HEIGHT));
    let source_height = (page_width * height / width).min(page_height);
    let rows = (width * source_height / page_width)
        .round()
        .clamp(1., height) as u32;
    let rgba = unsafe { render_on_warp(&page, size.Width, source_height as f32, rows) }.ok()?;
    let strip = RgbaImage::from_raw(WIDTH, HEIGHT, rgba)?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(strip)
        .to_rgb8()
        .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    (png.len() <= MAX_BYTES).then_some(png)
}

/// The PDF stays in memory: no plaintext file ever reaches the PDF engine.
fn first_page(bytes: &[u8]) -> windows::core::Result<PdfPage> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    PdfDocument::LoadFromStreamAsync(&stream)?
        .join()?
        .GetPage(0)
}

/// Renders through IPdfRendererNative onto WARP, Windows' software rasterizer.
/// No GPU driver is loaded into the process that parses untrusted PDFs, the
/// context is 96 DPI so sizes are exact pixels, and every object is released
/// before exit. (PdfPage::RenderToStreamAsync creates its own hardware device:
/// on this development machine the AMD D3D11 driver then faults at process exit.)
unsafe fn render_on_warp(
    page: &PdfPage,
    source_width: f32,
    source_height: f32,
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
        let size = D2D_SIZE_U {
            width: WIDTH,
            height: HEIGHT,
        };
        let target =
            context.CreateBitmap(size, None, 0, &properties(D2D1_BITMAP_OPTIONS_TARGET))?;
        let readback = context.CreateBitmap(
            size,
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
                right: source_width,
                bottom: source_height,
            },
            DestinationWidth: WIDTH,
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
        let mut rgba = Vec::with_capacity(WIDTH as usize * HEIGHT as usize * 4);
        for row in 0..HEIGHT as usize {
            let line = std::slice::from_raw_parts(
                mapped.bits.add(row * mapped.pitch as usize),
                WIDTH as usize * 4,
            );
            for bgra in line.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
            }
        }
        readback.Unmap()?;
        Ok(rgba)
    }
}
