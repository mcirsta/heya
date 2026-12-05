<#
.SYNOPSIS
Stages heya.exe for Windows and builds its per-user Inno Setup installer.

.DESCRIPTION
Stages heya.exe, the Visual C++ runtime DLLs it imports and the third-party
licenses in dist\windows\<arch>\stage, then compiles
packaging\windows\heya.iss into dist\windows\<arch>\Heya-<version>-windows-<arch>-setup.exe
with a .sha256 file beside it. Needs Visual Studio's C++ build tools for the
runtime DLLs and Inno Setup 6 (https://jrsoftware.org/isdl.php) for the
installer. Installs nothing.

.PARAMETER Arch
x64 or arm64; defaults to the host's architecture.

.PARAMETER Version
Defaults to the package version in Cargo.toml.

.PARAMETER BuildNumber
The fourth number of the installer's file version; defaults to
HEYA_BUILD_NUMBER, else 0.

.PARAMETER Exe
heya.exe to package, relative to the repository unless absolute; defaults
to target\release\heya.exe. Package right after cargo build --release:
cargo test --release rebuilds that file with test-only features.

.PARAMETER StageOnly
Stage the files and list them without compiling an installer.

.PARAMETER SignTool
A signing command for Inno Setup's "heya" Sign Tool, with $f for the file to
sign. Signs heya.exe, the uninstaller and the installer.
#>
[CmdletBinding()]
param(
    [ValidateSet('x64', 'arm64')]
    [string] $Arch = $(if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }),
    [string] $Version,
    [string] $BuildNumber = $(if ($env:HEYA_BUILD_NUMBER) { $env:HEYA_BUILD_NUMBER } else { '0' }),
    [string] $Exe = 'target\release\heya.exe',
    [switch] $StageOnly,
    [string] $SignTool
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not $Version) {
    $cargo = Get-Content -Raw -LiteralPath (Join-Path $root 'Cargo.toml')
    if ($cargo -notmatch '(?ms)^\[package\][^\[]*?^version\s*=\s*"([^"]+)"') {
        throw 'No package version in Cargo.toml'
    }
    $Version = $Matches[1]
}
if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?$') {
    throw "Unexpected version '$Version'"
}
$numeric = '{0}.{1}.{2}' -f $Matches[1], $Matches[2], $Matches[3]
if ($BuildNumber -notmatch '^\d{1,5}$' -or [int] $BuildNumber -gt 65535) {
    throw "The build number must be 0 to 65535, not '$BuildNumber'"
}
$fileVersion = "$numeric.$BuildNumber"

if (-not [IO.Path]::IsPathRooted($Exe)) {
    $Exe = Join-Path $root $Exe
}
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "$Exe does not exist. Build it first: cargo build --release --locked"
}
# The PE header's Machine field must match the installer's architecture.
$stream = [IO.File]::OpenRead($Exe)
try {
    $head = New-Object byte[] 4096
    [void] $stream.Read($head, 0, $head.Length)
} finally {
    $stream.Dispose()
}
$machine = [BitConverter]::ToUInt16($head, [BitConverter]::ToInt32($head, 0x3c) + 4)
$expected = @{ x64 = 0x8664; arm64 = 0xAA64 }[$Arch]
if ($machine -ne $expected) {
    throw ('{0} is not an {1} executable (PE machine 0x{2:X4})' -f $Exe, $Arch, $machine)
}

# The app-local Visual C++ runtime from the newest MSVC redist folder that
# has this architecture.
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
    throw 'vswhere.exe is missing; install Visual Studio Build Tools with the C++ workload'
}
# Collect all output: stopping the pipeline early (Select-Object -First) would
# leave $LASTEXITCODE unset, which strict mode rejects in pwsh.
$vs = @(& $vswhere -latest -products '*' -property installationPath)
if ($LASTEXITCODE -ne 0 -or $vs.Count -eq 0 -or -not $vs[0]) {
    throw 'vswhere found no Visual Studio installation'
}
$vs = $vs[0]
$redist = Join-Path $vs 'VC\Redist\MSVC'
$runtime = Get-ChildItem -LiteralPath $redist -Directory -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -as [version] } |
    Sort-Object { [version] $_.Name } -Descending |
    ForEach-Object {
        Get-ChildItem -LiteralPath (Join-Path $_.FullName $Arch) -Directory -Filter 'Microsoft.VC14*.CRT' -ErrorAction SilentlyContinue
    } |
    Select-Object -First 1
if (-not $runtime) {
    throw "No $Arch Visual C++ runtime under $redist; add the MSVC $Arch build tools in Visual Studio Installer"
}

$out = Join-Path $root "dist\windows\$Arch"
$stage = Join-Path $out 'stage'
if (Test-Path -LiteralPath $stage) {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
New-Item -ItemType Directory -Path $stage | Out-Null
Copy-Item -LiteralPath $Exe -Destination (Join-Path $stage 'heya.exe')
foreach ($dll in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    $source = Join-Path $runtime.FullName $dll
    if (Test-Path -LiteralPath $source -PathType Leaf) {
        Copy-Item -LiteralPath $source -Destination $stage
    } elseif ($Arch -eq 'x64' -or $dll -ne 'vcruntime140_1.dll') {
        throw "$source is missing"
    }
}
Copy-Item -LiteralPath (Join-Path $root 'third_party\licenses') -Destination (Join-Path $stage 'licenses') -Recurse
Write-Host "Staged Heya $Version ($Arch, file version $fileVersion) in $stage"
Write-Host "Visual C++ runtime from $($runtime.FullName)"
Get-ChildItem -LiteralPath $stage -Recurse -File | ForEach-Object {
    Write-Host ('  {0} ({1:N0} bytes)' -f $_.FullName.Substring($stage.Length + 1), $_.Length)
}
if ($StageOnly) {
    return
}

$iscc = $null
if ($env:ISCC) {
    if (-not (Test-Path -LiteralPath $env:ISCC -PathType Leaf)) {
        throw "ISCC is set to $env:ISCC, which does not exist"
    }
    $iscc = $env:ISCC
} else {
    $command = Get-Command 'ISCC.exe' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) {
        $iscc = $command.Path
    } else {
        $iscc = @(
            (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
            (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
        ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    }
}
if (-not $iscc) {
    throw 'Inno Setup 6 is not installed. Download it from https://jrsoftware.org/isdl.php, or set ISCC to the path of ISCC.exe'
}

$name = "Heya-$Version-windows-$Arch-setup.exe"
$installer = Join-Path $out $name
Remove-Item -LiteralPath $installer, "$installer.sha256" -ErrorAction SilentlyContinue
$arguments = @(
    "/DArch=$Arch",
    "/DAppVersion=$Version",
    "/DFileVersion=$fileVersion",
    "/DStageDir=$stage",
    "/DOutputDir=$out"
)
if ($SignTool) {
    $arguments += '/DSign', "/Sheya=$SignTool"
}
& $iscc @arguments (Join-Path $root 'packaging\windows\heya.iss')
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE"
}
if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) {
    throw "ISCC did not write $installer"
}
# The format sha256sum -c and shasum -a 256 -c read.
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$installer.sha256", "$hash  $name`n")
Write-Host "Packaged $installer"
