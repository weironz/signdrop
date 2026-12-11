; SignDrop Windows Installer Script (Inno Setup 6)
; Per-user installation (no UAC admin prompt required) with bundled 100% offline PP-OCRv6 Tiny models.

#ifndef MyAppVersion
  #define MyAppVersion "0.1.2"
#endif

#ifndef StagingDir
  #define StagingDir "..\..\dist\staging"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={{8F6C2B54-3D9E-4A7B-B4E2-7C8A9D51E2F0}
AppName=SignDrop
AppVersion={#MyAppVersion}
AppVerName=SignDrop {#MyAppVersion}
AppPublisher=SignDrop Contributors
AppPublisherURL=https://github.com/weironz/signdrop
AppSupportURL=https://github.com/weironz/signdrop/issues
DefaultDirName={autopf}\SignDrop
DefaultGroupName=SignDrop
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
OutputDir={#OutputDir}
OutputBaseFilename=SignDrop-v{#MyAppVersion}-windows-x86_64-setup
SetupIconFile=..\..\assets\icon.ico
UninstallDisplayIcon={app}\SignDrop.exe
CloseApplications=force
CloseApplicationsFilter=SignDrop.exe,signdrop-desktop.exe
RestartApplications=no
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut (SignDrop)"; GroupDescription: "Additional shortcuts:"; Flags: checkedonce

[InstallDelete]
; Clean up legacy Chinese-suffixed shortcuts from v0.1.0 during upgrade
Type: files; Name: "{autodesktop}\SignDrop 贴签.lnk"
Type: files; Name: "{autoprograms}\SignDrop 贴签.lnk"

[Files]
Source: "{#StagingDir}\SignDrop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StagingDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StagingDir}\models\*"; DestDir: "{app}\models"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\SignDrop"; Filename: "{app}\SignDrop.exe"
Name: "{autodesktop}\SignDrop"; Filename: "{app}\SignDrop.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\SignDrop.exe"; Description: "Launch SignDrop now"; Flags: nowait postinstall

[Code]
function InitializeSetup(): Boolean;
var
  ResultCode: Integer;
begin
  // Force-terminate any currently running SignDrop instance before installing/upgrading
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM SignDrop.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM signdrop-desktop.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := True;
end;
