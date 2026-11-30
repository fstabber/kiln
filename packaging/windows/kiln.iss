; Per-user installer for Kiln, built with Inno Setup 6:
;   iscc /DVersion=0.0.1 /DArch=x86_64 /DSource=target\release\kiln.exe packaging\windows\kiln.iss
; Installing for the current user only means updates never need an administrator.

#ifndef Version
  #error Pass /DVersion=<version>
#endif
#ifndef Arch
  #define Arch "x86_64"
#endif
#ifndef Source
  #define Source "..\..\target\release\kiln.exe"
#endif

[Setup]
; Never change the AppId: Windows uses it to find the installed copy to update.
AppId={{9C367EEE-C5E9-4653-A7A6-1E5468C80FFA}
AppName=Kiln
AppVersion={#Version}
AppVerName=Kiln {#Version} (pre-alpha)
AppPublisher=Kiln
AppPublisherURL=https://github.com/szpolny/kiln
AppUpdatesURL=https://github.com/szpolny/kiln/releases
DefaultDirName={autopf}\Kiln
DefaultGroupName=Kiln
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist
OutputBaseFilename=Kiln-{#Version}-windows-{#Arch}-setup
SetupIconFile=..\icons\kiln.ico
UninstallDisplayIcon={app}\kiln.exe
LicenseFile=..\..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Files]
Source: "{#Source}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\icons\kiln.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Kiln"; Filename: "{app}\kiln.exe"; IconFilename: "{app}\kiln.ico"
Name: "{autodesktop}\Kiln"; Filename: "{app}\kiln.exe"; IconFilename: "{app}\kiln.ico"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Registry]
; Kiln registers its notification name and icon at runtime; remove them on uninstall.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Kiln.Kiln"; Flags: uninsdeletekey dontcreatekey

[Run]
; Also runs after a silent update, which is how Kiln restarts into the new version.
Filename: "{app}\kiln.exe"; Description: "{cm:LaunchProgram,Kiln}"; Flags: nowait postinstall
