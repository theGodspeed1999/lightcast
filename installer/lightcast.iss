; Builds LightcastSetup.exe. CI runs: iscc /DAppVersion=0.1.7 installer\lightcast.iss
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{6D0C8B1E-3F5A-4B7C-9E21-5A7C1F0D4A92}
AppName=Lightcast
AppVersion={#AppVersion}
AppPublisher=theGodspeed1999
AppPublisherURL=https://github.com/theGodspeed1999/lightcast
AppSupportURL=https://github.com/theGodspeed1999/lightcast/issues
; Per-user install: no administrator prompt, and the in-app updater can replace the program.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Lightcast
DefaultGroupName=Lightcast
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\lightcast.exe
SetupIconFile=..\assets\icon.ico
LicenseFile=..\LICENSE
OutputDir=..\target\installer
OutputBaseFilename=LightcastSetup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible
AppMutex=Local\Lightcast.SingleInstance
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\lightcast.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Lightcast"; Filename: "{app}\lightcast.exe"
Name: "{autodesktop}\Lightcast"; Filename: "{app}\lightcast.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\lightcast.exe"; Description: "Start Lightcast"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\lightcast.old.exe"
Type: files; Name: "{app}\lightcast.new.exe"
