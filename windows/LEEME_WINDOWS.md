# OpenKrisp para Windows (prueba)

## Instalador y ejecutable ya compilados

- **`OpenKrispSetup.exe`** (~223 MB, recomendado): instalador que lleva dentro `OpenKrisp.exe`,
  los accesos directos y el **driver VB-CABLE** (paquete oficial sin modificar). Pide admin,
  instala VB-CABLE en silencio y deja listo el adaptador virtual. No hace falta Python ni
  `instalar.bat`.
- **`OpenKrisp.exe`** (~221 MB, onefile): version portable; requiere VB-CABLE ya instalado.
- Opcion **"Escucharme (monitoreo)"** en la UI: desactivada por defecto (no te oyes a ti mismo;
  solo se envia al microfono virtual). Si la marcas, eliges altavoces/audifonos de monitoreo.
- Los ejecutables no estan firmados: SmartScreen puede avisar.
- Compilados con Wine + Python 3.12.10 + PyInstaller 6.22.3; instalador con Inno Setup 6.7.4.
  Probado bajo Wine (arranque de UI, instalacion silenciosa); pendiente de probar en Windows real.

### Mejoras de voz (opcionales)

En la UI, grupo **Mejoras** (por defecto todo neutro: misma senal que DPDFNet solo):
- **Ganancia** (-12..+12 dB), **Cuerpo** (~180 Hz, +-6 dB), **Claridad** (~3,2 kHz, +-6 dB),
  **Aire** (~8,5 kHz, +-6 dB), **Compresion** (0..100 %; 100 = 4:1, umbral -18 dB),
  **Limitador** a -1 dBFS (activo por defecto). Boton **Restablecer**.
- Se aplican despues de DPDFNet y del filtro de voz; se guardan en la config y se bloquean
  mientras OpenKrisp esta encendido. En Bypass no se aplican.
- **Monitoreo ("Escucharme")** desactivado por defecto; solo si lo marcas se oye la voz
  procesada en el dispositivo elegido.

## Instalacion y uso

1. Copia esta carpeta completa a Windows (por ejemplo `C:\OpenKrisp-Windows`).
2. Doble clic en `instalar.bat`. Crea `.venv-win`, instala dependencias y descarga los modelos
   (DPDFNet8/2 y huella de voz, ~60 MB; necesita internet).
3. Doble clic en `iniciar_ui.bat` (sin consola) o `iniciar_ui_debug.bat` (con consola, para ver errores).
4. En la ventana de OpenKrisp:
   - **Motor**: DPDFNet8 48 kHz (recomendado), DPDFNet2 o Bypass.
   - **Microfono**: tu micro real.
   - **Salida**: `CABLE Input (VB-Audio Virtual Cable)` (se autoelige si esta instalado).
   - **Filtro de voz** (opcional): Añadir WAV o Grabar muestra (8 s) de la voz a detectar;
     modo Excluir esa voz o Dejar solo esa voz; umbral automatico o manual.
   - Pulsa **Encender**.
5. En Discord / Zoom / Meet / OBS elige **`CABLE Output (VB-Audio Virtual Cable)`** como microfono.
   En OBS tambien puedes elegir `CABLE Output` como dispositivo de entrada de audio.

Prueba por consola: `listar_dispositivos.bat` lista los dispositivos; `iniciar_cli.bat --help`
muestra las opciones (por ejemplo `--output "CABLE Input" --model dpdfnet8_48khz_hr`).

## Notas y limitaciones

- Latencia esperada sin filtro: ~40 ms de DPDFNet + buffers WASAPI (aprox. 80-120 ms en total).
- Con filtro de voz, el cambio de hablante tarda ~1-2 s (igual que en Linux); es para turnos
  sin voces encimadas. La primera vez que se enciende con filtro tarda ~10 s porque mejora la
  muestra con DPDFNet antes de calcular la huella.
- Cerrar la ventana la oculta en la bandeja; "Salir" cierra la app. "Iniciar con Windows" usa
  el registro (HKCU\Software\Microsoft\Windows\CurrentVersion\Run).
- `crear_exe.bat` (opcional, experimental) genera un `.exe` con PyInstaller; la UI normal ya
  funciona sin empaquetar. No se pudo probar el .exe desde Linux.
- **Importante**: esta version Windows fue escrita y revisada en Linux; no se pudo ejecutar
  aqui con WASAPI real. Si algo falla, ejecuta `iniciar_ui_debug.bat` o `iniciar_cli.bat --list`
  y copia el texto del error para corregirlo.
- Desinstalar: borra la carpeta; si usaste "Iniciar con Windows", desmarca la casilla antes.
