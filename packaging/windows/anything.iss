; Inno Setup 6 installer script for Anything (Windows x64)
#ifndef AppVersion
  #define AppVersion "0.2.1"
#endif
#ifndef AppId
  #define AppId "com.hrshd1eux.anything"
#endif
#ifndef SourceDir
  #define SourceDir "..\.."
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={#AppId}
AppName=Anything
AppVersion={#AppVersion}
AppPublisher=HrshD1eux
AppPublisherURL=https://hrshd1eux.github.io/anything/
AppSupportURL=https://github.com/HrshD1eux/anything/issues
AppContact=hrshd1eux@proton.me
AppCopyright=Copyright (C) 2026 HrshD1eux. All rights reserved. Licensed under GNU GPLv3.
DefaultDirName={autopf}\Anything
DefaultGroupName=Anything
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
OutputDir={#OutputDir}
OutputBaseFilename=Anything-{#AppVersion}-win64-setup
LicenseFile={#SourceDir}\LICENSE
SetupIconFile={#SourceDir}\docs\favicon.ico
UninstallDisplayIcon={app}\anything.ico
ChangesEnvironment=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "installservice"; Description: "Register Anything on-demand Windows Service (instant NTFS MFT indexing without UAC prompts; stops when closed)"; GroupDescription: "Background Indexing Service:"

[InstallDelete]
Type: filesandordirs; Name: "{autoprograms}\Anything"

[Files]
Source: "{#SourceDir}\target\release\anything.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\anything-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\anything-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\crates\anything-ui\locales\*.json"; DestDir: "{app}\locales"; Flags: ignoreversion
Source: "{#SourceDir}\docs\favicon.ico"; DestDir: "{app}"; DestName: "anything.ico"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Anything"; Filename: "{app}\anything.exe"; WorkingDir: "{app}"; IconFilename: "{app}\anything.ico"; AppUserModelID: "{#AppId}"; Comment: "Fast instant desktop file search, disk usage & duplicate finder"
Name: "{autodesktop}\Anything"; Filename: "{app}\anything.exe"; WorkingDir: "{app}"; IconFilename: "{app}\anything.ico"; AppUserModelID: "{#AppId}"; Tasks: desktopicon

[Registry]
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\anything.exe"; ValueType: string; ValueData: "{app}\anything.exe"; Flags: uninsdeletekey
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\anything.exe"; ValueType: string; ValueName: "Path"; ValueData: "{app}"; Flags: uninsdeletekey

[Run]
Filename: "sc.exe"; Parameters: "stop AnythingService"; Flags: runhidden waituntilterminated; StatusMsg: "Stopping existing AnythingService (if running)..."
Filename: "{app}\anything-service.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; Tasks: installservice; StatusMsg: "Refreshing AnythingService registration..."
Filename: "{app}\anything-service.exe"; Parameters: "--install"; Flags: runhidden waituntilterminated; Tasks: installservice; StatusMsg: "Installing and starting AnythingService..."
Filename: "{app}\anything.exe"; Description: "{cm:LaunchProgram,Anything}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "sc.exe"; Parameters: "stop AnythingService"; Flags: runhidden waituntilterminated; RunOnceId: "StopAnythingService"
Filename: "{app}\anything-service.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallAnythingService"
