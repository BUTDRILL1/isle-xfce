#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""
Self-contained stdio JSON bridge managing a PipeWire native 8-band filter-chain
virtual sink (isle_soundfx_sink) with live zero-glitch pw-cli parameter updates.
"""

import atexit
import ctypes
import json
import os
import re
import signal
import subprocess
import sys
import time

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

from soundfx_presets import BANDS, compute_curve

SINK_NAME = "isle_soundfx_sink"
SINK_DESC = "Isle Sound FX"
CONF_PATH = "/tmp/isle-soundfx.conf"


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def generate_filter_conf(bands: list[float], preamp_linear: float) -> str:
    graph_nodes = [
        f'                    {{ type = builtin name = preamp label = mixer control = {{ "Gain 1" = {preamp_linear:.5f} }} }}'
    ]
    for i, spec in enumerate(BANDS):
        gain = float(bands[i]) if i < len(bands) else 0.0
        graph_nodes.append(
            f'                    {{ type = builtin name = {spec["id"]} label = {spec["type"]} '
            f'control = {{ "Freq" = {spec["freq"]:.1f} "Q" = {spec["q"]:.2f} "Gain" = {gain:.2f} }} }}'
        )

    links = [
        '                    { output = "preamp:Out" input = "eq_band_0:In" }'
    ]
    for i in range(len(BANDS) - 1):
        links.append(
            f'                    {{ output = "eq_band_{i}:Out" input = "eq_band_{i + 1}:In" }}'
        )

    nodes_str = "\n".join(graph_nodes)
    links_str = "\n".join(links)

    return f"""context.properties = {{
    core.daemon = false
}}

context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}}

context.modules = [
    {{ name = libpipewire-module-rt flags = [ ifexists nofail ] }}
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{
        name = libpipewire-module-filter-chain
        args = {{
            node.description = "{SINK_DESC}"
            media.name = "{SINK_DESC}"
            filter.graph = {{
                nodes = [
{nodes_str}
                ]
                links = [
{links_str}
                ]
                inputs = [ "preamp:In 1" ]
                outputs = [ "eq_band_7:Out" ]
            }}
            audio.channels = 2
            audio.position = [ FL FR ]
            capture.props = {{
                node.name = "{SINK_NAME}"
                media.class = Audio/Sink
                node.description = "{SINK_DESC}"
            }}
            playback.props = {{
                node.name = "isle_soundfx_out"
                node.passive = true
            }}
        }}
    }}
]
"""


class SoundFxManager:

    def __init__(self):
        self.proc = None
        self.node_id = None
        self.enabled = False
        self.orig_sink = None
        self.last_curve = {"bands": [0.0] * 8, "preamp_db": 0.0, "preamp_linear": 1.0}

    def _get_sink_volume_pct(self, sink_name: str) -> int | None:
        try:
            res = subprocess.run(
                ["pactl", "get-sink-volume", sink_name],
                capture_output=True,
                text=True,
                timeout=1.0,
            )
            if res.returncode == 0:
                m = re.search(r"(\d+)%", res.stdout)
                if m:
                    return max(0, min(150, int(m.group(1))))
        except Exception:
            pass
        return None

    def _set_sink_volume_pct(self, sink_name: str, pct: int):
        try:
            subprocess.run(
                ["pactl", "set-sink-volume", sink_name, f"{max(0, min(150, int(pct)))}%"],
                capture_output=True,
                timeout=1.0,
            )
        except Exception:
            pass

    def _get_default_sink(self) -> str | None:
        try:
            res = subprocess.run(
                ["pactl", "get-default-sink"],
                capture_output=True,
                text=True,
                timeout=1.0,
            )
            if res.returncode == 0:
                s = res.stdout.strip()
                return s if s else None
        except Exception:
            pass
        return None

    def _move_inputs_to(self, sink_name: str):
        try:
            res = subprocess.run(
                ["pactl", "list", "short", "sink-inputs"],
                capture_output=True,
                text=True,
                timeout=1.0,
            )
            if res.returncode == 0:
                for line in res.stdout.splitlines():
                    parts = line.split()
                    if parts:
                        idx = parts[0]
                        subprocess.run(
                            ["pactl", "move-sink-input", idx, sink_name],
                            capture_output=True,
                            timeout=0.5,
                        )
        except Exception:
            pass

    def _find_node_id(self) -> int | None:
        try:
            res = subprocess.run(
                ["pw-dump"], capture_output=True, text=True, timeout=1.5
            )
            if res.returncode == 0:
                data = json.loads(res.stdout)
                if isinstance(data, list):
                    for obj in data:
                        if (
                            isinstance(obj, dict)
                            and obj.get("type") == "PipeWire:Interface:Node"
                        ):
                            props = obj.get("info", {}).get("props", {})
                            if props.get("node.name") == SINK_NAME:
                                return int(obj["id"])
        except Exception:
            pass
        return None

    def start(self, curve: dict):
        self.last_curve = curve
        if self.proc and self.proc.poll() is None:
            self.update_params(curve)
            return

        current_default = self._get_default_sink()
        if current_default and current_default != SINK_NAME:
            self.orig_sink = current_default

        # Clean up any orphaned filter-chain instance before spawning a fresh one
        try:
            subprocess.run(["pkill", "-f", f"[p]ipewire -c {CONF_PATH}"], capture_output=True, timeout=0.5)
        except Exception:
            pass

        conf_content = generate_filter_conf(curve["bands"], curve["preamp_linear"])
        try:
            with open(CONF_PATH, "w") as f:
                f.write(conf_content)
        except Exception:
            pass

        try:
            self.proc = subprocess.Popen(
                ["pipewire", "-c", CONF_PATH],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        except Exception as e:
            self.enabled = False
            return

        node_id = None
        for _ in range(15):
            time.sleep(0.1)
            node_id = self._find_node_id()
            if node_id is not None:
                break

        self.node_id = node_id
        if node_id is not None:
            try:
                orig_vol = self._get_sink_volume_pct(self.orig_sink) if self.orig_sink else None
                if orig_vol is not None:
                    # Match virtual sink to user's exact volume and set physical sink to 100% unity
                    # so volume never jumps AND isn't double-attenuated.
                    self._set_sink_volume_pct(SINK_NAME, orig_vol)
                    self._set_sink_volume_pct(self.orig_sink, 100)
                subprocess.run(
                    ["pactl", "set-default-sink", SINK_NAME],
                    capture_output=True,
                    timeout=1.0,
                )
                self._move_inputs_to(SINK_NAME)
            except Exception:
                pass

        self.enabled = True

    def update_params(self, curve: dict):
        self.last_curve = curve
        if self.node_id is None:
            self.node_id = self._find_node_id()
        if self.node_id is None:
            return

        preamp_linear = curve["preamp_linear"]
        bands = curve["bands"]

        # Build params string list
        # '"preamp:Gain 1" <val> "eq_band_0:Gain" <val> ...'
        parts = [f'"preamp:Gain 1" {preamp_linear}']
        for i, g in enumerate(bands):
            parts.append(f'"eq_band_{i}:Gain" {g}')

        params_str = " ".join(parts)
        cmd = ["pw-cli", "s", str(self.node_id), "Props", f"{{ params = [ {params_str} ] }}"]
        try:
            subprocess.run(cmd, capture_output=True, timeout=1.0)
        except Exception:
            pass

    def stop(self):
        if self.orig_sink and self.orig_sink != SINK_NAME:
            try:
                cur_vol = self._get_sink_volume_pct(SINK_NAME)
                if cur_vol is not None:
                    self._set_sink_volume_pct(self.orig_sink, cur_vol)
                subprocess.run(
                    ["pactl", "set-default-sink", self.orig_sink],
                    capture_output=True,
                    timeout=1.0,
                )
                self._move_inputs_to(self.orig_sink)
            except Exception:
                pass

        if self.proc:
            try:
                self.proc.terminate()
                self.proc.wait(timeout=0.5)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
            self.proc = None

        self.node_id = None
        self.enabled = False

        try:
            if os.path.exists(CONF_PATH):
                os.remove(CONF_PATH)
        except Exception:
            pass


def _install_parent_death_signal():
    try:
        libc = ctypes.CDLL("libc.so.6")
        # PR_SET_PDEATHSIG = 1, SIGTERM = 15
        libc.prctl(1, signal.SIGTERM)
    except Exception:
        pass


def main():
    _install_parent_death_signal()
    mgr = SoundFxManager()

    def cleanup():
        mgr.stop()

    atexit.register(cleanup)

    def handle_sigterm(signum, frame):
        mgr.stop()
        sys.exit(0)

    signal.signal(signal.SIGTERM, handle_sigterm)
    signal.signal(signal.SIGINT, handle_sigint := lambda s, f: (mgr.stop(), sys.exit(0)))

    # Main stdio JSON loop
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue

        cmd = msg.get("cmd")
        if cmd == "apply":
            enabled = bool(msg.get("enabled", False))
            presets = msg.get("presets", {})
            eq = msg.get("eq", None)
            output_gain = float(msg.get("output_gain", 0.0))

            curve = compute_curve(presets, eq, output_gain)
            if enabled:
                mgr.start(curve)
            else:
                mgr.stop()

            emit({
                "type": "status",
                "enabled": mgr.enabled,
                "node_id": mgr.node_id,
                "bands": curve["bands"],
                "preamp_db": curve["preamp_db"],
            })
        elif cmd == "stop":
            mgr.stop()
            emit({
                "type": "status",
                "enabled": mgr.enabled,
                "node_id": mgr.node_id,
                "bands": mgr.last_curve["bands"],
                "preamp_db": mgr.last_curve["preamp_db"],
            })


if __name__ == "__main__":
    main()
