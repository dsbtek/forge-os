use std::{future::Future, net::IpAddr, pin::Pin, time::Duration};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde::Serialize;

use crate::config::Settings;

use super::protocol::{
    AgentChatMessage, RawToolCall, TokenUsage, ToolChatRequest, ToolChatResponse, ToolDefinition,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    LocalLoopback,
    CloudRemote,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum EgressClass {
    TaskText,
    RedactedSnapshot,
    Screenshot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressPolicy {
    LocalOnly,
    CloudOptIn {
        allow_task_text: bool,
        allow_redacted_snapshots: bool,
        allow_screenshots: bool,
    },
}

impl EgressPolicy {
    pub fn check(&self, kind: ProviderKind, classes: &[EgressClass]) -> Result<()> {
        if kind == ProviderKind::LocalLoopback {
            return Ok(());
        }
        match *self {
            Self::LocalOnly => {
                bail!(
                    "Blocked cloud model request: endpoint is non-loopback and egress policy is local_only. Pass --cloud-opt-in to explicitly allow cloud model egress."
                );
            }
            Self::CloudOptIn {
                allow_task_text,
                allow_redacted_snapshots,
                allow_screenshots,
            } => {
                for &class in classes {
                    let allowed = match class {
                        EgressClass::TaskText => allow_task_text,
                        EgressClass::RedactedSnapshot => allow_redacted_snapshots,
                        EgressClass::Screenshot => allow_screenshots,
                    };
                    if !allowed {
                        bail!(
                            "Blocked cloud model request: egress class '{class:?}' is not allowed by the configured cloud egress policy."
                        );
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderTurn {
    pub content: Option<String>,
    pub tool_calls: Vec<RawToolCall>,
    pub usage: Option<TokenUsage>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait ModelProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn kind(&self) -> ProviderKind;
    fn egress_policy(&self) -> &EgressPolicy;

    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [AgentChatMessage],
        tools: &'a [ToolDefinition],
        egress_classes: &'a [EgressClass],
    ) -> BoxFuture<'a, Result<ProviderTurn>>;
}

pub struct OpenAiCompatibleProvider {
    client: Client,
    base_url: Url,
    model: String,
    api_key: Option<String>,
    kind: ProviderKind,
    egress_policy: EgressPolicy,
    provider_id: String,
}

impl OpenAiCompatibleProvider {
    pub fn new(settings: Settings, egress_policy: EgressPolicy) -> Result<Self> {
        let kind = classify_endpoint(&settings.base_url);
        let client = Client::builder()
            .timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Could not initialize the model provider HTTP client")?;
        let provider_id = match kind {
            ProviderKind::LocalLoopback => format!("local:{}", settings.model),
            ProviderKind::CloudRemote => format!("cloud:{}", settings.model),
        };
        Ok(Self {
            client,
            base_url: settings.base_url,
            model: settings.model,
            api_key: settings.api_key,
            kind,
            egress_policy,
            provider_id,
        })
    }

    fn endpoint(&self, path: &str) -> Result<Url> {
        let mut endpoint = self.base_url.clone();
        let base_path = endpoint.path().trim_end_matches('/');
        endpoint.set_path(&format!("{base_path}/{path}"));
        Ok(endpoint)
    }

    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.api_key.as_deref() {
            Some(api_key) => request.bearer_auth(api_key),
            None => request,
        }
    }
}

impl ModelProvider for OpenAiCompatibleProvider {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn egress_policy(&self) -> &EgressPolicy {
        &self.egress_policy
    }

    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [AgentChatMessage],
        tools: &'a [ToolDefinition],
        egress_classes: &'a [EgressClass],
    ) -> BoxFuture<'a, Result<ProviderTurn>> {
        Box::pin(async move {
            self.egress_policy.check(self.kind, egress_classes)?;
            let request = ToolChatRequest {
                model: &self.model,
                messages,
                tools: tools.to_vec(),
                tool_choice: if tools.is_empty() { None } else { Some("auto") },
                temperature: 0.1,
                stream: false,
            };
            let url = self.endpoint("v1/chat/completions")?;
            let response = self
                .authorize(
                    self.client
                        .post(url)
                        .header("X-Memory-Mode", "off")
                        .json(&request),
                )
                .send()
                .await
                .context("Could not reach the configured model provider")?;
            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                let snippet: String = body.trim().chars().take(240).collect();
                if snippet.is_empty() {
                    bail!("Model provider '{}' returned HTTP {status}", self.provider_id);
                }
                bail!(
                    "Model provider '{}' returned HTTP {status}: {snippet}",
                    self.provider_id
                );
            }
            let parsed: ToolChatResponse = response
                .json()
                .await
                .context("Model provider returned an invalid tool-calling response")?;
            let choice = parsed
                .choices
                .into_iter()
                .next()
                .context("Model provider returned no choices")?;
            Ok(ProviderTurn {
                content: choice.message.content,
                tool_calls: choice.message.tool_calls,
                usage: parsed.usage,
            })
        })
    }
}

pub fn classify_endpoint(url: &Url) -> ProviderKind {
    let host = url.host_str().unwrap_or_default();
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || matches!(host.parse::<IpAddr>(), Ok(address) if address.is_loopback());
    if is_loopback {
        ProviderKind::LocalLoopback
    } else {
        ProviderKind::CloudRemote
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Url;

    use super::{classify_endpoint, EgressClass, EgressPolicy, ProviderKind};

    #[test]
    fn classifies_loopback_vs_cloud_endpoints() {
        assert_eq!(
            classify_endpoint(&Url::parse("http://127.0.0.1:8080").unwrap()),
            ProviderKind::LocalLoopback
        );
        assert_eq!(
            classify_endpoint(&Url::parse("http://localhost:8080").unwrap()),
            ProviderKind::LocalLoopback
        );
        assert_eq!(
            classify_endpoint(&Url::parse("https://api.example.com").unwrap()),
            ProviderKind::CloudRemote
        );
    }

    #[test]
    fn egress_policy_blocks_cloud_by_default_and_checks_classes() {
        let local_only = EgressPolicy::LocalOnly;
        assert!(local_only
            .check(ProviderKind::LocalLoopback, &[EgressClass::Screenshot])
            .is_ok());
        assert!(local_only
            .check(ProviderKind::CloudRemote, &[EgressClass::TaskText])
            .is_err());

        let opt_in = EgressPolicy::CloudOptIn {
            allow_task_text: true,
            allow_redacted_snapshots: true,
            allow_screenshots: false,
        };
        assert!(opt_in
            .check(
                ProviderKind::CloudRemote,
                &[EgressClass::TaskText, EgressClass::RedactedSnapshot]
            )
            .is_ok());
        assert!(opt_in
            .check(ProviderKind::CloudRemote, &[EgressClass::Screenshot])
            .is_err());
    }
}
