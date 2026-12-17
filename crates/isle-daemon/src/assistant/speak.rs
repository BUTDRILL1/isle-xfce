// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! Piper Text-to-Speech integration with streaming sentence delivery and selective speech.
//! Uses Piper (`en_GB-jenny_dioco-medium`, Irish female accent) piped into `paplay`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

const JENNY_REL: &str = "piper/voices/en_GB-jenny_dioco-medium.onnx";
const ALAN_REL: &str = "piper/voices/en_GB-alan-medium.onnx";
const BIN_REL: &str = "piper/piper/piper";
const MAX_SPOKEN_CHARS: usize = 700;

static EPOCH: AtomicU64 = AtomicU64::new(0);
static NARRATE_ON: AtomicBool = AtomicBool::new(true);
static TURN_FORCE_SPEAK: AtomicBool = AtomicBool::new(false);

pub fn epoch() -> u64 {
    EPOCH.load(Ordering::SeqCst)
}

pub fn set_narration(enabled: bool) {
    NARRATE_ON.store(enabled, Ordering::SeqCst);
}

pub fn set_turn_force_speak(force: bool) {
    TURN_FORCE_SPEAK.store(force, Ordering::SeqCst);
}

struct PiperProcess {
    piper: Child,
    paplay: Child,
}

struct SpeakState {
    process: Option<PiperProcess>,
    spoken_chars: usize,
    finished: bool,
    voice_mode: String,
    active_model: PathBuf,
    speech_speed: f32,
    last_narration: String,
    last_narration_at: Option<Instant>,
    written_any: bool,
}

static STATE: LazyLock<Mutex<SpeakState>> = LazyLock::new(|| {
    Mutex::new(SpeakState {
        process: None,
        spoken_chars: 0,
        finished: false,
        voice_mode: "random".to_string(),
        active_model: PathBuf::new(),
        speech_speed: 1.0,
        last_narration: String::new(),
        last_narration_at: None,
        written_any: false,
    })
});

fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("isle")
}

fn piper_bin() -> PathBuf {
    data_dir().join(BIN_REL)
}

fn jenny_path() -> PathBuf {
    data_dir().join(JENNY_REL)
}

fn alan_path() -> PathBuf {
    data_dir().join(ALAN_REL)
}

/// Checks if piper executable and at least one model are installed.
pub fn installed() -> bool {
    piper_bin().is_file() && (jenny_path().is_file() || alan_path().is_file())
}

/// Sets the voice mode ("jenny" | "alan" | "random").
pub fn set_voice_mode(mode: &str) {
    let normalized = match mode.trim().to_lowercase().as_str() {
        "jenny" => "jenny",
        "alan" => "alan",
        _ => "random",
    };
    if let Ok(mut state) = STATE.lock() {
        state.voice_mode = normalized.to_string();
    }
}

/// Sets speech playback speed multiplier (0.5..=2.0, default 1.0).
pub fn set_speech_speed(speed: f32) {
    let clamped = if speed.is_finite() {
        speed.clamp(0.5, 2.0)
    } else {
        1.0
    };
    if let Ok(mut state) = STATE.lock() {
        state.speech_speed = clamped;
    }
}

fn pick_model(mode: &str, jenny_path: &Path, alan_exists: bool, jenny_exists: bool, rand_even: bool, alan_path: &Path) -> PathBuf {
    match mode {
        "jenny" => {
            if jenny_exists {
                jenny_path.to_path_buf()
            } else if alan_exists {
                alan_path.to_path_buf()
            } else {
                jenny_path.to_path_buf()
            }
        }
        "alan" => {
            if alan_exists {
                alan_path.to_path_buf()
            } else if jenny_exists {
                jenny_path.to_path_buf()
            } else {
                alan_path.to_path_buf()
            }
        }
        _ => {
            if jenny_exists && alan_exists {
                if rand_even {
                    jenny_path.to_path_buf()
                } else {
                    alan_path.to_path_buf()
                }
            } else if jenny_exists {
                jenny_path.to_path_buf()
            } else if alan_exists {
                alan_path.to_path_buf()
            } else {
                jenny_path.to_path_buf()
            }
        }
    }
}

/// Checks if speech output is currently muted by user flag file (unless forced for live talkback).
pub fn muted() -> bool {
    if TURN_FORCE_SPEAK.load(Ordering::SeqCst) {
        return false;
    }
    let flag = dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("isle-speech-muted");
    flag.exists()
}

/// Resets state for a new turn.
pub fn begin_turn() {
    stop();
    EPOCH.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut state) = STATE.lock() {
        state.spoken_chars = 0;
        state.finished = false;
        state.last_narration.clear();
        state.last_narration_at = None;
        state.written_any = false;
        let rand_even = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos()
            & 1 == 0;
        let j_path = jenny_path();
        let a_path = alan_path();
        state.active_model = pick_model(
            &state.voice_mode,
            &j_path,
            a_path.is_file(),
            j_path.is_file(),
            rand_even,
            &a_path,
        );
    }
}

/// Immediately terminates active synthesis and playback.
pub fn stop() {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut state) = STATE.lock() {
        if let Some(mut proc) = state.process.take() {
            let _ = proc.piper.kill();
            let _ = proc.paplay.kill();
            let _ = proc.piper.wait();
            let _ = proc.paplay.wait();
        }
    }
}

/// Checks if speech is currently active (Piper or paplay is still running).
pub fn is_speaking() -> bool {
    if let Ok(mut state) = STATE.lock() {
        if let Some(ref mut proc) = state.process {
            let piper_alive = matches!(proc.piper.try_wait(), Ok(None));
            let paplay_alive = matches!(proc.paplay.try_wait(), Ok(None));
            if piper_alive || paplay_alive {
                true
            } else {
                state.process = None;
                false
            }
        } else {
            false
        }
    } else {
        false
    }
}

pub fn is_audible() -> bool {
    if let Ok(mut state) = STATE.lock() {
        if state.written_any {
            if let Some(ref mut proc) = state.process {
                let piper_alive = matches!(proc.piper.try_wait(), Ok(None));
                let paplay_alive = matches!(proc.paplay.try_wait(), Ok(None));
                if piper_alive || paplay_alive {
                    return true;
                } else {
                    state.process = None;
                    return false;
                }
            } else {
                return false;
            }
        } else {
            false
        }
    } else {
        false
    }
}

#[allow(dead_code)]
pub fn close_input() {
    if let Ok(mut state) = STATE.lock() {
        if let Some(proc) = state.process.as_mut() {
            proc.piper.stdin.take();
        }
    }
}

pub fn stream_if(ep: u64, say_so_far: &str) {
    if ep == epoch() {
        stream(say_so_far);
    }
}

/// Stops buffered/streamed draft speech without rotating the turn epoch so narration can continue.
pub fn retract_stream() {
    if let Ok(mut state) = STATE.lock() {
        if state.spoken_chars > 0 {
            if let Some(mut proc) = state.process.take() {
                let _ = proc.piper.kill();
                let _ = proc.paplay.kill();
                let _ = proc.piper.wait();
                let _ = proc.paplay.wait();
            }
            state.spoken_chars = 0;
            state.written_any = false;
        }
    }
}

/// Truncates text before any trailing JSON object or ```json fence so TTS never speaks JSON.
pub fn strip_json_blocks(text: &str) -> &str {
    let mut cut = text.len();
    if let Some(fence_idx) = text.find("```json") {
        cut = cut.min(fence_idx);
    }
    let bytes = text.as_bytes();
    for i in 0..cut {
        if bytes[i] == b'{' {
            let rest = text[i + 1..cut].trim_start();
            if rest.starts_with("\"actions\"")
                || rest.starts_with("\"done\"")
                || rest.starts_with("\"say\"")
                || rest.starts_with("\"listen\"")
                || rest.starts_with('}')
                || rest.is_empty()
            {
                cut = cut.min(i);
                break;
            }
        }
    }
    text[..cut].trim_end()
}

/// Clean markdown, code blocks, URLs, and formatting characters before speaking.
pub fn clean_text(text: &str) -> String {
    let text = strip_json_blocks(text);
    let mut cleaned = String::with_capacity(text.len());
    let mut in_code_block = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block {
            continue;
        }

        let mut in_inline_code = false;
        let chars = line.chars();
        for c in chars {
            if c == '`' {
                in_inline_code = !in_inline_code;
                continue;
            }
            if in_inline_code {
                continue;
            }
            if matches!(c, '*' | '_' | '#' | '>' | '{' | '}' | '[' | ']' | '"') {
                continue;
            }
            cleaned.push(c);
        }
        cleaned.push(' ');
    }

    // Strip basic URLs
    let words: Vec<&str> = cleaned
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect();

    words.join(" ")
}

/// Extracts complete sentences and returns (sentences_to_speak, consumed_len).
pub fn split_sentences(text: &str) -> (Vec<String>, usize) {
    let mut sentences = Vec::new();
    let mut last_end = 0;
    let chars: Vec<(usize, char)> = text.char_indices().collect();

    for i in 0..chars.len() {
        let (byte_idx, c) = chars[i];
        if c == '.' || c == '!' || c == '?' || c == '\n' {
            let next_is_space_or_end = if i + 1 < chars.len() {
                chars[i + 1].1.is_whitespace()
            } else {
                true
            };

            if next_is_space_or_end {
                let sentence = text[last_end..=byte_idx].trim();
                if !sentence.is_empty() {
                    sentences.push(sentence.to_string());
                }
                last_end = if i + 1 < chars.len() {
                    chars[i + 1].0
                } else {
                    text.len()
                };
            }
        }
    }

    (sentences, last_end)
}

fn write_to_piper(proc: &mut PiperProcess, text: &str) -> bool {
    let cleaned = clean_text(text);
    if cleaned.trim().is_empty() {
        return true;
    }
    if let Some(stdin) = proc.piper.stdin.as_mut() {
        if writeln!(stdin, "{}", cleaned).is_ok() && stdin.flush().is_ok() {
            return true;
        }
    }
    false
}

fn ensure_process(state: &mut SpeakState) -> bool {
    if state.process.is_some() {
        return true;
    }
    if !installed() || muted() {
        return false;
    }

    let mut piper_cmd = Command::new(piper_bin());
    let model_to_use = if state.active_model.as_os_str().is_empty() {
        jenny_path()
    } else {
        state.active_model.clone()
    };
    let length_scale = 1.0 / state.speech_speed.clamp(0.5, 2.0);
    piper_cmd
        .arg("--model")
        .arg(model_to_use)
        .arg("--length_scale")
        .arg(format!("{length_scale:.2}"))
        .arg("--output-raw")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut piper = match piper_cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            log::warn!("Failed to spawn piper: {e}");
            return false;
        }
    };

    let piper_stdout = match piper.stdout.take() {
        Some(out) => out,
        None => return false,
    };

    let mut paplay_cmd = Command::new("paplay");
    paplay_cmd
        .arg("--raw")
        .arg("--rate=22050")
        .arg("--channels=1")
        .arg("--format=s16le")
        .stdin(Stdio::from(piper_stdout))
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let paplay = match paplay_cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            log::warn!("Failed to spawn paplay: {e}");
            let _ = piper.kill();
            return false;
        }
    };

    state.process = Some(PiperProcess { piper, paplay });
    true
}

/// Feeds newly formed complete sentences during streaming of final answer.
pub fn stream(say_so_far: &str) {
    if !installed() || muted() {
        return;
    }
    let say_so_far = strip_json_blocks(say_so_far);

    let mut state = match STATE.lock() {
        Ok(s) => s,
        Err(_) => return,
    };

    if state.finished || state.spoken_chars >= MAX_SPOKEN_CHARS {
        return;
    }

    if say_so_far.len() <= state.spoken_chars {
        return;
    }
    if !say_so_far.is_char_boundary(state.spoken_chars) {
        state.spoken_chars = 0;
    }

    let new_content = &say_so_far[state.spoken_chars..];
    let (sentences, consumed) = split_sentences(new_content);

    if !sentences.is_empty() {
        if ensure_process(&mut state) {
            for sentence in sentences {
                if let Some(proc) = state.process.as_mut() {
                    if write_to_piper(proc, &sentence) {
                        state.written_any = true;
                    }
                }
            }
            state.spoken_chars += consumed;
        }
    }
}

pub fn filter_narration(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_string();
    while s.ends_with('…') || s.ends_with("...") {
        if s.ends_with('…') {
            s.pop();
        } else {
            s.truncate(s.len() - 3);
        }
        s = s.trim().to_string();
    }
    if s.is_empty() {
        return None;
    }
    let lower = s.to_lowercase();
    if matches!(lower.as_str(), "thinking" | "working" | "hearing" | "transcribing") {
        return None;
    }
    if s.chars().count() > 140 {
        let mut char_indices: Vec<usize> = s.char_indices().map(|(idx, _)| idx).collect();
        char_indices.push(s.len());
        if char_indices.len() > 141 {
            let limit_idx = char_indices[140];
            let sub = &s[..limit_idx];
            if let Some(last_space) = sub.rfind(|c: char| c.is_whitespace()) {
                s = s[..last_space].trim().to_string();
            } else {
                s = sub.trim().to_string();
            }
        }
    }
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn narrate(line: &str) {
    if !NARRATE_ON.load(Ordering::SeqCst) || !installed() || muted() {
        return;
    }
    let filtered = match filter_narration(line) {
        Some(f) => f,
        None => return,
    };

    let mut state = match STATE.lock() {
        Ok(s) => s,
        Err(_) => return,
    };

    if state.finished || state.spoken_chars > 0 {
        return;
    }
    if state.last_narration == filtered {
        return;
    }
    if state.last_narration_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(2500)) {
        return;
    }

    let cleaned = clean_text(&filtered);
    if cleaned.trim().is_empty() {
        return;
    }

    if ensure_process(&mut state) {
        if let Some(proc) = state.process.as_mut() {
            if write_to_piper(proc, &cleaned) {
                state.written_any = true;
            }
        }
        state.last_narration = filtered;
        state.last_narration_at = Some(Instant::now());
    }
}

/// Speaks any remaining unspoken content when the reply turn completes.
pub fn finish(say: &str) {
    if !installed() || muted() {
        if let Ok(mut state) = STATE.lock() {
            if let Some(proc) = state.process.as_mut() {
                proc.piper.stdin.take();
            }
        }
        return;
    }
    let say = strip_json_blocks(say);

    let mut state = match STATE.lock() {
        Ok(s) => s,
        Err(_) => return,
    };

    if state.finished {
        if let Some(proc) = state.process.as_mut() {
            proc.piper.stdin.take();
        }
        return;
    }
    state.finished = true;

    if say.len() > state.spoken_chars && state.spoken_chars < MAX_SPOKEN_CHARS {
        if !say.is_char_boundary(state.spoken_chars) {
            state.spoken_chars = 0;
        }
        let remainder = &say[state.spoken_chars..];
        let cleaned = clean_text(remainder);
        if !cleaned.trim().is_empty() && ensure_process(&mut state) {
            if let Some(proc) = state.process.as_mut() {
                if write_to_piper(proc, &cleaned) {
                    state.written_any = true;
                }
            }
        }
        state.spoken_chars = say.len();
    }

    // Drop piper stdin to signal EOF so speech finishes and process exits cleanly
    if let Some(proc) = state.process.as_mut() {
        proc.piper.stdin.take();
    }
}

/// Speaks an interactive command approval question.
pub fn offer(why: &str) {
    if !installed() || muted() {
        return;
    }
    begin_turn();

    let mut state = match STATE.lock() {
        Ok(s) => s,
        Err(_) => return,
    };

    let text = if why.trim().is_empty() {
        "Shall I run this command for you?".to_string()
    } else {
        format!("Shall I run this: {}?", why.trim())
    };

    if ensure_process(&mut state) {
        let written = if let Some(proc) = state.process.as_mut() {
            let res = write_to_piper(proc, &text);
            proc.piper.stdin.take();
            res
        } else {
            false
        };
        if written {
            state.written_any = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_text() {
        let input = "Here is `some code` and a link: https://example.com.\n```bash\necho ignore\n```\n**Bold** text!";
        let cleaned = clean_text(input);
        assert_eq!(cleaned.trim(), "Here is and a link: Bold text!");
    }

    #[test]
    fn test_split_sentences() {
        let input = "First sentence. Second sentence! Incomplete part";
        let (sentences, consumed) = split_sentences(input);
        assert_eq!(sentences.len(), 2);
        assert_eq!(sentences[0], "First sentence.");
        assert_eq!(sentences[1], "Second sentence!");
        assert_eq!(input[consumed..].trim(), "Incomplete part");
    }

    #[test]
    fn test_pick_model() {
        let j = PathBuf::from("/jenny.onnx");
        let a = PathBuf::from("/alan.onnx");

        // Jenny mode
        assert_eq!(pick_model("jenny", &j, true, true, true, &a), j);
        assert_eq!(pick_model("jenny", &j, true, false, true, &a), a); // fallback

        // Alan mode
        assert_eq!(pick_model("alan", &j, true, true, true, &a), a);
        assert_eq!(pick_model("alan", &j, false, true, true, &a), j); // fallback

        // Random mode with both present
        assert_eq!(pick_model("random", &j, true, true, true, &a), j);
        assert_eq!(pick_model("random", &j, true, true, false, &a), a);

        // Random mode with only jenny
        assert_eq!(pick_model("random", &j, false, true, true, &a), j);
        assert_eq!(pick_model("random", &j, false, true, false, &a), j);
    }

    #[test]
    fn test_filter_narration() {
        assert_eq!(filter_narration("Thinking..."), None);
        assert_eq!(filter_narration("Working…"), None);
        assert_eq!(filter_narration(""), None);
        assert_eq!(filter_narration("Hearing"), None);
        assert_eq!(filter_narration("Searching Downloads for ttd…").as_deref(), Some("Searching Downloads for ttd"));

        let long = "a".repeat(200);
        let filtered = filter_narration(&long).unwrap();
        assert!(filtered.chars().count() <= 140);
    }

    #[test]
    fn test_epoch_and_stream_if() {
        let e1 = epoch();
        begin_turn();
        let e2 = epoch();
        assert!(e2 > e1);
        stop();
        let e3 = epoch();
        assert!(e3 > e2);

        stream_if(e3, "Hello");
    }

    #[test]
    fn test_narration_dedupe_and_throttle() {
        begin_turn();
        set_narration(true);
        narrate("Checking status");
        narrate("Checking status");
    }

    #[test]
    fn test_retract_stream_keeps_epoch_and_resets_spoken_chars() {
        begin_turn();
        let e_before = epoch();
        if let Ok(mut state) = STATE.lock() {
            state.spoken_chars = 42;
            state.written_any = true;
        }
        retract_stream();
        assert_eq!(epoch(), e_before);
        if let Ok(state) = STATE.lock() {
            assert_eq!(state.spoken_chars, 0);
            assert!(!state.written_any);
        }
        stop();
        assert!(epoch() > e_before);
    }
}
