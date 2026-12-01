; Batch Mover per-user installer (Inno Setup 6). Build it with scripts\build-installer.ps1,
; which builds the release exe, stages the shipped files and passes the defines below.
; What is shipped, why, and how to release: docs\installer.md.

#ifndef AppVersion
  #error AppVersion is not defined. Build with scripts\build-installer.ps1 (it reads Cargo.toml).
#endif
#ifndef AppVersionNumeric
  #define AppVersionNumeric AppVersion
#endif
#ifndef StageDir
  #error StageDir is not defined. Build with scripts\build-installer.ps1.
#endif
#ifndef OutputDir
  #define OutputDir SourcePath + "..\target\installer"
#endif
#ifndef IconFile
  #define IconFile SourcePath + "..\assets\logo\icon\batch-mover.ico"
#endif
#ifndef LogoPng
  #define LogoPng SourcePath + "..\assets\logo\icon\png\batch-mover-256.png"
#endif

#define AppName "Batch Mover"
#define AppExeName "Batch Mover.exe"
#define AppPublisher "Rama"
#define AppUrl "https://github.com/quenzvezda/Batch-Organize-Compress"

[Setup]
; The AppId identifies this app to Windows and to later installers (upgrade in place, the
; uninstall entry HKCU\...\Uninstall\{AppId}_is1). Never change it: a new id would install
; a second copy beside the old one. ("{{" is Inno's escape for a literal brace.)
AppId={{F30A3D93-D446-41A7-8589-B9C70111610B}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}
AppCopyright=Copyright (C) 2026 {#AppPublisher}
VersionInfoVersion={#AppVersionNumeric}
VersionInfoProductVersion={#AppVersionNumeric}
VersionInfoDescription={#AppName} Setup

; Per-user install, no administrator rights: {autopf} is %LOCALAPPDATA%\Programs here.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
; Lets /NOICONS (and so a sandboxed test install) skip the Start menu shortcut; the
; Select Start Menu Folder page that would show the check box is disabled above.
AllowNoIcons=yes
DisableWelcomePage=no
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}

; The app is x64 only. An arm64 build would add arm64 here (see docs\installer.md).
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0

; A running Batch Mover holds its exe open. [Code] asks it to close first (WM_CLOSE, which
; the app handles like its close button: settings and queue are saved). The Restart Manager
; remains the fallback; on its own it could not close the app in testing (the app does not
; exit on the end-session messages it sends). Not "force": a running batch is never killed. The finished
; page offers to launch the app again.
CloseApplications=yes
RestartApplications=no

#ifdef AppLicenseFile
LicenseFile={#AppLicenseFile}
#endif

WizardStyle=modern
SetupIconFile={#IconFile}
; The logo instead of Inno's default box art: the app icon in the page header, and on the
; welcome and finished pages a panel in the icon's tile colour with the icon centred, which
; build-installer.ps1 draws from the same PNG (wizard-image.png, 164:314 like the panel).
WizardSmallImageFile={#LogoPng}
#ifdef WizardImage
WizardImageFile={#WizardImage}
#endif
OutputDir={#OutputDir}
OutputBaseFilename=BatchMover-Setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; The stage folder holds exactly what ships (Batch Mover.exe, config\*.json presets,
; bin\7z.exe, bin\7z.dll, bin\7-Zip-License.txt, LICENSE.txt, THIRD-PARTY-NOTICES.txt). A filled
; password vault must never ship; the exclusion repeats the build script's check.
Source: "{#StageDir}\*"; DestDir: "{app}"; Excludes: "archive_passwords*.json"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Check: not WizardNoIcons
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
// The app keeps settings, the queue checkpoint, logs, the default password vault and the
// HandBrakeCLI that setup downloaded in %LOCALAPPDATA%\BatchMover (src/runtime.rs). An
// upgrade never touches it. Uninstall keeps it unless the user agrees to delete it, or the
// command line has /DELETEDATA. Output folders and a vault chosen elsewhere are never deleted.

const
  DataFolderName = 'BatchMover';
  // The app's main window: winit's default class name and the title set in main.rs.
  AppWindowClass = 'Window Class';
  AppWindowTitle = '{#AppName}';
  WM_CLOSE = $0010;
  SYNCHRONIZE = $00100000;
  PROCESS_QUERY_LIMITED_INFORMATION = $1000;
  WAIT_OBJECT_0 = 0;
  CloseTimeoutMs = 20000;

function FindWindowEx(Parent, ChildAfter: HWND; ClassName, WindowName: String): HWND;
  external 'FindWindowExW@user32.dll stdcall';
function GetWindowThreadProcessId(Wnd: HWND; var ProcessId: DWORD): DWORD;
  external 'GetWindowThreadProcessId@user32.dll stdcall';
function OpenProcess(Access: DWORD; Inherit: BOOL; ProcessId: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function QueryFullProcessImageName(Process: THandle; Flags: DWORD; Name: String; var Size: DWORD): BOOL;
  external 'QueryFullProcessImageNameW@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Milliseconds: DWORD): DWORD;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

// Asks every Batch Mover window whose process runs {app}\Batch Mover.exe to close, and
// waits for those processes to exit. Other copies (a development build, another install)
// and other windows with the same title are left alone. False when one is still running.
function CloseRunningApp(): Boolean;
var
  Exe, Name: String;
  Wnd: HWND;
  Pid, Size: DWORD;
  Process: THandle;
  Elapsed: Integer;
begin
  Result := True;
  Exe := ExpandConstant('{app}\{#AppExeName}');
  Wnd := 0;
  repeat
    Wnd := FindWindowEx(0, Wnd, AppWindowClass, AppWindowTitle);
    if Wnd = 0 then
      Break;
    Pid := 0;
    GetWindowThreadProcessId(Wnd, Pid);
    Process := OpenProcess(SYNCHRONIZE or PROCESS_QUERY_LIMITED_INFORMATION, False, Pid);
    if Process = 0 then
      Continue;
    Size := 1024;
    Name := StringOfChar(' ', Size);
    if QueryFullProcessImageName(Process, 0, Name, Size) then
      SetLength(Name, Size)
    else
      Name := '';
    if CompareText(Name, Exe) = 0 then
    begin
      Log('Asking the running Batch Mover to close (process ' + IntToStr(Pid) + ').');
      PostMessage(Wnd, WM_CLOSE, 0, 0);
      Elapsed := 0;
      while (WaitForSingleObject(Process, 250) <> WAIT_OBJECT_0) and (Elapsed < CloseTimeoutMs) do
        Elapsed := Elapsed + 250;
      if WaitForSingleObject(Process, 0) = WAIT_OBJECT_0 then
        // Its window is gone: search again from the first window.
        Wnd := 0
      else
      begin
        Log('Batch Mover did not close.');
        Result := False;
      end;
    end;
    CloseHandle(Process);
  until False;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  // On failure the Restart Manager step that follows lists the app and lets the user
  // close it (or, when silent, Setup stops instead of replacing files in use).
  CloseRunningApp();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  Result := CloseRunningApp();
  if not Result then
    SuppressibleMsgBox('Batch Mover is still running. Close it, then uninstall again.',
      mbError, MB_OK, IDOK);
end;

// The same folder the app uses: it reads the LOCALAPPDATA environment variable, which
// {localappdata} (the shell folder) normally matches.
function DataFolder(): String;
var
  Base: String;
begin
  Base := GetEnv('LOCALAPPDATA');
  if Base = '' then
    Base := ExpandConstant('{localappdata}');
  if Length(Base) < 4 then
    Result := ''
  else
    Result := AddBackslash(Base) + DataFolderName;
end;

function HasParam(const Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Name) = 0 then
    begin
      Result := True;
      Exit;
    end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
  Remove: Boolean;
begin
  if CurUninstallStep <> usPostUninstall then
    Exit;
  Data := DataFolder();
  if (Data = '') or not DirExists(Data) then
    Exit;
  if HasParam('/DELETEDATA') then
    Remove := True
  else if UninstallSilent then
    Remove := False
  else
    Remove := MsgBox('Also delete your settings, password vault, logs and downloaded tools?'
      + #13#10#13#10 + Data + #13#10#13#10
      + 'Choose No to keep them for a later install. Your output folders are never deleted.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
  if not Remove then
  begin
    Log('Kept the data folder: ' + Data);
    Exit;
  end;
  Log('Deleting the data folder: ' + Data);
  if not DelTree(Data, True, True, True) then
    SuppressibleMsgBox('Some files in ' + Data + ' could not be deleted. Delete the folder by hand.',
      mbError, MB_OK, IDOK);
end;
