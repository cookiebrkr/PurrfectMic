; Instalador de OpenKrisp para Windows (Inno Setup 6)
; Incluye OpenKrisp.exe + driver VB-CABLE y lo instala en modo silencioso.

#define MyAppName "OpenKrisp"
#define MyAppVersion "0.1.0"
#define MyAppPublisher "OpenKrisp"

[Setup]
AppId={{8F6E2C1A-6E1B-4D5C-9E0F-2A7B9D3C4E51}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\OpenKrisp
DefaultGroupName=OpenKrisp
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\winbuild\out
OutputBaseFilename=OpenKrispSetup
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\OpenKrisp.exe
SetupLogging=yes
VersionInfoVersion=0.1.0.0
VersionInfoDescription=Instalador de OpenKrisp
VersionInfoProductName=OpenKrisp

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "Crear acceso directo en el Escritorio"; GroupDescription: "Accesos directos:"; Flags: unchecked

[Files]
Source: "..\..\winbuild\installer_payload\OpenKrisp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\winbuild\installer_payload\LEEME.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\winbuild\installer_payload\vbcable\*"; DestDir: "{tmp}\vbcable"; Flags: ignoreversion recursesubdirs createallsubdirs deleteafterinstall
Source: "..\..\winbuild\installer_payload\install_vbcable.bat"; DestDir: "{tmp}"; Flags: ignoreversion deleteafterinstall

[Icons]
Name: "{group}\OpenKrisp"; Filename: "{app}\OpenKrisp.exe"
Name: "{group}\Desinstalar OpenKrisp"; Filename: "{uninstallexe}"
Name: "{autodesktop}\OpenKrisp"; Filename: "{app}\OpenKrisp.exe"; Tasks: desktopicon

[Run]
Filename: "{tmp}\install_vbcable.bat"; WorkingDir: "{tmp}"; StatusMsg: "Instalando adaptador de audio virtual (VB-CABLE)..."; Flags: runhidden waituntilterminated
Filename: "{app}\OpenKrisp.exe"; Description: "Ejecutar OpenKrisp"; Flags: nowait postinstall skipifsilent
