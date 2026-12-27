#!/usr/bin/env python3
"""OpenKrisp para Windows: UI nativa PyQt6 + bandeja sobre WASAPI (sounddevice) y DPDFNet."""
import json
import math
import os
import sys
import threading
import time
from datetime import datetime
from pathlib import Path

from PyQt6.QtCore import Qt, QTimer, pyqtSignal, QObject
from PyQt6.QtGui import QAction, QBrush, QColor, QIcon, QLinearGradient, QPainter, QPainterPath, QPen, QPixmap
from PyQt6.QtWidgets import (
    QApplication, QCheckBox, QComboBox, QDoubleSpinBox, QFileDialog, QFormLayout, QGridLayout,
    QGroupBox, QHBoxLayout, QLabel, QListWidget, QMainWindow, QMenu, QPushButton, QProgressBar,
    QSizePolicy, QSystemTrayIcon, QVBoxLayout, QWidget,
)

from openkrisp_win_engine import (
    Engine, ENGINES, list_audio_devices, default_input_index, default_output_index,
    find_virtual_output, VIRTUAL_RE, record_sample,
)

APP_NAME = "OpenKrisp"
CONFIG_DIR = Path(os.environ.get("APPDATA", str(Path.home()))) / "OpenKrisp"
CONFIG_PATH = CONFIG_DIR / "config.json"
VOICES_DIR = CONFIG_DIR / "voces"


def make_icon() -> QIcon:
    icon = QIcon()
    for size in (32, 64, 128):
        pm = QPixmap(size, size)
        pm.fill(Qt.GlobalColor.transparent)
        p = QPainter(pm)
        p.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        grad = QLinearGradient(0, 0, size, size)
        grad.setColorAt(0.0, QColor("#2563eb"))
        grad.setColorAt(1.0, QColor("#06b6d4"))
        p.setBrush(QBrush(grad))
        p.setPen(Qt.PenStyle.NoPen)
        p.drawRoundedRect(2, 2, size - 4, size - 4, size * 0.22, size * 0.22)
        pen = QPen(QColor("#ffffff"))
        pen.setCapStyle(Qt.PenCapStyle.RoundCap)
        pen.setWidthF(max(2.0, size * 0.065))
        p.setPen(pen)
        p.setBrush(QColor("#ffffff"))
        p.drawRoundedRect(int(size * 0.38), int(size * 0.20), int(size * 0.24), int(size * 0.38), size * 0.12, size * 0.12)
        p.setBrush(Qt.BrushStyle.NoBrush)
        path = QPainterPath()
        path.moveTo(size * 0.27, size * 0.46)
        path.lineTo(size * 0.27, size * 0.50)
        path.arcTo(size * 0.27, size * 0.28, size * 0.46, size * 0.44, 180, -180)
        path.lineTo(size * 0.73, size * 0.46)
        p.drawPath(path)
        p.drawLine(int(size * 0.50), int(size * 0.72), int(size * 0.50), int(size * 0.82))
        p.drawLine(int(size * 0.36), int(size * 0.82), int(size * 0.64), int(size * 0.82))
        p.end()
        icon.addPixmap(pm)
    return icon


def _format_uptime(sec):
    h, rem = divmod(int(sec), 3600)
    m, s = divmod(rem, 60)
    return f"{h}:{m:02d}:{s:02d}" if h else f"{m:02d}:{s:02d}"


class MainWindow(QMainWindow):
    record_done = pyqtSignal(bool, str)

    def __init__(self, start_minimized=False):
        super().__init__()
        self.icon = make_icon()
        self.setWindowIcon(self.icon)
        self.setWindowTitle(APP_NAME)
        self.setMinimumWidth(450)
        self.resize(470, 770)

        self.engine = Engine()
        self.devices_in = []
        self.devices_out = []
        self.recording = False
        self._loading = True
        self._really_quit = False
        self._meter_in = 0.0
        self._meter_out = 0.0
        self._last_state = "stopped"
        self._last_error_shown = ""
        self._pending_label = ""
        self.tray = None
        self.record_done.connect(self._on_record_done)

        self._build_ui()
        self._load_config()
        self._loading = False
        self._refresh_devices()
        self._update_enabled()
        self._setup_tray()

        self.timer = QTimer(self)
        self.timer.timeout.connect(self._poll)
        self.timer.start(120)
        self._poll()

        if not start_minimized or not QSystemTrayIcon.isSystemTrayAvailable():
            self.show()

    # ------------------------------------------------------------------- UI
    def _build_ui(self):
        root = QWidget()
        self.setCentralWidget(root)
        lay = QVBoxLayout(root)
        lay.setContentsMargins(18, 16, 18, 16)
        lay.setSpacing(12)

        title = QLabel("OpenKrisp")
        title.setObjectName("title")
        self.status_label = QLabel("Apagado")
        self.status_label.setObjectName("status")
        self.status_label.setWordWrap(True)
        lay.addWidget(title)
        lay.addWidget(self.status_label)

        self.toggle_btn = QPushButton("Encender")
        self.toggle_btn.setObjectName("primary")
        self.toggle_btn.setMinimumHeight(40)
        self.toggle_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.toggle_btn.clicked.connect(self.on_toggle)
        lay.addWidget(self.toggle_btn)

        audio_box = QGroupBox("Audio")
        form = QFormLayout(audio_box)
        form.setContentsMargins(12, 12, 12, 10)
        form.setSpacing(8)
        self.engine_combo = QComboBox()
        for e in ENGINES:
            self.engine_combo.addItem(f"{e['label']} · {e['detail']}", e["key"])
        self.engine_combo.currentIndexChanged.connect(self._on_engine_changed)
        form.addRow("Motor", self.engine_combo)

        in_row = QHBoxLayout()
        in_row.setSpacing(6)
        self.input_combo = QComboBox()
        self.input_combo.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Fixed)
        self.input_combo.currentIndexChanged.connect(self._save_config)
        self.refresh_btn = QPushButton("Actualizar")
        self.refresh_btn.clicked.connect(self._refresh_devices)
        in_row.addWidget(self.input_combo, 1)
        in_row.addWidget(self.refresh_btn)
        form.addRow("Micrófono", in_row)

        self.output_combo = QComboBox()
        self.output_combo.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Fixed)
        self.output_combo.currentIndexChanged.connect(self._on_output_changed)
        form.addRow("Salida", self.output_combo)
        self.output_hint = QLabel("")
        self.output_hint.setWordWrap(True)
        self.output_hint.setObjectName("hint")
        form.addRow("", self.output_hint)

        self.chk_monitor = QCheckBox("Escucharme (monitoreo)")
        self.chk_monitor.setChecked(False)
        self.chk_monitor.setToolTip("Opcional: reproduce tu voz procesada en unos altavoces o audífonos")
        self.chk_monitor.toggled.connect(self._on_monitor_toggled)
        form.addRow("", self.chk_monitor)
        self.monitor_combo = QComboBox()
        self.monitor_combo.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Fixed)
        self.monitor_combo.currentIndexChanged.connect(self._save_config)
        form.addRow("Escuchar en", self.monitor_combo)
        lay.addWidget(audio_box)

        self.fx_box = QGroupBox("Mejoras")
        fx_grid = QGridLayout(self.fx_box)
        fx_grid.setContentsMargins(12, 12, 12, 10)
        fx_grid.setHorizontalSpacing(8)
        fx_grid.setVerticalSpacing(8)

        def make_spin(lo, hi, step, decimals, suffix, tip):
            s = QDoubleSpinBox()
            s.setRange(lo, hi)
            s.setSingleStep(step)
            s.setDecimals(decimals)
            s.setSuffix(suffix)
            s.setToolTip(tip)
            s.setMinimumWidth(72)
            s.valueChanged.connect(self._save_config)
            return s

        self.sp_gain = make_spin(-12, 12, 0.5, 1, " dB", "Ganancia general de salida")
        self.sp_body = make_spin(-6, 6, 0.5, 1, " dB", "Graves / cuerpo (~180 Hz)")
        self.sp_clarity = make_spin(-6, 6, 0.5, 1, " dB", "Presencia / claridad (~3,2 kHz)")
        self.sp_air = make_spin(-6, 6, 0.5, 1, " dB", "Aire / brillo (~8,5 kHz)")
        self.sp_comp = make_spin(0, 100, 5, 0, " %", "Compresion: 0 = apagada; 100 = 4:1 (umbral -18 dB)")
        fx_grid.addWidget(QLabel("Ganancia"), 0, 0)
        fx_grid.addWidget(self.sp_gain, 0, 1)
        fx_grid.addWidget(QLabel("Compresión"), 0, 2)
        fx_grid.addWidget(self.sp_comp, 0, 3)
        fx_grid.addWidget(QLabel("Cuerpo"), 1, 0)
        fx_grid.addWidget(self.sp_body, 1, 1)
        fx_grid.addWidget(QLabel("Claridad"), 1, 2)
        fx_grid.addWidget(self.sp_clarity, 1, 3)
        fx_grid.addWidget(QLabel("Aire"), 2, 0)
        fx_grid.addWidget(self.sp_air, 2, 1)
        self.chk_limiter = QCheckBox("Limitador (-1 dBFS)")
        self.chk_limiter.setChecked(True)
        self.chk_limiter.toggled.connect(self._save_config)
        fx_grid.addWidget(self.chk_limiter, 2, 2)
        self.btn_fx_reset = QPushButton("Restablecer")
        self.btn_fx_reset.setToolTip("Volver a las mejoras neutras (0 dB, sin compresion, limitador activo)")
        self.btn_fx_reset.clicked.connect(self._reset_fx)
        fx_grid.addWidget(self.btn_fx_reset, 2, 3)
        self._fx_widgets = [self.sp_gain, self.sp_body, self.sp_clarity, self.sp_air, self.sp_comp,
                            self.chk_limiter, self.btn_fx_reset]
        lay.addWidget(self.fx_box)

        self.voice_box = QGroupBox("Filtro de voz")
        voice_lay = QVBoxLayout(self.voice_box)
        voice_lay.setContentsMargins(12, 12, 12, 10)
        voice_lay.setSpacing(8)
        mode_row = QHBoxLayout()
        mode_row.addWidget(QLabel("Modo"))
        self.voice_mode = QComboBox()
        self.voice_mode.addItem("Desactivado", "off")
        self.voice_mode.addItem("Excluir esa voz", "exclude")
        self.voice_mode.addItem("Dejar solo esa voz", "only")
        self.voice_mode.currentIndexChanged.connect(self._on_voice_mode_changed)
        mode_row.addWidget(self.voice_mode, 1)
        voice_lay.addLayout(mode_row)
        self.voice_list = QListWidget()
        self.voice_list.setFixedHeight(68)
        voice_lay.addWidget(self.voice_list)

        vbtn = QHBoxLayout()
        vbtn.setSpacing(6)
        self.btn_add_voice = QPushButton("Añadir WAV")
        self.btn_add_voice.clicked.connect(self._add_voice_files)
        self.btn_record = QPushButton("Grabar muestra")
        self.btn_record.setToolTip("Graba 8 segundos de la voz a detectar desde el micrófono elegido")
        self.btn_record.clicked.connect(self._record_sample)
        self.btn_remove_voice = QPushButton("Quitar")
        self.btn_remove_voice.clicked.connect(self._remove_voice_file)
        vbtn.addWidget(self.btn_add_voice)
        vbtn.addWidget(self.btn_record)
        vbtn.addWidget(self.btn_remove_voice)
        voice_lay.addLayout(vbtn)

        thr = QHBoxLayout()
        self.chk_auto_thr = QCheckBox("Umbral automático")
        self.chk_auto_thr.setChecked(True)
        self.chk_auto_thr.toggled.connect(self._on_auto_thr_changed)
        self.spin_thr = QDoubleSpinBox()
        self.spin_thr.setRange(0.30, 0.90)
        self.spin_thr.setSingleStep(0.01)
        self.spin_thr.setDecimals(2)
        self.spin_thr.setValue(0.60)
        self.spin_thr.valueChanged.connect(self._save_config)
        thr.addWidget(self.chk_auto_thr)
        thr.addStretch(1)
        thr.addWidget(QLabel("Umbral"))
        thr.addWidget(self.spin_thr)
        voice_lay.addLayout(thr)
        lay.addWidget(self.voice_box)

        meter_box = QGroupBox("Nivel")
        grid = QGridLayout(meter_box)
        grid.setContentsMargins(12, 10, 12, 10)
        grid.setHorizontalSpacing(10)
        grid.setVerticalSpacing(6)
        grid.addWidget(QLabel("Entrada"), 0, 0)
        self.bar_in = self._make_bar("#38bdf8")
        grid.addWidget(self.bar_in, 0, 1)
        grid.addWidget(QLabel("Salida"), 1, 0)
        self.bar_out = self._make_bar("#34d399")
        grid.addWidget(self.bar_out, 1, 1)
        lay.addWidget(meter_box)

        bottom = QHBoxLayout()
        self.chk_autostart = QCheckBox("Iniciar con Windows")
        self.chk_autostart.toggled.connect(self._on_autostart_changed)
        if os.name != "nt":
            self.chk_autostart.setEnabled(False)
            self.chk_autostart.setToolTip("Solo disponible en Windows")
        bottom.addWidget(self.chk_autostart)
        bottom.addStretch(1)
        self.quit_btn = QPushButton("Salir")
        self.quit_btn.clicked.connect(self._quit_app)
        bottom.addWidget(self.quit_btn)
        lay.addLayout(bottom)
        lay.addStretch(1)

        self.setStyleSheet("""
            QLabel#title { font-size: 20px; font-weight: 600; }
            QLabel#status { color: palette(mid); }
            QLabel#hint { color: palette(mid); }
            QPushButton#primary {
                background-color: #2563eb; color: white; border: none; border-radius: 7px;
                font-weight: 600; padding: 8px 14px;
            }
            QPushButton#primary:hover { background-color: #1d4ed8; }
            QPushButton#primary:disabled { background-color: #64748b; color: #e2e8f0; }
            QGroupBox { font-weight: 600; border: 1px solid palette(midlight); border-radius: 8px;
                        margin-top: 8px; padding-top: 4px; }
            QGroupBox::title { subcontrol-origin: margin; left: 10px; padding: 0 4px; }
        """)

    @staticmethod
    def _make_bar(color):
        bar = QProgressBar()
        bar.setRange(0, 1000)
        bar.setValue(0)
        bar.setTextVisible(False)
        bar.setFixedHeight(10)
        bar.setStyleSheet(
            "QProgressBar { background: rgba(127,127,127,0.22); border: none; border-radius: 5px; }"
            f"QProgressBar::chunk {{ background: {color}; border-radius: 5px; }}"
        )
        return bar

    def _setup_tray(self):
        if not QSystemTrayIcon.isSystemTrayAvailable():
            return
        self.tray = QSystemTrayIcon(self.icon, self)
        self.tray.setToolTip("OpenKrisp · Apagado")
        menu = QMenu()
        act_show = QAction("Mostrar ventana", self)
        act_show.triggered.connect(self._show_window)
        self.act_toggle = QAction("Encender", self)
        self.act_toggle.triggered.connect(self.on_toggle)
        act_quit = QAction("Salir", self)
        act_quit.triggered.connect(self._quit_app)
        menu.addAction(act_show)
        menu.addAction(self.act_toggle)
        menu.addSeparator()
        menu.addAction(act_quit)
        self.tray.setContextMenu(menu)
        self.tray.activated.connect(self._on_tray_activated)
        self.tray.show()

    def _show_window(self):
        self.showNormal()
        self.raise_()
        self.activateWindow()

    def _on_tray_activated(self, reason):
        if reason in (QSystemTrayIcon.ActivationReason.Trigger, QSystemTrayIcon.ActivationReason.DoubleClick):
            if self.isVisible() and not self.isMinimized():
                self.hide()
            else:
                self._show_window()

    def closeEvent(self, event):
        if self.tray is not None and not self._really_quit:
            self.hide()
            event.ignore()
        else:
            event.accept()

    # --------------------------------------------------------------- config
    def _load_config(self):
        try:
            cfg = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
        except Exception:
            cfg = {}
        idx = self.engine_combo.findData(cfg.get("engine", "dpdf8"))
        if idx >= 0:
            self.engine_combo.setCurrentIndex(idx)
        self._want_input = cfg.get("input_name") or ""
        self._want_output = cfg.get("output_name") or ""
        self._want_monitor = cfg.get("monitor_name") or ""
        self.chk_monitor.setChecked(bool(cfg.get("monitor_enabled", False)))
        mode_idx = self.voice_mode.findData(cfg.get("voice_mode", "off"))
        if mode_idx >= 0:
            self.voice_mode.setCurrentIndex(mode_idx)
        for p in cfg.get("voice_files", []):
            if isinstance(p, str):
                self.voice_list.addItem(p)
        auto = bool(cfg.get("voice_threshold_auto", True))
        self.chk_auto_thr.setChecked(auto)
        self.spin_thr.setEnabled(not auto)
        try:
            self.spin_thr.setValue(max(0.30, min(0.90, float(cfg.get("voice_threshold", 0.60)))))
        except Exception:
            pass
        def fval(key, default=0.0):
            try:
                return float(cfg.get(key, default))
            except Exception:
                return default
        self.sp_gain.setValue(fval("fx_gain_db", 0.0))
        self.sp_body.setValue(fval("fx_body_db", 0.0))
        self.sp_clarity.setValue(fval("fx_clarity_db", 0.0))
        self.sp_air.setValue(fval("fx_air_db", 0.0))
        self.sp_comp.setValue(fval("fx_compression", 0.0))
        self.chk_limiter.setChecked(bool(cfg.get("fx_limiter", True)))
        if os.name == "nt":
            self.chk_autostart.setChecked(self._autostart_command() is not None)

    def _save_config(self, *_):
        if self._loading:
            return
        cfg = {
            "engine": self.engine_combo.currentData(),
            "input_name": self.input_combo.currentText() if self.input_combo.currentData() is not None else "",
            "output_name": self.output_combo.currentText() if self.output_combo.currentData() is not None else "",
            "monitor_enabled": self.chk_monitor.isChecked(),
            "monitor_name": self.monitor_combo.currentText() if self.monitor_combo.currentData() is not None else "",
            "voice_mode": self.voice_mode.currentData(),
            "voice_files": [self.voice_list.item(i).text() for i in range(self.voice_list.count())],
            "voice_threshold_auto": self.chk_auto_thr.isChecked(),
            "voice_threshold": round(float(self.spin_thr.value()), 2),
            "fx_gain_db": round(float(self.sp_gain.value()), 1),
            "fx_body_db": round(float(self.sp_body.value()), 1),
            "fx_clarity_db": round(float(self.sp_clarity.value()), 1),
            "fx_air_db": round(float(self.sp_air.value()), 1),
            "fx_compression": round(float(self.sp_comp.value()), 0),
            "fx_limiter": self.chk_limiter.isChecked(),
        }
        try:
            CONFIG_DIR.mkdir(parents=True, exist_ok=True)
            CONFIG_PATH.write_text(json.dumps(cfg, ensure_ascii=False, indent=2), encoding="utf-8")
        except Exception:
            pass

    # ------------------------------------------------------------ dispositivos
    def _refresh_devices(self):
        if self.engine.state in ("starting", "running", "stopping"):
            return
        try:
            ins, outs = list_audio_devices()
        except Exception as e:
            self.status_label.setText("Error: " + str(e))
            self.status_label.setStyleSheet("color: #ef4444;")
            return
        self.devices_in, self.devices_out = ins, outs
        cur_in = self.input_combo.currentData()
        cur_out = self.output_combo.currentData()

        self.input_combo.blockSignals(True)
        self.input_combo.clear()
        for d in ins:
            self.input_combo.addItem(f"{d['name']} ({d['hostapi']})" if d["hostapi"] else d["name"], d["index"])
        self.input_combo.blockSignals(False)
        self.output_combo.blockSignals(True)
        self.output_combo.clear()
        for d in outs:
            self.output_combo.addItem(f"{d['name']} ({d['hostapi']})" if d["hostapi"] else d["name"], d["index"])
        self.output_combo.blockSignals(False)

        # entrada
        want = cur_in
        if want is None:
            saved = (self._want_input or "").strip()
            if saved:
                for i, d in enumerate(ins):
                    if saved.startswith(d["name"]) or d["name"] in saved:
                        want = d["index"]
                        break
        if want is None:
            want = default_input_index(ins)
        idx = self.input_combo.findData(want)
        self.input_combo.setCurrentIndex(idx if idx >= 0 else (0 if ins else -1))

        # salida: guardada o virtual (VB-Cable) o por defecto
        want_o = cur_out
        if want_o is None:
            saved = (self._want_output or "").strip()
            if saved:
                for d in outs:
                    if saved.startswith(d["name"]) or d["name"] in saved:
                        want_o = d["index"]
                        break
        if want_o is None:
            v = find_virtual_output(outs)
            want_o = v["index"] if v is not None else default_output_index(outs)
        idx = self.output_combo.findData(want_o)
        self.output_combo.setCurrentIndex(idx if idx >= 0 else (0 if outs else -1))

        # salida de monitoreo opcional (por defecto altavoces/audifonos, nunca el cable)
        cur_mon = self.monitor_combo.currentData()
        self.monitor_combo.blockSignals(True)
        self.monitor_combo.clear()
        for d in outs:
            self.monitor_combo.addItem(f"{d['name']} ({d['hostapi']})" if d["hostapi"] else d["name"], d["index"])
        self.monitor_combo.blockSignals(False)
        want_m = cur_mon
        if want_m is None:
            saved = (self._want_monitor or "").strip()
            if saved:
                for d in outs:
                    if saved.startswith(d["name"]) or d["name"] in saved:
                        want_m = d["index"]
                        break
        if want_m is None:
            dflt = default_output_index(outs)
            if any(d["index"] == dflt and VIRTUAL_RE.search(d["name"]) for d in outs):
                nonvirt = [d for d in outs if not VIRTUAL_RE.search(d["name"])]
                want_m = nonvirt[0]["index"] if nonvirt else dflt
            else:
                want_m = dflt
        idxm = self.monitor_combo.findData(want_m)
        self.monitor_combo.setCurrentIndex(idxm if idxm >= 0 else (0 if outs else -1))

        self._on_output_changed()
        self._save_config()

    def _output_is_virtual(self, name):
        return bool(VIRTUAL_RE.search(name or ""))

    def _on_output_changed(self, *_):
        name = self.output_combo.currentText()
        if self._output_is_virtual(name):
            self.output_hint.setText("Las apps verán la salida virtual como micrófono (p. ej. «CABLE Output»).")
            self.output_hint.setStyleSheet("color: palette(mid);")
        else:
            self.output_hint.setText("Para tener micrófono virtual, instala VB-CABLE y elige aquí «CABLE Input».")
            self.output_hint.setStyleSheet("color: #d97706;")
        self._save_config()

    # ----------------------------------------------------------- estado/botones
    def _current_engine(self):
        key = self.engine_combo.currentData()
        for e in ENGINES:
            if e["key"] == key:
                return e
        return ENGINES[0]

    def _busy(self):
        return self.engine.state in ("starting", "stopping") or self.recording

    def _active(self):
        return self.engine.state == "running"

    def _on_engine_changed(self, *_):
        self._update_enabled()
        self._save_config()

    def _on_voice_mode_changed(self, *_):
        self._update_enabled()
        self._save_config()

    def _on_auto_thr_changed(self, checked):
        self.spin_thr.setEnabled(not checked)
        self._update_enabled()
        self._save_config()

    def _on_monitor_toggled(self, *_):
        self._update_enabled()
        self._save_config()

    def _reset_fx(self):
        self.sp_gain.setValue(0.0)
        self.sp_body.setValue(0.0)
        self.sp_clarity.setValue(0.0)
        self.sp_air.setValue(0.0)
        self.sp_comp.setValue(0.0)
        self.chk_limiter.setChecked(True)
        self._save_config()

    def _fx_cfg(self):
        return {
            "gain_db": round(float(self.sp_gain.value()), 1),
            "body_db": round(float(self.sp_body.value()), 1),
            "clarity_db": round(float(self.sp_clarity.value()), 1),
            "air_db": round(float(self.sp_air.value()), 1),
            "compression": round(float(self.sp_comp.value()), 0),
            "limiter": self.chk_limiter.isChecked(),
        }

    def _fx_custom(self):
        return bool(
            abs(self.sp_gain.value()) > 0.05
            or abs(self.sp_body.value()) > 0.05
            or abs(self.sp_clarity.value()) > 0.05
            or abs(self.sp_air.value()) > 0.05
            or self.sp_comp.value() > 0.5
        )

    def _update_enabled(self):
        state = self.engine.state
        busy = state in ("starting", "stopping") or self.recording
        running = state == "running"
        eng = self._current_engine()
        allow_filter = not eng["bypass"]

        for w in (self.engine_combo, self.input_combo, self.refresh_btn, self.output_combo,
                  self.chk_monitor, self.chk_autostart, self.quit_btn):
            w.setEnabled(not busy and not running)
        self.monitor_combo.setEnabled(not busy and not running and self.chk_monitor.isChecked())
        fx_enabled = not busy and not running and not eng["bypass"]
        self.fx_box.setEnabled(fx_enabled)
        self.fx_box.setToolTip("Las mejoras no se aplican en Bypass" if eng["bypass"] else "")
        self.toggle_btn.setEnabled(not busy)
        self.toggle_btn.setText("Un momento…" if busy else ("Apagar" if running else "Encender"))

        self.voice_box.setEnabled(allow_filter and not busy and not running)
        editing = allow_filter and not busy and not running and self.voice_mode.currentData() != "off"
        self.voice_list.setEnabled(editing)
        self.btn_add_voice.setEnabled(editing)
        self.btn_record.setEnabled(editing)
        self.btn_remove_voice.setEnabled(editing)
        self.chk_auto_thr.setEnabled(editing)
        self.spin_thr.setEnabled(editing and not self.chk_auto_thr.isChecked())
        if not allow_filter:
            self.voice_box.setToolTip("El filtro de voz no está disponible en Bypass")
        else:
            self.voice_box.setToolTip("")

        if self.tray is not None:
            self.act_toggle.setText("Apagar" if running else "Encender")
            self.act_toggle.setEnabled(not busy)
            self.tray.setToolTip("OpenKrisp · " + ("Encendido" if running else "Apagado"))

    def _poll(self):
        st = self.engine.status()
        state = st["state"]
        err = st.get("error") or ""

        if state == "running":
            m_in = float(st.get("level_in") or 0.0)
            m_out = float(st.get("level_out") or 0.0)

            def to_norm(x):
                db = 20.0 * math.log10(max(x, 1e-5))
                return max(0.0, min(1.0, (db + 60.0) / 60.0))

            ti, to = to_norm(m_in), to_norm(m_out)
            self._meter_in = 0.55 * self._meter_in + 0.45 * ti if ti > self._meter_in else 0.78 * self._meter_in + 0.22 * ti
            self._meter_out = 0.55 * self._meter_out + 0.45 * to if to > self._meter_out else 0.78 * self._meter_out + 0.22 * to
            self.bar_in.setValue(int(self._meter_in * 1000))
            self.bar_out.setValue(int(self._meter_out * 1000))
        else:
            self._meter_in = self._meter_out = 0.0
            self.bar_in.setValue(0)
            self.bar_out.setValue(0)

        if state != self._last_state or err != self._last_error_shown or state in ("running", "starting", "stopping"):
            self._update_enabled()
        self._last_state = state
        self._last_error_shown = err

        if state == "running":
            eng = self._current_engine()
            name = eng["label"].replace(" 48 kHz", "")
            lat = "~40 ms" if not eng["bypass"] else "directo"
            extra = ""
            mode = self.voice_mode.currentData()
            if not eng["bypass"] and mode != "off" and self.voice_list.count() > 0 and not self.recording:
                extra = " · filtro: " + ("excluir" if mode == "exclude" else "solo esa voz")
            if self.chk_monitor.isChecked():
                extra += " · monitoreo"
            if self._fx_custom():
                extra += " · mejoras"
            self.status_label.setStyleSheet("")
            self.status_label.setText(f"Encendido · {name} · {lat} · {_format_uptime(st.get('uptime_s', 0))}{extra}")
        elif state == "starting":
            self.status_label.setStyleSheet("")
            self.status_label.setText("Iniciando… (con filtro de voz puede tardar ~10 s)")
        elif state == "stopping":
            self.status_label.setStyleSheet("")
            self.status_label.setText("Apagando…")
        elif self.recording:
            pass
        elif err:
            self.status_label.setStyleSheet("color: #ef4444;")
            self.status_label.setText("Error: " + err)
        else:
            self.status_label.setStyleSheet("")
            self.status_label.setText("Apagado")

    def _build_payload(self):
        eng = self._current_engine()
        in_idx = self.input_combo.currentData()
        out_idx = self.output_combo.currentData()
        if in_idx is None:
            raise RuntimeError("no hay micrófono de entrada disponible")
        if out_idx is None:
            raise RuntimeError("no hay dispositivo de salida disponible")
        files = [self.voice_list.item(i).text() for i in range(self.voice_list.count())]
        mode = self.voice_mode.currentData()
        voice_files = []
        if not eng["bypass"] and mode in ("exclude", "only") and files:
            voice_files = files
        payload = {
            "input_index": int(in_idx),
            "output_index": int(out_idx),
            "model": eng["model"],
            "bypass": bool(eng["bypass"]),
            "voice_files": voice_files,
            "voice_mode": mode,
            "voice_threshold": None,
            "monitor_enabled": bool(self.chk_monitor.isChecked()),
            "monitor_output_index": int(self.monitor_combo.currentData())
            if (self.chk_monitor.isChecked() and self.monitor_combo.currentData() is not None)
            else -1,
            "fx": self._fx_cfg(),
        }
        if voice_files and not self.chk_auto_thr.isChecked():
            payload["voice_threshold"] = round(float(self.spin_thr.value()), 2)
        return payload, voice_files

    def on_toggle(self):
        state = self.engine.state
        if state in ("starting", "stopping") or self.recording:
            return
        if state == "running":
            self.engine.stop_async()
            self._update_enabled()
            self.status_label.setStyleSheet("")
            self.status_label.setText("Apagando…")
            return
        try:
            payload, voice_files = self._build_payload()
        except Exception as e:
            self.status_label.setStyleSheet("color: #ef4444;")
            self.status_label.setText("Error: " + str(e))
            return
        if self.chk_monitor.isChecked() and self.monitor_combo.currentData() is None:
            self.status_label.setStyleSheet("color: #ef4444;")
            self.status_label.setText("Error: elige un dispositivo para escucharte (monitoreo)")
            return
        if self.voice_mode.currentData() in ("exclude", "only") and not self._current_engine()["bypass"]:
            files = [self.voice_list.item(i).text() for i in range(self.voice_list.count())]
            if not files:
                self.status_label.setStyleSheet("color: #ef4444;")
                self.status_label.setText("Error: agrega o graba una muestra de voz para el filtro")
                return
            if any(not Path(p).exists() for p in files):
                self.status_label.setStyleSheet("color: #ef4444;")
                self.status_label.setText("Error: no se encuentra algún WAV de voz")
                return
        self._save_config()
        self.engine.start_async(payload)
        self._update_enabled()
        self.status_label.setStyleSheet("")
        self.status_label.setText("Iniciando…")

    # -------------------------------------------------------------- voces
    def _add_voice_files(self):
        start_dir = str(VOICES_DIR if VOICES_DIR.exists() else Path.home())
        files, _ = QFileDialog.getOpenFileNames(self, "Elegir muestra de voz", start_dir, "Audio (*.wav *.flac *.ogg);;Todos (*)")
        existing = {self.voice_list.item(i).text() for i in range(self.voice_list.count())}
        added = False
        for f in files:
            if f not in existing:
                self.voice_list.addItem(f)
                added = True
        if added:
            if self.voice_mode.currentData() == "off":
                self.voice_mode.setCurrentIndex(self.voice_mode.findData("exclude"))
            self._save_config()
            self._update_enabled()

    def _remove_voice_file(self):
        row = self.voice_list.currentRow()
        if row >= 0:
            self.voice_list.takeItem(row)
        elif self.voice_list.count() > 0:
            self.voice_list.takeItem(self.voice_list.count() - 1)
        self._save_config()

    def _record_sample(self):
        if self.recording or self._busy():
            return
        idx = self.input_combo.currentData()
        if idx is None:
            self.status_label.setStyleSheet("color: #ef4444;")
            self.status_label.setText("Error: elige un micrófono para grabar la muestra")
            return
        VOICES_DIR.mkdir(parents=True, exist_ok=True)
        out_path = VOICES_DIR / ("muestra_%s.wav" % datetime.now().strftime("%Y%m%d_%H%M%S"))
        self.recording = True
        self._update_enabled()
        self.status_label.setStyleSheet("color: #d97706;")
        self.status_label.setText("Grabando 8 s… habla ahora")

        def work():
            try:
                record_sample(int(idx), 8.0, out_path)
                if out_path.exists() and out_path.stat().st_size > 4000:
                    self.record_done.emit(True, str(out_path))
                else:
                    self.record_done.emit(False, "no se grabó audio")
            except Exception as e:
                self.record_done.emit(False, str(e))

        threading.Thread(target=work, daemon=True).start()

    def _on_record_done(self, ok, result):
        self.recording = False
        if ok:
            self.voice_list.addItem(result)
            if self.voice_mode.currentData() == "off":
                self.voice_mode.setCurrentIndex(self.voice_mode.findData("exclude"))
            self._save_config()
            self.status_label.setStyleSheet("")
            self.status_label.setText("Muestra grabada y agregada")
            QTimer.singleShot(1500, lambda: self._poll())
        else:
            self.status_label.setStyleSheet("color: #ef4444;")
            self.status_label.setText("Error al grabar: " + result)
        self._update_enabled()

    # -------------------------------------------------------------- autostart
    def _autostart_command(self):
        if os.name != "nt":
            return None
        try:
            import winreg
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Run") as k:
                val, _ = winreg.QueryValueEx(k, APP_NAME)
                return val
        except Exception:
            return None

    def _on_autostart_changed(self, checked):
        if self._loading or os.name != "nt":
            return
        try:
            import winreg
            key = winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Run", 0, winreg.KEY_SET_VALUE)
            try:
                if checked:
                    exe = Path(sys.executable)
                    pythonw = exe.with_name("pythonw.exe")
                    if pythonw.exists():
                        exe = pythonw
                    script = Path(__file__).resolve()
                    cmd = f'"{exe}" "{script}" --minimized'
                    winreg.SetValueEx(key, APP_NAME, 0, winreg.REG_SZ, cmd)
                else:
                    try:
                        winreg.DeleteValue(key, APP_NAME)
                    except FileNotFoundError:
                        pass
            finally:
                winreg.CloseKey(key)
        except Exception as e:
            self.status_label.setStyleSheet("color: #ef4444;")
            self.status_label.setText("Error autostart: " + str(e))

    def _quit_app(self):
        self._save_config()
        self._really_quit = True
        try:
            self.engine.stop_and_wait()
        except Exception:
            pass
        if self.tray is not None:
            self.tray.hide()
        QApplication.quit()


def main():
    app = QApplication(sys.argv)
    app.setApplicationName(APP_NAME)
    app.setQuitOnLastWindowClosed(False)
    start_minimized = "--minimized" in sys.argv[1:]
    win = MainWindow(start_minimized=start_minimized)
    return app.exec()


if __name__ == "__main__":
    sys.exit(main())
