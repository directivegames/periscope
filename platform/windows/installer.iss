; Windows installer for periscope (Inno Setup 6). `cargo xtask dist`
; compiles it from the staged package folder, after signing the exes:
;
;   ISCC /DVersion=0.1.0 /DFileVersion=0.1.0 /DSource=<stage folder>
;        /DOutputDir=<folder> /DOutputName=<file name without .exe>
;        platform\windows\installer.iss
;
; It installs for all users into Program Files, so it needs administrator
; rights: the service runs periscope-host.exe as SYSTEM, so only
; administrators may change it. For that reason the folder cannot be
; chosen: another folder would not be protected like Program Files. Keep
; AppId: a new setup finds and replaces the install by it.
;
; The "service" task runs `periscope-host service install` on a first
; install. An update stops the service while it replaces the files and
; starts it again, also when the setup fails or is cancelled; uninstalling
; runs `periscope-host service uninstall`.
;
; periscope updates itself by running a newer setup with /SILENT or
; /VERYSILENT (crates/periscope-update/src/install.rs). From the viewer it
; adds /RELAUNCH=yes, and the setup starts the viewer again afterwards.

#ifndef Version
  #error Pass /DVersion=<version>
#endif
#ifndef FileVersion
  #define FileVersion Version
#endif
#ifndef Source
  #error Pass /DSource=<staged package folder>
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifndef OutputName
  #define OutputName "periscope-" + Version + "-windows-x64-setup"
#endif

#define AppGuid "6B0E8F43-2C5D-4E1A-9F37-8D2A5C41B7E9"

[Setup]
AppId={{{#AppGuid}}
AppName=Periscope
AppVersion={#Version}
AppVerName=Periscope {#Version}
AppPublisher=Periscope
AppPublisherURL=https://github.com/directivegames/periscope
AppSupportURL=https://github.com/directivegames/periscope/issues
AppUpdatesURL=https://github.com/directivegames/periscope/releases
VersionInfoVersion={#FileVersion}
VersionInfoProductName=Periscope
VersionInfoDescription=Periscope Setup
DefaultDirName={autopf}\periscope
DefaultGroupName=Periscope
DisableProgramGroupPage=yes
; Always Program Files, which only administrators can change.
DisableDirPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename={#OutputName}
SetupIconFile=..\..\assets\icon\periscope.ico
UninstallDisplayIcon={app}\periscope.exe
UninstallDisplayName=Periscope
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; Close a running viewer or host before replacing it.
CloseApplications=yes
CloseApplicationsFilter=periscope.exe,periscope-host.exe
RestartApplications=no

[Tasks]
Name: service; Description: "Run the host as a service: it starts with Windows, and also shows the lock screen and UAC prompts"; Flags: unchecked

[Files]
Source: "{#Source}\periscope.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Source}\periscope-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Source}\README.txt"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Shortcuts from before the name was Periscope: deleting them first makes
; the new ones take the new spelling.
Type: files; Name: "{autoprograms}\periscope.lnk"
Type: files; Name: "{autoprograms}\periscope host.lnk"

[Icons]
Name: "{autoprograms}\Periscope"; Filename: "{app}\periscope.exe"
Name: "{autoprograms}\Periscope host"; Filename: "{app}\periscope-host.exe"

[Run]
; After an update from the viewer (silent, /RELAUNCH=yes): start it again,
; as the user rather than as the administrator the setup runs as.
Filename: "{app}\periscope.exe"; Flags: nowait runasoriginaluser; Check: Relaunch

[UninstallDelete]
Type: dirifempty; Name: "{app}"

[Code]
var
  HadService: Boolean;
  WasInstalled: Boolean;
  { Whether the service was started again after PrepareToInstall stopped it. }
  ServiceStarted: Boolean;

function RunHidden(const Filename, Params: String): Integer;
var
  Code: Integer;
begin
  if Exec(Filename, Params, '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Result := Code
  else
    Result := -1;
end;

function Relaunch: Boolean;
begin
  Result := WizardSilent and (CompareText(ExpandConstant('{param:relaunch|no}'), 'yes') = 0);
end;

function ServiceExists: Boolean;
begin
  Result := RunHidden(ExpandConstant('{sys}\sc.exe'), 'query periscope') = 0;
end;

function InitializeSetup: Boolean;
begin
  WasInstalled := RegValueExists(HKLM,
    'Software\Microsoft\Windows\CurrentVersion\Uninstall\{' + '{#AppGuid}' + '}_is1',
    'UninstallString');
  Result := True;
end;

{ Stops the service, so its programs can be replaced. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  HadService := ServiceExists;
  if HadService then
  begin
    RunHidden(ExpandConstant('{sys}\net.exe'), 'stop periscope');
    { The host it started may take a moment to go. }
    Sleep(2000);
  end;
end;

procedure StartService;
begin
  RunHidden(ExpandConstant('{sys}\net.exe'), 'start periscope');
  ServiceStarted := True;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep <> ssPostInstall then
    exit;
  if HadService then
    StartService
  { A silent update keeps the tasks of the first install; it must not
    bring back a service someone removed. }
  else if WizardIsTaskSelected('service') and not (WasInstalled and WizardSilent) then
  begin
    if RunHidden(ExpandConstant('{app}\periscope-host.exe'), 'service install') <> 0 then
      SuppressibleMsgBox('Could not install the Periscope service. Run "periscope-host service install" in an administrator prompt to see why.',
        mbError, MB_OK, IDOK);
  end;
end;

{ A setup that failed or was cancelled after stopping the service starts
  it again, so the old version keeps running. }
procedure DeinitializeSetup;
begin
  if HadService and not ServiceStarted then
    StartService;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usUninstall) and ServiceExists then
  begin
    RunHidden(ExpandConstant('{app}\periscope-host.exe'), 'service uninstall');
    Sleep(2000);
  end;
end;
