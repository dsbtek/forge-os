use anyhow::{Context, Result};
use std::process::Command;

use super::LaunchTarget;

mod accessibility;
pub use accessibility::{observe, record_teaching};

struct LaunchSpec {
    program: &'static str,
    args: &'static [&'static str],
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
}
