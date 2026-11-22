// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! Barge-in detection: measures audio RMS with optional speaker-monitor echo tracking and pre-roll handoff.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::mic::{self, Mic};

const PREROLL_MAX_SAMPLES: usize = 6400; // 400ms @ 16kHz
const MONITOR_ACTIVE_RMS: f64 = 200.0;

pub struct Interruption {
    pub preroll: Vec<i16>,
    pub mic: Mic,
}

/// Computes root-mean-square energy of 16-bit PCM samples.
pub fn chunk_rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

pub struct BargeInDetector {
    aec: bool,
    startup_ms: u64,
    quiet_floor: f64,
    echo_gain: f64,
    echo_cal_ms: u64,
    fallback_floor: f64,
    fallback_settle_ms: u64,
    streak_ms: u64,
    preroll: VecDeque<Vec<i16>>,
    preroll_samples: usize,
    last_rms: f64,
    last_thresh: f64,
}

impl BargeInDetector {
    pub fn new(aec: bool) -> Self {
        Self {
            aec,
            startup_ms: 0,
            quiet_floor: 100.0,
            echo_gain: 0.0,
            echo_cal_ms: 0,
            fallback_floor: 0.0,
            fallback_settle_ms: 0,
            streak_ms: 0,
            preroll: VecDeque::new(),
            preroll_samples: 0,
            last_rms: 0.0,
            last_thresh: 0.0,
        }
    }

    pub fn feed(&mut self, samples: &[i16]) -> Option<Vec<i16>> {
        self.feed_with_ref(samples, None, true)
    }

    pub fn feed_with_ref(
        &mut self,
        samples: &[i16],
        mon_peak: Option<f64>,
        audible: bool,
    ) -> Option<Vec<i16>> {
        if samples.is_empty() {
            return None;
        }
        let chunk_ms = ((samples.len() as u64 * 1000) / mic::RATE as u64).max(1);
        let rms = chunk_rms(samples);
        self.push_preroll(samples.to_vec());

        if self.startup_ms < 100 {
            self.startup_ms += chunk_ms;
            if !audible && mon_peak.unwrap_or(0.0) < MONITOR_ACTIVE_RMS {
                self.quiet_floor = (self.quiet_floor * 0.7 + rms * 0.3).clamp(30.0, 800.0);
            }
            return None;
        }

        let thresh = if self.aec {
            500.0_f64.max(self.quiet_floor * 3.0)
        } else if let Some(mon) = mon_peak {
            if mon >= MONITOR_ACTIVE_RMS {
                if self.echo_cal_ms < 350 {
                    let ratio = (rms / mon).clamp(0.08, 2.5);
                    self.echo_gain = self.echo_gain.max(ratio);
                    self.echo_cal_ms += chunk_ms;
                    self.streak_ms = 0;
                    return None;
                }
                650.0_f64
                    .max(self.quiet_floor * 3.0)
                    .max(self.echo_gain * mon * 1.55)
            } else {
                550.0_f64.max(self.quiet_floor * 3.0)
            }
        } else if !audible {
            self.fallback_settle_ms = 0;
            self.fallback_floor = 0.0;
            550.0_f64.max(self.quiet_floor * 3.0)
        } else if self.fallback_settle_ms < 400 {
            if rms > 150.0 {
                self.fallback_floor = self.fallback_floor.max(rms);
                self.fallback_settle_ms += chunk_ms;
            }
            self.streak_ms = 0;
            return None;
        } else {
            900.0_f64.max(self.fallback_floor * 1.85)
        };

        self.last_rms = rms;
        self.last_thresh = thresh;

        if rms >= thresh {
            self.streak_ms += chunk_ms;
            if self.streak_ms >= 150 {
                self.streak_ms = 0;
                return Some(self.flatten_preroll());
            }
        } else {
            self.streak_ms = 0;
            let quiet_speaker = mon_peak.unwrap_or(0.0) < MONITOR_ACTIVE_RMS;
            if quiet_speaker && (!audible || self.aec || mon_peak.is_some()) {
                self.quiet_floor = (self.quiet_floor * 0.90 + rms * 0.10).clamp(30.0, 800.0);
            } else if let Some(mon) = mon_peak
                && mon >= MONITOR_ACTIVE_RMS
                && self.echo_cal_ms >= 350
            {
                let ratio = (rms / mon).clamp(0.08, 2.5);
                self.echo_gain = self.echo_gain * 0.95 + ratio * 0.05;
            }
        }

        None
    }

    fn push_preroll(&mut self, chunk: Vec<i16>) {
        self.preroll_samples += chunk.len();
        self.preroll.push_back(chunk);
        while self.preroll_samples > PREROLL_MAX_SAMPLES {
            if let Some(front) = self.preroll.pop_front() {
                self.preroll_samples -= front.len();
            } else {
                break;
            }
        }
    }

    fn flatten_preroll(&self) -> Vec<i16> {
        let mut flat = Vec::with_capacity(self.preroll_samples);
        for chunk in &self.preroll {
            flat.extend_from_slice(chunk);
        }
        flat
    }
}

/// Watches the microphone (and speaker monitor when not using AEC/headphones) for user speech to interrupt.
pub async fn watch(aec: bool, while_audible_only: bool) -> Option<Interruption> {
    if while_audible_only && !super::speak::is_audible() {
        return None;
    }

    let mut mic = match Mic::start_with(mic::aec_source().as_deref()) {
        Ok(m) => m,
        Err(_) => return None,
    };

    let mut monitor = if !aec {
        mic::default_sink_monitor().and_then(|dev| Mic::start_monitor(&dev).ok())
    } else {
        None
    };

    log::info!(
        "barge-in armed (aec={aec}, monitor={}, reply_only={while_audible_only})",
        monitor.is_some()
    );

    let mut detector = BargeInDetector::new(aec);
    let mut mon_window: VecDeque<(Instant, f64)> = VecDeque::new();
    let window_len = Duration::from_millis(300);

    while !while_audible_only || super::speak::is_audible() {
        tokio::select! {
            chunk = async {
                match monitor.as_mut() {
                    Some(m) => m.chunk().await,
                    None => std::future::pending().await,
                }
            }, if monitor.is_some() => {
                match chunk {
                    Some(c) => {
                        mon_window.push_back((Instant::now(), chunk_rms(&c)));
                    }
                    None => {
                        monitor = None;
                    }
                }
            }
            res = tokio::time::timeout(Duration::from_millis(120), mic.chunk()) => {
                match res {
                    Ok(Some(chunk)) => {
                        let now = Instant::now();
                        while mon_window
                            .front()
                            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > window_len)
                        {
                            mon_window.pop_front();
                        }
                        let mon_peak = if monitor.is_some() {
                            Some(mon_window.iter().map(|(_, r)| *r).fold(0.0, f64::max))
                        } else {
                            None
                        };
                        if let Some(preroll) = detector.feed_with_ref(&chunk, mon_peak, super::speak::is_audible()) {
                            drop(monitor);
                            super::speak::stop();
                            log::info!(
                                "barge-in triggered (rms={:.0}, thresh={:.0}, mon={:.0}, gain={:.2}, quiet={:.0})",
                                detector.last_rms,
                                detector.last_thresh,
                                mon_peak.unwrap_or(0.0),
                                detector.echo_gain,
                                detector.quiet_floor
                            );
                            return Some(Interruption { preroll, mic });
                        }
                    }
                    Ok(None) => break,
                    Err(_) => continue,
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_chunk(amp: f64, freq: f64, samples: usize) -> Vec<i16> {
        let mut out = vec![0i16; samples];
        for (i, s) in out.iter_mut().enumerate() {
            let t = i as f64 / mic::RATE as f64;
            *s = (amp * (2.0 * std::f64::consts::PI * freq * t).sin()) as i16;
        }
        out
    }

    #[test]
    fn speech_triggers_and_returns_preroll() {
        let mut detector = BargeInDetector::new(true);
        let quiet = vec![60i16; 800]; // 50ms chunks
        for _ in 0..4 {
            assert!(detector.feed_with_ref(&quiet, None, false).is_none());
        }

        // Conversational laptop mic speech (~1100 RMS)
        let speech = sine_chunk(1600.0, 220.0, 800);
        let mut result = None;
        for _ in 0..5 {
            if let Some(p) = detector.feed_with_ref(&speech, None, true) {
                result = Some(p);
                break;
            }
        }

        let preroll = result.expect("conversational speech should trigger interruption");
        assert!(preroll.len() <= PREROLL_MAX_SAMPLES + 800);
    }

    #[test]
    fn speaker_monitor_echo_does_not_self_interrupt() {
        let mut detector = BargeInDetector::new(false);
        let echo = sine_chunk(1700.0, 300.0, 800); // ~1200 RMS echo in mic
        let mon_rms = 8000.0;

        // Startup (100ms) + echo calibration (350ms) + ongoing playback
        for _ in 0..25 {
            assert!(
                detector
                    .feed_with_ref(&echo, Some(mon_rms), true)
                    .is_none()
            );
        }
    }

    #[test]
    fn voice_over_speaker_echo_or_pause_triggers() {
        let mut detector = BargeInDetector::new(false);
        let echo = sine_chunk(1400.0, 300.0, 800); // ~990 RMS echo
        let mon_rms = 6000.0;

        for _ in 0..10 {
            assert!(
                detector
                    .feed_with_ref(&echo, Some(mon_rms), true)
                    .is_none()
            );
        }

        // 1. Talking loudly over active speaker playback (~3000 RMS)
        let loud_voice = sine_chunk(4300.0, 220.0, 800);
        let mut triggered_over_echo = false;
        for _ in 0..5 {
            if detector
                .feed_with_ref(&loud_voice, Some(mon_rms), true)
                .is_some()
            {
                triggered_over_echo = true;
                break;
            }
        }
        assert!(triggered_over_echo);

        // 2. Normal speech (~1000 RMS) during a brief Piper pause (mon_peak < 200)
        let mut detector2 = BargeInDetector::new(false);
        let quiet = vec![50i16; 800];
        for _ in 0..3 {
            assert!(detector2.feed_with_ref(&quiet, Some(0.0), false).is_none());
        }
        let normal_voice = sine_chunk(1500.0, 220.0, 800);
        let mut triggered_pause = false;
        for _ in 0..5 {
            if detector2
                .feed_with_ref(&normal_voice, Some(0.0), true)
                .is_some()
            {
                triggered_pause = true;
                break;
            }
        }
        assert!(triggered_pause);
    }

    #[test]
    fn fallback_constant_echo_does_not_trigger() {
        let mut detector = BargeInDetector::new(false);
        let echo = sine_chunk(4000.0, 400.0, 320); // 20ms chunks

        for _ in 0..30 {
            assert!(detector.feed(&echo).is_none());
        }
        for _ in 0..25 {
            assert!(detector.feed(&echo).is_none());
        }
    }

    #[test]
    fn silence_never_triggers() {
        let mut detector = BargeInDetector::new(false);
        let silence = vec![0i16; 320];
        for _ in 0..50 {
            assert!(detector.feed(&silence).is_none());
        }
    }
}
