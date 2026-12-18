// Compiled on every host so Linux and macOS lint it; used for Windows targets.
#[path = "packaging/windows/resources.rs"]
mod windows_resources;

fn main() {
    // Without this, Cargo reruns the script after any change in the package.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/resources.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            windows_resources::emit();
            // Media Foundation is missing on Windows N editions without the Media
            // Feature Pack; delay-loading keeps Heya starting there, and the video
            // helper reports it unavailable.
            println!("cargo:rustc-link-arg=/DELAYLOAD:mf.dll");
            println!("cargo:rustc-link-arg=/DELAYLOAD:mfplat.dll");
            println!("cargo:rustc-link-arg=/DELAYLOAD:mfreadwrite.dll");
            println!("cargo:rustc-link-lib=delayimp");
        } else {
            println!("cargo:warning=Windows resources are embedded only for MSVC targets");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/platform/macos.m");
        println!("cargo:rerun-if-changed=src/platform/macos_audio.m");
        println!("cargo:rerun-if-changed=src/platform/macos_call_audio.m");
        println!("cargo:rerun-if-changed=src/platform/macos_call_video.m");
        println!("cargo:rerun-if-changed=src/platform/macos_notifications.m");
        println!("cargo:rerun-if-changed=src/platform/macos_tray.m");
        println!("cargo:rerun-if-changed=src/platform/macos_video.m");
        cc_macos();
    }
}

#[cfg(target_os = "macos")]
fn cc_macos() {
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    let minimum = std::env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "11.0".into());
    cc::Build::new()
        .file("src/platform/macos.m")
        .file("src/platform/macos_audio.m")
        .file("src/platform/macos_call_audio.m")
        .file("src/platform/macos_call_video.m")
        .file("src/platform/macos_notifications.m")
        .file("src/platform/macos_tray.m")
        .file("src/platform/macos_video.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .flag(format!("-mmacosx-version-min={minimum}"))
        .compile("heya_macos");
    println!("cargo:rustc-link-arg=-mmacosx-version-min={minimum}");
    for framework in [
        "AppKit",
        "CoreGraphics",
        "CoreServices",
        "CoreText",
        "ImageIO",
        "Metal",
        "ServiceManagement",
        "Foundation",
        "UniformTypeIdentifiers",
        "UserNotifications",
        "AVFoundation",
        "VideoToolbox",
        "AudioToolbox",
        "AudioUnit",
        "CoreAudio",
        "CoreVideo",
        "CoreMedia",
        "CoreImage",
        "QuartzCore",
        "Security",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

#[cfg(not(target_os = "macos"))]
fn cc_macos() {
    panic!("Build macOS on a macOS host with Apple's SDK installed");
}
