<#
.SYNOPSIS
Installs, upgrades and uninstalls Heya's Windows installer for the current
user, and checks each step. For CI runners only.

.DESCRIPTION
This changes the machine it runs on: it installs Heya under
%LOCALAPPDATA%\Programs\Heya, adds a Start-menu shortcut, an uninstall
entry and Heya's org.heya.heya: scheme, registers Heya for whatsapp: links
during the upgrade, writes synthetic marker files in Heya's data and settings
folders, and then uninstalls Heya again. It refuses to run outside CI
(CI=true) unless -Force is given, and always refuses if Heya is already
installed for this user or either scheme already has a handler. Opens no
window and uses no account.

.PARAMETER Arch
x64 or arm64; defaults to the host's architecture.

.PARAMETER Installer
Defaults to dist\windows\<arch>\Heya-<version>-windows-<arch>-setup.exe.

.PARAMETER Version
The expected DisplayVersion; defaults to the package version in Cargo.toml.

.PARAMETER LogDir
Setup, uninstaller and helper output; defaults to dist\windows\install-check.
#>
[CmdletBinding()]
param(
    [ValidateSet('x64', 'arm64')]
    [string] $Arch = $(if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }),
    [string] $Installer,
    [string] $Version,
    [string] $LogDir,
    [switch] $Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true' -and -not $Force) {
    throw 'This check installs and uninstalls Heya on this machine. It runs on CI; pass -Force to run it elsewhere.'
}
$root = Split-Path -Parent $PSScriptRoot
if (-not $Version) {
    $cargo = Get-Content -Raw -LiteralPath (Join-Path $root 'Cargo.toml')
    if ($cargo -notmatch '(?ms)^\[package\][^\[]*?^version\s*=\s*"([^"]+)"') {
        throw 'No package version in Cargo.toml'
    }
    $Version = $Matches[1]
}
if (-not $Installer) {
    $Installer = Join-Path $root "dist\windows\$Arch\Heya-$Version-windows-$Arch-setup.exe"
}
if (-not $LogDir) {
    $LogDir = Join-Path $root 'dist\windows\install-check'
}
if (-not (Test-Path -LiteralPath $Installer -PathType Leaf)) {
    throw "$Installer does not exist; run scripts\package-windows.ps1 first"
}
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null

$appDir = Join-Path $env:LOCALAPPDATA 'Programs\Heya'
$exe = Join-Path $appDir 'heya.exe'
$userKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\org.heya.Heya_is1'
$machineKeys = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\org.heya.Heya_is1",
    "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\org.heya.Heya_is1"
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Heya.lnk'
# directories::ProjectDirs("org", "heya", "Heya"): data and settings.
$dataRoots = (Join-Path $env:LOCALAPPDATA 'heya'), (Join-Path $env:APPDATA 'heya')
$dataDirs = (Join-Path $env:LOCALAPPDATA 'heya\Heya\data'), (Join-Path $env:APPDATA 'heya\Heya\config')
if ((Test-Path -LiteralPath $userKey) -or (Test-Path -LiteralPath $appDir)) {
    throw 'Heya is already installed for this user; this check would uninstall it'
}
# What the opt-in whatsapplinks task writes.
$linkKeys = 'HKCU:\Software\Classes\whatsapp', 'HKCU:\Software\Classes\org.heya.Heya.whatsapp', 'HKCU:\Software\org.heya.Heya'
function Test-Registered {
    $null -ne (Get-ItemProperty -LiteralPath 'HKCU:\Software\RegisteredApplications' -Name 'Heya' -ErrorAction SilentlyContinue)
}
if (@($linkKeys | Where-Object { Test-Path -LiteralPath $_ }).Count -gt 0 -or (Test-Registered)) {
    throw 'This user already has a whatsapp: link handler or Heya link registration; this check would replace it'
}
# Heya's own scheme, which a click on a notification launches.
$toastKey = 'HKCU:\Software\Classes\org.heya.heya'
if (Test-Path -LiteralPath $toastKey) {
    throw "$toastKey already exists; this check would replace it"
}
# The PDF helper's AppContainer, which Heya registers on its first preview.
$containerFolder = Join-Path $env:LOCALAPPDATA 'Packages\heya.pdfpreview'
$containerMappings = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings'
function Test-PdfContainer {
    (Test-Path -LiteralPath $containerFolder) -or @(Get-ChildItem -LiteralPath $containerMappings -ErrorAction SilentlyContinue |
        Where-Object { (Get-ItemProperty -LiteralPath $_.PSPath).Moniker -eq 'heya.pdfpreview' }).Count -gt 0
}
if (Test-PdfContainer) {
    throw "Heya's PDF AppContainer is already registered for this user; this check would remove it"
}
# "Start at login" writes this value.
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
function Test-LoginItem {
    $null -ne (Get-ItemProperty -LiteralPath $runKey -Name 'org.heya.Heya' -ErrorAction SilentlyContinue)
}
if (Test-LoginItem) {
    throw 'Heya already starts at login for this user; this check would remove that'
}

function Invoke-Setup([string] $Program, [string] $Log, [string[]] $Extra = @()) {
    $process = Start-Process -FilePath $Program -PassThru -ArgumentList (@(
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$Log`""
    ) + $Extra)
    # Windows PowerShell reports ExitCode only if the handle was read.
    $null = $process.Handle
    if (-not $process.WaitForExit(300000)) {
        $process.Kill()
        throw "$Program did not finish within 5 minutes; see $Log"
    }
    $process.ExitCode
}

function Assert-Check([bool] $Condition, [string] $Message) {
    if (-not $Condition) {
        throw "Install check failed: $Message"
    }
    Write-Host "ok: $Message"
}

function Test-Installed {
    (Test-Path -LiteralPath $appDir) -or (Test-Path -LiteralPath $shortcut) -or (Test-Path -LiteralPath $userKey)
}

$createdRoots = @($dataRoots | Where-Object { -not (Test-Path -LiteralPath $_) })
$containerCreated = $false
$loginItemCreated = $false
try {
    # 1. A silent per-user install.
    $code = Invoke-Setup $Installer (Join-Path $LogDir 'install.log')
    Assert-Check ($code -eq 0) "silent install exits 0 (exit code $code)"
    # package-windows.ps1 requires vcruntime140_1.dll on x64 only. The
    # installed heya.exe --help below proves every DLL it imports is present.
    $expected = @('heya.exe', 'msvcp140.dll', 'vcruntime140.dll', 'unins000.exe', 'unins000.dat')
    if (Test-Path -LiteralPath (Join-Path $root "dist\windows\$Arch\stage\vcruntime140_1.dll")) {
        $expected += 'vcruntime140_1.dll'
    }
    foreach ($file in $expected) {
        Assert-Check (Test-Path -LiteralPath (Join-Path $appDir $file) -PathType Leaf) "$file is in $appDir"
    }
    foreach ($license in Get-ChildItem -LiteralPath (Join-Path $root 'third_party\licenses') -File) {
        Assert-Check (Test-Path -LiteralPath (Join-Path $appDir "licenses\$($license.Name)") -PathType Leaf) "licenses\$($license.Name) is installed"
    }

    # 2. The uninstall entry is per user only.
    $entry = Get-ItemProperty -LiteralPath $userKey
    Assert-Check ($entry.DisplayVersion -eq $Version) "the HKCU uninstall entry has DisplayVersion $Version ($($entry.DisplayVersion))"
    foreach ($key in $machineKeys) {
        Assert-Check (-not (Test-Path -LiteralPath $key)) "nothing under $key"
    }
    # Handling whatsapp: links is opt-in.
    foreach ($key in $linkKeys) {
        Assert-Check (-not (Test-Path -LiteralPath $key)) "a default install leaves $key alone"
    }
    Assert-Check (-not (Test-Registered)) 'a default install does not register Heya for links'

    # 3. The Start-menu shortcut starts heya.exe with Heya's AppUserModelID.
    Assert-Check (Test-Path -LiteralPath $shortcut -PathType Leaf) "$shortcut exists"
    $target = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
    Assert-Check ($target -eq $exe) "the shortcut targets $exe ($target)"
    $item = (New-Object -ComObject Shell.Application).NameSpace((Split-Path -Parent $shortcut)).ParseName('Heya.lnk')
    $aumid = $item.ExtendedProperty('System.AppUserModel.ID')
    Assert-Check ($aumid -ceq 'org.heya.Heya') "the shortcut's AppUserModelID is org.heya.Heya ($aumid)"
    # Clicking a notification launches org.heya.heya:chat/ID, also once Heya
    # has closed, so every install registers the scheme.
    $command = (Get-ItemProperty -LiteralPath "$toastKey\shell\open\command").'(default)'
    Assert-Check ($command -eq "`"$exe`" -- `"%1`"") "org.heya.heya: links run $command"
    $protocol = Get-ItemProperty -LiteralPath $toastKey -Name 'URL Protocol' -ErrorAction SilentlyContinue
    Assert-Check ($null -ne $protocol) 'org.heya.heya is registered as a URL protocol'

    # 4. The installed GUI-subsystem executable starts with the shipped runtime.
    $help = Join-Path $LogDir 'help.out'
    $process = Start-Process -FilePath $exe -ArgumentList '--help' -Wait -PassThru `
        -RedirectStandardOutput $help -RedirectStandardError (Join-Path $LogDir 'help.err')
    Assert-Check ($process.ExitCode -eq 0) "heya.exe --help exits 0 ($($process.ExitCode))"
    Assert-Check ((Get-Content -Raw -LiteralPath $help) -match 'Usage: heya') 'heya.exe --help prints its usage'
    # The PDF helper renders through Windows.Data.Pdf at Low integrity.
    $pages = Join-Path $LogDir 'pdf-count.out'
    $process = Start-Process -FilePath $exe -ArgumentList '--heya-pdf-worker', 'count' -Wait -PassThru `
        -RedirectStandardInput (Join-Path $root 'tests\fixtures\preview-portrait.pdf') `
        -RedirectStandardOutput $pages -RedirectStandardError (Join-Path $LogDir 'pdf-count.err')
    $count = [IO.File]::ReadAllBytes($pages)
    Assert-Check ($process.ExitCode -eq 0 -and $count.Length -eq 4 -and ($count -ne 0).Count -gt 0) `
        "the installed PDF helper counts the fixture's pages (exit code $($process.ExitCode), $($count.Length) bytes)"

    # 5. This script holds the mutex a running Heya holds: Setup must refuse,
    # then upgrade once it is released.
    $mutex = New-Object System.Threading.Mutex($false, 'org.heya.Heya.running')
    try {
        $code = Invoke-Setup $Installer (Join-Path $LogDir 'reinstall-while-running.log')
    } finally {
        $mutex.Dispose()
    }
    Assert-Check ($code -ne 0) "setup refuses while org.heya.Heya.running exists (exit code $code)"
    $code = Invoke-Setup $Installer (Join-Path $LogDir 'upgrade.log') '/TASKS=whatsapplinks'
    Assert-Check ($code -eq 0) "the upgrade exits 0 (exit code $code)"
    Assert-Check (Test-Path -LiteralPath $exe -PathType Leaf) 'heya.exe is still installed after the upgrade'

    # 6. The upgrade chose the whatsapplinks task: whatsapp: links open the
    # installed heya.exe, and Windows lists Heya as a handler for them.
    $command = (Get-ItemProperty -LiteralPath 'HKCU:\Software\Classes\whatsapp\shell\open\command').'(default)'
    Assert-Check ($command -eq "`"$exe`" -- `"%1`"") "whatsapp: links run $command"
    $protocol = Get-ItemProperty -LiteralPath 'HKCU:\Software\Classes\whatsapp' -Name 'URL Protocol' -ErrorAction SilentlyContinue
    Assert-Check ($null -ne $protocol) 'whatsapp is registered as a URL protocol'
    $association = (Get-ItemProperty -LiteralPath 'HKCU:\Software\org.heya.Heya\Capabilities\URLAssociations').whatsapp
    Assert-Check ($association -eq 'org.heya.Heya.whatsapp' -and (Test-Registered)) "Heya is listed as a whatsapp: handler ($association)"

    # 7. Uninstalling removes the app, shortcut, entry, PDF AppContainer and
    # login item but keeps user data. The container and login item are
    # registered as Heya registers them.
    Add-Type -Namespace HeyaCheck -Name UserEnv -MemberDefinition @'
[DllImport("userenv.dll", CharSet = CharSet.Unicode)]
public static extern int CreateAppContainerProfile(string name, string display, string description, IntPtr capabilities, int count, out IntPtr sid);
[DllImport("userenv.dll", CharSet = CharSet.Unicode)]
public static extern int DeleteAppContainerProfile(string name);
'@
    $sid = [IntPtr]::Zero
    $result = [HeyaCheck.UserEnv]::CreateAppContainerProfile('Heya.PdfPreview', 'Heya PDF previews', 'Install check', [IntPtr]::Zero, 0, [ref] $sid)
    $containerCreated = $result -eq 0
    Assert-Check ($result -eq 0 -and (Test-PdfContainer)) "the PDF AppContainer is registered before uninstalling (HRESULT $result)"
    New-ItemProperty -LiteralPath $runKey -Name 'org.heya.Heya' -Value "`"$exe`" --background" -PropertyType String | Out-Null
    $loginItemCreated = $true
    Assert-Check (Test-LoginItem) 'Heya starts at login before uninstalling'
    $markers = foreach ($dir in $dataDirs) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $marker = Join-Path $dir 'heya-install-check.synthetic'
        [IO.File]::WriteAllText($marker, "synthetic marker`n")
        $marker
    }
    $code = Invoke-Setup (Join-Path $appDir 'unins000.exe') (Join-Path $LogDir 'uninstall.log')
    Assert-Check ($code -eq 0) "the silent uninstaller exits 0 (exit code $code)"
    # The uninstaller finishes from a temporary copy of itself.
    $deadline = (Get-Date).AddSeconds(60)
    while ((Test-Installed) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 500
    }
    Assert-Check (-not (Test-Path -LiteralPath $appDir)) "$appDir is removed"
    Assert-Check (-not (Test-Path -LiteralPath $shortcut)) "$shortcut is removed"
    Assert-Check (-not (Test-Path -LiteralPath $userKey)) 'the uninstall entry is removed'
    foreach ($key in $linkKeys) {
        Assert-Check (-not (Test-Path -LiteralPath $key)) "$key is removed"
    }
    Assert-Check (-not (Test-Registered)) 'the link handler registration is removed'
    Assert-Check (-not (Test-Path -LiteralPath $toastKey)) "$toastKey is removed"
    Assert-Check (-not (Test-PdfContainer)) 'the PDF AppContainer registration and folder are removed'
    Assert-Check (-not (Test-LoginItem)) 'Heya no longer starts at login'
    foreach ($marker in $markers) {
        Assert-Check (Test-Path -LiteralPath $marker -PathType Leaf) "$marker is kept"
    }
} finally {
    if ($containerCreated -and (Test-PdfContainer)) {
        $null = [HeyaCheck.UserEnv]::DeleteAppContainerProfile('Heya.PdfPreview')
    }
    if ($loginItemCreated -and (Test-LoginItem)) {
        Remove-ItemProperty -LiteralPath $runKey -Name 'org.heya.Heya'
    }
    foreach ($dir in $dataDirs) {
        Remove-Item -LiteralPath (Join-Path $dir 'heya-install-check.synthetic') -ErrorAction SilentlyContinue
    }
    foreach ($dir in $createdRoots) {
        Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
Write-Host 'The Windows installer passed the install, upgrade and uninstall checks.'
