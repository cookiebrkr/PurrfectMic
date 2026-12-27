#!/usr/bin/env python3
"""Descarga los modelos de DPDFNet y de huella de voz (ERes2Net) para Windows."""
import os
import sys
from pathlib import Path


def main():
    here = Path(__file__).resolve().parent
    try:
        import dpdfnet
    except Exception as e:
        print("ERROR: dpdfnet no esta instalado:", e)
        return 1
    for m in ("dpdfnet8_48khz_hr", "dpdfnet2_48khz_hr"):
        try:
            dpdfnet.download(m)
            print("Modelo DPDFNet listo:", m)
        except Exception as e:
            print("ERROR descargando %s: %s" % (m, e))
            return 1
    models = here / "models"
    models.mkdir(exist_ok=True)
    target = models / "3dspeaker_eres2net_base.onnx"
    url = ("https://github.com/k2-fsa/sherpa-onnx/releases/download/"
           "speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx")
    if target.exists() and target.stat().st_size > 30_000_000:
        print("Modelo de huella de voz ya presente")
    else:
        import urllib.request
        tmp = models / "3dspeaker_eres2net_base.onnx.tmp"
        print("Descargando modelo de huella de voz (~38 MB)...")
        try:
            urllib.request.urlretrieve(url, tmp)
            os.replace(tmp, target)
        except Exception as e:
            print("ERROR descargando huella de voz:", e)
            try:
                tmp.unlink()
            except OSError:
                pass
            return 1
        print("Huella de voz lista")
    print("Modelos listos en", models)
    return 0


if __name__ == "__main__":
    sys.exit(main())
