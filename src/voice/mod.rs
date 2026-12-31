use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub mod commands;
pub mod pipeline;

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

const VOICE_FORMAT_VERSION: u32 = 1;
const MAX_VOICE_CONFIG_BYTES: usize = 16 * 1024;

fn default_wake_phrase() -> String {
    pipeline::DEFAULT_WAKE_PHRASE.to_owned()
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceConfig {
    pub format_version: u32,
    pub stt_enabled: bool,
    pub tts_enabled: bool,
    pub retain_raw_audio: bool,
    #[serde(default = "default_wake_phrase")]
    pub wake_phrase: String,
    #[serde(default)]
    pub wake_enabled: bool,
    #[serde(default)]
    pub muted: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            format_version: VOICE_FORMAT_VERSION,
            stt_enabled: false,
            tts_enabled: false,
            retain_raw_audio: false,
            wake_phrase: default_wake_phrase(),
            wake_enabled: false,
            muted: false,
        }
    }
}

pub fn status() -> Result<VoiceConfig> {
    load_config(&voice_config_path()?)
}

pub fn set_stt_enabled(enabled: bool) -> Result<VoiceConfig> {
    set_stt_enabled_at(&voice_config_path()?, enabled)
}

fn set_stt_enabled_at(path: &Path, enabled: bool) -> Result<VoiceConfig> {
    let mut cfg = load_config(path)?;
    cfg.stt_enabled = enabled;
    save_config(path, &cfg)?;
    Ok(cfg)
}

pub fn set_tts_enabled(enabled: bool) -> Result<VoiceConfig> {
    set_tts_enabled_at(&voice_config_path()?, enabled)
}

pub fn set_wake_enabled(enabled: bool) -> Result<VoiceConfig> {
    let path = voice_config_path()?;
    let mut cfg = load_config(&path)?;
    cfg.wake_enabled = enabled;
    save_config(&path, &cfg)?;
    Ok(cfg)
}

pub fn set_wake_phrase(phrase: &str) -> Result<VoiceConfig> {
    let trimmed = phrase.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        bail!("Wake phrase must be between 2 and 64 characters");
    }
    let path = voice_config_path()?;
    let mut cfg = load_config(&path)?;
    cfg.wake_phrase = trimmed.to_owned();
    save_config(&path, &cfg)?;
    Ok(cfg)
}

pub fn set_muted(muted: bool) -> Result<VoiceConfig> {
    let path = voice_config_path()?;
    let mut cfg = load_config(&path)?;
    cfg.muted = muted;
    save_config(&path, &cfg)?;
    Ok(cfg)
}

fn set_tts_enabled_at(path: &Path, enabled: bool) -> Result<VoiceConfig> {
    let mut cfg = load_config(path)?;
    cfg.tts_enabled = enabled;
    save_config(path, &cfg)?;
    Ok(cfg)
}

fn voice_config_path() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("voice-config.json"))
}

fn load_config(path: &Path) -> Result<VoiceConfig> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(VoiceConfig::default()),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Could not inspect voice config {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("Voice config path must be a regular file");
    }
    if metadata.len() > MAX_VOICE_CONFIG_BYTES as u64 {
        bail!("Voice config exceeds {MAX_VOICE_CONFIG_BYTES} bytes");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("Voice config has permissions broader than 0600");
        }
    }
    let bytes = fs::read(path)
        .with_context(|| format!("Could not read voice config {}", path.display()))?;
    let cfg: VoiceConfig =
        serde_json::from_slice(&bytes).context("Voice config is not valid ForgeOS JSON")?;
    if cfg.format_version != VOICE_FORMAT_VERSION {
        bail!("Unsupported voice config version {}", cfg.format_version);
    }
    Ok(cfg)
}

fn save_config(path: &Path, cfg: &VoiceConfig) -> Result<()> {
    let dir = path
        .parent()
        .context("Voice config path has no parent directory")?;
    ensure_private_directory(dir, "voice config")?;
    let bytes = serde_json::to_vec_pretty(cfg).context("Could not serialize voice config")?;
    if bytes.len() > MAX_VOICE_CONFIG_BYTES {
        bail!("Voice config exceeds {MAX_VOICE_CONFIG_BYTES} bytes");
    }

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let (temp_path, mut file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temp = dir.join(format!(".voice-config-{}-{id}.tmp", std::process::id()));
            match create_private_file(&temp) {
                Ok(f) => Some(Ok((temp, f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .context("Could not allocate temporary voice config file")??;

    let write_res = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err).context("Could not write temporary voice config");
    }
    if let Err(err) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err).context("Could not atomically update voice config");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{load_config, set_stt_enabled_at, set_tts_enabled_at};

    fn test_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-voice-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("voice-config.json")
    }

    #[test]
    fn voice_defaults_to_disabled_and_toggles_independently() {
        let path = test_path();
        let def = load_config(&path).unwrap();
        assert!(!def.stt_enabled);
        assert!(!def.tts_enabled);
        assert!(!def.retain_raw_audio);

        let after_stt = set_stt_enabled_at(&path, true).unwrap();
        assert!(after_stt.stt_enabled);
        assert!(!after_stt.tts_enabled);

        let after_tts = set_tts_enabled_at(&path, true).unwrap();
        assert!(after_stt.stt_enabled);
        assert!(after_tts.tts_enabled);

        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
