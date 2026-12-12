; Inno Setup script for the UpdateDeck installer.
; Built by .github/scripts/package.sh:  iscc /DAppVersion=0.1.0 packaging\windows\UpdateDeck.iss
; Installs for the current user by default (no admin prompt); the person can
; choose an all-users install instead.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef OutputName
  #define OutputName "UpdateDeck-setup"
#endif

[Setup]
AppId={{6F0A3C1E-4B7D-4E8A-9C52-2B1D7E5F9A10}
AppName=UpdateDeck
AppVersion={#AppVersion}
AppVerName=UpdateDeck {#AppVersion}
AppPublisher=UpdateDeck contributors
AppPublisherURL=https://github.com/usmslm102/UpdateDeck
AppSupportURL=https://github.com/usmslm102/UpdateDeck/issues
DefaultDirName={autopf}\UpdateDeck
DefaultGroupName=UpdateDeck
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\..\LICENSE
SetupIconFile=..\..\assets\updatedeck.ico
UninstallDisplayIcon={app}\UpdateDeck.exe
UninstallDisplayName=UpdateDeck
OutputDir=..\..\dist
OutputBaseFilename={#OutputName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\target\release\updatedeck.exe"; DestDir: "{app}"; DestName: "UpdateDeck.exe"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\SECURITY.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\UpdateDeck"; Filename: "{app}\UpdateDeck.exe"
Name: "{autodesktop}\UpdateDeck"; Filename: "{app}\UpdateDeck.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\UpdateDeck.exe"; Description: "{cm:LaunchProgram,UpdateDeck}"; Flags: nowait postinstall skipifsilent
