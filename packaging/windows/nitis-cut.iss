; NitisCut Windows Installer Script (Inno Setup 6)
; License: GPL-3.0-only

#ifndef MyAppVersion
  #define MyAppVersion "0.2.4"
#endif

#ifndef StagingDir
  #define StagingDir "..\..\dist\windows\NitisCut-" + MyAppVersion + "-windows-x64"
#endif

#ifndef OutputDirPath
  #define OutputDirPath "..\..\dist\windows"
#endif

[Setup]
AppId={{6D6A4E3B-8F7E-4C24-9C7C-7A1E6B2E8F10}
AppName=NitisCut
AppVersion={#MyAppVersion}
AppVerName=NitisCut {#MyAppVersion}
AppPublisher=Luis Henrique Perna
AppPublisherURL=https://github.com/luishperna/nitiscut
AppSupportURL=https://github.com/luishperna/nitiscut/issues
DefaultDirName={autopf}\NitisCut
DefaultGroupName=NitisCut
AllowNoIcons=yes
LicenseFile={#StagingDir}\LICENSE
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDirPath}
OutputBaseFilename=NitisCut-{#MyAppVersion}-windows-x64-setup
SetupIconFile=..\..\assets\logo\nitiscut.ico
UninstallDisplayIcon={app}\nitis-cut.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
DisableProgramGroupPage=yes
CloseApplications=yes
RestartApplications=yes

[Languages]
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#StagingDir}\nitis-cut.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StagingDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StagingDir}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StagingDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\NitisCut"; Filename: "{app}\nitis-cut.exe"
Name: "{autodesktop}\NitisCut"; Filename: "{app}\nitis-cut.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\nitis-cut.exe"; Description: "{cm:LaunchProgram,NitisCut}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\nitis-cut.exe"; Flags: nowait runasoriginaluser skipifnotsilent
