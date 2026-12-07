//! Render PDF pages in a short-lived helper: Quartz on macOS, Poppler on Linux,
//! Windows.Data.Pdf on Windows. PDF bytes and pixels travel over pipes, never
//! through plaintext cache files.
use crate::document_previews::MAX_BYTES;
#[cfg(any(not(any(target_os = "macos", windows)), test))]
use crate::document_previews::{HEIGHT, WIDTH};
#[cfg(not(windows))]
use std::process::Stdio;
use std::{sync::Arc, time::Duration};
#[cfg(not(windows))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub const MAX_PDF_BYTES: usize = 16 * 1024 * 1024;
/// Longest edge of an outgoing document's thumbnail, as WhatsApp Web sends it.
pub const PAGE_EDGE: u32 = 480;
const TIMEOUT: Duration = Duration::from_secs(8);
/// Sending waits for this render, so it gets WhatsApp Web's shorter budget.
/// Tests check the rendering, not the budget: a cold helper on a loaded
/// four-core CI runner can take longer than 3 s.
const PAGE_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 3 });
/// The in-app viewer holds the verified document in RAM while it is open.
pub const MAX_VIEW_BYTES: usize = 64 * 1024 * 1024;
/// Longest edge of a viewer page, in pixels.
pub const MAX_VIEW_EDGE: u32 = 3200;
/// A MAX_VIEW_EDGE page of photographs still fits; text pages are far smaller.
pub const MAX_VIEW_PNG: usize = 48 * 1024 * 1024;
const VIEW_TIMEOUT: Duration = Duration::from_secs(10);
/// The Linux and Windows helpers' memory limit. macOS enforces no such process
/// limit, so `run` checks the helper's footprint and kills it above this.
#[cfg(target_os = "macos")]
const MEMORY_LIMIT: u64 = 512 * 1024 * 1024;
#[cfg(target_os = "macos")]
const MEMORY_CHECK: Duration = Duration::from_millis(20);
/// Platforms with an isolated renderer. Elsewhere PDF cards keep the supplied
/// thumbnail, and no parser found on PATH ever receives an untrusted PDF.
pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Invalid,
    Failed,
    Timeout,
}

/// Page one of an outgoing PDF, and its page count when the helper reports one.
pub struct Page {
    pub png: Vec<u8>,
    pub pages: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    /// The received-card strip, WIDTH x HEIGHT from the top of the page.
    Strip,
    /// The whole page, longest edge PAGE_EDGE.
    Page,
    /// The page count only.
    Info,
    /// One whole page for the viewer, longest edge `edge`, scaled up or down.
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    View { page: u32, edge: u32 },
}
impl Job {
    /// The macOS and Windows worker's mode arguments, after `--heya-pdf-worker`.
    #[cfg(any(target_os = "macos", windows))]
    fn worker_args(self) -> Vec<String> {
        match self {
            Job::Strip => Vec::new(),
            Job::Page => vec!["page".into()],
            Job::Info => vec!["count".into()],
            Job::View { page, edge } => vec!["view".into(), page.to_string(), edge.to_string()],
        }
    }
}

fn command(job: Job) -> Result<Command, Error> {
    #[cfg(target_os = "linux")]
    {
        // Only system libraries/fonts are visible. No account files, network,
        // display, session bus or writable host filesystem enter the sandbox.
        let mut command = Command::new("/usr/bin/bwrap");
        command.args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--ro-bind",
            "/usr",
            "/usr",
            // Mirror the host's library layout: /lib64 is not /usr/lib on
            // every distribution (Ubuntu keeps its loader in /usr/lib64).
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--ro-bind",
            "/etc/fonts",
            "/etc/fonts",
            "--ro-bind-try",
            "/var/cache/fontconfig",
            "/var/cache/fontconfig",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--size",
            "67108864",
            "--tmpfs",
            "/tmp",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--chdir",
            "/tmp",
            "/usr/bin/prlimit",
            "--as=536870912",
            "--cpu=5",
            // Fontconfig needs a small disposable cache. This can only land
            // in the private /tmp tmpfs, never on the host filesystem.
            "--fsize=33554432",
            "--core=0",
            "--",
            if job == Job::Info {
                "/usr/bin/pdfinfo"
            } else {
                "/usr/bin/pdftoppm"
            },
        ]);
        Ok(command)
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        // The helper exits before creating UI, preferences or account services.
        // On macOS it enters its sandbox before reading the PDF (macos.rs).
        let mut command = Command::new(std::env::current_exe().unwrap_or_default());
        #[cfg(target_os = "macos")]
        command.env_clear();
        #[cfg(not(test))]
        command.arg("--heya-pdf-worker").args(job.worker_args());
        #[cfg(test)]
        command
            .args([
                "--exact",
                "pdf_preview::tests::native_pdf_child",
                "--ignored",
                "--nocapture",
            ])
            // "worker" plus the mode arguments; the strip mode has none.
            .env(
                "HEYA_TEST_PDF_WORKER",
                ["worker".to_string()]
                    .into_iter()
                    .chain(job.worker_args())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        Ok(command)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = job;
        Err(Error::Unavailable)
    }
}

/// Cancellation drops the child with kill-on-drop, including its sandbox.
/// Reading output and feeding input concurrently avoids full-pipe deadlocks.
pub async fn render(bytes: Vec<u8>) -> Result<Vec<u8>, Error> {
    if bytes.len() > MAX_PDF_BYTES || !bytes.starts_with(b"%PDF-") {
        return Err(Error::Invalid);
    }
    let command = command(Job::Strip)?;
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut command = command;
    #[cfg(not(any(target_os = "macos", windows)))]
    command.args([
        "-f",
        "1",
        "-l",
        "1",
        "-singlefile",
        "-scale-dimension-before-rotation",
        "-scale-to-x",
        &WIDTH.to_string(),
        "-scale-to-y",
        "-1",
        "-x",
        "0",
        "-y",
        "0",
        "-W",
        &WIDTH.to_string(),
        "-H",
        &HEIGHT.to_string(),
        "-cropbox",
        "-png",
        "-q",
        "-",
    ]);
    run(command, bytes, TIMEOUT, MAX_BYTES).await
}

/// The whole first page, scaled so its longest edge is PAGE_EDGE. The page
/// count is best effort: a PDF that renders but hides its count still gets an
/// image.
pub async fn first_page(bytes: Vec<u8>) -> Result<Page, Error> {
    if bytes.len() > MAX_PDF_BYTES || !bytes.starts_with(b"%PDF-") {
        return Err(Error::Invalid);
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        // The worker prefixes its PNG with the page count, big-endian.
        let output = run(command(Job::Page)?, bytes, PAGE_TIMEOUT, MAX_BYTES).await?;
        let (count, png) = output.split_first_chunk::<4>().ok_or(Error::Failed)?;
        Ok(Page {
            png: png.to_vec(),
            pages: Some(u32::from_be_bytes(*count)).filter(|n| *n > 0),
        })
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let mut render = command(Job::Page)?;
        render.args([
            "-f",
            "1",
            "-l",
            "1",
            "-singlefile",
            "-scale-to",
            &PAGE_EDGE.to_string(),
            "-cropbox",
            "-png",
            "-q",
            "-",
        ]);
        let mut info = command(Job::Info)?;
        info.arg("-");
        let (png, info) = tokio::join!(
            run(render, bytes.clone(), PAGE_TIMEOUT, MAX_BYTES),
            run(info, bytes, PAGE_TIMEOUT, MAX_BYTES)
        );
        Ok(Page {
            png: png?,
            pages: info.ok().as_deref().and_then(page_count),
        })
    }
}

fn viewable(bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() > MAX_VIEW_BYTES || !bytes.starts_with(b"%PDF-") {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// The document's page count, for the viewer.
pub async fn pages(bytes: Arc<[u8]>) -> Result<u32, Error> {
    viewable(&bytes)?;
    let info = command(Job::Info)?;
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut info = info;
    #[cfg(not(any(target_os = "macos", windows)))]
    info.arg("-");
    let output = run(info, bytes, VIEW_TIMEOUT, MAX_BYTES).await?;
    #[cfg(any(target_os = "macos", windows))]
    let count = output
        .as_slice()
        .try_into()
        .ok()
        .map(u32::from_be_bytes)
        .filter(|n| *n > 0);
    #[cfg(not(any(target_os = "macos", windows)))]
    let count = page_count(&output);
    count.ok_or(Error::Failed)
}

/// One whole page (1-based), its longest edge `edge` pixels, as PNG. Unlike
/// the thumbnails, small pages are scaled up to stay sharp on HiDPI displays.
pub async fn view(bytes: Arc<[u8]>, page: u32, edge: u32) -> Result<Vec<u8>, Error> {
    viewable(&bytes)?;
    if page == 0 || !(1..=MAX_VIEW_EDGE).contains(&edge) {
        return Err(Error::Invalid);
    }
    let render = command(Job::View { page, edge })?;
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut render = render;
    #[cfg(not(any(target_os = "macos", windows)))]
    render.args([
        "-f",
        &page.to_string(),
        "-l",
        &page.to_string(),
        "-singlefile",
        "-scale-to",
        &edge.to_string(),
        "-cropbox",
        "-png",
        "-q",
        "-",
    ]);
    run(render, bytes, VIEW_TIMEOUT, MAX_VIEW_PNG).await
}

#[cfg(not(any(target_os = "macos", windows)))]
fn page_count(info: &[u8]) -> Option<u32> {
    // Metadata lines may carry any encoding; only the count line matters.
    String::from_utf8_lossy(info)
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))?
        .trim()
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

/// Windows starts the helper itself, suspended, in an AppContainer and a job
/// (windows_native::spawn_pdf_helper). Closing the job on timeout or
/// cancellation ends the helper and the blocking exchange with it.
#[cfg(windows)]
async fn run(
    command: Command,
    bytes: impl AsRef<[u8]> + Send + 'static,
    timeout: Duration,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    let command = command.as_std();
    let args: Vec<_> = command.get_args().map(ToOwned::to_owned).collect();
    let env: Vec<_> = command
        .get_envs()
        .filter_map(|(key, value)| Some((key.to_owned(), value?.to_owned())))
        .collect();
    // The libtest child writes PNG to stderr so its stdout banners cannot
    // enter the image stream. Production helpers use stdout exclusively.
    let (job, helper) =
        crate::windows_native::spawn_pdf_helper(command.get_program(), &args, &env, cfg!(test))
            .map_err(|_| Error::Unavailable)?;
    let exchange = tokio::task::spawn_blocking(move || helper.exchange(bytes.as_ref(), limit));
    let result = match tokio::time::timeout(timeout, exchange).await {
        Err(_) => Err(Error::Timeout),
        Ok(Ok(Ok(image))) if !image.is_empty() && image.len() <= limit => Ok(image),
        Ok(_) => Err(Error::Failed),
    };
    drop(job);
    result
}

/// Returns once the helper uses more than MEMORY_LIMIT.
#[cfg(target_os = "macos")]
async fn exceeds_memory(pid: u32) {
    while crate::macos::process_footprint(pid) <= MEMORY_LIMIT {
        tokio::time::sleep(MEMORY_CHECK).await;
    }
}

#[cfg(not(windows))]
async fn run(
    mut command: Command,
    bytes: impl AsRef<[u8]> + Send + 'static,
    timeout: Duration,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    command.stdin(Stdio::piped()).kill_on_drop(true);
    #[cfg(all(target_os = "macos", test))]
    command.stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(not(all(target_os = "macos", test)))]
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|_| Error::Unavailable)?;
    #[cfg(target_os = "macos")]
    let pid = child.id().ok_or(Error::Failed)?;
    let mut input = child.stdin.take().ok_or(Error::Failed)?;
    // The libtest child writes PNG to stderr so its stdout banners cannot
    // enter the image stream. Production helpers use stdout exclusively.
    #[cfg(all(target_os = "macos", test))]
    let mut output = child
        .stderr
        .take()
        .ok_or(Error::Failed)?
        .take((limit + 1) as u64);
    #[cfg(not(all(target_os = "macos", test)))]
    let mut output = child
        .stdout
        .take()
        .ok_or(Error::Failed)?
        .take((limit + 1) as u64);
    let exchange = async {
        let write = async move {
            input.write_all(bytes.as_ref()).await?;
            input.shutdown().await?;
            drop(input); // Poppler's stdin reader needs EOF, not just a flush.
            Ok::<_, std::io::Error>(())
        };
        let read = async {
            let mut image = Vec::new();
            output.read_to_end(&mut image).await?;
            Ok::<_, std::io::Error>(image)
        };
        let (_, image) = tokio::try_join!(write, read).map_err(|_| Error::Failed)?;
        if image.is_empty() || image.len() > limit {
            return Err(Error::Failed);
        }
        if !child.wait().await.map_err(|_| Error::Failed)?.success() {
            return Err(Error::Failed);
        }
        Ok(image)
    };
    #[cfg(target_os = "macos")]
    let exchange = async {
        tokio::select! {
            // First, so the PID is never used after the helper is reaped.
            biased;
            result = exchange => result,
            _ = exceeds_memory(pid) => Err(Error::Failed),
        }
    };
    let result = tokio::time::timeout(timeout, exchange)
        .await
        .unwrap_or(Err(Error::Timeout));
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    result
}

#[cfg(test)]
#[path = "pdf_preview_tests.rs"]
mod tests;
