; Instalador de PurrfectMic para Windows (Inno Setup 6)
;
; Incluye:
;   - PurrfectMic.exe (Rust + Slint + motor DSP), modelos y runtime ONNX/sherpa.
;   - VB-CABLE (paquete oficial de VB-Audio, sin modificar) como adaptador de audio virtual.
;       Origen: www.vb-cable.com - VB-CABLE es donationware de VB-Audio; se agradecen
;       las donaciones en https://vb-audio.com/Cable/
;   - Scripts que renombran los endpoints de VB-CABLE a "PurrfectMic" (salida) y
;       "PurrfectMic Mic" (entrada) para que aparezcan con el nombre de la app.
;       El renombrado es cosmetico (registro de Windows); el driver sigue siendo VB-CABLE.
;
; Requiere que winbuild\vbcable contenga el paquete oficial de VB-CABLE
; (windows\vbcable\fetch-vbcable.ps1 lo descarga y descomprime).

#define MyAppName "PurrfectMic"
#define MyAppVersion "0.4.10"
#define MyAppPublisher "PurrfectMic"
#define VbCableSource "..\..\winbuild\vbcable"

[Setup]
AppId={{C7D4E2B1-9A3F-4E6C-B8D5-1F2A7C9E4D63}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppComments=Incluye VB-CABLE de VB-Audio (www.vb-cable.com, donationware)
DefaultDirName={autopf}\PurrfectMic
DefaultGroupName=PurrfectMic
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist_windows
OutputBaseFilename=PurrfectMicSetup
SetupIconFile=..\..\assets\purrfectmic.ico
UninstallDisplayIcon={app}\PurrfectMic.exe
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
SetupLogging=yes
VersionInfoVersion=0.4.10.0
VersionInfoDescription=Instalador de PurrfectMic
VersionInfoProductName=PurrfectMic

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "Crear acceso directo en el Escritorio"; GroupDescription: "Accesos directos:"

[Files]
Source: "..\..\winbuild\purrfectmic\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
; VB-CABLE: paquete oficial sin modificar, se instala en silencio y se descarta el temporal.
Source: "{#VbCableSource}\*"; DestDir: "{tmp}\vbcable"; Flags: ignoreversion recursesubdirs createallsubdirs deleteafterinstall
; Scripts de instalacion/renombrado de endpoints (se quedan en {app}\vbcable).
Source: "..\..\windows\vbcable\install-vbcable.ps1"; DestDir: "{app}\vbcable"; Flags: ignoreversion
Source: "..\..\windows\vbcable\rename-endpoints.ps1"; DestDir: "{app}\vbcable"; Flags: ignoreversion
Source: "..\..\windows\vbcable\restore-endpoints.ps1"; DestDir: "{app}\vbcable"; Flags: ignoreversion

[Icons]
Name: "{group}\PurrfectMic"; Filename: "{app}\PurrfectMic.exe"; IconFilename: "{app}\PurrfectMic.exe"
Name: "{group}\Desinstalar PurrfectMic"; Filename: "{uninstallexe}"; IconFilename: "{app}\PurrfectMic.exe"
Name: "{autodesktop}\PurrfectMic"; Filename: "{app}\PurrfectMic.exe"; IconFilename: "{app}\PurrfectMic.exe"; Tasks: desktopicon

[Run]
; 1. Instalar VB-CABLE en silencio (-i -h) conservando las salidas/entradas predeterminadas.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\vbcable\install-vbcable.ps1"" -SetupDir ""{tmp}\vbcable"""; StatusMsg: "Instalando VB-CABLE (VB-Audio Virtual Cable)..."; Flags: runhidden waituntilterminated
; 2. Renombrar sus endpoints a PurrfectMic / PurrfectMic Mic.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\vbcable\rename-endpoints.ps1"""; StatusMsg: "Configurando dispositivos de audio PurrfectMic..."; Flags: runhidden waituntilterminated
; 3. Abrir la app.
Filename: "{app}\PurrfectMic.exe"; Description: "Ejecutar PurrfectMic"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{cmd}"; Parameters: "/c taskkill /IM PurrfectMic.exe /F"; Flags: runhidden; RunOnceId: "KillPurrfectMic"
; Restaurar los nombres originales de VB-CABLE (el driver VB-CABLE se deja instalado).
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\vbcable\restore-endpoints.ps1"""; Flags: runhidden; RunOnceId: "RestoreVbCableNames"
