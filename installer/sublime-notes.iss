; Inno Setup script for Sublime Notes: a per-user installer (no admin prompt).
; Build the release exe first, then compile this from the crate root:
;   cargo build --release
;   ISCC installer\sublime-notes.iss
; The installer lands in target\installer\. The version comes from the exe, which build.rs
; stamps with Cargo.toml's version, so there is one place to bump it.

#define AppExe "sublime-notes.exe"
#define AppExePath "..\target\release\" + AppExe
; the exe says 0.1.0.0: drop the fourth part to match Cargo.toml
#define AppVersion RemoveFileExt(GetVersionNumbersString(AppExePath))

[Setup]
; never change AppId: it's how upgrades and the uninstaller find the installed copy
AppId={{6B3F2B8E-5C1A-4D6E-9F2A-8E7C4A1D2B90}
AppName=Sublime Notes
AppVersion={#AppVersion}
AppVerName=Sublime Notes {#AppVersion}
AppPublisher=imlokesh
AppPublisherURL=https://github.com/imlokesh/sublime-notes
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\Sublime Notes
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\target\installer
OutputBaseFilename=SublimeNotes-{#AppVersion}-setup
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName=Sublime Notes
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; the app quits itself through --quit (see PrepareToInstall): Restart Manager would only
; reach a window whose X hides to the tray
CloseApplications=no
MinVersion=10.0

[Tasks]
Name: "autostart"; Description: "Start with Windows (in the tray)"; GroupDescription: "Options:"
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Options:"; Flags: unchecked

[Files]
Source: "{#AppExePath}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[InstallDelete]
; 0.1.0 test builds put the shortcut in a Start menu folder; it's top-level now
Type: filesandordirs; Name: "{autoprograms}\Sublime Notes"

[Icons]
Name: "{autoprograms}\Sublime Notes"; Filename: "{app}\{#AppExe}"; Comment: "Notes that are never unsaved"
Name: "{autodesktop}\Sublime Notes"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; the same value the app's own "Start with Windows" toggle writes and reads; the uninstaller
; removes it whichever of the two set it
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SublimeNotes"; ValueData: """{app}\{#AppExe}"" --hidden"; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#AppExe}"; Description: "Launch Sublime Notes"; Flags: nowait postinstall skipifsilent

[Code]
{ Notes live in %APPDATA%\sublime-notes and are deliberately left behind by the uninstaller:
  uninstalling an app shouldn't delete what you wrote in it. }

{ Ask a running copy to quit (it saves first). The exe's --quit waits up to 8 s and exits 1
  if the copy is still up, e.g. because a note couldn't be saved and it's asking the user. }
function QuitRunning(const Exe: String): Boolean;
var
  Code: Integer;
begin
  Result := True;
  if FileExists(Exe) then
    if Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code) then
      Result := Code = 0;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  { the new exe works for this: --quit finds the running copy by its named mutex, wherever
    that copy was started from }
  ExtractTemporaryFile('{#AppExe}');
  if not QuitRunning(ExpandConstant('{tmp}\{#AppExe}')) then
    Result := 'Sublime Notes is still running. Quit it from its tray icon, then click Back and Next to try again.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  while Result and not QuitRunning(ExpandConstant('{app}\{#AppExe}')) do
    Result := MsgBox('Sublime Notes is still running. Quit it from its tray icon, then click OK.',
      mbError, MB_OKCANCEL) = IDOK;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  { the app's own toggle may have written the Run value even if the task wasn't picked }
  if CurUninstallStep = usPostUninstall then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'SublimeNotes');
end;
