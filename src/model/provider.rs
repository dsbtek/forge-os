use std::{future::Future, net::IpAddr, pin::Pin, time::Duration};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde::Serialize;

use crate::config::{GatewayIdentity, Settings};

use super::protocol::{
    AgentChatMessage, GatewayResponseMeta, RawToolCall, TokenUsage, ToolChatRequest,
    ToolChatResponse, ToolDefinition,
};

const DEFAULT_AGENT_MAX_TOKENS: u32 = 384;
pub const COMPACTION_CONTEXT_THRESHOLD: u32 = 1350;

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
    pub meta: GatewayResponseMeta,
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

    /// Proactively compact an active gateway session when `X-Context-Tokens` approaches the 2048 ceiling.
    fn compact_session(&self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

pub struct OpenAiCompatibleProvider {
    client: Client,
    base_url: Url,
    model: String,
    api_key: Option<String>,
    gateway: GatewayIdentity,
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
            gateway: settings.gateway,
            kind,
            egress_policy,
            provider_id,
        })
    }

    fn apply_gateway_headers(
        &self,
        mut request: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        request = request.header("X-Memory-Mode", self.gateway.memory_mode.as_header_str());
        if let Some(app_id) = &self.gateway.app_id {
            request = request.header("X-App-Id", app_id);
        }
        if let Some(user_id) = &self.gateway.user_id {
            request = request.header("X-User-Id", user_id);
        }
        if let Some(session_id) = &self.gateway.session_id {
            request = request.header("X-Session-Id", session_id);
        }
        if let Some(ttl) = self.gateway.session_ttl_hours {
            request = request.header("X-Session-TTL-Hours", ttl.to_string());
        }
        request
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
                max_tokens: Some(DEFAULT_AGENT_MAX_TOKENS),
                stream: false,
            };
            let url = self.endpoint("v1/chat/completions")?;
            let req = self.apply_gateway_headers(self.authorize(self.client.post(url).json(&request)));
            let response = req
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
            let mut meta = extract_gateway_meta(response.headers());
            let parsed: ToolChatResponse = response
                .json()
                .await
                .context("Model provider returned an invalid tool-calling response")?;
            let choice = parsed
                .choices
                .into_iter()
                .next()
                .context("Model provider returned no choices")?;
            meta.finish_reason = choice.finish_reason;
            Ok(ProviderTurn {
                content: choice.message.content,
                tool_calls: choice.message.tool_calls,
                usage: parsed.usage,
                meta,
            })
        })
    }

    fn compact_session(&self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            let (Some(session_id), Some(user_id)) =
                (&self.gateway.session_id, &self.gateway.user_id)
            else {
                return Ok(false);
            };
            if !session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Ok(false);
            }
            let url = self.endpoint(&format!("v1/sessions/{session_id}/compact"))?;
            let mut req = self.authorize(self.client.post(url).header("X-User-Id", user_id));
            if let Some(app_id) = &self.gateway.app_id {
                req = req.header("X-App-Id", app_id);
            }
            let resp = req
                .send()
                .await
                .context("Could not reach gateway session compaction endpoint")?;
            Ok(resp.status().is_success())
        })
    }
}

pub fn extract_gateway_meta(headers: &reqwest::header::HeaderMap) -> GatewayResponseMeta {
    let header_str = |name: &str| -> Option<String> {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    GatewayResponseMeta {
        context_tokens: header_str("x-context-tokens").and_then(|s| s.parse().ok()),
        memories_recalled: header_str("x-memories-recalled").and_then(|s| s.parse().ok()),
        routed_model: header_str("x-routed-model"),
        route_reason: header_str("x-route-reason"),
        router_prep_ms: header_str("x-router-prep-ms").and_then(|s| s.parse().ok()),
        finish_reason: None,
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
    use reqwest::{
        header::{HeaderMap, HeaderValue},
        Url,
    };

    use super::{
        classify_endpoint, extract_gateway_meta, EgressClass, EgressPolicy, ProviderKind,
    };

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

    #[test]
    fn extracts_gateway_routing_and_context_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-context-tokens", HeaderValue::from_static("1420"));
        headers.insert("x-memories-recalled", HeaderValue::from_static("3"));
        headers.insert("x-routed-model", HeaderValue::from_static("coder"));
        headers.insert("x-route-reason", HeaderValue::from_static("code_keyword"));
        headers.insert("x-router-prep-ms", HeaderValue::from_static("14"));

        let meta = extract_gateway_meta(&headers);
        assert_eq!(meta.context_tokens, Some(1420));
        assert_eq!(meta.memories_recalled, Some(3));
        assert_eq!(meta.routed_model.as_deref(), Some("coder"));
        assert_eq!(meta.route_reason.as_deref(), Some("code_keyword"));
        assert_eq!(meta.router_prep_ms, Some(14));
    }
}
