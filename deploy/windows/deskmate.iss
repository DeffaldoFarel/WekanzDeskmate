; Wekanz Deskmate — Windows installer (Inno Setup 6)
;
; Builds dist\WekanzDeskmate-1.0.0-Setup.exe from the release host binary.
; The host exe is built with the server address + pinned server pubkey baked
; in (DESKMATE_DEFAULT_SERVER / DESKMATE_DEFAULT_SERVER_PUBKEY), see README.
;
; Per-user install into %LOCALAPPDATA%\Programs\Wekanz Deskmate (no UAC on
; install; the host asks for elevation itself only when lock-screen control
; is wanted). Everything the host needs at runtime lives next to the exe.

#define AppName "Wekanz Deskmate"
#define AppVersion "1.0.0"
#define AppPublisher "Wekanz"
#define AppExeName "deskmate-host.exe"

[Setup]
AppId={{8E3C2B41-5D77-4E2B-9E8A-6D1F0B9C7A31}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppComments=Remote desktop internal — control a Windows PC from Android
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
AllowNoIcons=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist
OutputBaseFilename=WekanzDeskmate-{#AppVersion}-Setup
SetupIconFile=icon.ico
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
MinVersion=10.0

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "startup"; Description: "Start Wekanz Deskmate when I sign in"; GroupDescription: "Startup:"; Flags: unchecked

[Files]
Source: "..\..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\{#AppExeName}"; Tasks: desktopicon
Name: "{userstartup}\{#AppName}"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\{#AppExeName}"; Tasks: startup

[Run]
Filename: "{app}\{#AppExeName}"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

[Code]
// The host keeps running in the tray; ask it to quit before files are
// replaced (taskkill /IM matches by image name, no /F so it exits cleanly)
// — the host also holds the window mutex and answers CloseApplications.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM {#AppExeName}', '',
    SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;

function InitializeUninstall(): Boolean;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM {#AppExeName}', '',
    SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := True;
end;

