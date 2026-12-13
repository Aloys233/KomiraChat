; KomiraChat Windows 安装包脚本 (Inno Setup 6)

#ifndef AppVersion
  #define AppVersion "0.1.2"
#endif

#ifndef AppVersionNumeric
  #define AppVersionNumeric "0.1.2.0"
#endif

#ifndef SourceExe
  #define SourceExe "..\..\target\x86_64-pc-windows-msvc\release\komirachat.exe"
#endif

#ifndef IconFile
  #define IconFile "..\..\dist\komirachat.ico"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist\packages"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "KomiraChat-setup"
#endif

[Setup]
; 固定 AppId，确保后续版本覆盖升级时自动识别已有安装目录与卸载条目
AppId={{8D7C4E12-5B3A-4F6E-9C1D-2A8E6F0B3D41}
AppName=KomiraChat
AppVersion={#AppVersion}
AppVerName=KomiraChat {#AppVersion}
AppPublisher=KomiraChat
AppPublisherURL=https://github.com/Aloys233/KomiraChat
AppSupportURL=https://github.com/Aloys233/KomiraChat/issues
AppUpdatesURL=https://github.com/Aloys233/KomiraChat/releases
VersionInfoVersion={#AppVersionNumeric}
VersionInfoProductName=KomiraChat
VersionInfoProductVersion={#AppVersion}
VersionInfoDescription=KomiraChat Setup
DefaultDirName={autopf}\KomiraChat
DefaultGroupName=KomiraChat
AllowNoIcons=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\komirachat.ico
UninstallDisplayName=KomiraChat
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "komirachat.exe"; Flags: ignoreversion
Source: "{#IconFile}"; DestDir: "{app}"; DestName: "komirachat.ico"; Flags: ignoreversion
#ifdef ReadmeFile
Source: "{#ReadmeFile}"; DestDir: "{app}"; DestName: "README.md"; Flags: ignoreversion
#endif

[Icons]
Name: "{group}\KomiraChat"; Filename: "{app}\komirachat.exe"; IconFilename: "{app}\komirachat.ico"
Name: "{group}\{cm:UninstallProgram,KomiraChat}"; Filename: "{uninstallexe}"; IconFilename: "{app}\komirachat.ico"
Name: "{autodesktop}\KomiraChat"; Filename: "{app}\komirachat.exe"; IconFilename: "{app}\komirachat.ico"; Tasks: desktopicon

[Registry]
; 卸载时清理当前用户可能写入的开机自启动项，避免残留无效条目
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "KomiraChat"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\komirachat.exe"; Description: "{cm:LaunchProgram,KomiraChat}"; Flags: nowait postinstall skipifsilent
