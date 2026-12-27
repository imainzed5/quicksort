; The QuickSort setup program, built with Inno Setup (https://jrsoftware.org/isinfo.php).
;
; It installs for the current user only, into %LOCALAPPDATA%\Programs\QuickSort,
; so it never asks for administrator rights, and QuickSort can later update
; itself by running a newer setup silently (see src/update.rs).
;
; Built by .github/workflows/release.yml with Inno Setup 6.3 or later. By hand,
; after `cargo build --release`:
;   iscc /DAppVersion=0.1.0 installer\quicksort.iss
; which writes target\installer\QuickSort-0.1.0-setup.exe.

#ifndef AppVersion
  #error Pass the version: iscc /DAppVersion=x.y.z installer\quicksort.iss
#endif

[Setup]
; Never change the AppId: Windows files the installed copy under it, and
; QuickSort looks it up there to tell that it was installed.
AppId={{48C3B15F-E65D-4C0D-A7D5-EE0C9107CF57}
AppName=QuickSort
AppVersion={#AppVersion}
AppVerName=QuickSort {#AppVersion}
AppPublisher=imainzed5
AppPublisherURL=https://github.com/imainzed5/quicksort
AppSupportURL=https://github.com/imainzed5/quicksort/issues
AppUpdatesURL=https://github.com/imainzed5/quicksort/releases
VersionInfoVersion={#AppVersion}
PrivilegesRequired=lowest
DefaultDirName={autopf}\QuickSort
DisableProgramGroupPage=yes
DisableReadyPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
WizardStyle=modern
SetupIconFile=..\assets\quicksort.ico
UninstallDisplayIcon={app}\quicksort.exe
UninstallDisplayName=QuickSort
OutputDir=..\target\installer
OutputBaseFilename=QuickSort-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
; A running QuickSort is closed before its files are replaced. It is started
; again by [Run] below rather than by Windows.
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\quicksort.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\QuickSort"; Filename: "{app}\quicksort.exe"
Name: "{autodesktop}\QuickSort"; Filename: "{app}\quicksort.exe"; Tasks: desktopicon

[Registry]
; So that "quicksort" is enough to start it, from Win+R or another program.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\quicksort.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\quicksort.exe"; Flags: uninsdeletekey

[Run]
; Also runs after a silent update, which is what starts the new version.
Filename: "{app}\quicksort.exe"; Description: "{cm:LaunchProgram,QuickSort}"; Flags: nowait postinstall skipifdoesntexist

[UninstallRun]
; Before the program goes: folders that open in it go back to Explorer, or
; they would not open at all (see src/filemanager.rs).
Filename: "{app}\quicksort.exe"; Parameters: "--give-folders-back"; Flags: runhidden skipifdoesntexist; RunOnceId: "GiveFoldersBack"

[UninstallDelete]
; Updates downloaded but not yet installed. Settings in %APPDATA%\QuickSort
; are kept, as is usual.
Type: filesandordirs; Name: "{localappdata}\QuickSort\updates"
