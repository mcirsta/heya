//! The built heya.exe carries its manifest, icon and version resources, and
//! uses the GUI subsystem only in release builds. Reads the PE file directly;
//! opens no window.
#![cfg(windows)]

use std::process::Command;

const EXE: &str = env!("CARGO_BIN_EXE_heya");

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// The PE optional header's Subsystem, and the type IDs at the root of the
/// resource directory.
fn inspect(pe: &[u8]) -> (u16, Vec<u32>) {
    let header = u32_at(pe, 0x3c) as usize;
    assert_eq!(&pe[header..header + 4], b"PE\0\0");
    let coff = header + 4;
    let sections = u16_at(pe, coff + 2) as usize;
    let optional = coff + 20;
    assert_eq!(u16_at(pe, optional), 0x20b, "PE32+");
    let subsystem = u16_at(pe, optional + 68);
    // Data directory 2 (resources) in a PE32+ optional header.
    let resource_rva = u32_at(pe, optional + 112 + 2 * 8) as usize;
    assert_ne!(resource_rva, 0, "no resource directory");
    let table = optional + u16_at(pe, coff + 16) as usize;
    let offset = (0..sections)
        .map(|i| table + i * 40)
        .find_map(|s| {
            let address = u32_at(pe, s + 12) as usize;
            let size = u32_at(pe, s + 16) as usize;
            (address..address + size)
                .contains(&resource_rva)
                .then(|| resource_rva - address + u32_at(pe, s + 20) as usize)
        })
        .expect("resource directory section");
    let named = u16_at(pe, offset + 12) as usize;
    let ids = u16_at(pe, offset + 14) as usize;
    let types = (named..named + ids)
        .map(|i| u32_at(pe, offset + 16 + i * 8))
        .collect();
    (subsystem, types)
}

#[test]
fn heya_exe_embeds_manifest_icon_and_version() {
    let pe = std::fs::read(EXE).unwrap();
    let (subsystem, types) = inspect(&pe);
    // 2 = Windows GUI, 3 = console.
    let gui = !cfg!(debug_assertions);
    assert_eq!(subsystem, if gui { 2 } else { 3 });
    for kind in [3, 14, 16, 24] {
        assert!(types.contains(&kind), "resource type {kind} in {types:?}");
    }
    let manifest = include_bytes!("../packaging/windows/heya.exe.manifest");
    assert!(
        pe.windows(manifest.len()).any(|w| w == manifest),
        "the manifest is embedded unchanged"
    );
    let version: Vec<u8> = env!("CARGO_PKG_VERSION")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert!(pe.windows(version.len()).any(|w| w == version));
}

#[test]
fn help_and_option_errors_reach_redirected_output() {
    let help = Command::new(EXE).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: heya"));
    let bad = Command::new(EXE)
        .arg("--synthetic-bad-option")
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("Unknown option"));
}

/// A release helper is a GUI-subsystem process, so Windows shows the busy
/// cursor until it reports itself idle. It must do so at once, not after the
/// two-second timeout. Debug helpers are console programs and have no idle
/// state to report.
#[test]
#[allow(unsafe_code)]
fn release_helpers_end_the_startup_cursor_at_once() {
    use std::os::windows::io::AsRawHandle;
    use std::process::Stdio;
    use windows::Win32::{Foundation::HANDLE, System::Threading::WaitForInputIdle};
    if cfg!(debug_assertions) {
        return;
    }
    // Blocks reading the PDF from stdin until the pipe closes.
    let mut helper = Command::new(EXE)
        .args(["--heya-pdf-worker", "count"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let waited = unsafe { WaitForInputIdle(HANDLE(helper.as_raw_handle()), 10_000) };
    let elapsed = started.elapsed();
    drop(helper.stdin.take());
    let _ = helper.wait();
    assert_eq!(waited, 0, "WAIT_OBJECT_0");
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
}
