; Heya's per-user Windows installer, for Inno Setup 6.3 or later. Build it with
; scripts/package-windows.ps1, which stages the files and passes:
;   /DAppVersion=0.1.0-alpha.3  the Cargo package version
;   /DFileVersion=0.1.0.42      the numeric version and HEYA_BUILD_NUMBER
;   /DArch=x64 or /DArch=arm64  the architecture of heya.exe (default x64)
;   /DStageDir=<path>           heya.exe, the Visual C++ runtime DLLs, licenses
;   /DOutputDir=<path>          where the installer is written
;   /DSign                      sign with the "heya" Sign Tool (/Sheya=...)
; It installs under %LOCALAPPDATA%\Programs\Heya without an administrator
; prompt. Uninstalling leaves the user's data, settings and archive key.

#ifndef Arch
  #define Arch "x64"
#endif
#if Arch == "x64"
  #define Architectures "x64compatible"
#elif Arch == "arm64"
  #define Architectures "arm64"
#else
  #error Arch must be x64 or arm64
#endif
#ifndef AppVersion
  #error Build with scripts/package-windows.ps1, which defines AppVersion
#endif
#ifndef FileVersion
  #error Build with scripts/package-windows.ps1, which defines FileVersion
#endif
#ifndef StageDir
  #error Build with scripts/package-windows.ps1, which defines StageDir
#endif
#ifndef OutputDir
  #error Build with scripts/package-windows.ps1, which defines OutputDir
#endif

[Setup]
; One AppId for every architecture: the uninstall key is
; HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\org.heya.Heya_is1.
AppId=org.heya.Heya
AppName=Heya
AppVersion={#AppVersion}
AppPublisher=Heya
VersionInfoVersion={#FileVersion}
PrivilegesRequired=lowest
DefaultDirName={autopf}\Heya
DisableProgramGroupPage=yes
ArchitecturesAllowed={#Architectures}
ArchitecturesInstallIn64BitMode={#Architectures}
MinVersion=10.0
; Setup and the uninstaller refuse to run while this mutex exists. Every Heya
; window process holds it (src/windows_native.rs).
AppMutex=org.heya.Heya.running
UninstallDisplayName=Heya
UninstallDisplayIcon={app}\heya.exe
OutputDir={#OutputDir}
OutputBaseFilename=Heya-{#AppVersion}-windows-{#Arch}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; Tells Explorer when the whatsapplinks task adds or removes the link handler.
ChangesAssociations=yes
#ifdef Sign
SignTool=heya
#endif

[Files]
#ifdef Sign
Source: "{#StageDir}\heya.exe"; DestDir: "{app}"; Flags: ignoreversion sign
#else
Source: "{#StageDir}\heya.exe"; DestDir: "{app}"; Flags: ignoreversion
#endif
; The Visual C++ runtime beside heya.exe: vc_redist would need an administrator.
Source: "{#StageDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs

[Icons]
; Notifications identify Heya by this shortcut's AppUserModelID.
Name: "{autoprograms}\Heya"; Filename: "{app}\heya.exe"; AppUserModelID: "org.heya.Heya"

[Tasks]
; Opt-in, as on Linux and macOS: Heya handles whatsapp: links only if chosen.
Name: "whatsapplinks"; Description: "Open WhatsApp links with Heya"; Flags: unchecked

[Registry]
; Clicking a notification launches org.heya.heya:chat/<id>, which opens that
; chat in a running Heya or starts one, also after Heya has closed.
Root: HKCU; Subkey: "Software\Classes\org.heya.heya"; ValueType: string; ValueName: ""; ValueData: "URL:Heya"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\org.heya.heya"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\org.heya.heya\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\heya.exe"",0"
Root: HKCU; Subkey: "Software\Classes\org.heya.heya\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\heya.exe"" -- ""%1"""
; The whatsapp: scheme opens heya.exe -- <link>; a running Heya takes it over.
Root: HKCU; Subkey: "Software\Classes\whatsapp"; ValueType: string; ValueName: ""; ValueData: "URL:WhatsApp link"; Flags: uninsdeletekey; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\Classes\whatsapp"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\Classes\whatsapp\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\heya.exe"",0"; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\Classes\whatsapp\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\heya.exe"" -- ""%1"""; Tasks: whatsapplinks
; Lists Heya under Settings > Default apps for WHATSAPP links, so it can be
; chosen even when another app is already the default.
Root: HKCU; Subkey: "Software\Classes\org.heya.Heya.whatsapp"; ValueType: string; ValueName: ""; ValueData: "WhatsApp link"; Flags: uninsdeletekey; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\Classes\org.heya.Heya.whatsapp\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\heya.exe"" -- ""%1"""; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\org.heya.Heya"; Flags: uninsdeletekeyifempty; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\org.heya.Heya\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Heya"; Flags: uninsdeletekey; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\org.heya.Heya\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Desktop chat client"; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\org.heya.Heya\Capabilities\URLAssociations"; ValueType: string; ValueName: "whatsapp"; ValueData: "org.heya.Heya.whatsapp"; Tasks: whatsapplinks
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Heya"; ValueData: "Software\org.heya.Heya\Capabilities"; Flags: uninsdeletevalue; Tasks: whatsapplinks

[Run]
Filename: "{app}\heya.exe"; Description: "Open Heya"; Flags: nowait postinstall skipifsilent

; Removes the PDF helper's AppContainer registration and the login item
; (docs/windows.md).
[UninstallRun]
Filename: "{app}\heya.exe"; Parameters: "--heya-uninstall"; RunOnceId: "RemovePdfContainer"; Flags: runhidden waituntilterminated
