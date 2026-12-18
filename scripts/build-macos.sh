#!/bin/sh
# Build a standalone, signed (ad hoc unless an identity is found) macOS bundle and optional testing DMG.
set -eu
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
    echo "Build this bundle on macOS with Apple's Command Line Tools installed." >&2
    exit 1
fi
heya_target=""
heya_package=false
while [ "$#" -gt 0 ]; do
    case "$1" in
        --target) heya_target=${2:?Missing target}; shift 2 ;;
        --package) heya_package=true; shift ;;
        *) echo "Usage: $0 [--target aarch64-apple-darwin|x86_64-apple-darwin] [--package]" >&2; exit 2 ;;
    esac
done
python3 scripts/macos-icons.py
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-15.0}
if [ -n "$heya_target" ]; then
    case "$heya_target" in
        aarch64-apple-darwin) heya_arch=arm64 ;;
        x86_64-apple-darwin) heya_arch=x86_64 ;;
        *) echo "Unsupported macOS target: $heya_target" >&2; exit 2 ;;
    esac
    cargo build --release --locked --target "$heya_target"
    heya_binary="target/$heya_target/release/heya"
    heya_bundle="target/macos-$heya_arch/Heya.app"
else
    cargo build --release --locked
    heya_binary=target/release/heya
    heya_bundle=target/macos/Heya.app
    heya_arch=$(lipo -archs "$heya_binary")
fi
[ "$(lipo -archs "$heya_binary")" = "$heya_arch" ]
heya_version=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "heya"))')
heya_build=${HEYA_BUILD_NUMBER:-$(git rev-list --count HEAD)}
mkdir -p "$heya_bundle/Contents/MacOS" "$heya_bundle/Contents/Resources"
cp "$heya_binary" "$heya_bundle/Contents/MacOS/heya.new"
mv "$heya_bundle/Contents/MacOS/heya.new" "$heya_bundle/Contents/MacOS/heya"
cp -R third_party/licenses "$heya_bundle/Contents/Resources/"
iconutil -c icns -o "$heya_bundle/Contents/Resources/Heya.icns" packaging/macos/Heya.iconset
python3 - "$heya_bundle" "$heya_version" "$heya_build" "$MACOSX_DEPLOYMENT_TARGET" <<'PY'
import pathlib,plistlib,re,sys
bundle,version,build,minimum=sys.argv[1:]
assert re.fullmatch(r'\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?',version)
assert re.fullmatch(r'\d+',build)
assert re.fullmatch(r'\d+\.\d+(?:\.\d+)?',minimum)
info={
 'CFBundleIdentifier':'org.heya.Heya','CFBundleName':'Heya','CFBundleDisplayName':'Heya',
 'CFBundleExecutable':'heya','CFBundlePackageType':'APPL',
 'CFBundleIconFile':'Heya.icns',
 'CFBundleURLTypes':[{
  'CFBundleURLName':'org.heya.Heya.whatsapp',
  'CFBundleTypeRole':'Viewer',
  'CFBundleURLSchemes':['whatsapp'],
 }],
 'CFBundleShortVersionString':version.split('-')[0],'CFBundleVersion':build,
 'CFBundleGetInfoString':'Heya '+version,
 'NSHighResolutionCapable':True,'NSPrincipalClass':'NSApplication',
 'NSMicrophoneUsageDescription':'Use your microphone when you record a voice message or place or answer a call.',
 'NSCameraUsageDescription':'Use your camera when you place or answer a video call.',
 'LSMinimumSystemVersion':minimum,
}
with (pathlib.Path(bundle)/'Contents/Info.plist').open('wb') as f:plistlib.dump(info,f)
PY
plutil -lint "$heya_bundle/Contents/Info.plist"
# An ad hoc signature is the binary's hash, so every rebuild is a new app to the
# Keychain and to privacy permissions. A stable identity keeps both across
# rebuilds. HEYA_SIGN_IDENTITY names one ("-" forces ad hoc); otherwise a
# "Heya Local Signing" certificate in the user's keychains is used if present.
heya_identity=${HEYA_SIGN_IDENTITY-}
if [ -z "$heya_identity" ]; then
    heya_identity=-
    # By SHA-1: a self-signed certificate is untrusted, and its hash still
    # selects it unambiguously.
    heya_local=$(security find-identity -p codesigning 2>/dev/null |
        awk '/"Heya Local Signing"/ { print $2; exit }')
    if [ -n "$heya_local" ]; then
        heya_identity=$heya_local
    fi
fi
if [ "$heya_identity" = - ]; then
    codesign --force --sign - "$heya_bundle"
    echo "Signed ad hoc: rebuilds ask again for the Keychain key and permissions"
else
    codesign --force --timestamp=none --sign "$heya_identity" "$heya_bundle"
    echo "Signed with \"$heya_identity\""
fi
codesign --verify --deep --strict "$heya_bundle"
python3 - "$heya_bundle/Contents/MacOS/heya" "$MACOSX_DEPLOYMENT_TARGET" <<'PY'
import re,subprocess,sys
binary,minimum=sys.argv[1:]
build=subprocess.check_output(['vtool','-show-build',binary],text=True)
assert re.search(r'\bminos\s+'+re.escape(minimum)+r'\s',build),build
for line in subprocess.check_output(['otool','-L',binary],text=True).splitlines()[1:]:
 library=line.strip().split()[0]
 assert library.startswith(('/System/Library/','/usr/lib/')), 'Non-system runtime dependency: '+library
PY
echo "Built $heya_bundle ($heya_arch, macOS $MACOSX_DEPLOYMENT_TARGET+)"
if [ "$heya_package" = true ]; then
    heya_name="Heya-$heya_version-macos-$heya_arch.dmg"
    mkdir -p target/dist
    heya_stage=$(mktemp -d target/dist/.heya-dmg.XXXXXX)
    trap 'rm -rf -- "$heya_stage"' EXIT HUP INT TERM
    ditto "$heya_bundle" "$heya_stage/Heya.app"
    ln -s /Applications "$heya_stage/Applications"
    # Leave room for filesystem metadata instead of relying on hdiutil's estimate.
    heya_image_kib=$(du -sk "$heya_stage" | awk '{print $1 + 32768}')
    hdiutil create -volname "Heya $heya_version" -srcfolder "$heya_stage" \
        -fs HFS+ -size "${heya_image_kib}k" -format UDZO -ov "target/dist/$heya_name"
    hdiutil verify "target/dist/$heya_name"
    (cd target/dist && shasum -a 256 "$heya_name" > "$heya_name.sha256")
    echo "Packaged target/dist/$heya_name"
fi
