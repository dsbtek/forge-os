use anyhow::{Context, Result};
use std::process::Command;

use super::LaunchTarget;

mod accessibility;
pub use accessibility::{
    activate_button, observe, record_teaching, type_text, verify_document_text_contains,
    verify_navigation, verify_navigation_origin, verify_window_title, wait_for_active_window,
};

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
        .env_remove("API_KEY")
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
        .env_remove("API_KEY")
        .spawn()
        .context("Could not start Firefox. Confirm it is installed and available on PATH")?;
    Ok(child.id())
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
