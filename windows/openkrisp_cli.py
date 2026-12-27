#!/usr/bin/env python3
"""CLI de OpenKrisp para Windows (diagnostico y prueba sin UI)."""
import argparse
import signal
import sys
import time

import openkrisp_win_engine as E


def print_devices():
    ins, outs = E.list_audio_devices()
    print("== Entradas (microfonos) ==")
    if not ins:
        print("  (ninguna)")
    for d in ins:
        print("  [%d] %s  <%s>" % (d["index"], d["name"], d["hostapi"]))
    print("  por defecto: [%d]" % E.default_input_index(ins))
    print("== Salidas ==")
    if not outs:
        print("  (ninguna)")
    for d in outs:
        virtual = " [VIRTUAL]" if E.VIRTUAL_RE.search(d["name"]) else ""
        print("  [%d] %s  <%s>%s" % (d["index"], d["name"], d["hostapi"], virtual))
    v = E.find_virtual_output(outs)
    print("  virtual detectada: %s" % (v["name"] if v else "ninguna (instala VB-CABLE)"))
    print("  por defecto: [%d]" % E.default_output_index(outs))
    return ins, outs


def main():
    ap = argparse.ArgumentParser(description="OpenKrisp para Windows (linea de comandos)")
    ap.add_argument("--list", action="store_true", help="listar dispositivos de audio y salir")
    ap.add_argument("--input", help="indice o parte del nombre del microfono")
    ap.add_argument("--output", help="indice o parte del nombre de salida (ej. CABLE Input)")
    ap.add_argument("--model", default="dpdfnet8_48khz_hr", choices=["dpdfnet8_48khz_hr", "dpdfnet2_48khz_hr"])
    ap.add_argument("--bypass", action="store_true", help="pasar el micro sin procesar")
    ap.add_argument("--voice", nargs="*", default=[], help="WAV(s) de la voz a detectar")
    ap.add_argument("--voice-mode", default="exclude", choices=["exclude", "only"])
    ap.add_argument("--voice-threshold", type=float, default=None)
    ap.add_argument("--seconds", type=float, default=0, help="detener tras N segundos (0 = hasta Ctrl+C)")
    a = ap.parse_args()

    ins, outs = print_devices()
    if a.list:
        return 0
    in_idx = E.resolve_device(a.input, ins, E.default_input_index(ins))
    vout = E.find_virtual_output(outs)
    out_idx = E.resolve_device(a.output, outs, vout["index"] if vout else E.default_output_index(outs))
    if in_idx is None or out_idx is None:
        print("ERROR: no hay microfono o salida disponible")
        return 1
    in_name = next((d["name"] for d in ins if d["index"] == in_idx), str(in_idx))
    out_name = next((d["name"] for d in outs if d["index"] == out_idx), str(out_idx))
    print("== Configuracion ==")
    print("  entrada: [%d] %s" % (in_idx, in_name))
    print("  salida : [%d] %s" % (out_idx, out_name))
    if not E.VIRTUAL_RE.search(out_name):
        print("  AVISO: la salida no parece un cable virtual (VB-CABLE). Las apps no veran un micro nuevo.")
    print("  motor  : %s" % ("Bypass" if a.bypass else a.model))
    if a.voice:
        print("  filtro : %s (%d muestra(s))" % (a.voice_mode, len(a.voice)))
    print("  Ctrl+C para terminar")

    eng = E.Engine()
    cfg = {
        "input_index": in_idx, "output_index": out_idx, "model": a.model, "bypass": a.bypass,
        "voice_files": a.voice, "voice_mode": a.voice_mode, "voice_threshold": a.voice_threshold,
    }
    t0 = time.time()
    eng.start_async(cfg)
    while eng.state == "starting" and time.time() - t0 < 60:
        time.sleep(0.1)
    st = eng.status()
    if st["state"] != "running":
        print("ERROR al iniciar: %s" % (st.get("error") or "desconocido"))
        return 1
    print("OpenKrisp encendido")
    t0 = time.time()
    try:
        last = 0.0
        while True:
            time.sleep(0.25)
            now = time.time()
            if a.seconds and now - t0 >= a.seconds:
                break
            if now - last >= 1.0:
                last = now
                st = eng.status()
                if st["state"] != "running":
                    print("Se detuvo: %s" % (st.get("error") or st["state"]))
                    break
                import math
                def db(x):
                    return 20 * math.log10(max(x, 1e-6))
                print("  %.0fs  in %.1f dBFS  out %.1f dBFS" % (now - t0, db(st["level_in"]), db(st["level_out"])))
    except KeyboardInterrupt:
        print("\nDeteniendo...")
    finally:
        eng.stop_and_wait()
    print("OpenKrisp apagado")
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGINT, signal.default_int_handler)
    sys.exit(main())
