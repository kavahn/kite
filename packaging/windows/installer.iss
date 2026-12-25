; Inno Setup script: per-user install (no admin prompt), Start menu entry, uninstaller.
; Built in CI with: iscc /DVersion=x.y.z packaging\windows\installer.iss
; Kite's updater runs it with /SILENT /SUPPRESSMSGBOXES /NORESTART; the [Run] entry then
; starts the new version (no skipifsilent on purpose).

#ifndef Version
  #define Version "0.0.0"
#endif

[Setup]
AppId={{6F1C1E9A-3B7D-4E57-9C2E-5A8B6D0F4C21}
AppName=Kite
AppVersion={#Version}
AppPublisher=kavahn
AppPublisherURL=https://github.com/kavahn/kite
DefaultDirName={localappdata}\Programs\Kite
DefaultGroupName=Kite
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\..\dist
OutputBaseFilename=Kite-setup
VersionInfoVersion={#Version}
VersionInfoProductName=Kite
CloseApplications=yes
RestartApplications=no
SetupIconFile=..\..\assets\icons\app.ico
UninstallDisplayIcon={app}\kite.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "..\..\target\release\kite.exe"; DestDir: "{app}"; Flags: ignoreversion
; ffmpeg for video thumbnails, compression and in-chat playback (see FFMPEG-LICENSE.txt).
Source: "..\..\target\release\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "FFMPEG-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Kite"; Filename: "{app}\kite.exe"
Name: "{userdesktop}\Kite"; Filename: "{app}\kite.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\kite.exe"; Description: "Start Kite"; Flags: nowait postinstall
