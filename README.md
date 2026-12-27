# PurrfectMic

Microfono virtual con reduccion de ruido por IA y voz "profesional" para Windows (VB-CABLE) y Linux (PipeWire).

> Nombre visible de la app: **PurrfectMic** (microfono virtual **PurrfectMic Mic**). Los binarios,
> la CLI `openkrisp`, el socket y la carpeta de config conservan el nombre interno anterior para
> no romper configuraciones existentes.

## Estado

- [x] Fase 0: motor DSP offline (DeepFilterNet3 / RNNoise / passthrough), benchmarks.
- [x] Fase 1 (MVP): daemon `openkrisp` con microfono virtual `PurrfectMic Mic`, sin dependencias extra.
- [x] Fase 2 (primer preset): cadena `podcast` en tiempo real (DFN3 + aire + EQ + master a -16.4 LUFS).
- [ ] Fase 2b: mas presets (natural, llamadas) y ajuste fino con muestras reales.
- [ ] Fase 3: sincronia A/V con camara virtual retardada `OpenKrisp Camera`.
- [ ] Fase 4: UI nativa PyQt6 + bandeja.

## Uso

```bash
openkrisp on       # crea PurrfectMic Mic (DPDFNet8), lo deja como micro por defecto
openkrisp status   # estado y tiempo encendido
openkrisp off      # apaga el micro virtual y restaura el micro por defecto
openkrisp quit     # apaga y cierra el daemon
```

Opciones de `on`: `--model dfn3|rnnoise|none`, `--preset podcast|none`, `--source <nombre-nodo>`, `--no-default`.

### Cadena de voz `podcast` (tiempo real)

1. DFN3 denoisa (retardo 30 ms, fase preservada).
2. Crossover Linkwitz-Riley 4o orden a 3 kHz: el camino bajo sale de DFN3; el camino alto
   (aire original, 3-10.5 kHz) pasa por una compuerta que solo abre con voz y suma +5 dB.
3. EQ de mastering calibrada contra Audo.ai: HPF 130 Hz, +5 dB @150, -3 @260, -6.5 @750 (Q 0.55),
   -3 @1.7k, -5 @4.6k, high-shelf -8 dB @3.2k, LP 24 dB/oct @10.5k.
4. Ganancia +7.5 dB y limitador de pico a -1 dBFS. Salida medida: -16.4 LUFS.

Costo: ~0.9 ms por frame de 10 ms en total (DFN3 ~0.8 ms + cadena ~0.1 ms). Sin GPU.
Para solo denoise: `openkrisp on --preset none`.
El daemon escucha en `$XDG_RUNTIME_DIR/openkrisp.sock` (JSON por linea) y registra en
`~/.local/state/openkrisp/daemon.log`.

Pipeline: `pw-cat -r` (micro real) → DPDFNet8 en Rust → `pw-cat -p` → sink de `pw-loopback` → `PurrfectMic Mic`.

## Resultados Fase 0 (jfk 48 kHz + ruido, SNR 5 dB)

| Mezcla | none | rnnoise | dfn3 |
|---|---|---|---|
| Ruido de sala (grabado con el micro del notebook) | 5.0 dB | 7.1 dB | 11.6 dB |
| Ruido rosa | 5.0 dB | 12.5 dB | 14.0 dB |

SI-SDR en dB. Velocidad DFN3: ~12× tiempo real en 1 núcleo (0.8 ms por frame de 10 ms);
RNNoise ~85×. Archivos para escuchar en `samples/eval/`:
`noisy_room_snr5.wav`, `noisy_room_snr5_rnnoise.wav`, `noisy_room_snr5_dfn3.wav`.

## Build

```bash
source scripts/env.sh          # CARGO_HOME y target (configurables por variables de entorno)
cargo build --release
```

El binario queda en `target/release/openkrisp-dsp`.

## Uso (Fase 0)

```bash
openkrisp-dsp process --model dfn3 -i entrada.wav -o salida.wav
openkrisp-dsp bench   --model dfn3 -i ruidoso.wav --clean limpio.wav
openkrisp-dsp stream  --model dfn3 < raw_f32le_48k_mono > procesado.raw
```

## Muestras

`scripts/record.sh samples/eval/mi_voz.wav 15` graba 15 s del microfono actual a 48 kHz mono.
`samples/` no se versiona (audios personales y resultados de prueba).

## Motor en vivo por defecto: DPDFNet8 48 kHz HR (causal, ~40 ms)

`openkrisp on` usa por defecto el motor `dpdf`, 100 % Rust en tiempo de ejecucion:
- `src/dpdf.rs` + `src/bin/openkrisp-dpdf-worker.rs`: DPDFNet 48 kHz HR (`dpdfnet8_48khz_hr`)
  con `ort` (ONNX Runtime CPU, 2 hilos) y ventana Vorbis de 960 muestras; replica exacta de
  `dpdfnet.StreamEnhancer` (corr 1.000000, SNR 134.5 dB, maxdiff 0.000000 contra Python).
- Latencia ~40 ms (sin ventanas de 1 s); arranque ~1 s. RTF ~0.40 en este i7
  (`--model dpdfnet2_48khz_hr` es mas liviano).
- La lib de ONNX Runtime se carga desde `runtime/linux-x86_64/libonnxruntime.so.1.32.0`.

## Motores disponibles

- `dpdf` (por defecto): DPDFNet8 en Rust; `--model dpdfnet8_48khz_hr` o `dpdfnet2_48khz_hr`.
- `dsp`: DFN3 + cadena de voz (`src/denoise.rs`, `src/enhance.rs`), baja latencia (~40 ms).
- **MossFormer2 retirado**: se eliminaron `tools/mossformer` y el modelo
  `models/mossformer2-se-48k`; el daemon rechaza `--engine moss` (usa DPDFNet8).
- Descartados por calidad: GigaEdge Enhance (ruido/retumbe, peor timbre), Resemble Enhance
  (re-sintesis robotica), MossFormer2 + masters agresivos o inyeccion de agudos del original
  (amplificaban artefactos/ruido).

### Uso actual

```bash
openkrisp on                                      # DPDFNet8 48 kHz (~40 ms)
openkrisp on --model dpdfnet2_48khz_hr            # DPDFNet2 (mas liviano, casi igual)
openkrisp on --engine dsp --model dfn3 --preset none  # DFN3 (~40 ms, respaldo)
openkrisp status | off | quit
```

### Pendiente

- Filtro de hablante en Rust: hecho (`openkrisp-spk-worker`, ver abajo).
- Camara virtual retardada (ya no critica: DPDFNet agrega solo ~40 ms).
- Portar la UI Slint y el motor a Windows/WASAPI.

## Filtro de hablante (huella de voz, experimental)

```bash
./scripts/record.sh samples/yo.wav 8   # 5-10 s de la voz a detectar, desde el mismo micro
openkrisp on --voice samples/yo.wav --voice-mode exclude   # silencia esa voz
openkrisp on --voice samples/yo.wav --voice-mode only      # deja pasar solo esa voz
openkrisp on --voice a.wav --voice b.wav --voice-mode exclude --voice-threshold 0.6
```

- Cadena: captura -> DPDFNet8 (Rust) -> `openkrisp-spk-worker` (Rust) -> salida. El filtro
  clasifica la salida ya limpia de DPDFNet (la matricula se mejora con el mismo DPDFNet al arrancar).
- Modelo: 3D-Speaker ERes2Net via C API de sherpa-onnx cargada dinamicamente con `libloading`
  (`runtime/linux-x86_64/libsherpa-onnx-c-api.so` + `libonnxruntime.so`), 16 kHz, ventanas
  moviles de 2 s cada 0,5 s; remuestreo polyphase Kaiser(5) identico a scipy; umbral adaptativo =
  mediana de similitud de la matricula - 0,07 (limites 0,52-0,70) u override.
- Compuerta con rampa exponencial (20 ms abrir / 120 ms cerrar) y 0,4 s de lookahead.
- Paridad con la version Python anterior: mismos scores (2 decimales), mismas transiciones y
  salida con correlacion 1.0 / maxdiff 6e-8; ya no se ejecuta Python en el daemon.
- Limitaciones: pensado para turnos sin voces encimadas; la deteccion de cambio de hablante tarda
  ~1-2 s (puede filtrar el inicio de una frase o dejar pasar el final de otra); arranque con filtro
  de ~8-12 s con muestras largas (mejora DPDFNet de la matricula incluida).

## UI anterior (PyQt6, legado)

> Ya no la usa el lanzador; se conserva como referencia.

```bash
./scripts/install-desktop.sh   # crea ~/.local/bin/openkrisp-ui y la entrada de menu
purrfectmic-ui                 # tambien aparece como "PurrfectMic" en el menu de apps
openkrisp-ui --minimized       # arranca solo en la bandeja
```

- Ventana `ui/openkrisp_ui.py`: encender/apagar, motor (DPDFNet8, DPDFNet2, DFN3, Bypass),
  microfono de PipeWire, filtro de voz (añadir WAV o grabar muestra de 8 s, modo
  excluir / solo esa voz, umbral automatico o manual), medidores de entrada/salida en vivo,
  autostart e icono en bandeja (Mostrar / Encender-Apagar / Salir; cerrar oculta a bandeja).
- El daemon expone `level_in` y `level_out` (RMS) en el estado; la UI los pide cada ~0.45 s.
- Config de la UI en `~/.config/openkrisp/ui.json`; el autostart crea
  `~/.config/autostart/openkrisp.desktop` ejecutando `openkrisp-ui --minimized`.
- Los ajustes se bloquean mientras PurrfectMic esta encendido: apagar para cambiarlos.

## Version Windows nativa (Rust + Slint)

La app nueva corre en Windows como un unico `PurrfectMic.exe` (UI Slint + motor en el mismo
proceso, sin daemon ni Python):

- **Audio**: captura con `cpal`/WASAPI (CPAL 0.18) desde el microfono real elegido, remuestreo
  continuo a 48 kHz mono y salida procesada al endpoint de salida **`PurrfectMic`**. El
  microfono virtual es **VB-CABLE** (VB-Audio Virtual Cable, firmado por Microsoft) con sus
  endpoints renombrados a **`PurrfectMic`** (salida) y **`PurrfectMic Mic`** (entrada): en
  Windows se ven como `PurrfectMic (PurrfectMic Virtual Audio)` y
  `PurrfectMic Mic (PurrfectMic Virtual Audio)` (tambien se renombra el adaptador a
  "PurrfectMic Virtual Audio"; el driver de VB-CABLE sigue siendo el original firmado). La
  app busca primero cualquier salida que
  contenga `purrfectmic`, oculta los endpoints virtuales de la lista de micros y nunca los usa
  como micro real ni como salida de "Escucharse" (`is_virtual_endpoint`). "Escucharse" usa la
  salida real por defecto (voces procesadas con el micro encendido; micro directo si esta
  apagado).
- **VB-CABLE + renombrado**: `windows/vbcable/` (`fetch-vbcable.ps1`,
  `install-vbcable.ps1`, `rename-endpoints.ps1`, `restore-endpoints.ps1`). El instalador
  descarga/incluye el paquete oficial de VB-CABLE sin modificar, lo instala en silencio
  conservando las salidas/micros predeterminados, renombra los endpoints en el registro
  (`MMDevices\Audio\<flujo>\<guid>\Properties`, `PKEY_Device_DeviceDesc`) y al desinstalar
  restaura `CABLE Input` / `CABLE Output`. No requiere Secure Boot desactivado ni
  `testsigning`. VB-CABLE es donationware de VB-Audio (origen www.vb-cable.com).
- **Procesado**: DPDFNet8 48 kHz (ONNX Runtime 1.32 via `ort`), DFN3, Mejoras de voz y filtro
  de voz ERes2Net (sherpa-onnx 2.0.4 C API) en hilo propio; motor y UI viven en
  `src/win_engine.rs` + `src/bin/openkrisp-ui.rs` (modo `#[cfg(windows)]`).
- **UI de produccion en Windows**: pestana **Mejoras de voz** con Ganancia -12..+50 dB (para
  microfonos muy bajos; el limitador de -1 dBFS protege la salida), Cuerpo/Claridad/Aire
  +-6 dB, Compresion 0-100 %, Limitador y Restablecer. Los cambios de FX se aplican en vivo;
  el motor (DPDFNet8/DFN3) y el microfono tambien se pueden cambiar con el microfono
  encendido (se reinicia el pipeline en caliente: pausa breve mientras carga el motor). La
  pestana **Filtro de voz** esta oculta en la build de produccion de Windows
  (`SHOW_VOICE_FILTER=false`; el codigo del filtro sigue en el motor/daemon de Linux).
- **Actualizador** (solo Windows): pie de ventana con `v0.4.4` e icono de actualizacion (el
  texto solo aparece al pasar el raton o mientras trabaja; punto accent si hay version nueva);
  comprobacion automatica al arrancar. El script `windows/updater/updater.ps1` (incrustado
  en el exe) consulta por defecto la ultima release de GitHub del repo o un manifiesto JSON
  (`update_url` en `ui.json` o `PURRFECTMIC_UPDATE_URL`), compara versiones, descarga el
  instalador, verifica SHA-256 si el origen lo aporta, lo ejecuta en silencio y reabre la
  app. Requiere que el repo/release sea accesible publicamente (o servir un manifiesto).
- **Recursos**: `runtime/win-x86_64/` (ONNX Runtime, VC++ runtime y sherpa-onnx),
  modelos en `models/` y fuentes IBM Plex Sans / Space Grotesk incrustadas en el binario.
- **Config**: `%APPDATA%\PurrfectMic\ui.json` y muestras en
  `%APPDATA%\PurrfectMic\samples\`.
- **Construir desde Linux** (requiere `rustup target add x86_64-pc-windows-gnu`, mingw,
  modelos en `windows/models/`, Wine + Inno Setup en `.wine-openkrisp`):
  `bash scripts/build-windows.sh` (descarga VB-CABLE si falta en `winbuild/vbcable`).
- **Construir en Windows nativo** (Rust MSVC + Inno Setup; `build.rs` usa `rc.exe` en MSVC):
  `cargo build --release --bin openkrisp-ui` (desde un entorno de Visual Studio),
  `powershell -File windows\vbcable\fetch-vbcable.ps1`, copiar el exe a
  `winbuild\purrfectmic\PurrfectMic.exe` junto a `runtime\win-x86_64\*.dll` y
  `windows\models\*.onnx`, y compilar `windows\installer\PurrfectMicSetup.iss` con `ISCC.exe`.
- **Artefactos**: `dist_windows/PurrfectMicSetup.exe` (instalador Inno Setup con
  `PurrfectMic.exe`, modelos, runtime, VB-CABLE oficial y scripts de renombrado).
- **Verificado en Windows 11 build 26300 (27/12/2026)**: compilacion nativa de la app
  (Rust 1.101 MSVC); instalador 0.4.4 generado y probado (instalacion silenciosa, renombrado
  de endpoints, desinstalacion que restaura nombres y conserva los predeterminados);
  `examples/win_smoke.rs` (`loop`, `engine`, `switch`, `e2e` con voz TTS) confirma el bucle de
  audio, la deteccion `PurrfectMic`/`PurrfectMic Mic`, el motor DPDFNet8 entregando audio en
  el endpoint renombrado y el cambio de motor en caliente; en la app instalada se probaron
  con la UI real: encender/apagar, cambio DPDFNet8 <-> DFN3 en vivo, cambio de microfono en
  vivo, Restablecer FX en vivo, Ganancia hasta +50 dB, pestana Filtro de voz oculta y el
  actualizador (auto-comprobacion contra un manifiesto local -> "Actualizar a v0.4.4" ->
  descarga -> SHA-256 -> cierre de la app -> instalacion silenciosa -> reapertura).
  **Pendiente**: prueba de audio real con un micro fisico hablando (el test `engine` sin voz
  da salida ~0, como es esperable) y publicar las releases para que el actualizador por
  defecto (GitHub) funcione sin `update_url`.

## Version Windows legacy Python/PyQt6 (prueba)

Carpeta `windows/`: motor WASAPI (sounddevice/PortAudio) + DPDFNet ONNX en un proceso,
UI PyQt6 + bandeja y guia `windows/LEEME_WINDOWS.md`. Usa VB-CABLE como microfono virtual
(Windows no trae uno nativo). Paquete listo para copiar en `~/Escritorio/OpenKrisp-Windows/`
y `.zip`. No se pudo ejecutar en Windows desde este Linux; los scripts estan compilados y
la UI probada con un motor simulado.

### Ejecutable Windows

`dist_windows/OpenKrisp.exe` (~221 MB, onefile): no requiere instalar Python; lleva dentro
Python, Qt, DPDFNet8/2 y ERes2Net. Solo necesita VB-CABLE en Windows. Compilado con
PyInstaller bajo Wine; UI verificada arrancando en Wine (config/dispositivos), pendiente de
prueba en Windows real. `~/Escritorio/OpenKrisp.exe` es un symlink a ese archivo.

## Instalador Windows

`dist_windows/OpenKrispSetup.exe` (~223 MB): instalador Inno Setup que incluye OpenKrisp.exe
(con monitoreo opcional, desactivado por defecto) y el paquete VB-CABLE, que instala en
silencio como adaptador de audio virtual. `dist_windows/OpenKrisp.exe` queda como portable.
`~/Escritorio/OpenKrispSetup.exe` apunta al instalador.

### Mejoras de voz en Windows

Grupo "Mejoras" en la UI: Ganancia +-12 dB, Cuerpo/Claridad/Aire +-6 dB (180 Hz / 3,2 kHz /
8,5 kHz), Compresion 0-100 % (hasta 4:1, umbral -18 dB), Limitador -1 dBFS y Restablecer.
Todo neutro por defecto; se guarda en la config. El monitoreo ("Escucharme") es opcional y
desactivado por defecto. Implementado en `windows/openkrisp_win_engine.py` (clase Enhancement).

### Mejoras de voz (ganancia, EQ, compresion, limitador)

En la UI Windows, grupo "Mejoras" (todo neutro por defecto): Ganancia -12..+12 dB, Cuerpo
~180 Hz +-6 dB, Claridad ~3,2 kHz +-6 dB, Aire ~8,5 kHz +-6 dB, Compresion 0..100 %
(100 = 4:1, umbral -18 dB), Limitador -1 dBFS (activo) y boton Restablecer. Se guarda en
config; bloqueado mientras esta encendido; no aplica en Bypass. Implementado en
`windows/openkrisp_win_engine.py` (clase Enhancement con biquads RBJ + limitador).
Exe e instalador regenerados (dist_windows/OpenKrisp.exe y OpenKrispSetup.exe).

## UI nativa en Rust + Slint (Linux)

![PurrfectMic UI](assets/ui.png)

- `ui/openkrisp.slint` + `src/bin/openkrisp-ui.rs` + `build.rs`: interfaz de escritorio
  **PurrfectMic** (diseno plano oscuro aprobado, 440x708, ventana sin marco con cabecera propia
  arrastrable/minimizar/cerrar, controles segmentados y sliders planos), compilada a Rust con
  Slint 1.19 (winit + femtovg, respaldo software).
- Incluye: boton de encendido con estado, medidores Entrada/Salida en vivo,
  selector de motor (DPDFNet8, DFN3), chips de microfono PipeWire con boton
  Actualizar, pestana **Mejoras de voz** (Ganancia -12..+50 dB, Cuerpo/Claridad/Aire +-6 dB,
  Compresion 0-100 %, Limitador -1 dBFS, Restablecer) y pestana **Filtro de voz** en Linux
  (modo Desactivado/Excluir/Solo esa voz, lista de muestras, Anadir WAV con kdialog/zenity o
  Grabar 8 s con pw-record). Avisos flotantes y bandeja del sistema (SystemTrayIcon).
- Los cambios de mejoras se aplican **en vivo** mientras el microfono esta encendido
  (comando `set_fx` al daemon, con debounce). En Linux el motor y el microfono se bloquean
  mientras esta activo; en Windows (build de produccion) se cambian en vivo reiniciando el
  pipeline y la pestana de filtro de voz no se muestra.
- Config en `~/.config/openkrisp/ui.json` (compatible con claves de la UI anterior); muestras
  grabadas en `~/.config/openkrisp/samples/`.
- **Escucharse** (switch en la fila MICRÓFONO, siempre disponible aunque el micrófono virtual
  esté apagado): encendido monitorea la salida procesada (DPDFNet + Mejoras + filtro de voz);
  apagado monitorea el micrófono directo sin procesar, para comparar A/B antes/después. Se
  guarda en `ui.json` (`monitor_enabled`) y el daemon lo controla con `set_monitor`
  (`monitor` en `start`/`status`). Usa auriculares para evitar acople. Con el micro apagado
  el monitoreo es directo con `pw-loopback` nativo (latencia minima de PipeWire, sin retardo
  artificial). Con el micro encendido se monitorea la salida procesada (DPDFNet + FX).
- **Arreglo de audio robotico (pw-cat + stdin)**: `pw-cat -p` en modo raw leyendo de un pipe
  rellenaba con ceros 1 de cada 4 bloques cuando el pipe llegaba incompleto (glitches cada
  ~21 ms, audibles como robotico en monitoreo y en el micro virtual). La reproduccion procesada
  ahora usa un flujo WAV por stdin (libsndfile) y un colchon inicial de 8 KB en `WavWriter`
  para que `pw-cat` nunca haga lecturas cortas; el monitoreo directo usa `pw-loopback`.
- **Rendimiento / sonido robótico o entrecortado**: DPDFNet8 necesita ~0.4x tiempo real; con
  el perfil de energía de Kubuntu en **Ahorro (power-saver)** el CPU queda limitado (~1.3 GHz),
  el worker baja a ~1.3x tiempo real y PipeWire recorta audio (suena robótico). Usa
  `powerprofilesctl set balanced` (o `performance`) o el motor DFN3 mientras estés en ahorro.
- Compilar y abrir: `source scripts/env.sh && cargo build --release --bin openkrisp
  --bin openkrisp-ui --bin openkrisp-dpdf-worker --bin openkrisp-spk-worker` y luego
  `scripts/purrfectmic-ui` (el lanzador compila si falta; `scripts/openkrisp-ui` queda como alias).
- Menú de escritorio: `scripts/install-desktop.sh` instala `purrfectmic.desktop` (Nombre
  **PurrfectMic**) y el lanzador `~/.local/bin/purrfectmic-ui`; `~/.local/bin/openkrisp-ui`
  se mantiene como alias. Iconos nuevos de la marca Purr P en `assets/purrfectmic.svg`
  / `assets/purrfectmic.png` (app y ventana) y `assets/purrfectmic-mark.png` (cabecera y
  bandeja). La ventana fija `xdg_app_id = purrfectmic` y el lanzador declara
  `StartupWMClass=purrfectmic` para que la barra de tareas de KDE/Wayland asocie el icono.
  La UI PyQt6 `ui/openkrisp_ui.py` queda como version legada.

## Migracion a Rust (en curso)

- `src/dpdf.rs`: DPDFNet 48 kHz HR streaming en Rust puro (Vorbis window/realfft) + ONNX Runtime
  via crate `ort` (2.0.0-rc.15, load-dynamic). Replica exacta de `dpdfnet.StreamEnhancer`.
- Binario de prueba: `target/release/dpdf-rs-test --model windows/models/dpdfnet8_48khz_hr.onnx
  --ort-lib <libonnxruntime.so> --input wav --output wav [--compare ref.wav] [--threads N]`.
- Verificado sobre `samples/eval/noisy_pink_snr5.wav` (22 s) contra la salida Python:
  correlacion 1.000000, SNR 133.9 dB vs referencia, maxdiff 0.000000.
- Rendimiento (i7-1165G7): RTF ~0.396 (2,5x tiempo real), RSS pico ~83 MB en Rust vs ~110 MB
  en el script Python; la CPU es casi igual porque la inferencia ONNX Runtime domina.
- `src/fx.rs` + `src/bin/openkrisp-fx.rs`: mejoras de voz (biquads RBJ, compresor, limitador,
  ganancia) portadas a Rust; el daemon las aplica en una etapa propia del pipeline (`fx_shared`
  con `Mutex<Enhancement>`, editable con `{"cmd":"set_fx","fx":{...}}`). Ganancia +6 dB y
  limitador verificados contra el worker `openkrisp-fx`; `start`/medidores/`set_fx` en vivo
  probados con el daemon real y PipeWire (dsp y dpdf).
- `src/bin/openkrisp-dpdf-worker.rs`: worker de streaming DPDFNet en Rust puro (stdin/stdout
  f32le) con ONNX Runtime local (`runtime/linux-x86_64/`). El daemon ya no tiene fallback Python.
  Verificado contra la referencia Python en 2 s: corr 1.000000, SNR 134.5 dB, maxdiff 0.000000.
  Prueba real con daemon + PipeWire: arranque ~1 s, niveles activos, `set_fx` en vivo, parada
  limpia; log `[dpdf-rust] ... READY`.
- `src/speaker.rs` + `src/bin/openkrisp-spk-worker.rs`: filtro de hablante ERes2Net en Rust
  (FFI dinamica contra `libsherpa-onnx-c-api.so` de `runtime/linux-x86_64/`). Remuestreo
  polyphase, fbank/embeddings, umbral adaptativo y compuerta portados desde `spk_gate.py`.
  Verificado contra Python (mismos scores y transiciones, salida corr 1.0) y end-to-end con
  daemon + PipeWire: `[spk-gate] ... READY` y `[dpdf-rust] ... READY`, sin procesos Python.
- `runtime/linux-x86_64/`: librerias nativas necesarias (`libsherpa-onnx-c-api.so`,
  `libonnxruntime.so`, `libonnxruntime.so.1.32.0`) copiadas fuera del venv de Python.
- UI Slint integrada al daemon (seccion anterior).
- **Runtime activo 100 % Rust** (UI + daemon + DPDFNet + FX + filtro de voz). Python queda solo
  en scripts legados/herramientas de evaluacion; ya no se lanza ningun proceso Python.
- Windows: port nativo Rust + Slint con WASAPI (`cpal`) y empaquetado en
  `dist_windows/PurrfectMicSetup.exe`; ver seccion "Version Windows nativa".
- Pendiente: probar audio real en Windows con VB-CABLE, retirar los scripts Python legados y
  empaquetar binarios + runtime para Linux.
