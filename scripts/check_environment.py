#!/usr/bin/env python3
"""Inspect Heya's platform build prerequisites without changing the host."""

import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
from pathlib import Path


def inspect_command(label, command, required=True, minimum=None, expect=None):
    executable = shutil.which(command[0])
    if executable is None:
        return {"check": label, "status": "FAIL" if required else "WARN",
                "detail": f"{command[0]} not found"}
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=15)
    except (OSError, subprocess.TimeoutExpired) as error:
        return {"check": label, "status": "FAIL" if required else "WARN",
                "detail": str(error)}
    output = (result.stdout or result.stderr).strip()
    first_line = output.splitlines()[0] if output else f"exit {result.returncode}"
    passed = result.returncode == 0
    if passed and minimum is not None:
        match = re.search(r"(\d+)\.(\d+)(?:\.(\d+))?", output)
        version = tuple(int(part or 0) for part in match.groups()) if match else None
        passed = version is not None and version >= minimum
        if not passed:
            first_line += " (requires " + ".".join(map(str, minimum)) + "+)"
    if passed and expect is not None:
        match = re.search(expect, output, re.M)
        passed = match is not None
        first_line = match.group(0) if match else f"{first_line} (expected {expect})"
    return {"check": label, "status": "OK" if passed else ("FAIL" if required else "WARN"),
            "detail": first_line}


def inspect_windows_sdk():
    import winreg
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE,
                            r"SOFTWARE\Microsoft\Windows Kits\Installed Roots") as key:
            root = Path(winreg.QueryValueEx(key, "KitsRoot10")[0])
        versions = sorted(p.name for p in (root / "Include").iterdir()
                          if (p / "um" / "windows.h").is_file())
    except OSError:
        versions = []
    return {"check": "Windows 10/11 SDK", "status": "OK" if versions else "FAIL",
            "detail": versions[-1] if versions else "not found; install it with the MSVC build tools"}


def windows_checks(media):
    arm64 = platform.machine().upper() == "ARM64"
    tools = ("Microsoft.VisualStudio.Component.VC.Tools.ARM64" if arm64
             else "Microsoft.VisualStudio.Component.VC.Tools.x86.x64")
    vswhere = Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"),
                   "Microsoft Visual Studio", "Installer", "vswhere.exe")
    # Like the vendored cmake crate: CMAKE, then PATH, then the CMake bundled
    # with Visual Studio or its Build Tools (patches/cmake-build-tools.patch).
    cmake = os.environ.get("CMAKE") or shutil.which("cmake")
    if not cmake and vswhere.is_file():
        cmake = subprocess.run(
            [str(vswhere), "-latest", "-products", "*", "-requires", tools, "-find",
             r"Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"],
            capture_output=True, text=True).stdout.strip()
    host = "aarch64" if arm64 else "x86_64"
    checks = [
        inspect_command("Rust MSVC host", ["rustc", "-vV"], expect=rf"^host: {host}-pc-windows-msvc$"),
        # cc and openssl-src locate MSVC through Visual Studio, not PATH.
        inspect_command("MSVC C/C++ build tools",
                        [str(vswhere), "-latest", "-products", "*", "-requires", tools,
                         "-property", "installationVersion"], minimum=(17, 0)),
        inspect_windows_sdk(),
        # SQLCipher uses Windows CNG here, so neither Perl nor OpenSSL is needed.
        inspect_command("CMake for the SDK's Opus codec", [cmake or "cmake", "--version"]),
    ]
    if arm64:
        # ring compiles its C and assembly with clang on Windows Arm64 only.
        checks.append(inspect_command("Clang for ring on Arm64", ["clang", "--version"]))
    if media:
        # WASAPI and Media Foundation ship with Windows; N editions need the
        # Media Feature Pack, without which Heya reports media unavailable.
        mfplat = Path(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "mfplat.dll")
        checks.append({"check": "Windows audio/video (Media Foundation)",
                       "status": "OK" if mfplat.is_file() else "FAIL",
                       "detail": str(mfplat) if mfplat.is_file()
                       else "mfplat.dll not found; install the Media Feature Pack on N editions"})
    return checks


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--media", action="store_true", help="require Linux media spike prerequisites")
    parser.add_argument("--json", action="store_true", help="print a JSON report")
    args = parser.parse_args()
    # Apple's Command Line Tools provide Python 3.9, sufficient for this check.
    python_minimum = (3, 9) if platform.system() == "Darwin" else (3, 11)
    python_requirement = ".".join(map(str, python_minimum))
    checks = [
        {"check": "Python", "status": "OK" if sys.version_info >= python_minimum else "FAIL",
         "detail": platform.python_version() + f" (requires {python_requirement}+)"},
        inspect_command("Rust candidate", ["rustc", "--version"], minimum=(1, 99, 0)),
        inspect_command("Cargo", ["cargo", "--version"]),
        inspect_command("rustfmt", ["cargo", "fmt", "--version"]),
        inspect_command("clippy", ["cargo", "clippy", "--version"]),
        inspect_command("Git", ["git", "--version"]),
    ]
    if platform.system() == "Linux":
        checks.extend([
            inspect_command("C compiler", ["cc", "--version"]),
            inspect_command("pkg-config", ["pkg-config", "--version"]),
            inspect_command("CMake", ["cmake", "--version"], required=False),
            inspect_command("Ninja", ["ninja", "--version"], required=False),
            inspect_command("Perl for vendored OpenSSL", ["perl", "-e", "print $^V" ]),
            inspect_command("Make for vendored OpenSSL", ["make", "--version"]),
            inspect_command("PDF preview renderer", ["/usr/bin/pdftoppm", "-v"], required=args.media),
            inspect_command("PDF preview sandbox", ["/usr/bin/bwrap", "--version"], required=args.media),
            inspect_command("PDF preview resource limits", ["/usr/bin/prlimit", "--version"], required=args.media),
        ])
        for library in ("wayland-client", "xkbcommon"):
            checks.append(inspect_command(library, ["pkg-config", "--modversion", library]))
        for library in ("gstreamer-1.0", "gstreamer-app-1.0", "gstreamer-video-1.0"):
            checks.append(inspect_command(library, ["pkg-config", "--modversion", library],
                                          required=args.media, minimum=(1, 20, 0)))
        for plugin in ("playbin", "appsink", "videoconvert", "audioconvert", "autoaudiosink",
                       "qtdemux", "avdec_h264", "avdec_aac", "opusdec"):
            checks.append(inspect_command("GStreamer " + plugin,
                                          ["gst-inspect-1.0", plugin], required=args.media))
    elif platform.system() == "Darwin":
        checks.extend([
            inspect_command("Apple developer tools", ["xcode-select", "-p"]),
            inspect_command("macOS SDK", ["xcrun", "--sdk", "macosx", "--show-sdk-path"]),
            inspect_command("Apple C/Objective-C compiler", ["clang", "--version"]),
            inspect_command("Perl for SQLCipher's vendored OpenSSL", ["perl", "-e", "print $^V"]),
            inspect_command("Make for SQLCipher's vendored OpenSSL", ["make", "--version"]),
        ])
        if args.media:
            checks.append({"check": "macOS audio/video", "status": "FAIL",
                           "detail": "Native playback/recording is not implemented; GStreamer is Linux-only"})
    elif platform.system() == "Windows":
        checks.extend(windows_checks(args.media))
    else:
        checks.append({"check": "Platform", "status": "FAIL" if args.media else "WARN",
                       "detail": "Native checks cover Linux, macOS and Windows"})
    failures = sum(check["status"] == "FAIL" for check in checks)
    if args.json:
        print(json.dumps({"platform": platform.system(), "checks": checks,
                          "failures": failures, "application_build_verified": False}, indent=2))
    else:
        for check in checks:
            print(f"{check['status']:4} {check['check']}: {check['detail']}")
        print(f"\n{failures} required checks failed. This is an environment check, not a Heya build.")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
