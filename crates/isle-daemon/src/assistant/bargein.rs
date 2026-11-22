// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! Barge-in detection: measures audio RMS and pre-roll buffers to interrupt speech playback.

use std::collections::VecDeque;
use std::time::Duration;

pub struct Interruption {
    pub preroll: Vec<i16>,
}

pub struct BargeInDetector {
    aec: bool,
    elapsed_ms: u64,
    floor_sum: f64,
    floor_count: u64,
    floor: f64,
    streak_ms: u64,
    preroll: VecDeque<Vec<i16>>,
    preroll_samples: usize,
}

impl BargeInDetector {
    pub fn new(aec: bool) -> Self {
        Self {
            aec,
            elapsed_ms: 0,
            floor_sum: 0.0,
            floor_count: 0,
            floor: 0.0,
            streak_ms: 0,
            preroll: VecDeque::new(),
            preroll_samples: 0,
        }
    }

    pub fn feed(&mut self, samples: &[i16]) -> Option<Vec<i16>> {
        let n = samples.len();
        if n == 0 {
            return None;
        }
        let chunk_ms = (n as u64 * 1000) / 16000;
        self.elapsed_ms += chunk_ms;

        let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
        let rms = (sum_sq / n as f64).sqrt();

        if self.elapsed_ms <= 400 {
            if !self.aec {
                self.floor_sum += rms;
                self.floor_count += 1;
                self.floor = self.floor_sum / max_one(self.floor_count);
            }
            self.push_preroll(samples.to_vec());
            return None;
        }

        let mult = if self.aec { 1.4 } else { 2.5 };
        let thresh = 2400.0_f64.max(self.floor * mult);

        if rms >= thresh {
            self.streak_ms += chunk_ms;
            self.push_preroll(samples.to_vec());
            if self.streak_ms >= 150 {
                let mut flat = Vec::with_capacity(self.preroll_samples);
                for chunk in &self.preroll {
                    flat.extend_from_slice(chunk);
                }
                self.streak_ms = 0;
                return Some(flat);
            }
        } else {
            self.streak_ms = 0;
            self.push_preroll(samples.to_vec());
        }

        None
    }

    fn push_preroll(&mut self, chunk: Vec<i16>) {
        self.preroll_samples += chunk.len();
        self.preroll.push_back(chunk);
        while self.preroll_samples > 9600 {
            if let Some(front) = self.preroll.pop_front() {
                self.preroll_samples -= front.len();
            } else {
                break;
            }
        }
    }
}

fn max_one(v: u64) -> f64 {
    if v == 0 { 1.0 } else { v as f64 }
}

pub async fn watch(aec: bool) -> Option<Interruption> {
    tokio::time::sleep(Duration::from_millis(250)).await;
    if !super::speak::is_audible() {
        return None;
    }

    let mut mic = match super::mic::Mic::start_with(super::mic::aec_source().as_deref()) {
        Ok(m) => m,
        Err(_) => return None,
    };

    let mut detector = BargeInDetector::new(aec);

    while super::speak::is_audible() {
        match tokio::time::timeout(Duration::from_millis(120), mic.chunk()).await {
            Ok(Some(chunk)) => {
                if let Some(preroll) = detector.feed(&chunk) {
                    super::speak::stop();
                    return Some(Interruption { preroll });
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_triggers_and_returns_preroll() {
        let mut detector = BargeInDetector::new(false);
        let silence_chunk = vec![100i16; 320];
        for _ in 0..20 {
            assert!(detector.feed(&silence_chunk).is_none());
        }

        let mut speech_chunk = vec![0i16; 320];
        for (i, s) in speech_chunk.iter_mut().enumerate() {
            let t = i as f64 / 16000.0;
            *s = (4000.0 * (2.0 * std::f64::consts::PI * 200.0 * t).sin()
                + 4000.0 * (2.0 * std::f64::consts::PI * 600.0 * t).sin()) as i16;
        }

        let mut result = None;
        for _ in 0..10 {
            if let Some(p) = detector.feed(&speech_chunk) {
                result = Some(p);
                break;
            }
        }

        let preroll = result.expect("should trigger interruption");
        assert!(preroll.len() <= 10400);
    }

    #[test]
    fn constant_echo_floor_does_not_trigger() {
        let mut detector = BargeInDetector::new(false);
        let mut echo_chunk = vec![0i16; 320];
        for (i, s) in echo_chunk.iter_mut().enumerate() {
            let t = i as f64 / 16000.0;
            *s = (8485.0 * (2.0 * std::f64::consts::PI * 400.0 * t).sin()) as i16;
        }

        for _ in 0..20 {
            detector.feed(&echo_chunk);
        }

        for _ in 0..25 {
            assert!(detector.feed(&echo_chunk).is_none());
        }
    }

    #[test]
    fn speech_12db_over_echo_triggers() {
        let mut detector = BargeInDetector::new(false);
        let mut echo_chunk = vec![0i16; 320];
        for (i, s) in echo_chunk.iter_mut().enumerate() {
            let t = i as f64 / 16000.0;
            *s = (3000.0 * (2.0 * std::f64::consts::PI * 400.0 * t).sin()) as i16;
        }
        for _ in 0..20 {
            detector.feed(&echo_chunk);
        }

        let mut speech_chunk = vec![0i16; 320];
        for (i, s) in speech_chunk.iter_mut().enumerate() {
            let t = i as f64 / 16000.0;
            *s = (12000.0 * (2.0 * std::f64::consts::PI * 400.0 * t).sin()) as i16;
        }

        let mut triggered = false;
        for _ in 0..10 {
            if detector.feed(&speech_chunk).is_some() {
                triggered = true;
                break;
            }
        }
        assert!(triggered);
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
