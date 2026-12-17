// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! Sound FX & Equalizer page for Isle XFCE GTK4 runtime (FxSound / FxStudio style).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

import { Slider, icon, label } from '../widgets.js';
import { Page } from '../page.js';
import { getSettingsStore } from '../settingsStore.js';

const PYTHON = '/usr/bin/python3';
const PAGES_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const SFX_BRIDGE = GLib.build_filenamev([PAGES_DIR, '..', 'soundfx_bridge.py']);

const PRESET_LIST = [
    { id: 'bass',     label: 'Bass Boost' },
    { id: 'clarity',  label: 'Clarity' },
    { id: 'music',    label: 'Music' },
    { id: 'movies',   label: 'Movies' },
    { id: 'gaming',   label: 'Gaming' },
    { id: 'voice',    label: 'Voice' },
    { id: 'warm',     label: 'Warm' },
    { id: 'loudness', label: 'Dynamic' },
];

const EQ_LABELS = ['60', '125', '250', '500', '1k', '2.5k', '6k', '12k'];
const MAX_PRESETS = 3;

export const SoundFxPage = GObject.registerClass({
    GTypeName: 'IsleGtkSoundFxPage',
}, class SoundFxPage extends Page {
    _init(daemon, { height = 245 } = {}) {
        super._init(daemon, {
            name: 'soundfx',
            height,
            available: true,
        });

        this._settingsStore = getSettingsStore();
        const saved = this._settingsStore.get().soundfx || {};

        this._enabled = Boolean(saved.enabled);
        this._presets = saved.presets && typeof saved.presets === 'object' ? { ...saved.presets } : { music: 7 };
        
        // Initialize preset order
        if (Array.isArray(saved.presetOrder)) {
            this._presetOrder = saved.presetOrder.filter(id => PRESET_LIST.some(p => p.id === id));
        } else {
            this._presetOrder = Object.keys(this._presets).filter(id => PRESET_LIST.some(p => p.id === id));
        }
        // Ensure weights exist for ordered presets, or add default 7
        for (const id of this._presetOrder) {
            if (typeof this._presets[id] !== 'number') {
                this._presets[id] = 7;
            }
        }

        this._eq = Array.isArray(saved.eq) && saved.eq.length === 8 ? saved.eq.map(Number) : [0,0,0,0,0,0,0,0];
        this._outputGain = typeof saved.outputGain === 'number' ? saved.outputGain : 0;
        this._viewMode = saved.viewMode === 'eq' ? 'eq' : 'mix';
        this._preampDb = 0;
        this._activeState = false;

        this._proc = null;
        this._stdinStream = null;
        this._stdoutData = null;
        this._applyTimeoutId = null;
        this._savingState = false;

        this._buildUi();
        this._updateUiState();

        if (this._enabled) {
            this._startBridge();
        }

        this._settingsUnsub = this._settingsStore.subscribe('soundfx', (state) => {
            if (this._savingState) return;
            const s = state.soundfx || {};
            this._enabled = Boolean(s.enabled);
            if (s.presets && typeof s.presets === 'object') {
                this._presets = { ...s.presets };
            }
            if (Array.isArray(s.presetOrder)) {
                this._presetOrder = s.presetOrder.filter(id => PRESET_LIST.some(p => p.id === id));
            }
            if (Array.isArray(s.eq) && s.eq.length === 8) {
                this._eq = s.eq.map(Number);
            }
            if (typeof s.outputGain === 'number') {
                this._outputGain = s.outputGain;
            }
            this._updateUiState();
            this._syncBridgePower();
        });

        this.connect('destroy', () => {
            if (this._applyTimeoutId) {
                GLib.source_remove(this._applyTimeoutId);
                this._applyTimeoutId = null;
            }
            if (this._settingsUnsub) {
                this._settingsUnsub();
                this._settingsUnsub = null;
            }
            this._stopBridge();
        });
    }

    get available() {
        return true;
    }

    set available(_v) {
        super.available = true;
    }

    getDesiredHeight() {
        return 245;
    }

    _buildUi() {
        const rootBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 8,
            margin_start: 12,
            margin_end: 12,
            margin_top: 8,
            margin_bottom: 8,
        });

        // Header Row
        const headerBox = new Gtk.Box({
            orientation: Gtk.Orientation.HORIZONTAL,
            spacing: 8,
            valign: Gtk.Align.CENTER,
        });

        this._iconBox = new Gtk.Image({
            gicon: icon('isle-soundfx'),
            pixel_size: 15,
        });
        headerBox.append(this._iconBox);

        const titleLbl = label('Sound FX', 'isle-title');
        headerBox.append(titleLbl);

        this._statusDot = new Gtk.Box({
            css_classes: ['isle-device-dot'],
            width_request: 8,
            height_request: 8,
            valign: Gtk.Align.CENTER,
        });
        headerBox.append(this._statusDot);

        this._statusLbl = label('Bypassed', 'isle-subtitle');
        this._statusLbl.hexpand = true;
        headerBox.append(this._statusLbl);

        // View Mode Chips
        this._mixChip = new Gtk.Button({
            label: 'Mix',
            css_classes: ['isle-output-chip'],
            focus_on_click: false,
        });
        this._mixChip.connect('clicked', () => {
            this._viewMode = 'mix';
            this._updateUiState();
            this._saveSettings();
        });
        headerBox.append(this._mixChip);

        this._eqChip = new Gtk.Button({
            label: 'EQ',
            css_classes: ['isle-output-chip'],
            focus_on_click: false,
        });
        this._eqChip.connect('clicked', () => {
            this._viewMode = 'eq';
            this._updateUiState();
            this._saveSettings();
        });
        headerBox.append(this._eqChip);

        // Flat Reset Button
        const flatBtn = new Gtk.Button({
            label: 'Flat',
            css_classes: ['isle-output-chip'],
            focus_on_click: false,
        });
        flatBtn.connect('clicked', () => {
            this._presets = {};
            this._presetOrder = [];
            this._eq = [0,0,0,0,0,0,0,0];
            this._outputGain = 0;
            this._updateUiState();
            this._saveSettings();
            this._scheduleApply();
        });
        headerBox.append(flatBtn);

        // Master On/Off Button
        this._powerBtn = new Gtk.Button({
            label: 'Off',
            css_classes: ['isle-output-chip'],
            focus_on_click: false,
        });
        this._powerBtn.connect('clicked', () => {
            this._enabled = !this._enabled;
            this._updateUiState();
            this._saveSettings();
            this._syncBridgePower();
        });
        headerBox.append(this._powerBtn);

        rootBox.append(headerBox);

        // Preset Multi-Select Strip (2 rows of 4)
        const stripContainer = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 6,
        });

        this._presetButtons = {};
        const row1 = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
        const row2 = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });

        PRESET_LIST.forEach((preset, idx) => {
            const btn = new Gtk.Button({
                label: preset.label,
                css_classes: ['isle-output-chip'],
                focus_on_click: false,
                hexpand: true,
            });
            btn.connect('clicked', () => {
                this._togglePreset(preset.id);
            });
            this._presetButtons[preset.id] = btn;
            if (idx < 4) {
                row1.append(btn);
            } else {
                row2.append(btn);
            }
        });

        stripContainer.append(row1);
        stripContainer.append(row2);
        rootBox.append(stripContainer);

        // Body Stack (Mix vs EQ)
        this._bodyStackBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 6,
            vexpand: true,
        });

        // 1. Mix Box
        this._mixBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 6,
        });

        this._mixRowsBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 4,
        });
        this._mixBox.append(this._mixRowsBox);

        this._mixEmptyLbl = label('Select 1–3 presets above to blend (-10 to +10)', 'isle-muted');
        this._mixEmptyLbl.set_halign(Gtk.Align.CENTER);
        this._mixBox.append(this._mixEmptyLbl);

        // Output Gain Row
        const gainRow = new Gtk.Box({
            orientation: Gtk.Orientation.HORIZONTAL,
            spacing: 8,
            valign: Gtk.Align.CENTER,
            margin_top: 2,
        });
        gainRow.append(label('Gain', 'isle-subtitle'));

        this._gainSlider = new Slider({ scrollStep: 1 / 12 });
        this._gainSlider.value = (this._outputGain + 6) / 12;
        this._gainSlider.connect('value-changed', (_sl, val) => {
            const db = Math.round(val * 12 - 6);
            if (this._outputGain !== db) {
                this._outputGain = db;
                if (this._gainValLbl) {
                    this._gainValLbl.set_text(`${db >= 0 ? '+' : ''}${db} dB`);
                }
                this._saveSettings();
                this._scheduleApply();
            }
        });
        gainRow.append(this._gainSlider);

        this._gainValLbl = label('0 dB', 'isle-subtitle');
        this._gainValLbl.width_chars = 6;
        this._gainValLbl.set_xalign(1.0);
        gainRow.append(this._gainValLbl);

        this._mixBox.append(gainRow);

        // 2. EQ Box
        this._eqBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 6,
        });

        const eqHeader = new Gtk.Box({
            orientation: Gtk.Orientation.HORIZONTAL,
            spacing: 8,
        });
        eqHeader.append(label('8-Band Equalizer (-12 dB to +12 dB)', 'isle-subtitle'));
        
        const eqResetBtn = new Gtk.Button({
            label: 'Reset EQ',
            css_classes: ['isle-output-chip'],
            focus_on_click: false,
            halign: Gtk.Align.END,
        });
        eqResetBtn.connect('clicked', () => {
            this._eq = [0,0,0,0,0,0,0,0];
            this._updateEqSliders();
            this._saveSettings();
            this._scheduleApply();
        });
        const eqResetWrapper = new Gtk.Box({ hexpand: true, halign: Gtk.Align.END });
        eqResetWrapper.append(eqResetBtn);
        eqHeader.append(eqResetWrapper);
        this._eqBox.append(eqHeader);

        const eqGrid = new Gtk.Grid({
            column_spacing: 12,
            row_spacing: 4,
            column_homogeneous: true,
        });

        this._eqSliders = [];
        this._eqValLabels = [];

        EQ_LABELS.forEach((lblText, idx) => {
            const col = idx % 4;
            const row = Math.floor(idx / 4) * 3;

            const bandLbl = label(lblText, 'isle-subtitle');
            bandLbl.set_halign(Gtk.Align.CENTER);
            eqGrid.attach(bandLbl, col, row, 1, 1);

            const slider = new Slider({ scrollStep: 1 / 24 });
            slider.value = (this._eq[idx] + 12) / 24;
            slider.connect('value-changed', (_sl, val) => {
                const db = Math.round(val * 24 - 12);
                if (this._eq[idx] !== db) {
                    this._eq[idx] = db;
                    if (this._eqValLabels[idx]) {
                        this._eqValLabels[idx].set_text(`${db >= 0 ? '+' : ''}${db}`);
                    }
                    this._saveSettings();
                    this._scheduleApply();
                }
            });
            this._eqSliders.push(slider);
            eqGrid.attach(slider, col, row + 1, 1, 1);

            const valLbl = label(`${this._eq[idx] >= 0 ? '+' : ''}${this._eq[idx]}`, 'isle-subtitle');
            valLbl.set_halign(Gtk.Align.CENTER);
            this._eqValLabels.push(valLbl);
            eqGrid.attach(valLbl, col, row + 2, 1, 1);
        });

        this._eqBox.append(eqGrid);

        this._bodyStackBox.append(this._mixBox);
        this._bodyStackBox.append(this._eqBox);
        rootBox.append(this._bodyStackBox);

        this.append(rootBox);
    }

    _togglePreset(id) {
        const index = this._presetOrder.indexOf(id);
        if (index !== -1) {
            // Remove
            this._presetOrder.splice(index, 1);
            delete this._presets[id];
        } else {
            // Add
            if (this._presetOrder.length >= MAX_PRESETS) {
                const oldest = this._presetOrder.shift();
                if (oldest) delete this._presets[oldest];
            }
            this._presetOrder.push(id);
            if (typeof this._presets[id] !== 'number') {
                this._presets[id] = 7;
            }
        }
        this._updateUiState();
        this._saveSettings();
        this._scheduleApply();
    }

    _updateUiState() {
        // Power button
        if (this._enabled) {
            this._powerBtn.set_label('On');
            this._powerBtn.set_css_classes(['isle-output-chip', 'active']);
        } else {
            this._powerBtn.set_label('Off');
            this._powerBtn.set_css_classes(['isle-output-chip']);
        }

        // View mode chips
        if (this._viewMode === 'mix') {
            this._mixChip.set_css_classes(['isle-output-chip', 'active']);
            this._eqChip.set_css_classes(['isle-output-chip']);
            this._mixBox.set_visible(true);
            this._eqBox.set_visible(false);
        } else {
            this._mixChip.set_css_classes(['isle-output-chip']);
            this._eqChip.set_css_classes(['isle-output-chip', 'active']);
            this._mixBox.set_visible(false);
            this._eqBox.set_visible(true);
        }

        // Preset strip chips
        PRESET_LIST.forEach(p => {
            const btn = this._presetButtons[p.id];
            if (btn) {
                if (this._presetOrder.includes(p.id)) {
                    btn.set_css_classes(['isle-output-chip', 'active']);
                } else {
                    btn.set_css_classes(['isle-output-chip']);
                }
            }
        });

        // Status dot and label
        if (!this._enabled) {
            this._statusDot.set_css_classes(['isle-device-dot']);
            this._statusLbl.set_text('Bypassed');
        } else if (this._activeState) {
            this._statusDot.set_css_classes(['isle-device-dot', 'active']);
            const preampText = typeof this._preampDb === 'number' && this._preampDb !== 0 
                ? ` · ${this._preampDb >= 0 ? '+' : ''}${this._preampDb.toFixed(1)} dB` 
                : '';
            this._statusLbl.set_text(`Active${preampText}`);
        } else {
            this._statusDot.set_css_classes(['isle-device-dot']);
            this._statusLbl.set_text('Starting...');
        }

        // Rebuild mix rows
        let child = this._mixRowsBox.get_first_child();
        while (child !== null) {
            const next = child.get_next_sibling();
            this._mixRowsBox.remove(child);
            child = next;
        }

        if (this._presetOrder.length === 0) {
            this._mixEmptyLbl.set_visible(true);
        } else {
            this._mixEmptyLbl.set_visible(false);
            this._presetOrder.forEach(id => {
                const presetInfo = PRESET_LIST.find(p => p.id === id);
                const labelText = presetInfo ? presetInfo.label : id;
                const weight = typeof this._presets[id] === 'number' ? this._presets[id] : 7;

                const row = new Gtk.Box({
                    orientation: Gtk.Orientation.HORIZONTAL,
                    spacing: 8,
                    valign: Gtk.Align.CENTER,
                });

                const nameLbl = label(labelText, 'isle-subtitle');
                nameLbl.width_chars = 11;
                nameLbl.set_xalign(0.0);
                row.append(nameLbl);

                const mutedHint = label('-10', 'isle-muted');
                row.append(mutedHint);

                const slider = new Slider({ scrollStep: 0.05 });
                slider.value = (weight + 10) / 20;
                slider.connect('value-changed', (_sl, val) => {
                    const w = Math.round(val * 20) - 10;
                    if (this._presets[id] !== w) {
                        this._presets[id] = w;
                        if (valLbl) {
                            valLbl.set_text(`${w >= 0 ? '+' : ''}${w}`);
                        }
                        this._saveSettings();
                        this._scheduleApply();
                    }
                });
                row.append(slider);

                const valLbl = label(`${weight >= 0 ? '+' : ''}${weight}`, 'isle-subtitle');
                valLbl.width_chars = 4;
                valLbl.set_xalign(1.0);
                row.append(valLbl);

                const removeBtn = new Gtk.Button({
                    label: '×',
                    css_classes: ['isle-output-chip'],
                    focus_on_click: false,
                });
                removeBtn.connect('clicked', () => {
                    this._togglePreset(id);
                });
                row.append(removeBtn);

                this._mixRowsBox.append(row);
            });
        }

        // Gain slider value sync
        if (this._gainSlider) {
            this._gainSlider.value = (this._outputGain + 6) / 12;
        }
        if (this._gainValLbl) {
            this._gainValLbl.set_text(`${this._outputGain >= 0 ? '+' : ''}${this._outputGain} dB`);
        }
    }

    _updateEqSliders() {
        if (!this._eqSliders) return;
        this._eqSliders.forEach((slider, idx) => {
            const db = this._eq[idx];
            slider.value = (db + 12) / 24;
            if (this._eqValLabels[idx]) {
                this._eqValLabels[idx].set_text(`${db >= 0 ? '+' : ''}${db}`);
            }
        });
    }

    _saveSettings() {
        this._savingState = true;
        try {
            this._settingsStore.update(s => {
                s.soundfx = {
                    enabled: this._enabled,
                    presets: { ...this._presets },
                    presetOrder: [...this._presetOrder],
                    eq: [...this._eq],
                    outputGain: this._outputGain,
                    viewMode: this._viewMode,
                };
            }, 'soundfx');
        } finally {
            this._savingState = false;
        }
    }

    _scheduleApply() {
        if (this._applyTimeoutId) {
            GLib.source_remove(this._applyTimeoutId);
            this._applyTimeoutId = null;
        }
        this._applyTimeoutId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 35, () => {
            this._applyTimeoutId = null;
            this._sendStateToBridge();
            return GLib.SOURCE_REMOVE;
        });
    }

    _syncBridgePower() {
        if (this._enabled) {
            if (!this._proc) {
                this._startBridge();
            } else {
                this._scheduleApply();
            }
        } else {
            this._activeState = false;
            if (this._stdinStream) {
                try {
                    this._stdinStream.put_string(JSON.stringify({ cmd: 'stop' }) + '\n', null);
                } catch (_e) {}
            }
            this._updateUiState();
        }
    }

    _startBridge() {
        if (this._proc) return;
        try {
            this._proc = Gio.Subprocess.new(
                [PYTHON, '-u', SFX_BRIDGE],
                Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE
            );
            this._stdinStream = new Gio.DataOutputStream({
                base_stream: this._proc.get_stdin_pipe(),
            });
            this._stdoutData = new Gio.DataInputStream({
                base_stream: this._proc.get_stdout_pipe(),
            });
            this._readNextLine();
            // Send initial state immediately
            this._scheduleApply();
        } catch (e) {
            this._statusLbl.set_text('Bridge error');
            console.warn(`Isle SoundFX: failed to start bridge: ${e.message}`);
        }
    }

    _stopBridge() {
        if (this._stdinStream) {
            try {
                this._stdinStream.put_string(JSON.stringify({ cmd: 'stop' }) + '\n', null);
            } catch (_e) {}
        }
        if (this._proc) {
            try {
                this._proc.send_signal(15);
            } catch (_e) {}
            this._proc = null;
        }
        this._stdinStream = null;
        this._stdoutData = null;
    }

    _readNextLine() {
        if (!this._stdoutData) return;
        this._stdoutData.read_line_async(GLib.PRIORITY_DEFAULT, null, (stream, res) => {
            try {
                const [line] = stream.read_line_finish_utf8(res);
                if (line !== null) {
                    if (line.trim()) this._onBridgeMessage(line.trim());
                    this._readNextLine();
                }
            } catch (_e) {}
        });
    }

    _onBridgeMessage(jsonStr) {
        try {
            const data = JSON.parse(jsonStr);
            if (data.enabled !== undefined) {
                this._activeState = Boolean(data.enabled);
            } else if (data.active !== undefined) {
                this._activeState = Boolean(data.active);
            }
            if (data.preamp_db !== undefined) {
                this._preampDb = Number(data.preamp_db) || 0;
            }
            this._updateUiState();
        } catch (_e) {}
    }

    _sendStateToBridge() {
        if (!this._stdinStream || !this._enabled) return;
        const payload = {
            cmd: 'apply',
            enabled: this._enabled,
            presets: this._presets,
            presetOrder: this._presetOrder,
            eq: this._eq,
            output_gain: this._outputGain,
        };
        try {
            this._stdinStream.put_string(JSON.stringify(payload) + '\n', null);
        } catch (e) {
            console.warn(`Isle SoundFX: send failed: ${e.message}`);
        }
    }
});
