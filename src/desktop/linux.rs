use anyhow::{bail, Context, Result};
use std::{
    fs,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use super::{LaunchTarget, ScreenshotCapture, ScrollDirection};

mod accessibility;
pub use accessibility::{
    activate_button, attach_app, click_element, focus_element, observe, record_teaching,
    select_element_option, snapshot_active_window, type_into_element, type_text,
    verify_document_text_contains, verify_navigation, verify_navigation_origin,
    verify_window_title, wait_for_active_window,
};

const MAX_SCREENSHOT_BYTES: usize = 4 * 1024 * 1024;

struct LaunchSpec {
    program: &'static str,
    args: &'static [&'static str],
}

struct NavigationSpec<'a> {
    program: &'static str,
    args: [&'a str; 2],
}

fn launch_spec(target: LaunchTarget) -> LaunchSpec {
    match target {
        LaunchTarget::Firefox => LaunchSpec {
            program: "firefox",
            args: &[],
        },
        LaunchTarget::Writer => LaunchSpec {
            program: "libreoffice",
            args: &["--writer"],
        },
    }
}

fn navigation_spec(url: &str) -> NavigationSpec<'_> {
    NavigationSpec {
        program: "firefox",
        args: ["--new-window", url],
    }
}

pub fn launch(target: LaunchTarget) -> Result<u32> {
    let spec = launch_spec(target);
    let child = Command::new(spec.program)
        .args(spec.args)
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| {
            format!(
                "Could not start {}. Confirm it is installed and available on PATH",
                target.display_name()
            )
        })?;
    Ok(child.id())
}

pub fn navigate(url: &str) -> Result<u32> {
    let spec = navigation_spec(url);
    let child = Command::new(spec.program)
        .args(spec.args)
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Could not start Firefox. Confirm it is installed and available on PATH")?;
    Ok(child.id())
}

pub async fn scroll_active_window(
    target: LaunchTarget,
    direction: ScrollDirection,
    amount: u8,
) -> Result<()> {
    if !(1..=10).contains(&amount) {
        bail!("Scroll amount must be between 1 and 10");
    }
    // Re-check that target is the active foreground window before dispatching input.
    let _ = attach_app(target).await?;
    let button = match direction {
        ScrollDirection::Up => "4",
        ScrollDirection::Down => "5",
        ScrollDirection::Left => "6",
        ScrollDirection::Right => "7",
    };
    let status = Command::new("xdotool")
        .args(["click", "--repeat", &amount.to_string(), button])
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .status()
        .context(
            "ui.scroll requires `xdotool` on X11 (Wayland restricts synthetic pointer scrolling)",
        )?;
    if !status.success() {
        bail!("xdotool scroll exited with status {status}");
    }
    Ok(())
}

pub async fn press_key_chord(target: LaunchTarget, key: &str) -> Result<()> {
    super::validate_key_chord(key)?;
    // Re-check that target is the active foreground window before dispatching input.
    let _ = attach_app(target).await?;
    let xdo_key = key.replace("Ctrl+", "ctrl+");
    let status = Command::new("xdotool")
        .args(["key", "--clearmodifiers", &xdo_key])
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .status()
        .context(
            "ui.key requires `xdotool` on X11 (Wayland restricts synthetic keyboard injection)",
        )?;
    if !status.success() {
        bail!("xdotool key exited with status {status}");
    }
    Ok(())
}

/// Opt-in target-window screenshot capture for vision fallback.
/// Captures only the active target window into a private 0600 file and never sends it to the cloud
/// unless the user's cloud egress policy explicitly permits `EgressClass::Screenshot`.
pub async fn capture_target_window_screenshot(target: LaunchTarget) -> Result<ScreenshotCapture> {
    let _ = attach_app(target).await?;
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let out_dir = crate::storage::data_home_directory()?
        .join("forgeos")
        .join("screenshots");
    crate::storage::ensure_private_directory(&out_dir, "screenshots")?;
    let out_path = out_dir.join(format!("window-{}-{id}.png", std::process::id()));

    let status = Command::new("gnome-screenshot")
        .args(["-w", "-f"])
        .arg(&out_path)
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .status()
        .context(
            "Target-window screenshot capture requires `gnome-screenshot` on the current Linux desktop",
        )?;
    if !status.success() {
        let _ = fs::remove_file(&out_path);
        bail!("gnome-screenshot failed with status {status}");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(0o600));
    }

    let meta = fs::metadata(&out_path)
        .context("Screenshot capture completed but output file was not created")?;
    if meta.len() as usize > MAX_SCREENSHOT_BYTES {
        let _ = fs::remove_file(&out_path);
        bail!("Captured screenshot exceeds {MAX_SCREENSHOT_BYTES}-byte limit");
    }

    Ok(ScreenshotCapture {
        application: target.id(),
        mime_type: "image/png",
        bytes_len: meta.len() as usize,
        path: out_path,
        note: "Local target-window capture only; tagged EgressClass::Screenshot.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firefox_uses_fixed_program_without_arguments() {
        let spec = launch_spec(LaunchTarget::Firefox);
        assert_eq!(spec.program, "firefox");
        assert!(spec.args.is_empty());
    }

    #[test]
    fn writer_uses_fixed_program_and_writer_mode() {
        let spec = launch_spec(LaunchTarget::Writer);
        assert_eq!(spec.program, "libreoffice");
        assert_eq!(spec.args, &["--writer"]);
    }

    #[test]
    fn firefox_navigation_uses_fixed_program_and_new_window_argument() {
        let spec = navigation_spec("https://example.com");
        assert_eq!(spec.program, "firefox");
        assert_eq!(spec.args, ["--new-window", "https://example.com"]);
    }
}
