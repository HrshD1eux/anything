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
UninstallDisplayIcon={app}\anything.exe
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "installservice"; Description: "Install & start Anything Windows Service (required for instant raw NTFS indexing)"; GroupDescription: "Background Indexing Service:"

[Files]
Source: "{#SourceDir}\target\release\anything.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\anything-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\anything-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Anything"; Filename: "{app}\anything.exe"
Name: "{group}\Uninstall Anything"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Anything"; Filename: "{app}\anything.exe"; Tasks: desktopicon

[Run]
Filename: "sc.exe"; Parameters: "stop AnythingService"; Flags: runhidden waituntilterminated; StatusMsg: "Stopping existing AnythingService (if running)..."
Filename: "{app}\anything-service.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; Tasks: installservice; StatusMsg: "Refreshing AnythingService registration..."
Filename: "{app}\anything-service.exe"; Parameters: "--install"; Flags: runhidden waituntilterminated; Tasks: installservice; StatusMsg: "Installing and starting AnythingService..."
Filename: "{app}\anything.exe"; Description: "{cm:LaunchProgram,Anything}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "sc.exe"; Parameters: "stop AnythingService"; Flags: runhidden waituntilterminated; RunOnceId: "StopAnythingService"
Filename: "{app}\anything-service.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallAnythingService"
