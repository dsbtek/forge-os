#![allow(dead_code)]

use std::process::Command;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::provider::BoxFuture;

pub const DEFAULT_WAKE_PHRASE: &str = "Hey Forge";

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

/// Accessible ambient overlay projection (TDD §4.2 & §5.2).
/// Colour is never the sole status signal: every state carries an explicit text label and controls.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AmbientOverlayState {
    pub state: VoiceSessionState,
    pub label: &'static str,
    pub accent_hex: &'static str,
    pub mic_active: bool,
    pub muted: bool,
    pub text_fallback_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    pub controls: Vec<&'static str>,
}

/// Stateful voice session machine enforcing TDD §4.1 lifecycle and immediate stop/mute/interrupt.
#[derive(Clone, Debug)]
pub struct VoiceSessionMachine {
    state: VoiceSessionState,
    muted: bool,
    transcript: Option<String>,
}

impl Default for VoiceSessionMachine {
    fn default() -> Self {
        Self {
            state: VoiceSessionState::Idle,
            muted: false,
            transcript: None,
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
        AmbientOverlayState {
            state: self.state,
            label,
            accent_hex,
            mic_active: mic_active && !self.muted,
            muted: self.muted,
            text_fallback_available: true,
            transcript: self.transcript.clone(),
            controls,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceCapabilities {
    pub os: &'static str,
    pub audio_capture_backend: Option<&'static str>,
    pub local_stt_backend: Option<&'static str>,
    pub local_tts_backend: Option<&'static str>,
    pub wake_word_engine: Option<&'static str>,
    pub text_fallback: bool,
    pub notes: &'static str,
}

/// Probe local PATH honestly for audio capture, STT, and TTS backends.
pub fn detect_voice_capabilities() -> VoiceCapabilities {
    let audio_capture_backend = first_on_path(&["pw-record", "arecord", "rec"]);
    let local_stt_backend = first_on_path(&["whisper-cli", "whisper", "vosk-transcriber"]);
    let local_tts_backend = first_on_path(&["piper", "espeak-ng", "espeak", "spd-say"]);
    VoiceCapabilities {
        os: std::env::consts::OS,
        audio_capture_backend,
        local_stt_backend,
        local_tts_backend,
        wake_word_engine: None,
        text_fallback: true,
        notes: "Local-only voice pipeline; unavailable backends report honestly and fall back to text.",
    }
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
        Box::pin(async move {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 1000 {
                bail!("TTS text must be between 1 and 1000 bytes");
            }
            let Some(bin) = first_on_path(&["espeak-ng", "espeak", "spd-say"]) else {
                bail!("No local TTS engine (espeak-ng, espeak, spd-say) found on PATH");
            };
            let status = Command::new(bin)
                .arg(trimmed)
                .env_remove("API_KEY")
                .status()
                .with_context(|| format!("Could not invoke local TTS backend '{bin}'"))?;
            if !status.success() {
                bail!("Local TTS backend '{bin}' exited with status {status}");
            }
            Ok(AudioOutput {
                spoken_chars: trimmed.chars().count(),
                backend: bin.to_owned(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{VoiceSessionMachine, VoiceSessionState};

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
