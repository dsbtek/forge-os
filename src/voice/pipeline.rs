#![allow(dead_code)]

use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info_span, warn, Instrument};

use crate::{
    model::provider::BoxFuture,
    observability::{debug_payloads_enabled, format_error_chain, redact_url_for_log, truncate_for_debug},
    storage::{create_private_file, data_home_directory, ensure_private_directory},
};

pub const DEFAULT_WAKE_PHRASE: &str = "Hey Forge";
pub const GATEWAY_AUDIO_MODEL: &str = "lfm3-audio-2b";
pub const MAX_STT_AUDIO_BYTES: usize = 10 * 1024 * 1024;
const MAX_TTS_AUDIO_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct AudioInput {
    pub pcm_bytes: Vec<u8>,
    pub sample_rate_hz: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Transcript {
    pub text: String,
    pub editable: bool,
}

#[derive(Clone, Debug)]
pub struct AudioOutput {
    pub spoken_chars: usize,
    pub backend: String,
}

pub trait WakeWordDetector: Send {
    fn wake_phrase(&self) -> &str;
    fn start(&mut self) -> Result<()>;
    fn stop(&mut self) -> Result<()>;
}

pub trait SpeechToText: Send + Sync {
    fn transcribe<'a>(&'a self, audio: AudioInput) -> BoxFuture<'a, Result<Transcript>>;
}

pub trait TextToSpeech: Send + Sync {
    fn synthesize<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<AudioOutput>>;
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceSessionState {
    Idle,
    WakeDetected,
    Listening,
    Transcribing,
    Planning,
    AwaitingApproval,
    Executing,
    Verifying,
    Speaking,
    Error,
    Complete,
    Cancelled,
}

impl VoiceSessionState {
    /// States in which no active voice capture, thinking, or speaking is in progress,
    /// so the background wake-word loop is eligible to listen for the wake phrase.
    pub fn is_wake_eligible(self) -> bool {
        matches!(
            self,
            Self::Idle | Self::Complete | Self::Cancelled | Self::Error
        )
    }
}

/// Accessible ambient overlay projection (TDD §4.2 & §5.2).
/// Colour is never the sole status signal: every state carries an explicit text label and controls.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AmbientOverlayState {
    pub state: VoiceSessionState,
    pub label: &'static str,
    pub accent_hex: &'static str,
    pub mic_active: bool,
    pub muted: bool,
    pub audio_level: f32,
    pub text_fallback_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_reply: Option<String>,
    pub controls: Vec<&'static str>,
}

/// Stateful voice session machine enforcing TDD §4.1 lifecycle and immediate stop/mute/interrupt.
#[derive(Clone, Debug)]
pub struct VoiceSessionMachine {
    state: VoiceSessionState,
    muted: bool,
    transcript: Option<String>,
    assistant_reply: Option<String>,
}

impl Default for VoiceSessionMachine {
    fn default() -> Self {
        Self {
            state: VoiceSessionState::Idle,
            muted: false,
            transcript: None,
            assistant_reply: None,
        }
    }
}

impl VoiceSessionMachine {
    pub fn state(&self) -> VoiceSessionState {
        self.state
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if muted && matches!(self.state, VoiceSessionState::WakeDetected | VoiceSessionState::Listening) {
            self.state = VoiceSessionState::Idle;
        }
    }

    pub fn start_listening(&mut self, stt_enabled: bool) -> Result<()> {
        if !stt_enabled {
            bail!("Speech-to-text is disabled. Enable it with `forgeos voice enable-stt` or switch to typing.");
        }
        if self.muted {
            bail!("Microphone is muted. Unmute with `forgeos voice unmute` or switch to typing.");
        }
        self.transcript = None;
        self.state = VoiceSessionState::Listening;
        Ok(())
    }

    pub fn on_wake_detected(&mut self, wake_enabled: bool, stt_enabled: bool) -> Result<()> {
        if !wake_enabled || !stt_enabled || self.muted {
            bail!("Wake detection ignored because wake/STT is disabled or microphone is muted");
        }
        self.state = VoiceSessionState::WakeDetected;
        self.state = VoiceSessionState::Listening;
        Ok(())
    }

    pub fn submit_transcript(&mut self, text: impl Into<String>) -> Result<()> {
        let cleaned = text.into().trim().to_owned();
        if cleaned.is_empty() {
            bail!("Transcript must not be empty");
        }
        self.transcript = Some(cleaned);
        self.state = VoiceSessionState::Planning;
        Ok(())
    }

    pub fn transition(&mut self, next: VoiceSessionState) {
        self.state = next;
    }

    pub fn set_assistant_reply(&mut self, reply: Option<String>) {
        self.assistant_reply = reply.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty());
    }

    pub fn last_assistant_reply(&self) -> Option<&str> {
        self.assistant_reply.as_deref()
    }

    /// Immediate stop/cancel/interrupt from any state.
    pub fn stop(&mut self) {
        self.state = match self.state {
            VoiceSessionState::Executing | VoiceSessionState::AwaitingApproval => {
                VoiceSessionState::Cancelled
            }
            _ => VoiceSessionState::Idle,
        };
    }

    pub fn overlay_state(&self) -> AmbientOverlayState {
        self.overlay_state_with_level(0.0)
    }

    pub fn overlay_state_with_level(&self, raw_audio_level: f32) -> AmbientOverlayState {
        let (label, accent_hex, mic_active, controls) = match self.state {
            VoiceSessionState::Idle => (
                "Idle",
                "#94A3B8",
                false,
                vec!["open_ui", "mute", "type"],
            ),
            VoiceSessionState::WakeDetected => ("Wake detected", "#0EA5FF", true, vec!["cancel"]),
            VoiceSessionState::Listening => (
                "Listening",
                "#0EA5FF",
                true,
                vec!["stop", "mute", "switch_to_typing"],
            ),
            VoiceSessionState::Transcribing => (
                "Transcribing",
                "#0EA5FF",
                false,
                vec!["edit", "submit", "cancel"],
            ),
            VoiceSessionState::Planning => (
                "Thinking",
                "#6366F1",
                false,
                vec!["cancel", "open_task_details"],
            ),
            VoiceSessionState::AwaitingApproval => (
                "Awaiting approval",
                "#F59E0B",
                false,
                vec!["approve", "reject", "edit"],
            ),
            VoiceSessionState::Executing => (
                "Executing",
                "#0EA5FF",
                false,
                vec!["cancel", "inspect_plan"],
            ),
            VoiceSessionState::Verifying => ("Verifying", "#6366F1", false, vec!["cancel"]),
            VoiceSessionState::Speaking => (
                "Speaking",
                "#0EA5FF",
                false,
                vec!["interrupt", "pause", "repeat"],
            ),
            VoiceSessionState::Error => ("Error", "#EF4444", false, vec!["retry", "inspect", "stop"]),
            VoiceSessionState::Complete => (
                "Complete",
                "#10B981",
                false,
                vec!["follow_up", "dismiss", "open_dashboard"],
            ),
            VoiceSessionState::Cancelled => ("Cancelled", "#F59E0B", false, vec!["dismiss"]),
        };
        let active_mic = mic_active && !self.muted;
        let clamped_level = if active_mic && raw_audio_level.is_finite() {
            raw_audio_level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        AmbientOverlayState {
            state: self.state,
            label,
            accent_hex,
            mic_active: active_mic,
            muted: self.muted,
            audio_level: clamped_level,
            text_fallback_available: true,
            transcript: self.transcript.clone(),
            assistant_reply: self.assistant_reply.clone(),
            controls,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceCapabilities {
    pub os: &'static str,
    pub audio_capture_backend: Option<&'static str>,
    pub audio_playback_backend: Option<&'static str>,
    pub local_stt_backend: Option<&'static str>,
    pub local_tts_backend: Option<&'static str>,
    pub gateway_audio_model: &'static str,
    pub wake_word_engine: Option<&'static str>,
    pub text_fallback: bool,
    pub notes: &'static str,
}

/// Probe local PATH honestly for audio capture, playback, STT, and TTS backends.
pub fn detect_voice_capabilities() -> VoiceCapabilities {
    let audio_capture_backend = first_on_path(&["pw-record", "arecord", "rec"]);
    let audio_playback_backend = first_on_path(&["pw-play", "paplay", "aplay"]);
    let local_stt_backend = first_on_path(&["whisper-cli", "whisper", "vosk-transcriber"]);
    let local_tts_backend = first_on_path(&["piper", "espeak-ng", "espeak", "spd-say"]);
    let wake_word_engine = audio_capture_backend
        .map(|_| "rolling-stt-wake (pw-record/arecord + lfm3-audio-2b)");
    VoiceCapabilities {
        os: std::env::consts::OS,
        audio_capture_backend,
        audio_playback_backend,
        local_stt_backend,
        local_tts_backend,
        gateway_audio_model: GATEWAY_AUDIO_MODEL,
        wake_word_engine,
        text_fallback: true,
        notes: "Supports local binaries, rolling wake-word loop, and gateway lfm3-audio-2b (/v1/audio/transcriptions, /v1/audio/speech); unavailable backends fall back to text.",
    }
}

/// Compute a normalized RMS amplitude in `0.0..=1.0` from little-endian signed 16-bit PCM bytes.
/// Used transiently for live voice-reactive overlay animations; no audio samples are retained.
pub fn compute_pcm_rms_normalized(pcm_s16le: &[u8]) -> f32 {
    let sample_count = pcm_s16le.len() / 2;
    if sample_count == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for chunk in pcm_s16le.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        sum_sq += sample * sample;
    }
    let rms = (sum_sq / sample_count as f64).sqrt();
    // Apply gentle perceptual gain so normal speech fills 0.2..0.9 cleanly.
    ((rms * 3.2) as f32).clamp(0.0, 1.0)
}

fn read_wav_tail_rms(path: &Path) -> f32 {
    const TAIL_BYTES: usize = 1600; // ~50 ms of 16 kHz mono s16le
    let Ok(mut file) = fs::File::open(path) else {
        return 0.0;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return 0.0;
    };
    if len <= 44 {
        return 0.0;
    }
    let pcm_len = (len - 44) as usize;
    let to_read = pcm_len.min(TAIL_BYTES);
    let start = len - to_read as u64;
    if file.seek(SeekFrom::Start(start)).is_err() {
        return 0.0;
    }
    let mut buf = vec![0u8; to_read];
    if file.read_exact(&mut buf).is_err() {
        return 0.0;
    }
    compute_pcm_rms_normalized(&buf)
}

/// Compute the peak normalized RMS across 50ms windows of a 16kHz mono s16le WAV buffer.
/// Returns `0.0` if the buffer has no PCM samples beyond the 44-byte WAV header.
/// Used to skip sending pure silence to STT during background wake-word listening.
pub fn wav_pcm_peak_rms(wav_bytes: &[u8]) -> f32 {
    if wav_bytes.len() <= 44 {
        return 0.0;
    }
    const WINDOW_BYTES: usize = 1600; // ~50 ms of 16 kHz mono s16le
    let pcm = &wav_bytes[44..];
    let mut peak = 0.0f32;
    for chunk in pcm.chunks(WINDOW_BYTES) {
        let rms = compute_pcm_rms_normalized(chunk);
        if rms > peak {
            peak = rms;
        }
    }
    peak
}

/// Record a bounded ephemeral mono 16kHz WAV clip from the local microphone using `pw-record` or `arecord`.
/// Stops early when `stop_flag` becomes true and immediately deletes the temporary file from disk
/// so no raw audio is retained by default.
pub fn record_ephemeral_wav(max_duration: Duration, stop_flag: &AtomicBool) -> Result<AudioInput> {
    record_ephemeral_wav_with_level(max_duration, stop_flag, None)
}

/// Record a wake-word listening chunk: captures `base_duration` and, if speech is still active
/// at the end of the window, extends up to `max_extension` so a spoken wake phrase + command
/// is not sliced in half at a chunk boundary.
pub fn record_wake_chunk(
    base_duration: Duration,
    max_extension: Duration,
    stop_flag: &AtomicBool,
    audio_level_out: Option<&AtomicU32>,
) -> Result<AudioInput> {
    record_ephemeral_wav_adaptive(base_duration, max_extension, stop_flag, audio_level_out)
}

/// Same as `record_ephemeral_wav`, while optionally publishing transient smoothed RMS amplitude
/// (`0.0..=1.0` stored as `f32::to_bits()`) into `audio_level_out` for voice-reactive UI feedback.
pub fn record_ephemeral_wav_with_level(
    max_duration: Duration,
    stop_flag: &AtomicBool,
    audio_level_out: Option<&AtomicU32>,
) -> Result<AudioInput> {
    record_ephemeral_wav_adaptive(max_duration, Duration::ZERO, stop_flag, audio_level_out)
}

fn record_ephemeral_wav_adaptive(
    base_duration: Duration,
    max_extension: Duration,
    stop_flag: &AtomicBool,
    audio_level_out: Option<&AtomicU32>,
) -> Result<AudioInput> {
    let prefer_pulse = std::env::var("PULSE_SERVER")
        .ok()
        .is_some_and(|v| v.trim().starts_with("tcp:"));
    let order: [&'static str; 3] = if prefer_pulse {
        ["parecord", "pw-record", "arecord"]
    } else {
        ["pw-record", "parecord", "arecord"]
    };
    let recorders: Vec<&'static str> = order
        .into_iter()
        .filter(|bin| first_on_path(&[*bin]).is_some())
        .collect();
    if recorders.is_empty() {
        bail!("No local microphone recorder (`pw-record`, `parecord`, or `arecord`) found on PATH");
    }

    let mut errors: Vec<String> = Vec::new();
    for recorder in &recorders {
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }
        match record_with_single_backend(
            recorder,
            base_duration,
            max_extension,
            stop_flag,
            audio_level_out,
        ) {
            Ok(audio) => return Ok(audio),
            Err(err) => {
                debug!(
                    recorder = *recorder,
                    error = %err,
                    "Microphone recorder backend failed; trying next fallback if available"
                );
                errors.push(format!("{recorder}: {err}"));
            }
        }
    }

    bail!(
        "Captured audio clip was empty (all recorders failed: {})",
        errors.join("; ")
    )
}

fn record_with_single_backend(
    recorder: &str,
    base_duration: Duration,
    max_extension: Duration,
    stop_flag: &AtomicBool,
    audio_level_out: Option<&AtomicU32>,
) -> Result<AudioInput> {
    let started = Instant::now();
    static NEXT_REC: AtomicU64 = AtomicU64::new(1);
    let tmp_dir = data_home_directory()?.join("forgeos").join("tmp-audio");
    ensure_private_directory(&tmp_dir, "temporary audio")?;
    let tmp_path = tmp_dir.join(format!(
        "rec-{}-{}.wav",
        std::process::id(),
        NEXT_REC.fetch_add(1, Ordering::Relaxed)
    ));

    let mut cmd = Command::new(recorder);
    if recorder == "pw-record" {
        cmd.args(["--format", "s16", "--rate", "16000", "--channels", "1"])
            .arg(&tmp_path);
    } else if recorder == "parecord" {
        cmd.args([
            "--format=s16le",
            "--rate=16000",
            "--channels=1",
            "--file-format=wav",
        ])
        .arg(&tmp_path);
    } else {
        cmd.args(["-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "wav"])
            .arg(&tmp_path);
    }
    cmd.env_remove("API_KEY")
        .env_remove("GEMINI_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Could not start microphone recorder '{recorder}'"))?;
    let pid = child.id();
    let base_deadline = Instant::now() + base_duration;
    let hard_deadline = base_deadline + max_extension;
    let mut exited_early: Option<std::process::ExitStatus> = None;
    let mut silent_tail_ticks: u32 = 0;

    while !stop_flag.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= hard_deadline {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            exited_early = Some(status);
            break;
        }
        let level = read_wav_tail_rms(&tmp_path);
        if let Some(level_atom) = audio_level_out {
            level_atom.store(level.to_bits(), Ordering::Relaxed);
        }
        if now >= base_deadline {
            // In extension window: stop once the user pauses for ~250ms (5 ticks * 50ms).
            if level < 0.025 {
                silent_tail_ticks += 1;
                if silent_tail_ticks >= 5 {
                    break;
                }
            } else {
                silent_tail_ticks = 0;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(level_atom) = audio_level_out {
        level_atom.store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    // Send SIGINT so pw-record / parecord / arecord cleanly flushes the WAV header before exiting.
    // Use `/bin/sh -c "kill -INT ..."` so it relies on the POSIX shell builtin rather than
    // an external `kill` binary (which may be absent in minimal container images).
    #[cfg(unix)]
    if exited_early.is_none() && matches!(child.try_wait(), Ok(None)) {
        let _ = Command::new("/bin/sh")
            .args(["-c", &format!("kill -INT {pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let grace_deadline = Instant::now() + Duration::from_millis(500);
    let mut final_status = exited_early;
    while final_status.is_none() && Instant::now() < grace_deadline {
        if let Ok(Some(status)) = child.try_wait() {
            final_status = Some(status);
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if final_status.is_none() {
        let _ = child.kill();
        final_status = child.wait().ok();
    }

    let mut stderr_buf = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut stderr_buf);
    }
    let stderr_snippet = truncate_for_debug(&stderr_buf, 240);

    let bytes = fs::read(&tmp_path).unwrap_or_default();
    let _ = fs::remove_file(&tmp_path);

    let elapsed_ms = started.elapsed().as_millis() as u64;
    if bytes.len() <= 44 {
        let status_desc = final_status
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        debug!(
            recorder,
            exit_status = %status_desc,
            elapsed_ms,
            bytes = bytes.len(),
            stderr = %stderr_snippet,
            "Microphone recorder produced no audio samples"
        );
        if stderr_snippet.is_empty() {
            bail!("exited after {elapsed_ms}ms with status {status_desc} and 0 audio samples");
        }
        bail!(
            "exited after {elapsed_ms}ms with status {status_desc}: {stderr_snippet}"
        );
    }
    if bytes.len() > MAX_STT_AUDIO_BYTES {
        bail!("Captured audio clip exceeds {MAX_STT_AUDIO_BYTES}-byte limit");
    }
    debug!(
        recorder,
        elapsed_ms,
        bytes = bytes.len(),
        "Microphone audio capture completed"
    );
    Ok(AudioInput {
        pcm_bytes: bytes,
        sample_rate_hz: 16_000,
    })
}

/// Case-insensitive, punctuation-tolerant, STT-drift-tolerant wake-phrase detector.
/// Returns `Some(remainder)` when `wake_phrase` is detected in `transcript` (where `remainder`
/// is any inline command spoken immediately after the wake phrase, or empty if only the wake phrase was spoken).
pub fn match_wake_phrase(transcript: &str, wake_phrase: &str) -> Option<String> {
    let normalize_words = |s: &str| -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let wake_words = normalize_words(wake_phrase);
    if wake_words.is_empty() {
        return None;
    }
    let transcript_words = normalize_words(transcript);
    if transcript_words.is_empty() {
        return None;
    }

    // 1. Exact normalized multi-word match (fast path).
    if transcript_words.len() >= wake_words.len() {
        for i in 0..=(transcript_words.len() - wake_words.len()) {
            if transcript_words[i..i + wake_words.len()] == wake_words[..] {
                let remainder = transcript_words[i + wake_words.len()..].join(" ");
                return Some(remainder);
            }
        }
    }

    // 2. Merged compound token match (e.g., "heyforge" matching "hey forge").
    if wake_words.len() >= 2 {
        let joined_wake = wake_words.concat();
        for (i, w) in transcript_words.iter().enumerate() {
            if *w == joined_wake || (joined_wake.len() >= 6 && levenshtein_ascii(w, &joined_wake) <= 1) {
                let remainder = transcript_words[i + 1..].join(" ");
                return Some(remainder);
            }
        }
    }

    // 3. Phonetic / STT-drift-tolerant multi-word match (e.g. "hey forj", "hi forge", "hey forged").
    if transcript_words.len() >= wake_words.len() {
        for i in 0..=(transcript_words.len() - wake_words.len()) {
            let window = &transcript_words[i..i + wake_words.len()];
            let all_match = window
                .iter()
                .zip(wake_words.iter())
                .enumerate()
                .all(|(idx, (heard, target))| wake_word_token_matches(heard, target, idx == 0 && wake_words.len() > 1));
            if all_match {
                let remainder = transcript_words[i + wake_words.len()..].join(" ");
                return Some(remainder);
            }
        }
    }

    None
}

fn wake_word_token_matches(heard: &str, target: &str, is_greeting_prefix: bool) -> bool {
    if heard == target {
        return true;
    }
    if is_greeting_prefix && target == "hey" {
        return matches!(heard, "hi" | "ok" | "okay" | "hay" | "he" | "a");
    }
    if target == "forge" {
        if matches!(heard, "forj" | "forged" | "forges" | "ford" | "four" | "fort" | "fords") {
            return true;
        }
    }
    // Allow 1-edit typo on distinctive words (>= 4 chars) to handle minor STT drift.
    if target.len() >= 4 && heard.len() >= 4 && levenshtein_ascii(heard, target) <= 1 {
        return true;
    }
    false
}

fn levenshtein_ascii(a: &str, b: &str) -> usize {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn first_on_path(candidates: &[&'static str]) -> Option<&'static str> {
    let path_var = std::env::var_os("PATH")?;
    for &bin in candidates {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(bin).is_file() {
                return Some(bin);
            }
        }
    }
    None
}

/// Local TTS adapter invoking an installed local speech synthesizer (no cloud audio).
pub struct LocalSystemTts;

impl TextToSpeech for LocalSystemTts {
    fn synthesize<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<AudioOutput>> {
        let span = info_span!("voice.tts.local", chars = text.trim().chars().count());
        Box::pin(async move {
            let started = Instant::now();
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 1000 {
                bail!("TTS text must be between 1 and 1000 bytes");
            }
            let Some(bin) = first_on_path(&["espeak-ng", "espeak", "spd-say"]) else {
                warn!("No local TTS engine (espeak-ng, espeak, spd-say) found on PATH");
                bail!("No local TTS engine (espeak-ng, espeak, spd-say) found on PATH");
            };
            let status = Command::new(bin)
                .arg(trimmed)
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status()
                .with_context(|| format!("Could not invoke local TTS backend '{bin}'"))?;
            if !status.success() {
                warn!(
                    backend = bin,
                    status = %status,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Local TTS backend exited with non-zero status"
                );
                bail!("Local TTS backend '{bin}' exited with status {status}");
            }
            debug!(
                backend = bin,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Local TTS synthesis completed"
            );
            Ok(AudioOutput {
                spoken_chars: trimmed.chars().count(),
                backend: bin.to_owned(),
            })
        }.instrument(span))
    }
}

/// Gateway STT adapter calling `POST /v1/audio/transcriptions` with `lfm3-audio-2b`.
pub struct GatewaySttAdapter {
    client: Client,
    base_url: Url,
    api_key: Option<String>,
    language: Option<String>,
}

impl GatewaySttAdapter {
    pub fn new(base_url: Url, api_key: Option<String>, language: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Could not initialize gateway STT HTTP client")?;
        Ok(Self {
            client,
            base_url,
            api_key,
            language,
        })
    }

    pub fn load_wav_file(path: &Path) -> Result<AudioInput> {
        let meta = fs::symlink_metadata(path)
            .with_context(|| format!("Could not inspect audio file {}", path.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            bail!("Audio file must be a regular file, not a symlink");
        }
        if meta.len() == 0 || meta.len() > MAX_STT_AUDIO_BYTES as u64 {
            bail!("Audio file must be between 1 byte and {MAX_STT_AUDIO_BYTES} bytes");
        }
        let pcm_bytes = fs::read(path)
            .with_context(|| format!("Could not read audio file {}", path.display()))?;
        Ok(AudioInput {
            pcm_bytes,
            sample_rate_hz: 16_000,
        })
    }
}

#[derive(Deserialize)]
struct TranscriptionResponse {
    text: String,
}

impl SpeechToText for GatewaySttAdapter {
    fn transcribe<'a>(&'a self, audio: AudioInput) -> BoxFuture<'a, Result<Transcript>> {
        let audio_bytes = audio.pcm_bytes.len();
        let url = gateway_endpoint(&self.base_url, "v1/audio/transcriptions");
        let safe_url = redact_url_for_log(&url);
        let span = info_span!(
            "voice.stt.gateway",
            endpoint = %safe_url,
            model = GATEWAY_AUDIO_MODEL,
            audio_bytes,
        );
        Box::pin(async move {
            let started = Instant::now();
            if audio.pcm_bytes.is_empty() || audio.pcm_bytes.len() > MAX_STT_AUDIO_BYTES {
                bail!("Audio payload must be between 1 and {MAX_STT_AUDIO_BYTES} bytes");
            }
            let boundary = format!("----ForgeOSBoundary{}", std::process::id());
            let body = build_stt_multipart_body(
                &boundary,
                &audio.pcm_bytes,
                GATEWAY_AUDIO_MODEL,
                self.language.as_deref(),
            );
            let mut req = self
                .client
                .post(url)
                .header(
                    "Content-Type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(body);
            if let Some(key) = self.api_key.as_deref() {
                req = req.bearer_auth(key);
            }
            let resp = req
                .send()
                .await
                .context("Could not reach gateway STT endpoint (/v1/audio/transcriptions)")
                .inspect_err(|err| {
                    error!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Gateway STT HTTP request failed"
                    );
                })?;
            if !resp.status().is_success() {
                let status = resp.status();
                let snippet: String = resp
                    .text()
                    .await
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(200)
                    .collect();
                error!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Gateway STT returned non-success HTTP status"
                );
                bail!("Gateway STT returned HTTP {status}: {snippet}");
            }
            let parsed: TranscriptionResponse = resp
                .json()
                .await
                .context("Gateway STT returned invalid transcription JSON")?;
            let text = parsed.text.trim().to_owned();
            debug!(
                transcript_chars = text.chars().count(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Gateway STT transcription completed"
            );
            if debug_payloads_enabled() && !text.is_empty() {
                debug!(
                    transcript_preview = %truncate_for_debug(&text, 160),
                    "Gateway STT transcript preview (debug payloads enabled)"
                );
            }
            Ok(Transcript {
                text,
                editable: true,
            })
        }.instrument(span))
    }
}

pub fn build_stt_multipart_body(
    boundary: &str,
    wav_bytes: &[u8],
    model: &str,
    language: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(wav_bytes.len() + 512);
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(wav_bytes);
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        out.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang}\r\n"
            )
            .as_bytes(),
        );
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

/// Gateway TTS adapter calling `POST /v1/audio/speech` with `lfm3-audio-2b`.
/// Retains no raw audio by default (deletes temporary playback WAV immediately after playing).
pub struct GatewayTtsAdapter {
    client: Client,
    base_url: Url,
    api_key: Option<String>,
    output_path: Option<PathBuf>,
}

impl GatewayTtsAdapter {
    pub fn new(
        base_url: Url,
        api_key: Option<String>,
        output_path: Option<PathBuf>,
    ) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Could not initialize gateway TTS HTTP client")?;
        Ok(Self {
            client,
            base_url,
            api_key,
            output_path,
        })
    }
}

impl TextToSpeech for GatewayTtsAdapter {
    fn synthesize<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<AudioOutput>> {
        let url = gateway_endpoint(&self.base_url, "v1/audio/speech");
        let safe_url = redact_url_for_log(&url);
        let span = info_span!(
            "voice.tts.gateway",
            endpoint = %safe_url,
            model = GATEWAY_AUDIO_MODEL,
            chars = text.trim().chars().count(),
        );
        Box::pin(async move {
            let started = Instant::now();
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 1000 {
                bail!("TTS text must be between 1 and 1000 bytes");
            }
            let mut req = self.client.post(url).json(&serde_json::json!({
                "model": GATEWAY_AUDIO_MODEL,
                "input": trimmed,
            }));
            if let Some(key) = self.api_key.as_deref() {
                req = req.bearer_auth(key);
            }
            let resp = req
                .send()
                .await
                .context("Could not reach gateway TTS endpoint (/v1/audio/speech)")
                .inspect_err(|err| {
                    warn!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Gateway TTS HTTP request failed"
                    );
                })?;
            if !resp.status().is_success() {
                let status = resp.status();
                let snippet: String = resp
                    .text()
                    .await
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(200)
                    .collect();
                warn!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Gateway TTS returned non-success HTTP status"
                );
                bail!("Gateway TTS returned HTTP {status}: {snippet}");
            }
            let wav_bytes = resp
                .bytes()
                .await
                .context("Could not read gateway TTS audio payload")?;
            if wav_bytes.is_empty() || wav_bytes.len() > MAX_TTS_AUDIO_BYTES {
                bail!("Gateway TTS returned invalid audio size ({} bytes)", wav_bytes.len());
            }
            debug!(
                wav_bytes = wav_bytes.len(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Gateway TTS synthesis completed"
            );

            if let Some(out_path) = &self.output_path {
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() && !parent.exists() {
                        fs::create_dir_all(parent)?;
                    }
                }
                fs::write(out_path, &wav_bytes)
                    .with_context(|| format!("Could not write WAV output to {}", out_path.display()))?;
                return Ok(AudioOutput {
                    spoken_chars: trimmed.chars().count(),
                    backend: format!("gateway:{GATEWAY_AUDIO_MODEL} -> {}", out_path.display()),
                });
            }

            // Ephemeral private playback: write 0600 temp WAV, try available players in order, and immediately delete.
            let prefer_pulse = std::env::var("PULSE_SERVER")
                .ok()
                .is_some_and(|v| v.trim().starts_with("tcp:"));
            let order: [&'static str; 3] = if prefer_pulse {
                ["paplay", "pw-play", "aplay"]
            } else {
                ["pw-play", "paplay", "aplay"]
            };
            let players: Vec<&'static str> = order
                .into_iter()
                .filter(|bin| first_on_path(&[*bin]).is_some())
                .collect();
            if players.is_empty() {
                bail!(
                    "Gateway TTS synthesized {} bytes, but no local WAV player (pw-play, paplay, aplay) was found; pass --output <path> to save it",
                    wav_bytes.len()
                );
            }
            static NEXT_TMP: AtomicU64 = AtomicU64::new(1);
            let tmp_dir = data_home_directory()?.join("forgeos").join("tmp-audio");
            ensure_private_directory(&tmp_dir, "temporary audio")?;
            let tmp_path = tmp_dir.join(format!(
                "tts-{}-{}.wav",
                std::process::id(),
                NEXT_TMP.fetch_add(1, Ordering::Relaxed)
            ));
            {
                let mut f = create_private_file(&tmp_path)?;
                f.write_all(&wav_bytes)?;
                f.sync_all()?;
            }
            let mut errors: Vec<String> = Vec::new();
            let mut played_by: Option<&'static str> = None;
            for player in players {
                match Command::new(player)
                    .arg(&tmp_path)
                    .env_remove("API_KEY")
                    .env_remove("GEMINI_API_KEY")
                    .status()
                {
                    Ok(status) if status.success() => {
                        played_by = Some(player);
                        break;
                    }
                    Ok(status) => {
                        errors.push(format!("{player}: exited with {status}"));
                    }
                    Err(err) => {
                        errors.push(format!("{player}: {err}"));
                    }
                }
            }
            let _ = fs::remove_file(&tmp_path);
            let Some(player) = played_by else {
                bail!(
                    "All audio players failed ({})",
                    errors.join("; ")
                );
            };
            Ok(AudioOutput {
                spoken_chars: trimmed.chars().count(),
                backend: format!("gateway:{GATEWAY_AUDIO_MODEL} ({player})"),
            })
        }.instrument(span))
    }
}

fn gateway_endpoint(base_url: &Url, path: &str) -> Url {
    let mut url = base_url.clone();
    let base_path = url.path().trim_end_matches('/');
    url.set_path(&format!("{base_path}/{path}"));
    url
}

#[cfg(test)]
mod tests {
    use super::{
        build_stt_multipart_body, compute_pcm_rms_normalized, match_wake_phrase,
        VoiceSessionMachine, VoiceSessionState,
    };

    #[test]
    fn computes_normalized_pcm_rms_for_silence_and_speech() {
        let silence = vec![0u8; 320];
        assert_eq!(compute_pcm_rms_normalized(&silence), 0.0);

        let mut loud = Vec::with_capacity(320);
        for i in 0..160 {
            let sample = ((i as f32 * 0.25).sin() * 14_000.0) as i16;
            loud.extend_from_slice(&sample.to_le_bytes());
        }
        let rms = compute_pcm_rms_normalized(&loud);
        assert!(rms > 0.3 && rms <= 1.0, "expected rms in (0.3, 1.0], got {rms}");
    }

    #[test]
    fn matches_wake_phrase_case_and_punctuation_insensitively() {
        assert_eq!(
            match_wake_phrase("Hey, Forge! Open Firefox.", "Hey Forge"),
            Some("open firefox".to_owned())
        );
        assert_eq!(
            match_wake_phrase("  hey forge  ", "Hey Forge"),
            Some(String::new())
        );
        assert_eq!(match_wake_phrase("Hello world", "Hey Forge"), None);

        // STT phonetic drift & merged-token tolerance
        assert_eq!(
            match_wake_phrase("Hi, forj, check git status", "Hey Forge"),
            Some("check git status".to_owned())
        );
        assert_eq!(
            match_wake_phrase("Hey forged open firefox", "Hey Forge"),
            Some("open firefox".to_owned())
        );
        assert_eq!(
            match_wake_phrase("HeyForge status", "Hey Forge"),
            Some("status".to_owned())
        );
        assert_eq!(match_wake_phrase("Open Firefox please", "Hey Forge"), None);
    }

    #[test]
    fn wake_eligibility_includes_terminal_and_idle_states_only() {
        assert!(VoiceSessionState::Idle.is_wake_eligible());
        assert!(VoiceSessionState::Complete.is_wake_eligible());
        assert!(VoiceSessionState::Cancelled.is_wake_eligible());
        assert!(VoiceSessionState::Error.is_wake_eligible());
        assert!(!VoiceSessionState::Listening.is_wake_eligible());
        assert!(!VoiceSessionState::Transcribing.is_wake_eligible());
        assert!(!VoiceSessionState::Speaking.is_wake_eligible());
        assert!(!VoiceSessionState::Planning.is_wake_eligible());
    }

    #[test]
    fn computes_wav_peak_rms_ignoring_header() {
        let mut silent_wav = vec![0u8; 44 + 3200];
        assert_eq!(super::wav_pcm_peak_rms(&silent_wav), 0.0);

        // Inject a short loud burst into the second window
        for i in 0..800 {
            let sample = ((i as f32 * 0.2).sin() * 16_000.0) as i16;
            let bytes = sample.to_le_bytes();
            silent_wav[44 + 1600 + i * 2] = bytes[0];
            silent_wav[44 + 1600 + i * 2 + 1] = bytes[1];
        }
        let peak = super::wav_pcm_peak_rms(&silent_wav);
        assert!(peak > 0.3, "expected peak > 0.3, got {peak}");
    }

    #[test]
    fn builds_valid_multipart_stt_request_body() {
        let body = build_stt_multipart_body("BOUND", b"RIFFfakewav", "lfm3-audio-2b", Some("English"));
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--BOUND\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"speech.wav\""));
        assert!(text.contains("RIFFfakewav"));
        assert!(text.contains("name=\"model\"\r\n\r\nlfm3-audio-2b\r\n"));
        assert!(text.contains("name=\"language\"\r\n\r\nEnglish\r\n"));
        assert!(text.ends_with("--BOUND--\r\n"));
    }

    #[test]
    fn voice_session_enforces_stt_mute_and_immediate_stop() {
        let mut machine = VoiceSessionMachine::default();
        assert_eq!(machine.state(), VoiceSessionState::Idle);
        assert!(machine.start_listening(false).is_err());

        machine.start_listening(true).unwrap();
        let overlay = machine.overlay_state();
        assert_eq!(overlay.state, VoiceSessionState::Listening);
        assert!(overlay.mic_active);
        assert_eq!(overlay.accent_hex, "#0EA5FF");

        // Muting immediately ends active capture
        machine.set_muted(true);
        assert_eq!(machine.state(), VoiceSessionState::Idle);
        assert!(!machine.overlay_state().mic_active);
        assert!(machine.start_listening(true).is_err());

        // Unmute, capture transcript, execute, and interrupt
        machine.set_muted(false);
        machine.start_listening(true).unwrap();
        machine.submit_transcript("Open Firefox").unwrap();
        assert_eq!(machine.state(), VoiceSessionState::Planning);
        machine.transition(VoiceSessionState::Executing);
        machine.stop();
        assert_eq!(machine.state(), VoiceSessionState::Cancelled);
    }
}
