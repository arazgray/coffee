#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId=CoffeeMediaPlayer
AppName=Coffee
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\Coffee
DefaultGroupName=Coffee
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\Coffee.exe
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=coffee-{#AppVersion}-windows-x86_64-setup
SetupIconFile=..\assets\icon.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Files]
Source: "..\staging\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{userprograms}\Coffee"; Filename: "{app}\Coffee.exe"

[Run]
Filename: "{app}\Coffee.exe"; Description: "Open Coffee"; Flags: nowait postinstall skipifsilent
