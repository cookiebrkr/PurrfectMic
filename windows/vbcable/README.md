# Adaptador de audio virtual con VB-CABLE renombrado

El instalador de PurrfectMic usa **VB-CABLE** (VB-Audio Virtual Cable) como adaptador de
audio virtual y renombra sus endpoints para que aparezcan con el nombre de la app:

| Flujo | Endpoint original | Nombre visible tras el script |
| --- | --- | --- |
| Salida (render) | `CABLE Input (VB-Audio Virtual Cable)` | `PurrfectMic (PurrfectMic Virtual Audio)` |
| Entrada (capture) | `CABLE Output (VB-Audio Virtual Cable)` | `PurrfectMic Mic (PurrfectMic Virtual Audio)` |

También se renombra el adaptador (dispositivo) de `VB-Audio Virtual Cable` a
`PurrfectMic Virtual Audio` (campo `FriendlyName` del dispositivo raíz en el registro).

- El driver es VB-CABLE, **firmado por Microsoft**: no hace falta desactivar Secure Boot,
  ni `testsigning`, ni reiniciar el modo de pruebas.
- La app (`src/win_engine.rs`) busca primero una salida que contenga `purrfectmic`, y
  oculta de la lista de micros cualquier endpoint que contenga `purrfectmic` o
  `cable output`. Nunca usa el micro virtual como micro real ni como salida de
  "Escucharse" (`is_virtual_endpoint`).
- VB-CABLE expone además `CABLE In 16ch` (variante de 16 canales); no se toca.

## Archivos

| Archivo | Uso |
| --- | --- |
| `fetch-vbcable.ps1` | Descarga el paquete oficial `VBCABLE_Driver_Pack46.zip` y lo descomprime en `winbuild\vbcable`. |
| `install-vbcable.ps1` | Guarda los predeterminados de Windows, ejecuta `VBCABLE_Setup_x64.exe -i -h` y restaura los predeterminados si el instalador de VB-CABLE puso `CABLE Input` como salida por defecto. |
| `rename-endpoints.ps1` | Renombra los endpoints de VB-CABLE a `PurrfectMic` / `PurrfectMic Mic` (espera hasta 45 s a que aparezcan). Idempotente. |
| `restore-endpoints.ps1` | Vuelve a dejar `CABLE Input` / `CABLE Output`. Lo ejecuta el desinstalador. |

El instalador Inno (`windows/installer/PurrfectMicSetup.iss`) hace, en orden:

1. Copia la app y los scripts a `{app}` y el paquete de VB-CABLE a `{tmp}\vbcable`.
2. Ejecuta `install-vbcable.ps1 -SetupDir {tmp}\vbcable`.
3. Ejecuta `rename-endpoints.ps1`.
4. Al desinstalar: cierra la app y ejecuta `restore-endpoints.ps1` (VB-CABLE se deja
   instalado).

## Cómo funciona el renombrado

Windows guarda los endpoints de audio en
`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\<Render|Capture>\{guid}\Properties`:

- `{a45c254e-df1c-4efd-8020-67d146a850e0},2` = `PKEY_Device_DeviceDesc` (el nombre visible
  del endpoint, p. ej. `CABLE Input`).
- `{b3f8fa53-0004-438e-9003-51a46e139bfc},6` = `PKEY_DeviceInterface_FriendlyName`
  (`VB-Audio Virtual Cable`, el nombre entre paréntesis).

El script identifica los endpoints cuyo `InterfaceFriendlyName` contiene
`VB-Audio Virtual Cable` (o ya es `PurrfectMic Virtual Audio`) y cuyo `DeviceDesc` es
`CABLE Input` (render) o `CABLE Output` (capture), y cambia:
- `DeviceDesc` → `PurrfectMic` / `PurrfectMic Mic`.
- `InterfaceFriendlyName` → `PurrfectMic Virtual Audio`.
- `FriendlyName` del dispositivo raíz `ROOT\MEDIA\...` de VB-CABLE → `PurrfectMic Virtual
  Audio` (en el Administrador de dispositivos).

La app y WASAPI ven `PurrfectMic (PurrfectMic Virtual Audio)` y
`PurrfectMic Mic (PurrfectMic Virtual Audio)`. `restore-endpoints.ps1` revierte los tres
cambios (y elimina el `FriendlyName` añadido al dispositivo).

La clave `Properties` es propiedad de `SYSTEM` y `Administradores` solo tiene el permiso
`SetValue`; por eso el script abre la clave con `RegistryRights.SetValue` (con
`Set-ItemProperty` de PowerShell daría "Acceso denegado"). El cambio se aplica al momento
(WASAPI devuelve el nombre nuevo sin reiniciar el servicio de audio).

## Límites

- Es un cambio **cosmético y no oficial**: el driver sigue siendo VB-CABLE (firma,
  proveedor y servicio son de VB-Audio; en las propiedades del dispositivo se ve VB-Audio).
- Una actualización/reinstalación de VB-CABLE puede regenerar los endpoints con sus
  nombres originales; hay que volver a ejecutar `rename-endpoints.ps1` (como
  administrador).
- No toca los binarios de VB-CABLE.

## Licencia de VB-CABLE

VB-CABLE es donationware de VB-Audio (Vincent Burel). Origen: <https://www.vb-cable.com>.
Se incluye el paquete oficial sin modificar. Según la página de licencias de VB-Audio se
puede distribuir tal cual junto a otra aplicación y empaquetar en un instalador silencioso
siempre que se mantenga el modelo donationware y se identifique claramente el origen
(`www.vb-cable.com`) y que las donaciones son bienvenidas. El `readme.txt` del paquete
pide acuerdo con el autor para integrarlo en otro instalador; si se va a publicar
masivamente, conviene contactar con VB-Audio o pedir a los usuarios que lo instalen desde
su web.

## Pruebas hechas en este equipo (Windows 11 build 26300)

- `fetch-vbcable.ps1` descarga `VBCABLE_Driver_Pack46.zip` (SHA-256
  `BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90`).
- Instalación desde el instalador de PurrfectMic y renombrado: WASAPI enumera
  `PurrfectMic (PurrfectMic Virtual Audio)` y `PurrfectMic Mic (PurrfectMic Virtual Audio)`;
  el dispositivo raíz aparece como `PurrfectMic Virtual Audio`.
- Desinstalación: restaura `CABLE Input` / `CABLE Output`, `VB-Audio Virtual Cable` y
  elimina el `FriendlyName` del dispositivo.
- `examples/win_smoke.rs`:
  - `loop`: tono de 440 Hz por `PurrfectMic`, grabado desde `PurrfectMic Mic` (OK).
  - `engine`: arranca el motor real con el micro USB (ignora el micro virtual como
    predeterminado), estado y niveles (OK; sin voz el nivel de salida es ~0).
  - `e2e <wav>`: reproduce una voz TTS en `PurrfectMic` mientras el motor captura de
    `PurrfectMic Mic`, procesa con DPDFNet8 y entrega en `PurrfectMic` (niveles de salida
    hasta ~0.17 y RMS capturado hasta ~0.027; OK).
