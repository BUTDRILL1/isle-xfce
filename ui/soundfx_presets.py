#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""
Sound FX presets, band definitions, and multi-preset blending math for Isle XFCE Sound FX tab.
Pure Python standard library implementation.
"""

import math

BANDS = [
    {"id": "eq_band_0", "label": "60",  "type": "bq_lowshelf",  "freq": 60.0,    "q": 0.8},
    {"id": "eq_band_1", "label": "125", "type": "bq_peaking",   "freq": 125.0,   "q": 1.0},
    {"id": "eq_band_2", "label": "250", "type": "bq_peaking",   "freq": 250.0,   "q": 1.0},
    {"id": "eq_band_3", "label": "500", "type": "bq_peaking",   "freq": 500.0,   "q": 1.0},
    {"id": "eq_band_4", "label": "1k",  "type": "bq_peaking",   "freq": 1000.0,  "q": 1.0},
    {"id": "eq_band_5", "label": "2.5k","type": "bq_peaking",   "freq": 2500.0,  "q": 1.1},
    {"id": "eq_band_6", "label": "6k",  "type": "bq_peaking",   "freq": 6000.0,  "q": 1.1},
    {"id": "eq_band_7", "label": "12k", "type": "bq_highshelf", "freq": 12000.0, "q": 0.8},
]

PRESETS = {
    "bass": {
        "id": "bass",
        "label": "Bass Boost",
        "gains": [7.5, 6.5, 2.5, -1.0, -0.5, 0.5, 1.0, 0.5]
    },
    "clarity": {
        "id": "clarity",
        "label": "Clarity",
        "gains": [-0.5, -0.5, -1.5, -0.5, 1.0, 3.5, 5.5, 5.0]
    },
    "music": {
        "id": "music",
        "label": "Music",
        "gains": [3.5, 3.0, 1.0, -1.0, 0.0, 1.5, 3.0, 3.5]
    },
    "movies": {
        "id": "movies",
        "label": "Movies",
        "gains": [5.5, 4.0, 1.5, 0.0, 1.5, 3.5, 2.5, 1.5]
    },
    "gaming": {
        "id": "gaming",
        "label": "Gaming",
        "gains": [4.5, 2.5, -1.5, -1.5, 1.0, 4.0, 5.0, 3.0]
    },
    "voice": {
        "id": "voice",
        "label": "Voice",
        "gains": [-4.0, -2.5, -1.0, 1.5, 3.5, 5.0, 2.5, 0.5]
    },
    "warm": {
        "id": "warm",
        "label": "Warm",
        "gains": [3.0, 4.0, 3.5, 1.5, 0.0, -1.5, -2.5, -3.0]
    },
    "loudness": {
        "id": "loudness",
        "label": "Dynamic",
        "gains": [5.0, 3.5, 0.0, -1.5, -1.0, 1.5, 4.0, 4.5]
    },
}

def compute_curve(
    active_presets: dict[str, float],
    custom_eq: list[float] | None = None,
    output_gain_db: float = 0.0
) -> dict:
    """
    Computes blended EQ band gains, preamp headroom, and linear preamp multiplier.
    """
    # Initialize 8 bands with 0.0
    combined = [0.0] * 8

    # Sum contributions from active presets
    for pid, weight in active_presets.items():
        if pid not in PRESETS:
            continue
        # Clamp weight to [-10.0, 10.0]
        w = max(-10.0, min(10.0, float(weight)))
        scale = w / 10.0
        preset_gains = PRESETS[pid]["gains"]
        for i in range(8):
            combined[i] += preset_gains[i] * scale

    # Add custom EQ if provided
    if custom_eq is not None:
        for i in range(min(8, len(custom_eq))):
            c_val = max(-12.0, min(12.0, float(custom_eq[i])))
            combined[i] += c_val

    # Clamp combined band gains to [-12.0, +12.0] and round to 2 decimals
    bands = [round(max(-12.0, min(12.0, g)), 2) for g in combined]

    # Gentle loudness-matched headroom (prevents harsh clipping without suppressing perceived volume)
    max_boost = max(0.0, max(bands)) if bands else 0.0
    clamped_output_gain = max(-6.0, min(6.0, float(output_gain_db)))

    headroom_db = -min(4.5, max_boost * 0.35)
    preamp_db = max(-9.0, min(6.0, headroom_db + clamped_output_gain))
    preamp_linear = round(10.0 ** (preamp_db / 20.0), 5)

    return {
        "bands": bands,
        "preamp_db": round(preamp_db, 2),
        "preamp_linear": preamp_linear
    }


if __name__ == "__main__":
    # Self-tests
    # 1. Single preset at +10 matches exact gains
    res_bass_plus10 = compute_curve({"bass": 10.0})
    assert res_bass_plus10["bands"] == PRESETS["bass"]["gains"], f"Expected {PRESETS['bass']['gains']}, got {res_bass_plus10['bands']}"

    # 2. Single preset at -10 negates its gains
    res_bass_minus10 = compute_curve({"bass": -10.0})
    expected_neg = [-g for g in PRESETS["bass"]["gains"]]
    assert res_bass_minus10["bands"] == expected_neg, f"Expected {expected_neg}, got {res_bass_minus10['bands']}"

    # 3. Stacking 3 presets clamps bands <= 12.0 and applies gentle negative headroom
    res_stack = compute_curve({"bass": 10.0, "music": 10.0, "loudness": 10.0})
    for g in res_stack["bands"]:
        assert -12.0 <= g <= 12.0
    assert -5.0 <= res_stack["preamp_db"] <= -3.5

    # 4. Empty {} yields [0.0]*8, preamp_db == 0.0, preamp_linear == 1.0
    res_empty = compute_curve({})
    assert res_empty["bands"] == [0.0] * 8
    assert res_empty["preamp_db"] == 0.0
    assert res_empty["preamp_linear"] == 1.0

    print("SOUNDFX_PRESETS_OK")
