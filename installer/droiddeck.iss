; DroidDeck installer (Inno Setup 6).
; Build: iscc /DAppVersion=0.1.0 installer\droiddeck.iss
; Expects a release build at target\release\droiddeck.exe.
;
; Installs per user (no admin rights) to %LOCALAPPDATA%\Programs\DroidDeck.
; Phones, the Android SDK and downloads live in %LOCALAPPDATA%\DroidDeck and
; are kept on uninstall, so a reinstall finds everything again.

#ifndef AppVersion
  #define AppVersion "0.0.0-dev"
#endif

[Setup]
AppId={{6F2C1D7A-4B8E-4E43-9C1F-3D5A8B0E7C21}
AppName=DroidDeck
AppVersion={#AppVersion}
AppVerName=DroidDeck {#AppVersion}
AppPublisher=Galitube Development
AppPublisherURL=https://github.com/Galitube-Developement/DroidDeck
AppSupportURL=https://github.com/Galitube-Developement/DroidDeck/issues
AppUpdatesURL=https://github.com/Galitube-Developement/DroidDeck/releases
DefaultDirName={autopf}\DroidDeck
DefaultGroupName=DroidDeck
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\LICENSE
SetupIconFile=..\app\icons\icon.ico
UninstallDisplayIcon={app}\droiddeck.exe
UninstallDisplayName=DroidDeck
OutputDir=..\target\installer
OutputBaseFilename=DroidDeck-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\droiddeck.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\DroidDeck"; Filename: "{app}\droiddeck.exe"
Name: "{autodesktop}\DroidDeck"; Filename: "{app}\droiddeck.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\droiddeck.exe"; Description: "{cm:LaunchProgram,DroidDeck}"; Flags: nowait postinstall skipifsilent
