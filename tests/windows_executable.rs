//! The built heya.exe carries its manifest, icon and version resources, uses
//! the GUI subsystem only in release builds, and imports only DLLs that every
//! Windows system has or that the installer ships. Reads the PE file directly;
//! opens no window.
#![cfg(windows)]

use std::process::Command;

/// The heya.exe Cargo built for this test, or HEYA_CHECK_EXE: the copy a package
/// ships. Build the test in the same profile as that copy (`--release`).
fn exe() -> String {
    std::env::var("HEYA_CHECK_EXE").unwrap_or_else(|_| env!("CARGO_BIN_EXE_heya").to_owned())
}
/// The Visual C++ runtime DLLs scripts/package-windows.ps1 installs beside
/// heya.exe; the vc_redist installer would need administrator rights.
const SHIPPED_RUNTIME: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// The offsets of the PE32+ optional header and the section table, and the
/// number of sections.
fn headers(pe: &[u8]) -> (usize, usize, usize) {
    let header = u32_at(pe, 0x3c) as usize;
    assert_eq!(&pe[header..header + 4], b"PE\0\0");
    let coff = header + 4;
    let optional = coff + 20;
    assert_eq!(u16_at(pe, optional), 0x20b, "PE32+");
    let table = optional + u16_at(pe, coff + 16) as usize;
    (optional, table, u16_at(pe, coff + 2) as usize)
}

/// The file offset of a relative virtual address.
fn file_offset(pe: &[u8], rva: usize) -> usize {
    let (_, table, sections) = headers(pe);
    (0..sections)
        .map(|i| table + i * 40)
        .find_map(|s| {
            let address = u32_at(pe, s + 12) as usize;
            let size = u32_at(pe, s + 16) as usize;
            (address..address + size)
                .contains(&rva)
                .then(|| rva - address + u32_at(pe, s + 20) as usize)
        })
        .unwrap_or_else(|| panic!("RVA {rva:#x} is outside every section"))
}

/// The file offset of a data directory, if the image has one.
fn directory(pe: &[u8], index: usize) -> Option<usize> {
    let (optional, ..) = headers(pe);
    let rva = u32_at(pe, optional + 112 + index * 8) as usize;
    (rva != 0).then(|| file_offset(pe, rva))
}

/// The DLL names in the import directory and in the delay-load directory.
fn imports(pe: &[u8]) -> (Vec<String>, Vec<String>) {
    let names = |index: usize, size: usize, name: usize| -> Vec<String> {
        let Some(start) = directory(pe, index) else {
            return Vec::new();
        };
        // Each table ends with an all-zero descriptor.
        (0..)
            .map(|i| start + i * size)
            .take_while(|&at| pe[at..at + size].iter().any(|&b| b != 0))
            .map(|at| {
                let text = file_offset(pe, u32_at(pe, at + name) as usize);
                let end = pe[text..].iter().position(|&b| b == 0).unwrap();
                String::from_utf8_lossy(&pe[text..text + end]).into_owned()
            })
            .collect()
    };
    // IMAGE_IMPORT_DESCRIPTOR holds the name RVA at +12; the RVA-based
    // delay-load descriptor link.exe writes holds it at +4.
    (names(1, 20, 12), names(13, 32, 4))
}

/// The PE optional header's Subsystem, and the type IDs at the root of the
/// resource directory.
fn inspect(pe: &[u8]) -> (u16, Vec<u32>) {
    let (optional, ..) = headers(pe);
    let subsystem = u16_at(pe, optional + 68);
    let offset = directory(pe, 2).expect("resource directory");
    let named = u16_at(pe, offset + 12) as usize;
    let ids = u16_at(pe, offset + 14) as usize;
    let types = (named..named + ids)
        .map(|i| u32_at(pe, offset + 16 + i * 8))
        .collect();
    (subsystem, types)
}

#[test]
fn heya_exe_embeds_manifest_icon_and_version() {
    let pe = std::fs::read(exe()).unwrap();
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

/// A clean Windows 10 has API sets and the System32 DLLs, but not the Visual
/// C++ runtime, which the installer ships. Delay-loaded DLLs are optional
/// system components such as Media Foundation, absent on N editions. Debug
/// builds link the same runtime, so the rule holds for every profile. The
/// macOS counterpart is the otool check in scripts/build-macos.sh.
#[test]
fn heya_exe_imports_only_system_and_shipped_dlls() {
    let pe = std::fs::read(exe()).unwrap();
    let (imports, delayed) = imports(&pe);
    assert!(
        imports
            .iter()
            .any(|dll| dll.eq_ignore_ascii_case("kernel32.dll")),
        "{imports:?}"
    );
    let system32 = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
    let runtime = |name: &str| {
        ["msvcp", "vcruntime", "concrt"]
            .iter()
            .any(|p| name.starts_with(p))
    };
    for dll in &imports {
        let name = dll.to_ascii_lowercase();
        let allowed = if runtime(&name) {
            SHIPPED_RUNTIME.contains(&name.as_str())
        } else {
            name.starts_with("api-ms-win-") || system32.join(&name).is_file()
        };
        assert!(allowed, "{dll} is neither a system DLL nor shipped");
    }
    for dll in &delayed {
        let name = dll.to_ascii_lowercase();
        assert!(!runtime(&name), "{dll} is a delay-loaded runtime DLL");
    }
    let script = include_str!("../scripts/package-windows.ps1");
    for dll in SHIPPED_RUNTIME {
        assert!(script.contains(dll), "package-windows.ps1 ships {dll}");
    }
}

#[test]
fn help_and_option_errors_reach_redirected_output() {
    let help = Command::new(exe()).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: heya"));
    let bad = Command::new(exe())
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
    let mut helper = Command::new(exe())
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
