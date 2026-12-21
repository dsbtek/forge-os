#[cfg(not(target_os = "linux"))]
use anyhow::{bail, Result};
use clap::ValueEnum;

pub const MAX_SEMANTIC_EVENTS: usize = 50;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum LaunchTarget {
    Firefox,
    Writer,
}

impl LaunchTarget {
    pub fn id(self) -> &'static str {
        match self {
            Self::Firefox => "firefox",
            Self::Writer => "libreoffice-writer",
        }
    }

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
pub use linux::{launch, observe, record_teaching};

#[cfg(not(target_os = "linux"))]
pub fn launch(_target: LaunchTarget) -> Result<u32> {
    bail!("Desktop application launching is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn observe(_target: LaunchTarget) -> Result<Observation> {
    bail!("Desktop accessibility observation is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn record_teaching(_target: LaunchTarget) -> Result<Option<Vec<SemanticEvent>>> {
    bail!("Desktop teaching capture is currently supported only on Linux")
}

#[derive(serde::Serialize)]
pub struct Observation {
    pub application: &'static str,
    pub notice: &'static str,
    pub truncated: bool,
    pub nodes: Vec<ObservedNode>,
}

#[derive(serde::Serialize)]
pub struct ObservedNode {
    pub depth: usize,
    pub role: String,
    pub name: String,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct SemanticEvent {
    pub kind: String,
    pub role: String,
    pub name: Option<String>,
    pub detail: Option<String>,
}
