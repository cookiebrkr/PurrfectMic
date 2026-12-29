# PurrfectMic

PurrfectMic mejora la voz en tiempo real y la entrega como micrófono virtual para que se entienda mejor en llamadas, grabaciones y transmisiones. Está hecho en Rust y Slint.

En Windows es un único programa (`PurrfectMic.exe`) que procesa el audio y lo manda a un cable virtual que aparece con el nombre de la app. En Linux usa PipeWire: un daemon (`openkrisp`) crea el micrófono virtual y la misma interfaz gráfica lo controla por un socket local.

## Windows

### Cómo funciona

La app toma el micrófono real que elijas (o el predeterminado), lo convierte a 48 kHz mono y procesa la voz con uno de dos motores:

- DPDFNet8 a 48 kHz, el motor por defecto. Añade unos 40 ms de latencia y da la mejor calidad.
- DFN3, más liviano y rápido (unos 10 ms por bloque). Sirve para equipos con poca CPU o cuando no hace falta tanta calidad.

Después aplica las mejoras de voz y envía el resultado a `PurrfectMic (PurrfectMic Virtual Audio)`. Las demás aplicaciones graban desde `PurrfectMic Mic (PurrfectMic Virtual Audio)`.

El micrófono virtual es VB-CABLE, de VB-Audio, firmado por Microsoft. El instalador lo instala en silencio, conserva tus dispositivos predeterminados y renombra el adaptador y los dos endpoints con el nombre de la app. El driver sigue siendo VB-CABLE, solo cambian los nombres visibles. No hay que tocar Secure Boot ni activar `testsigning`.

VB-CABLE es donationware. Se incluye el paquete oficial sin modificar; si te resulta útil, puedes donar en https://vb-audio.com/Cable/ (origen: www.vb-cable.com).

### Instalación

Descarga `PurrfectMicSetup.exe` de la última release: https://github.com/cookiebrkr/PurrfectMic/releases/latest

El instalador copia la app y todo lo que necesita (modelos ONNX, ONNX Runtime, sherpa-onnx y runtime de VC++; no hace falta Python), instala VB-CABLE y renombra los dispositivos. Al terminar puedes abrir `PurrfectMic` desde el menú Inicio o el acceso directo del escritorio.

Si VB-CABLE se reinstala o actualiza más adelante, hay que volver a ejecutar como administrador `C:\Program Files\PurrfectMic\vbcable\rename-endpoints.ps1` para recuperar los nombres.

### Uso

En la ventana eliges el micrófono y pulsas el botón de encendido. En Discord, Zoom, Meet u OBS selecciona `PurrfectMic Mic (PurrfectMic Virtual Audio)` como entrada.

La interfaz tiene:

- Botón de encendido y medidores de entrada y salida.
- Selector de motor (DPDFNet8 o DFN3) y de micrófono. En Windows hay un interruptor "Modo GPU" a la derecha de MOTOR que, con DPDFNet8, alterna entre GPU (DirectML, activado por defecto) y CPU. El modo GPU usa DirectML 1.15.4, que va incluido con la app (requiere Windows 10 1903+ / Windows 11 y una placa compatible con DirectX 12), y libera CPU; la velocidad frente a CPU depende de la placa. Si no hay GPU/DirectML disponible, el modo GPU avisa con un error y puedes apagar el interruptor para usar CPU. Motor, modo y micrófono se pueden cambiar con el micrófono encendido: la app reinicia el audio por dentro y hay una pausa breve mientras carga el motor nuevo.
- Selector de micrófono: la barra muestra "Predeterminado" y los micrófonos favoritos, con un botón "+" que abre una ventana flotante con todos los micros disponibles y su nombre completo (si dos se llaman igual, aparecen numerados). La estrella marca un micro como favorito: queda fijo en la barra y la app lo usa. Los favoritos se guardan en `ui.json`.
- Con el motor apagado, el adaptador virtual sigue recibiendo el micrófono crudo (sin procesar ni mejoras), para que las demás apps puedan seguir usando "PurrfectMic Mic" como si fuera el micro del sistema. Al encender el motor recibe la voz procesada.
- Interruptor "Escucharse": devuelve por tu salida de audio real lo que se envía al micrófono virtual. Con el micro encendido se oye la voz procesada (DPDFNet + Mejoras de voz) y con el micro apagado se oye el micrófono crudo. Funciona con el motor encendido o apagado, al abrir la app siempre empieza apagado y, si lo apagas con el motor encendido, sigue activo pasando al micro crudo. Conviene usarlo con auriculares. Se puede activar y apagar en vivo.
- Si suspendes el equipo y lo reanudas, PurrfectMic detecta que los streams de audio quedaron detenidos y reconstruye automáticamente el motor y el paso directo (conservando motor, modelo, micrófono, mejoras y "Escucharse"). Si el micrófono elegido no está disponible al volver, usa el predeterminado para no quedarte mudo.
- Pestaña "Mejoras de voz", con cambios en vivo: Ganancia (-12 a +50 dB), Cuerpo (~180 Hz, ±6 dB), Claridad (~3,2 kHz, ±6 dB), Aire (~8,5 kHz, ±6 dB), Compresión (0 a 100 %, hasta 4:1 con umbral en -18 dB), Limitador a -1 dBFS y Restablecer. La ganancia alta sirve para micrófonos muy bajos; el limitador evita que la salida sature.
- Botón "?" en la cabecera: abre una tarjeta con la latencia de cada motor y qué hace cada control de Mejoras.
- Icono de actualización en la esquina inferior derecha.

La pestaña "Filtro de voz" está en el código y en la versión de Linux, pero en esta versión de Windows queda oculta.

Cerrar la ventana con la X la oculta en la bandeja del sistema. Un clic (o doble clic) en el icono la vuelve a mostrar; el menú del icono tiene Mostrar, Encender/Pagar micrófono y Salir.

La configuración se guarda en `%APPDATA%\PurrfectMic\ui.json`.

### Actualizaciones

Al arrancar, la app mira si hay una versión nueva. El icono de la esquina inferior derecha indica el estado y muestra el texto al pasar el ratón. Si hay una actualización, se descarga el instalador, se comprueba su SHA-256 cuando el origen lo incluye, se ejecuta en silencio y la app se vuelve a abrir.

Por defecto se consulta la última release de GitHub de este repositorio. También se puede servir un manifiesto JSON propio y apuntarlo con `update_url` en `ui.json` o con la variable de entorno `PURRFECTMIC_UPDATE_URL`. El manifiesto tiene esta forma:

```json
{
  "version": "0.4.5",
  "url": "https://ejemplo.com/PurrfectMicSetup.exe",
  "sha256": "hash en hexadecimal",
  "notes": "notas de la versión"
}
```

Si el origen es GitHub, se usa el asset `PurrfectMicSetup.exe` de la release.

### Compilar en Windows

Hacen falta Visual Studio 2022 con las herramientas de C++, Rust con el toolchain MSVC e Inno Setup 6. Desde una consola de Visual Studio:

```powershell
cargo build --release --bin openkrisp-ui
powershell -File windows\vbcable\fetch-vbcable.ps1
mkdir winbuild\purrfectmic\models -Force
copy target\release\openkrisp-ui.exe winbuild\purrfectmic\PurrfectMic.exe
copy runtime\win-x86_64\*.dll winbuild\purrfectmic\
copy windows\models\dpdfnet8_48khz_hr.onnx,windows\models\3dspeaker_eres2net_base.onnx winbuild\purrfectmic\models\
copy windows\LEEME_PURRECTMIC.txt winbuild\purrfectmic\LEEME.txt
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" windows\installer\PurrfectMicSetup.iss
```

El instalador queda en `dist_windows\PurrfectMicSetup.exe`.

Desde Linux se puede compilar en cruzado con `bash scripts/build-windows.sh`. Necesita el target `x86_64-pc-windows-gnu`, mingw, Wine e Inno Setup dentro de `.wine-openkrisp`, y los modelos en `windows/models/`. El script descarga VB-CABLE si no está en `winbuild/vbcable`.

### Pruebas

`examples/win_smoke.rs` sirve para comprobar el audio sin abrir la interfaz. Si el binario no se ejecuta desde la carpeta de la app, hay que definir `OPENKRISP_ROOT` con la ruta del repositorio.

- `cargo run --release --example win_smoke -- loop`: manda un tono de 440 Hz a `PurrfectMic` y comprueba que se captura en `PurrfectMic Mic`.
- `... engine [micro]`: arranca el motor real con el micrófono predeterminado o con el que se indique y muestra los niveles.
- `... switch`: arranca DPDFNet8, cambia a DFN3 con el micrófono activo y vuelve a DPDFNet8.
- `... e2e archivo.wav`: reproduce un WAV en `PurrfectMic` mientras el motor captura de `PurrfectMic Mic` y entrega el resultado en `PurrfectMic`.

En una prueba con voz sintética el motor procesó el audio y lo entregó en los endpoints renombrados; el bucle de audio y los cambios de motor en vivo también funcionaron. Falta probar con una persona hablando a un micrófono físico. El test `engine` sin voz da salida cero, que es lo esperable.

### Estructura

- `src/win_engine.rs`: motor de Windows (WASAPI con `cpal`, DPDFNet/DFN3, mejoras de voz, Escucharse y paso directo del micro al adaptador con el motor apagado).
- `src/dpdf.rs`, `src/denoise.rs`, `src/enhance.rs`, `src/fx.rs`, `src/speaker.rs`: procesado de audio. DPDFNet8 usa ONNX Runtime con CPU o GPU DirectML según el motor elegido.
- `src/bin/openkrisp-ui.rs` y `ui/openkrisp.slint`: interfaz.
- `windows/vbcable/`: scripts para instalar VB-CABLE y renombrar sus dispositivos.
- `windows/updater/updater.ps1`: actualizador (la app lo lleva incrustado).
- `windows/installer/PurrfectMicSetup.iss`: instalador de Inno Setup.
- `runtime/win-x86_64/`, `runtime/linux-x86_64/`: DLL y SO necesarios.
- `windows/models/`: modelos ONNX (se versionan en el repo).
- `examples/win_smoke.rs`: pruebas de audio para Windows.

## Linux

En Linux el audio pasa por PipeWire. El daemon `openkrisp` atiende por el socket `$XDG_RUNTIME_DIR/openkrisp.sock` (JSON por línea) y registra en `~/.local/state/openkrisp/daemon.log`.

### Instalar desde Releases

Descarga `PurrfectMic-linux-x86_64.tar.gz` de la última release:
https://github.com/cookiebrkr/PurrfectMic/releases/latest

```bash
tar -xzf PurrfectMic-linux-x86_64.tar.gz
cd PurrfectMic
./install.sh
purrfectmic-ui
```

El paquete incluye los binarios, el runtime de ONNX Runtime/OpenVINO/sherpa-onnx y los modelos, así que no hace falta compilar ni Python. El instalador deja `~/.local/bin/purrfectmic-ui`, `~/.local/bin/openkrisp` y la entrada de menú **PurrfectMic**. La app comprueba automáticamente si hay una release nueva; al pulsar el icono de actualizar abre la página de la release en el navegador.

Para generar el paquete: `scripts/build-linux-dist.sh`.

### Uso

```bash
openkrisp on       # crea PurrfectMic Mic (DPDFNet8) y lo deja como micro por defecto
openkrisp status   # estado y tiempo encendido
openkrisp off      # apaga el motor; desde la UI el micro virtual sigue con paso directo del micro crudo
openkrisp quit     # apaga y cierra el daemon
```

Opciones de `on`: `--model dfn3|rnnoise|none`, `--preset podcast|none`, `--source <nombre-nodo>`, `--no-default`.

```bash
openkrisp on                                      # DPDFNet8 48 kHz (~40 ms)
openkrisp on --model dpdfnet2_48khz_hr            # DPDFNet2 (más liviano, casi igual)
openkrisp on --engine dsp --model dfn3 --preset none  # DFN3 (~40 ms, respaldo)
```

El motor `dpdf` es el de por defecto (`dpdfnet8_48khz_hr` o `dpdfnet2_48khz_hr`). `dsp` usa DFN3 con la cadena de voz `podcast` (compuerta de aire, EQ de mastering y limitador). MossFormer2 se retiró del proyecto, y GigaEdge Enhance, Resemble Enhance y las variantes con masters agresivos se descartaron por calidad.

El pipeline es `pw-cat -r` (micro real) → DPDFNet8 en Rust → `pw-cat -p` → sink de `pw-loopback` → `PurrfectMic Mic`.

El sonido procesado se reproduce como WAV por stdin con un colchón inicial de 8 KB en `WavWriter`. El `pw-cat -p` en modo raw por un pipe podía rellenar de ceros uno de cada cuatro bloques y se oía robótico; con el flujo WAV no pasa.

Con la interfaz abierta y el motor apagado, el daemon mantiene `PurrfectMic Mic` disponible con un **paso directo del micro real** (sin procesar ni mejoras) mediante `pw-loopback` hacia `purrfectmic_sink`, igual que en Windows: al encender el motor pasa a recibir la voz procesada y, al apagarlo, vuelve al micro crudo. El paso directo se elige con `set_source`; si el micro elegido no está disponible, usa el predeterminado. Al salir de la app se cierra el micro virtual y se restaura el micro por defecto que hubiera antes.

El daemon vigila el audio y detecta cuando el equipo sale de suspensión (comparando los relojes de arranque y monotónico): reinicia el pipeline procesado o el paso directo, recrea el `pw-loopback` y sus conexiones si PipeWire las perdió, vuelve a fijar `PurrfectMic Mic` como micro por defecto cuando corresponde y desmutea los nodos virtuales y el micro real. El micro anterior se recuerda por nombre (no por id de PipeWire) y se restaura aunque los nodos cambien de id al suspender.

### Filtro de voz (experimental)

```bash
./scripts/record.sh samples/yo.wav 8   # 5-10 s de la voz a detectar, desde el mismo micro
openkrisp on --voice samples/yo.wav --voice-mode exclude   # silencia esa voz
openkrisp on --voice samples/yo.wav --voice-mode only      # deja pasar solo esa voz
openkrisp on --voice a.wav --voice b.wav --voice-mode exclude --voice-threshold 0.6
```

Usa el modelo 3D-Speaker ERes2Net a través de la API C de sherpa-onnx (cargada con `libloading`), a 16 kHz, con ventanas móviles de 2 s cada 0,5 s. El umbral se calcula a partir de la similitud de la matrícula (mediana menos 0,07, entre 0,52 y 0,70) y se puede fijar a mano. La compuerta abre en 20 ms y cierra en 120 ms, con 0,4 s de margen.

Está pensado para turnos de palabra sin voces encimadas. Tarda 1 o 2 s en detectar un cambio de hablante, así que puede cortar el inicio de una frase o dejar pasar el final de otra. Al empezar con muestras largas tarda entre 8 y 12 s porque mejora la matrícula con DPDFNet.

### Interfaz

La interfaz está en `ui/openkrisp.slint` y `src/bin/openkrisp-ui.rs` (Slint 1.19 con winit y femtovg, con renderizado por software como respaldo). Tiene botón de encendido, medidores, selector de motor (DPDFNet8 o DFN3), selector de micrófono de PipeWire con botón de icono para actualizar (a la izquierda de "+"), pestaña "Mejoras de voz" (Ganancia -12..+50 dB, Cuerpo/Claridad/Aire ±6 dB, Compresión 0-100 %, Limitador -1 dBFS, Restablecer) y, en Linux, pestaña "Filtro de voz" para añadir WAV con kdialog/zenity o grabar 8 s con pw-record. También tiene avisos flotantes y bandeja del sistema.

La interfaz es la misma que en Windows: cabecera con botón "?" de ayuda (latencias y explicación de los controles), **Modo GPU** a la derecha de MOTOR, selector de motor con píldoras unificadas, selector de micrófono con **favoritos** (botón "+" abre la lista completa con nombres completos y, si hay duplicados, numerados; la estrella fija el micro en la barra y lo usa; se guarda en `ui.json`), barra de "Escucharse" en la fila del micrófono, pie con versión y actualizador, y sin contador de tiempo al aire. En Linux se mantiene además visible la pestaña "Filtro de voz".

En Linux el **Modo GPU** usa DPDFNet8 con el proveedor **OpenVINO** de ONNX Runtime (GPU Intel; requiere las libs de `runtime/linux-x86_64/`). Si la GPU o el modelo no son compatibles (por ejemplo, el plugin GPU de OpenVINO puede rechazar las capas GRU de DPDFNet), el daemon avisa y vuelve automáticamente a DPDFNet en CPU: el interruptor se apaga solo y se puede seguir usando. El actualizador de Linux consulta el mismo GitHub Releases que Windows; si hay versión nueva abre la página de la release en el navegador (no instala en silencio).

Los cambios de Mejoras se aplican en vivo con `set_fx`. El motor y el micrófono se pueden cambiar también en vivo con el micrófono encendido, tanto en Windows como en Linux: la app reinicia el audio por dentro con una pausa breve mientras carga el motor nuevo.

"Escucharse" está en la fila del micrófono. Funciona con el motor encendido (se oye la salida procesada: DPDFNet + Mejoras + filtro de voz) y con el motor apagado (se oye el micro crudo, lo mismo que recibe el micro virtual). Sigue activo al apagar el motor: pasa a monitorear el micro crudo, y se puede activar o apagar en vivo en ambos estados. En Linux el monitoreo directo usa `pw-loopback` nativo (sin cortes ni retardo artificial); con el motor encendido se monitorea la salida procesada. Al abrir la app siempre empieza apagado. El daemon lo controla con `set_monitor`. Conviene usar auriculares para evitar el acople.

La configuración de la interfaz está en `~/.config/openkrisp/ui.json` y las muestras grabadas en `~/.config/openkrisp/samples/`.

Con DPDFNet8 hace falta un perfil de energía `balanced` o `performance`; en `power-saver` el CPU baja a ~1.3 GHz, el worker no llega al tiempo real y PipeWire corta el audio. Con `powerprofilesctl set balanced` (o `performance`) se soluciona, o se puede usar DFN3 mientras tanto.

### Compilar y lanzar

```bash
source scripts/env.sh
cargo build --release --bin openkrisp --bin openkrisp-ui --bin openkrisp-dpdf-worker --bin openkrisp-spk-worker
scripts/purrfectmic-ui            # lanzador (compila si falta)
scripts/install-desktop.sh        # entrada de menú y lanzador
```

La UI antigua en PyQt6 (`ui/openkrisp_ui.py`) queda en el repositorio como referencia; el lanzador ya no la usa.

### Herramientas de evaluación

```bash
openkrisp-dsp process --model dfn3 -i entrada.wav -o salida.wav
openkrisp-dsp bench   --model dfn3 -i ruidoso.wav --clean limpio.wav
openkrisp-dsp stream  --model dfn3 < raw_f32le_48k_mono > procesado.raw
```

Con voz `jfk` a 48 kHz y ruido a 5 dB de SNR, el SI-SDR quedó así:

| Mezcla | none | rnnoise | dfn3 |
|---|---:|---:|---:|
| Ruido de sala | 5.0 dB | 7.1 dB | 11.6 dB |
| Ruido rosa | 5.0 dB | 12.5 dB | 14.0 dB |

DFN3 iba a unas 12 veces el tiempo real en un núcleo (0,8 ms por frame de 10 ms) y RNNoise a unas 85 veces. Los audios de la prueba se graban con `scripts/record.sh samples/eval/mi_voz.wav 15`; la carpeta `samples/` no se versiona.

## Estado y pendientes

Lo que falta por comprobar o terminar:

- Probar el audio en Windows con una persona hablando a un micrófono real.
- Empaquetar los binarios y el runtime de Linux.
- Retirar los scripts Python antiguos que ya no usa el daemon.

## Créditos

- VB-CABLE, de VB-Audio (www.vb-cable.com). Es donationware; el paquete se distribuye sin modificar.
- DPDFNet y DeepFilterNet, usados como modelos de reducción de ruido.
- ONNX Runtime, sherpa-onnx y Slint.
- Las fuentes IBM Plex Sans y Space Grotesk están incrustadas en el binario bajo SIL OFL 1.1.
