# VB-CABLE renombrado como PurrfectMic Virtual Audio

El instalador de PurrfectMic usa VB-CABLE (VB-Audio Virtual Cable) como adaptador de audio virtual. Después de instalarlo, renombra sus dos endpoints y el propio adaptador para que aparezcan con el nombre de la app:

| Flujo | Nombre original | Nombre tras el script |
| --- | --- | --- |
| Salida (render) | `CABLE Input (VB-Audio Virtual Cable)` | `PurrfectMic (PurrfectMic Virtual Audio)` |
| Entrada (capture) | `CABLE Output (VB-Audio Virtual Cable)` | `PurrfectMic Mic (PurrfectMic Virtual Audio)` |

El adaptador (el dispositivo raíz) pasa de `VB-Audio Virtual Cable` a `PurrfectMic Virtual Audio` mediante su `FriendlyName` en el registro.

## Qué hace falta saber

- El driver es VB-CABLE y está firmado por Microsoft. No hay que desactivar Secure Boot ni `testsigning`, ni reiniciar en modo de pruebas.
- La app busca primero una salida que contenga `purrfectmic` y oculta de la lista de micrófonos cualquier endpoint que contenga `purrfectmic` o `cable output`. Tampoco usa nunca el micro virtual como micro real ni como salida de "Escucharse" (`is_virtual_endpoint` en `src/win_engine.rs`).
- Con el motor apagado, la app sigue escribiendo el micro real en `PurrfectMic`, así que `PurrfectMic Mic` lleva el micro crudo a las demás apps. Con el motor encendido lleva la voz procesada.
- VB-CABLE también expone `CABLE In 16ch`, una variante de 16 canales. Esa no se toca.

## Archivos

| Archivo | Para qué sirve |
| --- | --- |
| `fetch-vbcable.ps1` | Descarga el paquete oficial `VBCABLE_Driver_Pack46.zip` y lo descomprime en `winbuild\vbcable`. |
| `install-vbcable.ps1` | Guarda los dispositivos predeterminados de Windows, ejecuta `VBCABLE_Setup_x64.exe -i -h` y los restaura si el instalador de VB-CABLE deja `CABLE Input` como salida por defecto. |
| `rename-endpoints.ps1` | Renombra los endpoints y el adaptador (espera hasta 45 s a que aparezcan). Se puede ejecutar más de una vez sin efecto extra. |
| `restore-endpoints.ps1` | Deja otra vez `CABLE Input`, `CABLE Output` y `VB-Audio Virtual Cable`, y quita el `FriendlyName` añadido al dispositivo. Lo llama el desinstalador. |

El instalador de Inno (`windows/installer/PurrfectMicSetup.iss`) copia la app y los scripts a `{app}` y el paquete de VB-CABLE a `{tmp}\vbcable`. Luego ejecuta `install-vbcable.ps1 -SetupDir {tmp}\vbcable` y después `rename-endpoints.ps1`. Al desinstalar, cierra la app y ejecuta `restore-endpoints.ps1`; VB-CABLE se queda instalado.

## Cómo funciona el renombrado

Windows guarda los endpoints de audio en `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\<Render|Capture>\{guid}\Properties`. Las dos propiedades que se tocan son:

- `{a45c254e-df1c-4efd-8020-67d146a850e0},2` (`PKEY_Device_DeviceDesc`): el nombre visible del endpoint, por ejemplo `CABLE Input`.
- `{b3f8fa53-0004-438e-9003-51a46e139bfc},6` (`PKEY_DeviceInterface_FriendlyName`): el nombre del adaptador que Windows muestra entre paréntesis.

El script busca los endpoints cuyo `InterfaceFriendlyName` contiene `VB-Audio Virtual Cable` o ya es `PurrfectMic Virtual Audio`, y cuyo `DeviceDesc` es `CABLE Input` (render) o `CABLE Output` (capture). En esos cambia `DeviceDesc` por `PurrfectMic` o `PurrfectMic Mic`, `InterfaceFriendlyName` por `PurrfectMic Virtual Audio`, y el `FriendlyName` del dispositivo raíz `ROOT\MEDIA\...` de VB-CABLE por `PurrfectMic Virtual Audio`. También se recorre el resto de dispositivos de VB-CABLE para no dejar el adaptador con el nombre viejo.

La app y WASAPI pasan a ver `PurrfectMic (PurrfectMic Virtual Audio)` y `PurrfectMic Mic (PurrfectMic Virtual Audio)`. `restore-endpoints.ps1` deshace los tres cambios y borra el `FriendlyName` añadido al dispositivo.

La clave `Properties` es de `SYSTEM` y los administradores solo tienen el permiso `SetValue`. Por eso el script la abre con `RegistryRights.SetValue`: con `Set-ItemProperty` de PowerShell daría "Acceso denegado" porque pide también `CreateSubKey`. El cambio se aplica al momento en WASAPI, sin reiniciar el servicio de audio.

## Límites

- Es un cambio cosmético y no oficial. El driver sigue siendo VB-CABLE: la firma, el proveedor y el servicio son de VB-Audio, y así se ve en las propiedades del dispositivo.
- Si VB-CABLE se actualiza o se reinstala, los endpoints pueden volver a sus nombres originales. Hay que ejecutar `rename-endpoints.ps1` otra vez como administrador.
- No se modifican los binarios de VB-CABLE.

## Licencia de VB-CABLE

VB-CABLE es donationware de VB-Audio (Vincent Burel). Origen: <https://www.vb-cable.com>. Se incluye el paquete oficial sin modificar.

La página de licencias de VB-Audio permite distribuirlo tal cual junto a otra aplicación y empaquetarlo en un instalador silencioso, siempre que se mantenga el modelo donationware, se indique claramente el origen (`www.vb-cable.com`) y se invite a donar. El `readme.txt` del paquete pide acuerdo con el autor para integrarlo en otro instalador; si se va a publicar de forma masiva, conviene hablar con VB-Audio o pedir a los usuarios que lo instalen desde su web.

## Pruebas en Windows 11 (build 26300)

- `fetch-vbcable.ps1` descarga `VBCABLE_Driver_Pack46.zip` (SHA-256 `BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90`).
- El instalador de PurrfectMic instala VB-CABLE y renombra los dispositivos. WASAPI enumera `PurrfectMic (PurrfectMic Virtual Audio)` y `PurrfectMic Mic (PurrfectMic Virtual Audio)`, y el dispositivo raíz aparece como `PurrfectMic Virtual Audio`.
- Al desinstalar se restauran `CABLE Input`, `CABLE Output` y `VB-Audio Virtual Cable`, y se elimina el `FriendlyName` del dispositivo.
- `examples/win_smoke.rs` (`loop`, `engine`, `switch`, `e2e`) confirma el bucle de audio, el motor DPDFNet8 y el cambio de motor en caliente.
