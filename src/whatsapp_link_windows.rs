//! Desktop activation on Windows. The first Heya in a logon session serves a
//! named pipe; a later launch hands it its link, or nothing, and exits, as
//! the session bus does on Linux.
// SAFETY: pipe and file handles are owned by `Handle`, which closes them once;
// buffers passed to ReadFile and WriteFile outlive the synchronous calls.
#![allow(unsafe_code)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA,
            ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
            FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, SetNamedPipeHandleState,
                WaitNamedPipeW,
            },
            RemoteDesktop::ProcessIdToSessionId,
        },
        UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow},
    },
    core::HSTRING,
};

/// Links are at most this long, as `whatsapp_link::parse` accepts.
const MAX_MESSAGE: usize = 64 * 1024 + 1;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const ACTIVATE: u8 = b'A';
const OPEN: u8 = b'O';

struct Handle(HANDLE);
// A kernel handle may be used and closed from any thread.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The pipe's name; one per logon session, so other users' Heyas are apart.
fn name() -> HSTRING {
    let mut session = 0;
    let _ = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    HSTRING::from(format!(r"\\.\pipe\org.heya.Heya.{session}"))
}

fn message(link: Option<&str>) -> Vec<u8> {
    match link {
        Some(link) => [&[OPEN][..], link.as_bytes()].concat(),
        None => vec![ACTIVATE],
    }
}

/// The link a message carries, or None for activation; Err if malformed.
fn parse(message: &[u8]) -> Result<Option<String>, ()> {
    match message.split_first() {
        Some((&ACTIVATE, [])) => Ok(None),
        Some((&OPEN, link)) if !link.is_empty() => {
            String::from_utf8(link.to_vec()).map(Some).map_err(|_| ())
        }
        _ => Err(()),
    }
}

/// The running instance's side: answers launches until dropped.
pub(crate) struct Service {
    name: HSTRING,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Service {
    /// Removes the pipe, so a launch from now on becomes the new primary.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Wake a waiting ConnectNamedPipe; the thread sees `stop` and closes.
        let deadline = Instant::now() + IO_TIMEOUT;
        while !thread.is_finished() && Instant::now() < deadline {
            let _ = connect(&self.name, Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

pub(crate) enum Start {
    Primary(Option<Service>),
    Forwarded,
    Rejected,
}

fn create(name: &HSTRING) -> windows::core::Result<Handle> {
    let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE;
    let mode = PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let size = MAX_MESSAGE as u32;
    let pipe = unsafe { CreateNamedPipeW(name, open, mode, 1, 1, size, 0, None) };
    if pipe.is_invalid() {
        Err(windows::core::Error::from_thread())
    } else {
        Ok(Handle(pipe))
    }
}

fn serve(pipe: Handle, stop: &AtomicBool, callback: &(impl Fn(Option<String>) -> bool + ?Sized)) {
    let mut buffer = vec![0; MAX_MESSAGE];
    while !stop.load(Ordering::Acquire) {
        match unsafe { ConnectNamedPipe(pipe.0, None) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(_) => return,
        }
        if stop.load(Ordering::Acquire) {
            return;
        }
        let mut read = 0;
        let delivered = match unsafe { ReadFile(pipe.0, Some(&mut buffer), Some(&mut read), None) }
        {
            Ok(()) => parse(&buffer[..read as usize]).is_ok_and(callback),
            // Too long, or the client left.
            Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() => false,
            Err(_) => false,
        };
        let _ = unsafe { WriteFile(pipe.0, Some(&[u8::from(delivered)]), None, None) };
        // Disconnecting discards what the client has not read yet.
        let _ = unsafe { FlushFileBuffers(pipe.0) };
        let _ = unsafe { DisconnectNamedPipe(pipe.0) };
    }
}

/// A client end of the running instance's pipe, waiting while it is busy.
fn connect(name: &HSTRING, wait: Duration) -> windows::core::Result<Handle> {
    let deadline = Instant::now() + wait;
    loop {
        match unsafe {
            CreateFileW(
                name,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        } {
            Ok(handle) => return Ok(Handle(handle)),
            Err(error) if error.code() == ERROR_PIPE_BUSY.to_hresult() => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(error);
                }
                let _ = unsafe { WaitNamedPipeW(name, left.as_millis().max(1) as u32) };
            }
            Err(error) => return Err(error),
        }
    }
}

/// Hands `link` to the running instance; true once it accepted.
fn forward(pipe: &Handle, link: Option<&str>) -> bool {
    let mode = PIPE_READMODE_MESSAGE;
    let _ = unsafe { SetNamedPipeHandleState(pipe.0, Some(&mode), None, None) };
    // This launch may raise windows; let the running instance raise its own.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let message = message(link);
    let mut written = 0;
    if unsafe { WriteFile(pipe.0, Some(&message), Some(&mut written), None) }.is_err()
        || written as usize != message.len()
    {
        return false;
    }
    let mut answer = [0];
    let mut read = 0;
    unsafe { ReadFile(pipe.0, Some(&mut answer), Some(&mut read), None) }.is_ok()
        && read == 1
        && answer[0] == 1
}

pub(crate) fn start(
    initial: Option<&str>,
    callback: impl Fn(Option<String>) -> bool + Send + 'static,
) -> Start {
    start_named(name(), initial, callback)
}

fn start_named(
    name: HSTRING,
    initial: Option<&str>,
    callback: impl Fn(Option<String>) -> bool + Send + 'static,
) -> Start {
    // Twice: the running instance may close between the two steps.
    for _ in 0..2 {
        match create(&name) {
            Ok(pipe) => {
                let stop = Arc::new(AtomicBool::new(false));
                let flag = stop.clone();
                let thread = std::thread::Builder::new()
                    .name("heya-activation".into())
                    .spawn(move || serve(pipe, &flag, &callback));
                return Start::Primary(thread.ok().map(|thread| Service {
                    name,
                    stop,
                    thread: Some(thread),
                }));
            }
            // Another instance owns the pipe: busy while it exists, denied
            // if it was created first by someone else.
            Err(error)
                if [ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY]
                    .iter()
                    .any(|code| error.code() == code.to_hresult()) => {}
            Err(_) => return Start::Primary(None),
        }
        match connect(&name, IO_TIMEOUT) {
            Ok(pipe) => {
                return if forward(&pipe, initial) {
                    Start::Forwarded
                } else {
                    Start::Rejected
                };
            }
            Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => continue,
            Err(_) => return Start::Rejected,
        }
    }
    Start::Rejected
}

#[cfg(test)]
#[path = "whatsapp_link_windows_tests.rs"]
mod tests;
