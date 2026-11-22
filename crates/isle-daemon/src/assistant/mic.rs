// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! The microphone, through PulseAudio/PipeWire's `parec`: 16 kHz mono 16-bit LE PCM chunks.

use std::process::Stdio;

use isle_core::voice::CHUNK_MS;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub const RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = (RATE * CHUNK_MS / 1000) as usize;

/// A running `parec`, read chunk by chunk.
pub struct Mic {
    _child: Child,
    chunks: mpsc::Receiver<Vec<i16>>,
    reader: JoinHandle<()>,
}

impl Mic {
    fn start_raw(device: Option<&str>, warmup_chunks: u8) -> std::io::Result<Self> {
        let mut cmd = Command::new("parec");
        cmd.args([
            "--raw",
            "--latency-msec=20",
            "--rate=16000",
            "--channels=1",
            "--format=s16le",
            "--property=application.id=io.github.zickrian.isle",
        ]);
        if let Some(dev) = device {
            if !dev.is_empty() {
                cmd.arg(format!("--device={dev}"));
            }
        }
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        // Read on a task of its own, so waiting for a chunk can be interrupted without losing audio.
        let (sender, chunks) = mpsc::channel(64);
        let reader = tokio::spawn(async move {
            let mut bytes = vec![0u8; CHUNK_SAMPLES * 2];
            let mut warmup = warmup_chunks;
            while stdout.read_exact(&mut bytes).await.is_ok() {
                if warmup > 0 {
                    warmup -= 1;
                    continue;
                }
                let raw: Vec<i16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| i16::from_le_bytes(pair))
                    .collect();
                let mean = raw.iter().map(|&s| s as i64).sum::<i64>() / raw.len().max(1) as i64;
                let chunk: Vec<i16> = raw
                    .into_iter()
                    .map(|s| (s as i64 - mean).clamp(i16::MIN as i64, i16::MAX as i64) as i16)
                    .collect();
                if sender.send(chunk).await.is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            _child: child,
            chunks,
            reader,
        })
    }

    /// Starts recording with an optional device; the recorder is killed when this is dropped.
    pub fn start_with(device: Option<&str>) -> std::io::Result<Self> {
        // Normal `parec` startup click removal; barge-in compensates with its pre-roll.
        Self::start_raw(device, 3)
    }

    /// Starts capturing a speaker `.monitor` stream with zero warmup drop.
    pub fn start_monitor(device: &str) -> std::io::Result<Self> {
        Self::start_raw(Some(device), 0)
    }

    /// Starts recording; the recorder is killed when this is dropped.
    pub fn start() -> std::io::Result<Self> {
        Self::start_with(None)
    }

    /// The next chunk; `None` once the recorder stopped.
    pub async fn chunk(&mut self) -> Option<Vec<i16>> {
        self.chunks.recv().await
    }
}

/// Finds first tab/whitespace column #2 starting with `"isle_aec"`.
fn parse_aec_name(short_list: &str) -> Option<String> {
    for line in short_list.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() > 1 && cols[1].starts_with("isle_aec") {
            return Some(cols[1].to_string());
        }
    }
    None
}

/// Queries active AEC source via `pactl list short sources`.
pub fn aec_source() -> Option<String> {
    let output = std::process::Command::new("pactl")
        .args(["list", "short", "sources"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_aec_name(&stdout)
}

/// Formats `<default_sink>.monitor` for monitor capture when non-empty.
fn format_sink_monitor(default_sink: &str) -> Option<String> {
    let trimmed = default_sink.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.ends_with(".monitor") {
        Some(trimmed.to_string())
    } else {
        Some(format!("{trimmed}.monitor"))
    }
}

/// Queries the active default sink's monitor source name via `pactl get-default-sink`.
pub fn default_sink_monitor() -> Option<String> {
    let out = std::process::Command::new("pactl")
        .args(["get-default-sink"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sink = String::from_utf8_lossy(&out.stdout);
    format_sink_monitor(&sink)
}

/// Queries active AEC sink via `pactl list short sinks`.
#[allow(dead_code)]
pub fn aec_sink() -> Option<String> {
    let output = std::process::Command::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_aec_name(&stdout)
}

fn sink_looks_private(default_sink: &str, pactl_list_sinks: &str) -> bool {
    let lower_default = default_sink.to_ascii_lowercase();
    if lower_default.contains("headphone")
        || lower_default.contains("headset")
        || lower_default.contains("bluez")
        || lower_default.contains("usb")
    {
        return true;
    }

    for block in pactl_list_sinks.split("Sink #") {
        if block.is_empty() {
            continue;
        }
        let mut matches_name = false;
        let mut active_port = String::new();
        for line in block.lines() {
            let trimmed = line.trim();
            if let Some(name) = trimmed.strip_prefix("Name:") {
                if name.trim() == default_sink {
                    matches_name = true;
                }
            }
            if let Some(port) = trimmed.strip_prefix("Active Port:") {
                active_port = port.trim().to_ascii_lowercase();
            }
        }
        if matches_name {
            if active_port.contains("headphone")
                || active_port.contains("headset")
                || active_port.contains("handsfree")
                || active_port.contains("bluez")
            {
                return true;
            }
        }
    }
    false
}

/// Queries default sink and checks if output is private (headphones/headset/bluez/usb).
pub fn output_is_private() -> bool {
    let default_sink_output = std::process::Command::new("pactl")
        .args(["get-default-sink"])
        .output();
    let default_sink = match default_sink_output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => return false,
    };

    let sinks_output = std::process::Command::new("pactl")
        .args(["list", "sinks"])
        .output();
    let sinks_str = match sinks_output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
        _ => String::new(),
    };

    sink_looks_private(&default_sink, &sinks_str)
}

impl Drop for Mic {
    /// Stops the reader; `kill_on_drop` takes care of the recorder.
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_aec_name() {
        let list = "0\talsa_input.pci\tmodule-alsa\tfloat32le\n1\tisle_aec.source\tmodule-null-sink\ts16le\n";
        assert_eq!(parse_aec_name(list), Some("isle_aec.source".to_string()));

        let empty = "0\talsa_input\n";
        assert_eq!(parse_aec_name(empty), None);
    }

    #[test]
    fn test_sink_looks_private() {
        // Built-in speaker (not private)
        let sinks_speaker = "Sink #0\n\tName: alsa_output.pci\n\tActive Port: analog-output-speaker\n";
        assert!(!sink_looks_private("alsa_output.pci", sinks_speaker));

        // Bluetooth sink by name
        assert!(sink_looks_private("bluez_output.foo", sinks_speaker));

        // USB headset by name
        assert!(sink_looks_private("alsa_output.usb-headset", sinks_speaker));

        // Built-in sink name but active port is headphones
        let sinks_headphones = "Sink #0\n\tName: alsa_output.pci\n\tActive Port: analog-output-headphones\n";
        assert!(sink_looks_private("alsa_output.pci", sinks_headphones));
    }

    #[test]
    fn test_format_sink_monitor() {
        assert_eq!(
            format_sink_monitor("alsa_output.pci-0000_03_00.6.HiFi__Speaker__sink\n"),
            Some("alsa_output.pci-0000_03_00.6.HiFi__Speaker__sink.monitor".to_string())
        );
        assert_eq!(
            format_sink_monitor("alsa_output.foo.monitor"),
            Some("alsa_output.foo.monitor".to_string())
        );
        assert_eq!(format_sink_monitor("   \n"), None);
    }
}
