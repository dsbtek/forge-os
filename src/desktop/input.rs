//! Human-like system keyboard typing and mouse navigation backend (Linux Wayland/X11).
//!
//! Automatically selects the best available host input backend (`ydotool` for universal
//! Wayland/X11 via `/dev/uinput`, `xdotool` on X11, or `wtype` for Wayland keyboard),
//! and fails closed with clear setup instructions when no backend is installed.

use std::{
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use super::ScrollDirection;

pub const MAX_HUMAN_TYPE_BYTES: usize = 2048;
pub const MAX_SCREEN_COORD: i32 = 16_384;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "middle" => Ok(Self::Middle),
            other => bail!("Invalid mouse button '{other}' (expected left, right, or middle)"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputBackendKind {
    Ydotool,
    Xdotool,
    Wtype,
    Unavailable,
}

#[derive(Clone, Debug, Serialize)]
pub struct SystemInputCapabilities {
    pub keyboard_backend: InputBackendKind,
    pub mouse_backend: InputBackendKind,
    pub setup_hint: &'static str,
}

pub fn detect_system_input_capabilities() -> SystemInputCapabilities {
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let has_ydotool = on_path("ydotool");
    let has_xdotool = on_path("xdotool");
    let has_wtype = on_path("wtype");

    let keyboard_backend = if has_ydotool {
        InputBackendKind::Ydotool
    } else if is_wayland && has_wtype {
        InputBackendKind::Wtype
    } else if !is_wayland && has_xdotool {
        InputBackendKind::Xdotool
    } else if has_xdotool {
        InputBackendKind::Xdotool
    } else {
        InputBackendKind::Unavailable
    };

    let mouse_backend = if has_ydotool {
        InputBackendKind::Ydotool
    } else if has_xdotool {
        InputBackendKind::Xdotool
    } else {
        InputBackendKind::Unavailable
    };

    let setup_hint = if keyboard_backend == InputBackendKind::Unavailable
        || mouse_backend == InputBackendKind::Unavailable
    {
        if is_wayland {
            "Install `ydotool` (`sudo apt install ydotool` and enable `ydotoold`) for system-wide Wayland keyboard and mouse control."
        } else {
            "Install `xdotool` (`sudo apt install xdotool`) or `ydotool` for system-wide keyboard and mouse control."
        }
    } else {
        "System input backend ready."
    };

    SystemInputCapabilities {
        keyboard_backend,
        mouse_backend,
        setup_hint,
    }
}

fn on_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

pub fn validate_screen_coords(x: i32, y: i32) -> Result<()> {
    if !(0..=MAX_SCREEN_COORD).contains(&x) || !(0..=MAX_SCREEN_COORD).contains(&y) {
        bail!("Screen coordinates ({x}, {y}) must be within 0..={MAX_SCREEN_COORD}");
    }
    Ok(())
}

pub fn validate_system_key(key: &str) -> Result<()> {
    const ALLOWED: &[&str] = &[
        "Return",
        "Tab",
        "Escape",
        "BackSpace",
        "Space",
        "Up",
        "Down",
        "Left",
        "Right",
        "Home",
        "End",
        "Page_Up",
        "Page_Down",
        "Ctrl+a",
        "Ctrl+c",
        "Ctrl+v",
        "Ctrl+x",
        "Ctrl+s",
        "Ctrl+l",
        "Ctrl+z",
        "Ctrl+t",
        "Ctrl+w",
        "Alt+Tab",
        "Super",
    ];
    if !ALLOWED.contains(&key) {
        bail!("System key '{key}' is not in the allow-listed key/chord set");
    }
    Ok(())
}

/// Deterministic human-like inter-keystroke delay in milliseconds for realistic typing cadence.
pub fn human_keystroke_delay_ms(ch: char, wpm: u16, index: usize) -> u64 {
    let clamped_wpm = wpm.clamp(30, 140) as u64;
    // Average word = 5 chars => chars/sec = wpm * 5 / 60 => base_ms = 12_000 / wpm
    let base_ms = 12_000 / clamped_wpm;
    // Deterministic subtle jitter (-18% .. +22%)
    let jitter_pct: i64 = ((index.wrapping_mul(37).wrapping_add(ch as usize * 13)) % 41) as i64 - 18;
    let mut delay = ((base_ms as i64) * (100 + jitter_pct) / 100).max(20) as u64;
    if matches!(ch, '.' | '!' | '?' | '\n') {
        delay += 130;
    } else if matches!(ch, ',' | ';' | ':') {
        delay += 65;
    }
    delay
}

/// Generate a smooth human-like cubic-Bézier cursor trajectory with ease-in-out timing.
pub fn bezier_mouse_path(start: (i32, i32), end: (i32, i32), steps: usize) -> Vec<(i32, i32)> {
    let n = steps.clamp(2, 60);
    let (x0, y0) = (start.0 as f64, start.1 as f64);
    let (x3, y3) = (end.0 as f64, end.1 as f64);
    let dx = x3 - x0;
    let dy = y3 - y0;
    let dist = (dx * dx + dy * dy).sqrt().max(1.0);
    // Subtle perpendicular arc offset proportional to distance (capped at 36px)
    let curve = (dist * 0.08).min(36.0);
    let nx = -dy / dist;
    let ny = dx / dist;
    let x1 = x0 + dx * 0.30 + nx * curve;
    let y1 = y0 + dy * 0.30 + ny * curve;
    let x2 = x0 + dx * 0.72 - nx * (curve * 0.45);
    let y2 = y0 + dy * 0.72 - ny * (curve * 0.45);

    let mut points = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let u = i as f64 / n as f64;
        // Smoothstep ease-in-out
        let t = u * u * (3.0 - 2.0 * u);
        let omt = 1.0 - t;
        let px = omt.powi(3) * x0
            + 3.0 * omt.powi(2) * t * x1
            + 3.0 * omt * t.powi(2) * x2
            + t.powi(3) * x3;
        let py = omt.powi(3) * y0
            + 3.0 * omt.powi(2) * t * y1
            + 3.0 * omt * t.powi(2) * y2
            + t.powi(3) * y3;
        points.push((
            (px.round() as i32).clamp(0, MAX_SCREEN_COORD),
            (py.round() as i32).clamp(0, MAX_SCREEN_COORD),
        ));
    }
    points
}

/// Type text character-by-character with realistic human cadence, checking `cancelled` before every character.
pub async fn type_human(text: &str, wpm: u16, cancelled: &AtomicBool) -> Result<String> {
    if text.is_empty() || text.len() > MAX_HUMAN_TYPE_BYTES || text.contains('\0') {
        bail!("input.type_human text must be 1 to {MAX_HUMAN_TYPE_BYTES} bytes with no NUL characters");
    }
    let caps = detect_system_input_capabilities();
    if caps.keyboard_backend == InputBackendKind::Unavailable {
        bail!("No system keyboard backend found. {}", caps.setup_hint);
    }

    let mut typed = 0usize;
    for (idx, ch) in text.chars().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            bail!("Human typing cancelled by user after {typed} character(s)");
        }
        send_single_char(caps.keyboard_backend, ch)?;
        typed += 1;
        let delay = human_keystroke_delay_ms(ch, wpm, idx);
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    Ok(format!(
        "Typed {typed} character(s) at ~{} WPM via {:?}",
        wpm.clamp(30, 140),
        caps.keyboard_backend
    ))
}

fn send_single_char(backend: InputBackendKind, ch: char) -> Result<()> {
    let mut s = [0u8; 4];
    let ch_str = ch.encode_utf8(&mut s);
    let status = match backend {
        InputBackendKind::Ydotool => {
            if ch == '\n' {
                Command::new("ydotool")
                    .args(["key", "28:1", "28:0"])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            } else {
                Command::new("ydotool")
                    .args(["type", "--key-delay", "0", "--", ch_str])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            }
        }
        InputBackendKind::Wtype => {
            if ch == '\n' {
                Command::new("wtype")
                    .args(["-k", "Return"])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            } else {
                Command::new("wtype")
                    .args(["--", ch_str])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            }
        }
        InputBackendKind::Xdotool => {
            if ch == '\n' {
                Command::new("xdotool")
                    .args(["key", "Return"])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            } else {
                Command::new("xdotool")
                    .args(["type", "--delay", "0", "--", ch_str])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            }
        }
        InputBackendKind::Unavailable => bail!("No keyboard backend available"),
    }
    .with_context(|| format!("Failed to invoke {backend:?} for typing"))?;

    if !status.success() {
        bail!("{backend:?} exited with status {status}");
    }
    Ok(())
}

pub async fn press_system_key(key: &str) -> Result<String> {
    validate_system_key(key)?;
    let caps = detect_system_input_capabilities();
    if caps.keyboard_backend == InputBackendKind::Unavailable {
        bail!("No system keyboard backend found. {}", caps.setup_hint);
    }
    let status = match caps.keyboard_backend {
        InputBackendKind::Xdotool => {
            let xdo = key
                .replace("Ctrl+", "ctrl+")
                .replace("Alt+", "alt+")
                .replace("Super", "Super_L");
            Command::new("xdotool")
                .args(["key", "--clearmodifiers", &xdo])
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status()
        }
        InputBackendKind::Wtype => {
            let mut cmd = Command::new("wtype");
            if let Some(rest) = key.strip_prefix("Ctrl+") {
                cmd.args(["-M", "ctrl", "-k", rest, "-m", "ctrl"]);
            } else if let Some(rest) = key.strip_prefix("Alt+") {
                cmd.args(["-M", "alt", "-k", rest, "-m", "alt"]);
            } else {
                cmd.args(["-k", key]);
            }
            cmd.env_remove("API_KEY").env_remove("GEMINI_API_KEY").status()
        }
        InputBackendKind::Ydotool => {
            let seq = ydotool_key_sequence(key)?;
            Command::new("ydotool")
                .arg("key")
                .args(&seq)
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status()
        }
        InputBackendKind::Unavailable => bail!("No keyboard backend available"),
    }
    .with_context(|| format!("Failed to press system key '{key}'"))?;

    if !status.success() {
        bail!("System key backend exited with status {status}");
    }
    Ok(format!("Pressed system key '{key}' via {:?}", caps.keyboard_backend))
}

fn ydotool_key_sequence(key: &str) -> Result<Vec<&'static str>> {
    // Linux input-event-codes.h keycodes (press:1, release:0)
    Ok(match key {
        "Return" => vec!["28:1", "28:0"],
        "Tab" => vec!["15:1", "15:0"],
        "Escape" => vec!["1:1", "1:0"],
        "BackSpace" => vec!["14:1", "14:0"],
        "Space" => vec!["57:1", "57:0"],
        "Up" => vec!["103:1", "103:0"],
        "Down" => vec!["108:1", "108:0"],
        "Left" => vec!["105:1", "105:0"],
        "Right" => vec!["106:1", "106:0"],
        "Home" => vec!["102:1", "102:0"],
        "End" => vec!["107:1", "107:0"],
        "Page_Up" => vec!["104:1", "104:0"],
        "Page_Down" => vec!["109:1", "109:0"],
        "Super" => vec!["125:1", "125:0"],
        "Alt+Tab" => vec!["56:1", "15:1", "15:0", "56:0"],
        "Ctrl+a" => vec!["29:1", "30:1", "30:0", "29:0"],
        "Ctrl+c" => vec!["29:1", "46:1", "46:0", "29:0"],
        "Ctrl+v" => vec!["29:1", "47:1", "47:0", "29:0"],
        "Ctrl+x" => vec!["29:1", "45:1", "45:0", "29:0"],
        "Ctrl+s" => vec!["29:1", "31:1", "31:0", "29:0"],
        "Ctrl+l" => vec!["29:1", "38:1", "38:0", "29:0"],
        "Ctrl+z" => vec!["29:1", "44:1", "44:0", "29:0"],
        "Ctrl+t" => vec!["29:1", "20:1", "20:0", "29:0"],
        "Ctrl+w" => vec!["29:1", "17:1", "17:0", "29:0"],
        other => bail!("Unsupported ydotool key '{other}'"),
    })
}

/// Move the mouse smoothly along a human-like Bézier trajectory to `(x, y)`.
pub async fn move_mouse_human(
    x: i32,
    y: i32,
    duration_ms: u64,
    cancelled: &AtomicBool,
) -> Result<String> {
    validate_screen_coords(x, y)?;
    let caps = detect_system_input_capabilities();
    if caps.mouse_backend == InputBackendKind::Unavailable {
        bail!("No system mouse backend found. {}", caps.setup_hint);
    }

    let start = current_mouse_position(caps.mouse_backend).unwrap_or((x / 2, y / 2));
    let clamped_ms = duration_ms.clamp(80, 1500);
    let steps = (clamped_ms / 20).clamp(6, 30) as usize;
    let step_delay = Duration::from_millis((clamped_ms / steps as u64).max(10));
    let path = bezier_mouse_path(start, (x, y), steps);

    for (px, py) in path {
        if cancelled.load(Ordering::Relaxed) {
            bail!("Mouse movement cancelled by user");
        }
        let status = match caps.mouse_backend {
            InputBackendKind::Ydotool => Command::new("ydotool")
                .args(["mousemove", "--absolute", "-x", &px.to_string(), "-y", &py.to_string()])
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status(),
            InputBackendKind::Xdotool => Command::new("xdotool")
                .args(["mousemove", &px.to_string(), &py.to_string()])
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status(),
            _ => bail!("No mouse backend available"),
        }
        .context("Failed to move mouse pointer")?;
        if !status.success() {
            bail!("Mouse backend exited with status {status}");
        }
        tokio::time::sleep(step_delay).await;
    }
    Ok(format!("Moved mouse smoothly to ({x}, {y}) via {:?}", caps.mouse_backend))
}

fn current_mouse_position(backend: InputBackendKind) -> Option<(i32, i32)> {
    if backend != InputBackendKind::Xdotool {
        return None;
    }
    let out = Command::new("xdotool")
        .args(["getmouselocation", "--shell"])
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut x = None;
    let mut y = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("X=") {
            x = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("Y=") {
            y = v.trim().parse().ok();
        }
    }
    Some((x?, y?))
}

pub async fn click_mouse_human(
    button: MouseButton,
    double_click: bool,
    target: Option<(i32, i32)>,
    cancelled: &AtomicBool,
) -> Result<String> {
    if let Some((x, y)) = target {
        move_mouse_human(x, y, 260, cancelled).await?;
    }
    if cancelled.load(Ordering::Relaxed) {
        bail!("Mouse click cancelled by user");
    }
    let caps = detect_system_input_capabilities();
    if caps.mouse_backend == InputBackendKind::Unavailable {
        bail!("No system mouse backend found. {}", caps.setup_hint);
    }

    let clicks = if double_click { 2 } else { 1 };
    for c in 0..clicks {
        let status = match caps.mouse_backend {
            InputBackendKind::Ydotool => {
                let code = match button {
                    MouseButton::Left => "0xC0",
                    MouseButton::Right => "0xC1",
                    MouseButton::Middle => "0xC2",
                };
                Command::new("ydotool")
                    .args(["click", code])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            }
            InputBackendKind::Xdotool => {
                let btn = match button {
                    MouseButton::Left => "1",
                    MouseButton::Middle => "2",
                    MouseButton::Right => "3",
                };
                Command::new("xdotool")
                    .args(["click", btn])
                    .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                    .status()
            }
            _ => bail!("No mouse backend available"),
        }
        .context("Failed to execute mouse click")?;
        if !status.success() {
            bail!("Mouse click backend exited with status {status}");
        }
        if c + 1 < clicks {
            tokio::time::sleep(Duration::from_millis(110)).await;
        }
    }
    Ok(format!(
        "Performed {} {} click via {:?}",
        if double_click { "double" } else { "single" },
        button.as_str(),
        caps.mouse_backend
    ))
}

pub async fn scroll_mouse_human(direction: ScrollDirection, amount: u8) -> Result<String> {
    if !(1..=10).contains(&amount) {
        bail!("Scroll amount must be between 1 and 10");
    }
    let caps = detect_system_input_capabilities();
    if caps.mouse_backend == InputBackendKind::Unavailable {
        bail!("No system mouse backend found. {}", caps.setup_hint);
    }
    let status = match caps.mouse_backend {
        InputBackendKind::Ydotool => {
            let (x_val, y_val) = match direction {
                ScrollDirection::Up => (0i32, amount as i32),
                ScrollDirection::Down => (0i32, -(amount as i32)),
                ScrollDirection::Left => (-(amount as i32), 0i32),
                ScrollDirection::Right => (amount as i32, 0i32),
            };
            Command::new("ydotool")
                .args([
                    "mousemove",
                    "--wheel",
                    "-x",
                    &x_val.to_string(),
                    "-y",
                    &y_val.to_string(),
                ])
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status()
        }
        InputBackendKind::Xdotool => {
            let btn = match direction {
                ScrollDirection::Up => "4",
                ScrollDirection::Down => "5",
                ScrollDirection::Left => "6",
                ScrollDirection::Right => "7",
            };
            Command::new("xdotool")
                .args(["click", "--repeat", &amount.to_string(), btn])
                .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
                .status()
        }
        _ => bail!("No mouse backend available"),
    }
    .context("Failed to scroll mouse wheel")?;

    if !status.success() {
        bail!("Mouse scroll backend exited with status {status}");
    }
    Ok(format!(
        "Scrolled {direction:?} by {amount} via {:?}",
        caps.mouse_backend
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        bezier_mouse_path, human_keystroke_delay_ms, validate_screen_coords, validate_system_key,
        MouseButton,
    };

    #[test]
    fn bezier_mouse_path_starts_at_origin_and_ends_at_target() {
        let path = bezier_mouse_path((100, 120), (800, 460), 16);
        assert_eq!(path.len(), 17);
        assert_eq!(path.first().copied(), Some((100, 120)));
        assert_eq!(path.last().copied(), Some((800, 460)));
    }

    #[test]
    fn human_keystroke_cadence_pauses_longer_on_punctuation() {
        let normal = human_keystroke_delay_ms('a', 75, 1);
        let period = human_keystroke_delay_ms('.', 75, 1);
        assert!(normal >= 20 && normal <= 350);
        assert!(period > normal + 80);
    }

    #[test]
    fn validates_mouse_buttons_coords_and_system_keys() {
        assert_eq!(MouseButton::parse("left").unwrap(), MouseButton::Left);
        assert!(MouseButton::parse("side").is_err());
        assert!(validate_screen_coords(1920, 1080).is_ok());
        assert!(validate_screen_coords(-1, 10).is_err());
        assert!(validate_system_key("Ctrl+c").is_ok());
        assert!(validate_system_key("Alt+F4").is_err());
    }
}
