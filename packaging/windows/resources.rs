//! Writes heya.exe's Win32 resources (icon, version information, manifest) as
//! a compiled `.res` file, which link.exe embeds directly. No resource
//! compiler or SDK lookup is needed. Original code following Microsoft's
//! documented RESOURCEHEADER, GRPICONDIR and VS_VERSIONINFO layouts.
use std::path::Path;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
/// English (United States), as rc.exe uses for neutral application resources.
const LANGUAGE: u16 = 0x0409;
const MOVEABLE_PURE: u16 = 0x0030;
const MOVEABLE_DISCARDABLE: u16 = 0x1010;
const MOVEABLE_PURE_DISCARDABLE: u16 = 0x1030;

/// macOS iconset images reused as PNG icon entries (supported since Vista).
pub const ICONS: [&str; 5] = [
    "packaging/macos/Heya.iconset/icon_16x16.png",
    "packaging/macos/Heya.iconset/icon_32x32.png",
    "packaging/macos/Heya.iconset/icon_32x32@2x.png",
    "packaging/macos/Heya.iconset/icon_128x128.png",
    "packaging/macos/Heya.iconset/icon_256x256.png",
];
pub const MANIFEST: &str = "packaging/windows/heya.exe.manifest";

/// Called by build.rs for Windows MSVC targets only.
pub fn emit() {
    for path in ICONS.iter().chain([&MANIFEST]) {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=HEYA_BUILD_NUMBER");
    let icons = ICONS
        .iter()
        .map(|path| std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .collect::<Vec<_>>();
    let manifest = std::fs::read(MANIFEST).unwrap_or_else(|e| panic!("{MANIFEST}: {e}"));
    let version = Version::from_env();
    let res = resources(&icons, &manifest, &version);
    let out = Path::new(&std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("heya.res");
    std::fs::write(&out, res).expect("write heya.res");
    // Only the application binary (and its test harness) gets the resources.
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

pub struct Version {
    pub numbers: [u16; 4],
    pub text: String,
    pub prerelease: bool,
}
impl Version {
    fn from_env() -> Self {
        let number = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse::<u16>().ok())
                .unwrap_or(0)
        };
        Self {
            numbers: [
                number("CARGO_PKG_VERSION_MAJOR"),
                number("CARGO_PKG_VERSION_MINOR"),
                number("CARGO_PKG_VERSION_PATCH"),
                number("HEYA_BUILD_NUMBER"),
            ],
            text: std::env::var("CARGO_PKG_VERSION").unwrap_or_default(),
            prerelease: std::env::var("CARGO_PKG_VERSION_PRE").is_ok_and(|p| !p.is_empty()),
        }
    }
}

/// The complete `.res` image: the empty leading entry, then the resources.
pub fn resources(icons: &[Vec<u8>], manifest: &[u8], version: &Version) -> Vec<u8> {
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(icons.len() as u16).to_le_bytes());
    for (index, png) in icons.iter().enumerate() {
        let id = index as u16 + 1;
        entry(&mut res, RT_ICON, id, MOVEABLE_DISCARDABLE, LANGUAGE, png);
        let (width, height) = png_size(png).expect("icon entries must be PNG files");
        // 256 is written as 0.
        group.push(width as u8);
        group.push(height as u8);
        group.extend_from_slice(&[0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&32u16.to_le_bytes());
        group.extend_from_slice(&(png.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(
        &mut res,
        RT_GROUP_ICON,
        1,
        MOVEABLE_PURE_DISCARDABLE,
        LANGUAGE,
        &group,
    );
    entry(
        &mut res,
        RT_VERSION,
        1,
        MOVEABLE_PURE,
        LANGUAGE,
        &version_info(version),
    );
    entry(&mut res, RT_MANIFEST, 1, MOVEABLE_PURE, LANGUAGE, manifest);
    res
}

/// One RESOURCEHEADER with a numeric type and name, then DWORD-aligned data.
fn entry(res: &mut Vec<u8>, kind: u16, name: u16, flags: u16, language: u16, data: &[u8]) {
    res.extend_from_slice(&(data.len() as u32).to_le_bytes());
    res.extend_from_slice(&32u32.to_le_bytes());
    for id in [kind, name] {
        res.extend_from_slice(&0xffffu16.to_le_bytes());
        res.extend_from_slice(&id.to_le_bytes());
    }
    res.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    res.extend_from_slice(&flags.to_le_bytes());
    res.extend_from_slice(&language.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // Version
    res.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    res.extend_from_slice(data);
    pad(res);
}

fn pad(bytes: &mut Vec<u8>) {
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
}

fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let read = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?));
    Some((read(16)?, read(20)?))
}

enum Value<'a> {
    None,
    Binary(&'a [u8]),
    Text(&'a str),
}

/// A VS_VERSIONINFO-style block: wLength, wValueLength, wType, key, value and
/// children, each DWORD-aligned. wValueLength counts WORDs for text values.
fn block(key: &str, value: Value, children: &[Vec<u8>]) -> Vec<u8> {
    let (value, value_length, text) = match value {
        Value::None => (Vec::new(), 0, false),
        Value::Binary(bytes) => (bytes.to_vec(), bytes.len(), false),
        Value::Text(text) => {
            let words = utf16z(text);
            let count = words.len() / 2;
            (words, count, true)
        }
    };
    let mut out = vec![0; 6];
    out.extend(utf16z(key));
    pad(&mut out);
    out.extend(value);
    for child in children {
        pad(&mut out);
        out.extend_from_slice(child);
    }
    let length = out.len() as u16;
    out[0..2].copy_from_slice(&length.to_le_bytes());
    out[2..4].copy_from_slice(&(value_length as u16).to_le_bytes());
    out[4..6].copy_from_slice(&u16::from(text || value_length == 0).to_le_bytes());
    out
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

pub fn version_info(version: &Version) -> Vec<u8> {
    let [major, minor, patch, build] = version.numbers.map(u32::from);
    let mut fixed = Vec::new();
    for value in [
        0xfeef04bd,                          // dwSignature
        0x0001_0000,                         // dwStrucVersion
        (major << 16) | minor,               // dwFileVersionMS
        (patch << 16) | build,               // dwFileVersionLS
        (major << 16) | minor,               // dwProductVersionMS
        (patch << 16) | build,               // dwProductVersionLS
        0x3f,                                // dwFileFlagsMask
        u32::from(version.prerelease) * 0x2, // VS_FF_PRERELEASE
        0x0004_0004,                         // VOS_NT_WINDOWS32
        0x1,                                 // VFT_APP
        0,                                   // dwFileSubtype
        0,                                   // dwFileDateMS
        0,                                   // dwFileDateLS
    ] {
        fixed.extend_from_slice(&u32::to_le_bytes(value));
    }
    let strings = [
        ("CompanyName", "Heya"),
        ("FileDescription", "Heya"),
        ("FileVersion", version.text.as_str()),
        ("InternalName", "heya"),
        ("OriginalFilename", "heya.exe"),
        ("ProductName", "Heya"),
        ("ProductVersion", version.text.as_str()),
    ]
    .map(|(key, value)| block(key, Value::Text(value), &[]));
    let table = block("040904B0", Value::None, &strings);
    let string_info = block("StringFileInfo", Value::None, &[table]);
    let translation = [0x0409u16, 0x04b0].map(u16::to_le_bytes).concat();
    // Var's value is binary: wType 0.
    let mut var = block("Translation", Value::Binary(&translation), &[]);
    var[4..6].copy_from_slice(&0u16.to_le_bytes());
    let var_info = block("VarFileInfo", Value::None, &[var]);
    let mut info = block(
        "VS_VERSION_INFO",
        Value::Binary(&fixed),
        &[string_info, var_info],
    );
    info[4..6].copy_from_slice(&0u16.to_le_bytes());
    info
}
