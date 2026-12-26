; SkyVox Windows 11 x64 Installer Script (Inno Setup 6)
; Build example (with bundled X-ASR Offline model):
;   ISCC.exe /DMyAppVersion=1.0.0 /DPayloadDir="path\to\payload" /DXAsrModelDir="path\to\zipformer-offline" /DOutputDir="path\to\out" SkyVox-Setup.iss

#ifndef MyAppVersion
  #define MyAppVersion "1.0.0"
#endif

#ifndef PayloadDir
  #define PayloadDir "..\..\dist\payload"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={{8D6B2A4E-7F1C-4B29-9A3E-5C81E6F01A92}
AppName=SkyVox
AppVersion={#MyAppVersion}
AppVerName=SkyVox {#MyAppVersion}
AppPublisher=SkyVox Contributors
AppPublisherURL=https://github.com/zjc1772665101-source/SkyVox
AppSupportURL=https://github.com/zjc1772665101-source/SkyVox/issues
AppUpdatesURL=https://github.com/zjc1772665101-source/SkyVox/releases
DefaultDirName={autopf}\SkyVox
DefaultGroupName=SkyVox
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/normal
SolidCompression=yes
WizardStyle=modern dynamic
SetupIconFile={#PayloadDir}\skyvox.ico
UninstallDisplayIcon={app}\skyvox.ico
UninstallDisplayName=SkyVox
LicenseFile={#PayloadDir}\LICENSE
OutputDir={#OutputDir}
OutputBaseFilename=SkyVox-v{#MyAppVersion}-Setup
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName=SkyVox
VersionInfoProductVersion={#MyAppVersion}
VersionInfoDescription=SkyVox — Native Rust Voice Desktop Companion for Windows 11
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "Start SkyVox automatically when Windows starts"; GroupDescription: "Startup:"; Flags: unchecked

[Files]
Source: "{#PayloadDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
#ifdef XAsrModelDir
Source: "{#XAsrModelDir}\*"; DestDir: "{app}\models\zipformer-offline"; Excludes: "test_onnx.py"; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

[Icons]
Name: "{autoprograms}\SkyVox"; Filename: "{sys}\wscript.exe"; Parameters: """{app}\Launch-SkyVox.vbs"""; WorkingDir: "{app}"; IconFilename: "{app}\skyvox.ico"; Comment: "Launch SkyVox silently in the system tray"
Name: "{autodesktop}\SkyVox"; Filename: "{sys}\wscript.exe"; Parameters: """{app}\Launch-SkyVox.vbs"""; WorkingDir: "{app}"; IconFilename: "{app}\skyvox.ico"; Comment: "Launch SkyVox silently in the system tray"; Tasks: desktopicon

[Registry]
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SkyVox"; ValueData: """{sys}\wscript.exe"" ""{app}\Launch-SkyVox.vbs"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{sys}\wscript.exe"; Parameters: """{app}\Launch-SkyVox.vbs"""; WorkingDir: "{app}"; Description: "Launch SkyVox now"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopSkyVoxProcesses();
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM skyvox.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM skyvox-agent.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM skyvox-hear.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(400);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopSkyVoxProcesses();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopSkyVoxProcesses();
  Result := True;
end;
