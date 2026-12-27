#!/usr/bin/env python3
"""OpenKrisp UI: ventana nativa PyQt6 + icono en bandeja para el daemon openkrisp."""
import json
import math
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime
from pathlib import Path

from PyQt6.QtCore import QObject, QSize, Qt, QTimer, pyqtSignal
from PyQt6.QtGui import QAction, QBrush, QColor, QFont, QIcon, QLinearGradient, QPainter, QPainterPath, QPen, QPixmap
from PyQt6.QtWidgets import (
    QApplication, QCheckBox, QComboBox, QDoubleSpinBox, QFileDialog, QFormLayout, QFrame, QGridLayout,
    QGroupBox, QHBoxLayout, QLabel, QListWidget, QMainWindow, QMenu, QMessageBox, QProgressBar,
    QPushButton, QSizePolicy, QSystemTrayIcon, QVBoxLayout, QWidget,
)

ROOT = Path(__file__).resolve().parents[1]
CONFIG_DIR = Path(os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config"))) / "openkrisp"
UI_CONFIG = CONFIG_DIR / "ui.json"
VOICES_DIR = Path.home() / ".local" / "share" / "openkrisp" / "voces"
SOCKET_PATH = Path(os.environ.get("XDG_RUNTIME_DIR", "/tmp")) / "openkrisp.sock"

ENGINES = [
    {"key": "dpdf8", "label": "DPDFNet8 48 kHz", "detail": "~40 ms", "engine": "dpdf", "model": "dpdfnet8_48khz_hr", "preset": "podcast"},
    {"key": "dpdf2", "label": "DPDFNet2 48 kHz", "detail": "liviano, ~40 ms", "engine": "dpdf", "model": "dpdfnet2_48khz_hr", "preset": "podcast"},
    {"key": "dfn3", "label": "DFN3", "detail": "baja latencia", "engine": "dsp", "model": "dfn3", "preset": "none"},
    {"key": "bypass", "label": "Bypass (sin procesar)", "detail": "directo", "engine": "dsp", "model": "none", "preset": "none"},
]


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
        # microfono
        pen = QPen(QColor("#ffffff"))
        pen.setCapStyle(Qt.PenCapStyle.RoundCap)
        pen.setJoinStyle(Qt.PenJoinStyle.RoundJoin)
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


def list_pipewire_sources():
    try:
        out = subprocess.run(["wpctl", "status"], capture_output=True, text=True, timeout=4).stdout
    except Exception:
        return []
    in_sources = False
    sources = []
    for line in out.splitlines():
        if "Sources:" in line:
            in_sources = True
            continue
        if in_sources and any(k in line for k in ("Filters:", "Streams:", "Devices:", "Sinks:", "Video")):
            break
        if not in_sources:
            continue
        m = re.search(r"([*]?)\s*(\d+)\.\s+(.*?)(?:\s+\[vol:.*)?$", line)
        if not m:
            continue
        starred = m.group(1) == "*"
        sid = int(m.group(2))
        desc = m.group(3).strip()
        node_name = None
        try:
            insp = subprocess.run(["wpctl", "inspect", str(sid)], capture_output=True, text=True, timeout=2).stdout
            nm = re.search(r'node\.name\s*=\s*"([^"]+)"', insp)
            if nm:
                node_name = nm.group(1)
        except Exception:
            pass
        if node_name:
            sources.append({"id": sid, "name": node_name, "desc": desc, "default": starred})
    return sources


class TaskSignals(QObject):
    done = pyqtSignal(bool, str)


class Backend(QObject):
    status_changed = pyqtSignal(object)
    start_finished = pyqtSignal(bool, str)
    stop_finished = pyqtSignal(bool, str)

    def __init__(self):
        super().__init__()
        self._stop_event = threading.Event()
        self._poll = threading.Thread(target=self._poll_loop, daemon=True)
        self._poll.start()

    def _request(self, obj, timeout=0.5):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        try:
            s.connect(str(SOCKET_PATH))
            s.sendall((json.dumps(obj) + "\n").encode())
            data = b""
            while not data.endswith(b"\n"):
                chunk = s.recv(4096)
                if not chunk:
                    break
                data += chunk
            if not data:
                raise ConnectionError("sin respuesta")
            return json.loads(data.decode())
        finally:
            s.close()

    def status(self):
        try:
            return self._request({"cmd": "status"}, timeout=0.4)
        except Exception:
            return None

    def _poll_loop(self):
        while not self._stop_event.is_set():
            st = self.status()
            self.status_changed.emit(st if st is not None else {"active": False, "no_daemon": True})
            time.sleep(0.45)

    def _ensure_daemon(self):
        if self.status() is not None:
            return
        exe = shutil.which("openkrisp") or str(ROOT / "target" / "release" / "openkrisp")
        log_path = Path.home() / ".local" / "state" / "openkrisp" / "daemon.log"
        log_path.parent.mkdir(parents=True, exist_ok=True)
        with open(log_path, "ab") as log:
            subprocess.Popen(
                [exe, "daemon"], stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                start_new_session=True, close_fds=True,
            )
        for _ in range(80):
            time.sleep(0.05)
            if self.status() is not None:
                return
        raise RuntimeError("no se pudo iniciar el daemon")

    def start(self, payload):
        threading.Thread(target=self._do_start, args=(payload,), daemon=True).start()

    def _do_start(self, payload):
        try:
            self._ensure_daemon()
            rep = self._request({"cmd": "start", **payload}, timeout=80)
            self.start_finished.emit(bool(rep.get("ok")), rep.get("message") or "")
        except Exception as e:
            self.start_finished.emit(False, str(e))

    def stop(self):
        threading.Thread(target=self._do_stop, daemon=True).start()

    def _do_stop(self):
        try:
            rep = self._request({"cmd": "stop"}, timeout=15)
            self.stop_finished.emit(bool(rep.get("ok")), rep.get("message") or "")
        except Exception as e:
            self.stop_finished.emit(True, "")

    def shutdown(self):
        self._stop_event.set()


class MainWindow(QMainWindow):
    def __init__(self, start_minimized=False):
        super().__init__()
        self.icon = make_icon()
        self.setWindowIcon(self.icon)
        self.setWindowTitle("OpenKrisp")
        self.setMinimumWidth(430)
        self.resize(440, 560)

        self.sources = []
        self.active = False
        self.busy = False
        self.recording = False
        self.last_status = {"active": False}
        self.last_error = ""
        self._meter_in = 0.0
        self._meter_out = 0.0
        self._loading = True
        self._really_quit = False
        self._pending_payload = None
        self.tray = None

        self.backend = Backend()
        self.backend.status_changed.connect(self.on_status)
        self.backend.start_finished.connect(self.on_start_finished)
        self.backend.stop_finished.connect(self.on_stop_finished)
        self._task = TaskSignals()
        self._task.done.connect(self.on_record_done)

        self._build_ui()
        self._load_config()
        self._loading = False
        self._refresh_sources()
        self._update_filter_enabled()
        self._update_ui()
        self._setup_tray()

        if not start_minimized or not QSystemTrayIcon.isSystemTrayAvailable():
            self.show()

    # ------------------------------------------------------------------ UI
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
        form.setLabelAlignment(Qt.AlignmentFlag.AlignLeft)
        form.setContentsMargins(12, 12, 12, 10)
        form.setSpacing(8)
        self.engine_combo = QComboBox()
        for e in ENGINES:
            self.engine_combo.addItem(f"{e['label']} · {e['detail']}", e["key"])
        self.engine_combo.currentIndexChanged.connect(self._on_engine_changed)
        form.addRow("Motor", self.engine_combo)

        src_row = QHBoxLayout()
        src_row.setSpacing(6)
        self.source_combo = QComboBox()
        self.source_combo.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Fixed)
        self.source_combo.currentIndexChanged.connect(self._save_config)
        self.refresh_btn = QPushButton("Actualizar")
        self.refresh_btn.setToolTip("Volver a listar los micrófonos de PipeWire")
        self.refresh_btn.clicked.connect(self._refresh_sources)
        src_row.addWidget(self.source_combo, 1)
        src_row.addWidget(self.refresh_btn)
        form.addRow("Micrófono", src_row)
        self.chk_default = QCheckBox("Usar OpenKrisp Mic como micrófono predeterminado")
        self.chk_default.setChecked(True)
        self.chk_default.toggled.connect(self._save_config)
        form.addRow("", self.chk_default)
        lay.addWidget(audio_box)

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
        self.voice_list.setFixedHeight(72)
        self.voice_list.setSelectionMode(QListWidget.SelectionMode.SingleSelection)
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
        self.spin_thr.setEnabled(False)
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
        self.chk_autostart = QCheckBox("Iniciar con el sistema")
        self.chk_autostart.toggled.connect(self._on_autostart_changed)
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
    def _make_bar(color: str) -> QProgressBar:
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
        self.tray = None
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

    # ------------------------------------------------------------- config
    def _load_config(self):
        cfg = {}
        try:
            cfg = json.loads(UI_CONFIG.read_text())
        except Exception:
            cfg = {}
        idx = self.engine_combo.findData(cfg.get("engine", "dpdf8"))
        if idx >= 0:
            self.engine_combo.setCurrentIndex(idx)
        self.chk_default.setChecked(bool(cfg.get("use_default", True)))
        mode_idx = self.voice_mode.findData(cfg.get("voice_mode", "off"))
        if mode_idx >= 0:
            self.voice_mode.setCurrentIndex(mode_idx)
        self.voice_list.clear()
        for p in cfg.get("voice_files", []):
            if isinstance(p, str):
                self.voice_list.addItem(p)
        auto = cfg.get("voice_threshold_auto", True)
        self.chk_auto_thr.setChecked(bool(auto))
        try:
            val = float(cfg.get("voice_threshold", 0.60))
        except Exception:
            val = 0.60
        self.spin_thr.setValue(max(0.30, min(0.90, val)))
        self.spin_thr.setEnabled(not auto)
        self.chk_autostart.setChecked((Path.home() / ".config" / "autostart" / "openkrisp.desktop").exists())
        self._want_source = cfg.get("source")
        self._saved_source_name = cfg.get("source_name") or cfg.get("source")

    def _save_config(self, *_):
        if self._loading:
            return
        cfg = {
            "engine": self.engine_combo.currentData(),
            "source": self.source_combo.currentData(),
            "source_name": self.source_combo.currentText() if self.source_combo.currentData() else "",
            "use_default": self.chk_default.isChecked(),
            "voice_mode": self.voice_mode.currentData(),
            "voice_files": [self.voice_list.item(i).text() for i in range(self.voice_list.count())],
            "voice_threshold_auto": self.chk_auto_thr.isChecked(),
            "voice_threshold": round(float(self.spin_thr.value()), 2),
        }
        try:
            CONFIG_DIR.mkdir(parents=True, exist_ok=True)
            UI_CONFIG.write_text(json.dumps(cfg, ensure_ascii=False, indent=2))
        except Exception:
            pass

    # ------------------------------------------------------------ fuentes
    def _refresh_sources(self):
        prev = self.source_combo.currentData() if self.source_combo.count() else getattr(self, "_want_source", None)
        self.sources = list_pipewire_sources()
        self.source_combo.blockSignals(True)
        self.source_combo.clear()
        self.source_combo.addItem("Micrófono por defecto del sistema", None)
        for s in self.sources:
            self.source_combo.addItem(("★ " if s["default"] else "") + s["desc"], s["name"])
        idx = self.source_combo.findData(prev) if prev else 0
        if idx < 0:
            idx = 0
        self.source_combo.setCurrentIndex(idx)
        self.source_combo.blockSignals(False)
        self._save_config()

    # ------------------------------------------------------------- estado
    def _current_engine(self):
        key = self.engine_combo.currentData()
        for e in ENGINES:
            if e["key"] == key:
                return e
        return ENGINES[0]

    def _on_engine_changed(self, *_):
        self._update_filter_enabled()
        self._save_config()

    def _on_voice_mode_changed(self, *_):
        self._update_filter_enabled()
        self._save_config()

    def _on_auto_thr_changed(self, checked):
        self.spin_thr.setEnabled(not checked)
        self._save_config()

    def _update_filter_enabled(self):
        eng = self._current_engine()
        allow = eng["engine"] == "dpdf"
        editable = allow and not self.busy and not self.active and not self.recording
        self.voice_box.setEnabled(editable)
        if not allow:
            self.voice_box.setToolTip("El filtro de voz no está disponible con este motor")
        else:
            self.voice_box.setToolTip("")

        for w in (self.engine_combo, self.source_combo, self.refresh_btn, self.chk_default):
            w.setEnabled(not self.busy and not self.active)
        running_editable = editable and self.voice_mode.currentData() != "off"
        self.voice_list.setEnabled(running_editable)
        self.btn_add_voice.setEnabled(running_editable)
        self.btn_remove_voice.setEnabled(running_editable)
        self.btn_record.setEnabled(running_editable and not self.recording)
        self.chk_auto_thr.setEnabled(running_editable)
        self.spin_thr.setEnabled(running_editable and not self.chk_auto_thr.isChecked())
        self.toggle_btn.setEnabled(not self.busy and not self.recording)
        self.quit_btn.setEnabled(not self.busy and not self.recording)

    def _set_busy(self, busy):
        self.busy = busy
        self._update_ui()

    def _update_ui(self):
        eng = self._current_engine()
        if self.busy:
            self.toggle_btn.setText("Un momento…")
        elif self.active:
            self.toggle_btn.setText("Apagar")
        else:
            self.toggle_btn.setText("Encender")
        self._update_filter_enabled()
        self._refresh_status_label()
        if self.tray is not None:
            self.act_toggle.setText("Apagar" if self.active else "Encender")
            self.act_toggle.setEnabled(not self.busy)
            self.tray.setToolTip("OpenKrisp · " + ("Encendido" if self.active else "Apagado"))

    def _refresh_status_label(self):
        if self.busy:
            return
        if self.last_error:
            self.status_label.setText(self.last_error)
            self.status_label.setStyleSheet("color: #ef4444;")
            return
        self.status_label.setStyleSheet("")
        if not self.active:
            self.status_label.setText("Apagado")
            return
        st = self.last_status or {}
        engine = st.get("engine", "")
        model = st.get("model", "")
        if engine == "dpdf":
            name = "DPDFNet8" if "8" in model else "DPDFNet2"
            lat = "~40 ms"
        elif engine == "dsp" and model == "none":
            name = "Bypass"
            lat = "directo"
        else:
            name = "DFN3"
            lat = "~40 ms"
        up = int(st.get("uptime_s") or 0)
        h, rem = divmod(up, 3600)
        m, s = divmod(rem, 60)
        up_txt = f"{h}:{m:02d}:{s:02d}" if h else f"{m:02d}:{s:02d}"
        extra = ""
        vm = st.get("voice_mode")
        if vm:
            extra = " · filtro: " + ("excluir" if vm == "exclude" else "solo esa voz")
        self.status_label.setText(f"Encendido · {name} · {lat} · {up_txt}{extra}")

    def on_status(self, st):
        if self.busy:
            return
        was_active = self.active
        self.active = bool(st.get("active"))
        self.last_status = st
        if self.active:
            self.last_error = ""
        if self.active:
            lin = float(st.get("level_in") or 0.0)
            lout = float(st.get("level_out") or 0.0)
            def to_bar(x):
                db = 20.0 * math.log10(max(x, 1e-5))
                return max(0.0, min(1.0, (db + 60.0) / 60.0))
            ti, to = to_bar(lin), to_bar(lout)
            self._meter_in = 0.55 * self._meter_in + 0.45 * ti if ti > self._meter_in else 0.75 * self._meter_in + 0.25 * ti
            self._meter_out = 0.55 * self._meter_out + 0.45 * to if to > self._meter_out else 0.75 * self._meter_out + 0.25 * to
            self.bar_in.setValue(int(self._meter_in * 1000))
            self.bar_out.setValue(int(self._meter_out * 1000))
        else:
            self._meter_in = self._meter_out = 0.0
            self.bar_in.setValue(0)
            self.bar_out.setValue(0)
        if was_active != self.active or True:
            self._update_ui()

    def on_start_finished(self, ok, message):
        self.busy = False
        if ok:
            self.active = True
            self.last_error = ""
            pl = self._pending_payload or {}
            self.last_status = {
                "active": True, "engine": pl.get("engine", "dpdf"), "model": pl.get("model", ""),
                "preset": pl.get("preset", ""), "uptime_s": 0,
                "voice_mode": pl.get("voice_mode") if pl.get("voice") else None,
            }
        else:
            self.active = False
            self.last_error = "Error: " + (message or "no se pudo encender")
        self._pending_payload = None
        self._update_ui()

    def on_stop_finished(self, ok, message):
        self.busy = False
        self.active = False
        if not ok and message:
            self.last_error = "Error: " + message
        else:
            self.last_error = ""
        self._update_ui()

    # -------------------------------------------------------- encender/apagar
    def _build_start_payload(self):
        eng = self._current_engine()
        files = [self.voice_list.item(i).text() for i in range(self.voice_list.count())]
        mode = self.voice_mode.currentData()
        voice = []
        if eng["engine"] == "dpdf" and mode in ("exclude", "only") and files:
            voice = files
        payload = {
            "engine": eng["engine"],
            "model": eng["model"],
            "preset": eng.get("preset", "podcast"),
            "source": self.source_combo.currentData(),
            "set_default": self.chk_default.isChecked(),
            "voice": voice,
            "voice_mode": mode if voice else "exclude",
            "voice_threshold": None,
        }
        if voice and not self.chk_auto_thr.isChecked():
            payload["voice_threshold"] = round(float(self.spin_thr.value()), 2)
        return payload

    def on_toggle(self):
        if self.busy or self.recording:
            return
        self.last_error = ""
        if self.active:
            self.busy = True
            self.status_label.setText("Apagando…")
            self.status_label.setStyleSheet("")
            self._update_ui()
            self.backend.stop()
            return
        payload = self._build_start_payload()
        eng = self._current_engine()
        if eng["engine"] == "dpdf" and self.voice_mode.currentData() != "off":
            files = [self.voice_list.item(i).text() for i in range(self.voice_list.count())]
            if not files:
                self.last_error = "Agrega o graba una muestra de voz para el filtro"
                self._refresh_status_label()
                return
            if any(not Path(p).exists() for p in files):
                self.last_error = "No se encuentra algún WAV de voz"
                self._refresh_status_label()
                return
        self.busy = True
        self._pending_payload = payload
        self._save_config()
        note = "Iniciando… (puede tardar ~10 s con filtro de voz)" if payload["voice"] else "Iniciando…"
        self.status_label.setText(note)
        self.status_label.setStyleSheet("")
        self._update_ui()
        self.backend.start(payload)

    # -------------------------------------------------------------- voces
    def _add_voice_files(self):
        start_dir = str(VOICES_DIR if VOICES_DIR.exists() else Path.home())
        files, _ = QFileDialog.getOpenFileNames(
            self, "Elegir muestra de voz", start_dir, "Audio (*.wav *.flac *.ogg);;Todos (*)"
        )
        added = False
        existing = {self.voice_list.item(i).text() for i in range(self.voice_list.count())}
        for f in files:
            if f not in existing:
                self.voice_list.addItem(f)
                added = True
        if added:
            if self.voice_mode.currentData() == "off":
                self.voice_mode.setCurrentIndex(self.voice_mode.findData("exclude"))
            self._save_config()
            self._update_filter_enabled()

    def _remove_voice_file(self):
        row = self.voice_list.currentRow()
        if row >= 0:
            self.voice_list.takeItem(row)
        elif self.voice_list.count() > 0:
            self.voice_list.takeItem(self.voice_list.count() - 1)
        self._save_config()

    def _record_sample(self):
        if self.busy or self.recording or self.active:
            return
        src = self.source_combo.currentData()
        VOICES_DIR.mkdir(parents=True, exist_ok=True)
        out_path = VOICES_DIR / ("muestra_%s.wav" % datetime.now().strftime("%Y%m%d_%H%M%S"))
        self.recording = True
        self.last_error = ""
        self.status_label.setText("Grabando 8 s… habla ahora")
        self.status_label.setStyleSheet("color: #f59e0b;")
        self._update_filter_enabled()
        self.toggle_btn.setEnabled(False)

        def work():
            fd, tmp_raw = tempfile.mkstemp(suffix=".raw", prefix="openkrisp-rec-")
            os.close(fd)
            try:
                args = ["pw-cat", "-r", "-a", "--rate", "48000", "--channels", "1", "--format", "f32",
                        "--sample-count", str(8 * 48000)]
                if src:
                    args += ["--target", str(src)]
                args.append(tmp_raw)
                subprocess.run(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15)
                ff = subprocess.run(
                    ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "f32le", "-ar", "48000",
                     "-ac", "1", "-i", tmp_raw, "-c:a", "pcm_f32le", str(out_path)],
                    capture_output=True, text=True, timeout=20,
                )
                if ff.returncode != 0 or not out_path.exists() or out_path.stat().st_size < 4000:
                    self._task.done.emit(False, "No se pudo grabar la muestra")
                else:
                    self._task.done.emit(True, str(out_path))
            except Exception as e:
                self._task.done.emit(False, str(e))
            finally:
                try:
                    os.unlink(tmp_raw)
                except OSError:
                    pass

        threading.Thread(target=work, daemon=True).start()

    def on_record_done(self, ok, result):
        self.recording = False
        if ok:
            self.voice_list.addItem(result)
            if self.voice_mode.currentData() == "off":
                self.voice_mode.setCurrentIndex(self.voice_mode.findData("exclude"))
            self.last_error = ""
            self._save_config()
        else:
            self.last_error = "Error al grabar: " + result
        self._update_ui()

    # ------------------------------------------------------------ autostart
    def _on_autostart_changed(self, checked):
        if self._loading:
            return
        autostart_dir = Path.home() / ".config" / "autostart"
        desktop = autostart_dir / "openkrisp.desktop"
        try:
            if checked:
                autostart_dir.mkdir(parents=True, exist_ok=True)
                exe = Path.home() / ".local" / "bin" / "openkrisp-ui"
                if not exe.exists():
                    exe = ROOT / "scripts" / "openkrisp-ui"
                desktop.write_text(
                    "[Desktop Entry]\n"
                    "Type=Application\n"
                    "Name=OpenKrisp\n"
                    "Comment=Microfono virtual con IA\n"
                    f"Exec={exe} --minimized\n"
                    f"Icon={ROOT / 'assets' / 'openkrisp.svg'}\n"
                    "Terminal=false\n"
                    "X-GNOME-Autostart-enabled=true\n"
                )
            else:
                desktop.unlink(missing_ok=True)
        except Exception as e:
            self.last_error = "No se pudo cambiar el autostart: " + str(e)
            self._refresh_status_label()

    def _quit_app(self):
        self._save_config()
        self._really_quit = True
        self.backend.shutdown()
        if getattr(self, "tray", None) is not None:
            self.tray.hide()
        QApplication.quit()


def main():
    app = QApplication(sys.argv)
    app.setApplicationName("OpenKrisp")
    app.setQuitOnLastWindowClosed(False)
    start_minimized = "--minimized" in sys.argv[1:]
    win = MainWindow(start_minimized=start_minimized)
    return app.exec()


if __name__ == "__main__":
    sys.exit(main())
