mod client;
pub mod gemini;
pub mod protocol;
pub mod provider;

use anyhow::Result;

use crate::config::ResolvedModelConfig;

pub use client::ModelClient;
pub use gemini::GeminiInteractionsProvider;
pub use provider::{EgressClass, EgressPolicy, ModelProvider, OpenAiCompatibleProvider};

/// Construct the active `ModelProvider` from a resolved configuration.
///
/// - When `ResolvedModelConfig::Gemini` is active, automatically enables redacted cloud egress
///   for task text and redacted snapshots (screenshots remain blocked by default).
/// - When `ResolvedModelConfig::Local` is active, preserves the exact local-only / `--cloud-opt-in`
///   behavior for full backward compatibility.
pub fn build_model_provider(
    resolved: &ResolvedModelConfig,
    explicit_cloud_opt_in: bool,
) -> Result<Box<dyn ModelProvider>> {
    match resolved {
        ResolvedModelConfig::Gemini(gemini) => {
            let egress_policy = EgressPolicy::CloudOptIn {
                allow_task_text: true,
                allow_redacted_snapshots: true,
                allow_screenshots: false,
            };
            Ok(Box::new(GeminiInteractionsProvider::new(
                gemini.clone(),
                egress_policy,
            )?))
        }
        ResolvedModelConfig::Local(settings) => {
            let egress_policy = if explicit_cloud_opt_in {
                EgressPolicy::CloudOptIn {
                    allow_task_text: true,
                    allow_redacted_snapshots: true,
                    allow_screenshots: false,
                }
            } else {
                EgressPolicy::LocalOnly
            };
            Ok(Box::new(OpenAiCompatibleProvider::new(
                settings.clone(),
                egress_policy,
            )?))
        }
    }
}
