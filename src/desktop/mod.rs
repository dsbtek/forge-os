#[cfg(not(target_os = "linux"))]
use anyhow::{bail, Result};
use clap::ValueEnum;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum LaunchTarget {
    Firefox,
    Writer,
}

impl LaunchTarget {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Firefox => "Firefox",
            Self::Writer => "LibreOffice Writer",
        }
    }
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
pub use linux::launch;

#[cfg(not(target_os = "linux"))]
pub fn launch(_target: LaunchTarget) -> Result<u32> {
    bail!("Desktop application launching is currently supported only on Linux")
}
