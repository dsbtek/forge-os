use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde::Serialize;
use tracing::{debug, error, info, info_span, warn, Instrument};

use crate::{
    config::{GatewayIdentity, Settings},
    observability::{debug_payloads_enabled, format_error_chain, redact_url_for_log, truncate_for_debug},
};

use super::protocol::{
    AgentChatMessage, GatewayResponseMeta, RawFunctionCall, RawToolCall, TokenUsage,
    ToolChatRequest, ToolChatResponse, ToolDefinition,
};

const DEFAULT_AGENT_MAX_TOKENS: u32 = 384;
pub const COMPACTION_CONTEXT_THRESHOLD: u32 = 2200;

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
    allowed_cloud_hosts: Vec<String>,
    provider_id: String,
}

impl OpenAiCompatibleProvider {
    pub fn new(settings: Settings, egress_policy: EgressPolicy) -> Result<Self> {
        let kind = classify_endpoint(&settings.base_url);
        if kind == ProviderKind::CloudRemote && settings.base_url.scheme() != "https" {
            bail!(
                "Blocked cloud model endpoint: non-loopback model providers must use HTTPS (got '{}')",
                settings.base_url.scheme()
            );
        }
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
            allowed_cloud_hosts: Vec::new(),
            provider_id,
        })
    }

    #[allow(dead_code)]
    pub fn with_allowed_cloud_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_cloud_hosts = hosts
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        self
    }

    fn check_cloud_host_allowlist(&self) -> Result<()> {
        if self.kind != ProviderKind::CloudRemote || self.allowed_cloud_hosts.is_empty() {
            return Ok(());
        }
        let host = self
            .base_url
            .host_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !self.allowed_cloud_hosts.iter().any(|allowed| allowed == &host) {
            bail!(
                "Blocked cloud model request: host '{host}' is not in the configured cloud provider allow-list"
            );
        }
        Ok(())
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
        let span = info_span!(
            "model.chat_with_tools",
            provider_id = %self.provider_id,
            model = %self.model,
            messages_count = messages.len(),
            tools_count = tools.len(),
        );
        Box::pin(async move {
            let started = Instant::now();
            if let Err(err) = self.egress_policy.check(self.kind, egress_classes) {
                warn!(error = %err, "Blocked model request by egress policy");
                return Err(err);
            }
            if let Err(err) = self.check_cloud_host_allowlist() {
                warn!(error = %err, "Blocked model request by cloud host allowlist");
                return Err(err);
            }
            let redacted_messages;
            let outgoing_messages = if self.kind == ProviderKind::CloudRemote {
                redacted_messages = redact_messages_for_cloud_egress(messages);
                redacted_messages.as_slice()
            } else {
                messages
            };
            let request = ToolChatRequest {
                model: &self.model,
                messages: outgoing_messages,
                tools: tools.to_vec(),
                tool_choice: if tools.is_empty() { None } else { Some("auto") },
                temperature: 0.15,
                max_tokens: Some(DEFAULT_AGENT_MAX_TOKENS),
                stream: false,
            };
            let url = self.endpoint("v1/chat/completions")?;
            let safe_url = redact_url_for_log(&url);
            let req = self.apply_gateway_headers(self.authorize(self.client.post(url.clone()).json(&request)));
            let response = req
                .send()
                .await
                .context("Could not reach the configured model provider")
                .inspect_err(|err| {
                    error!(
                        endpoint = %safe_url,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Model provider HTTP request failed"
                    );
                })?;
            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                if !tools.is_empty() && is_tool_format_server_error(status.as_u16(), &body) {
                    warn!(
                        endpoint = %safe_url,
                        status = status.as_u16(),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "Native tool-calling failed with grammar/tool error; retrying with JSON tool fallback"
                    );
                    // Fallback for small local llama.cpp models whose output fails strict PEG tool parsing:
                    // retry without native `tools` and parse a single JSON tool call from plain text.
                    let fallback_messages = build_json_tool_fallback_messages(outgoing_messages, tools);
                    let fallback_req = ToolChatRequest {
                        model: &self.model,
                        messages: &fallback_messages,
                        tools: Vec::new(),
                        tool_choice: None,
                        temperature: 0.1,
                        max_tokens: Some(DEFAULT_AGENT_MAX_TOKENS),
                        stream: false,
                    };
                    let fb_resp = self
                        .apply_gateway_headers(self.authorize(self.client.post(url).json(&fallback_req)))
                        .send()
                        .await
                        .context("Could not reach model provider during JSON tool-call fallback")?;
                    if fb_resp.status().is_success() {
                        let mut fb_meta = extract_gateway_meta(fb_resp.headers());
                        let fb_parsed: ToolChatResponse = fb_resp
                            .json()
                            .await
                            .context("Model provider returned invalid JSON in fallback response")?;
                        let fb_choice = fb_parsed
                            .choices
                            .into_iter()
                            .next()
                            .context("Model provider returned no choices in fallback response")?;
                        fb_meta.finish_reason = fb_choice.finish_reason;
                        let mut tool_calls = fb_choice.message.tool_calls;
                        let mut content = fb_choice.message.content;
                        if tool_calls.is_empty() {
                            if let Some(raw_text) = content.as_deref() {
                                if let Some(tc) = extract_json_tool_call(raw_text) {
                                    tool_calls.push(tc);
                                    content = None;
                                }
                            }
                        }
                        info!(
                            endpoint = %safe_url,
                            fallback = true,
                            tool_calls = tool_calls.len(),
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "Model JSON tool-call fallback succeeded"
                        );
                        return Ok(ProviderTurn {
                            content,
                            tool_calls,
                            usage: fb_parsed.usage,
                            meta: fb_meta,
                        });
                    }
                    warn!(
                        endpoint = %safe_url,
                        fallback_status = fb_resp.status().as_u16(),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "Model JSON tool-call fallback also returned non-success status"
                    );
                }
                let snippet: String = body.trim().chars().take(240).collect();
                error!(
                    endpoint = %safe_url,
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Model provider returned non-success HTTP status"
                );
                if debug_payloads_enabled() && !snippet.is_empty() {
                    debug!(
                        body_preview = %truncate_for_debug(&snippet, 240),
                        "Model provider error body preview"
                    );
                }
                if snippet.is_empty() {
                    bail!("Model provider '{}' returned HTTP {status}", self.provider_id);
                }
                bail!(
                    "Model provider '{}' returned HTTP {status}: {snippet}",
                    self.provider_id
                );
            }
            let status = response.status().as_u16();
            let mut meta = extract_gateway_meta(response.headers());
            let parsed: ToolChatResponse = response
                .json()
                .await
                .context("Model provider returned an invalid tool-calling response")
                .inspect_err(|err| {
                    error!(
                        endpoint = %safe_url,
                        status,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Failed to deserialize model tool-calling response"
                    );
                })?;
            let choice = parsed
                .choices
                .into_iter()
                .next()
                .context("Model provider returned no choices")?;
            meta.finish_reason = choice.finish_reason;
            debug!(
                endpoint = %safe_url,
                status,
                elapsed_ms = started.elapsed().as_millis() as u64,
                tool_calls = choice.message.tool_calls.len(),
                finish_reason = meta.finish_reason.as_deref().unwrap_or("none"),
                "Model chat_with_tools succeeded"
            );
            Ok(ProviderTurn {
                content: choice.message.content,
                tool_calls: choice.message.tool_calls,
                usage: parsed.usage,
                meta,
            })
        }.instrument(span))
    }

    fn compact_session(&self) -> BoxFuture<'_, Result<bool>> {
        let span = info_span!("model.compact_session", provider_id = %self.provider_id);
        Box::pin(async move {
            let started = Instant::now();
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
            let safe_url = redact_url_for_log(&url);
            let mut req = self.authorize(self.client.post(url).header("X-User-Id", user_id));
            if let Some(app_id) = &self.gateway.app_id {
                req = req.header("X-App-Id", app_id);
            }
            let resp = req
                .send()
                .await
                .context("Could not reach gateway session compaction endpoint")
                .inspect_err(|err| {
                    warn!(
                        endpoint = %safe_url,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        "Gateway session compaction request failed"
                    );
                })?;
            let ok = resp.status().is_success();
            info!(
                endpoint = %safe_url,
                status = resp.status().as_u16(),
                ok,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Gateway session compaction completed"
            );
            Ok(ok)
        }.instrument(span))
    }
}

pub fn is_tool_format_server_error(status: u16, body: &str) -> bool {
    if !matches!(status, 400 | 500) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("peg-native")
        || lower.contains("peg")
        || lower.contains("grammar")
        || lower.contains("tool")
}

fn build_json_tool_fallback_messages(
    messages: &[AgentChatMessage],
    tools: &[ToolDefinition],
) -> Vec<AgentChatMessage> {
    let tool_list: Vec<String> = tools
        .iter()
        .map(|t| {
            let req = t
                .function
                .parameters
                .get("required")
                .and_then(|r| r.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            if req.is_empty() {
                t.function.name.clone()
            } else {
                format!("{}({req})", t.function.name)
            }
        })
        .collect();
    let instruction = format!(
        "To call a tool, respond with ONLY a JSON object: {{\"tool\":\"<name>\",\"arguments\":{{...}}}}.\nAvailable tools: {}.",
        tool_list.join("; ")
    );

    let mut out = Vec::with_capacity(messages.len() + 1);
    let mut injected = false;
    for msg in messages {
        if msg.role == "system" && !injected {
            let existing = msg.content.as_deref().unwrap_or_default();
            out.push(AgentChatMessage::system(format!("{existing}\n\n{instruction}")));
            injected = true;
        } else if msg.role == "tool" {
            let text = msg.content.as_deref().unwrap_or_default();
            out.push(AgentChatMessage::user(format!("Tool result: {text}")));
        } else if msg.role == "assistant" && msg.tool_calls.is_some() {
            let summary = msg
                .tool_calls
                .as_ref()
                .and_then(|c| c.first())
                .map(|c| format!("{{\"tool\":\"{}\",\"arguments\":{}}}", c.function.name, c.function.arguments))
                .unwrap_or_default();
            out.push(AgentChatMessage {
                role: "assistant".to_owned(),
                content: Some(summary),
                tool_calls: None,
                tool_call_id: None,
            });
        } else {
            out.push(msg.clone());
        }
    }
    if !injected {
        out.insert(0, AgentChatMessage::system(instruction));
    }
    out
}

/// Parse a fallback JSON tool call (`{"tool":"...","arguments":{...}}` or `{"name":"...","arguments":{...}}`)
/// from plain model text, stripping optional markdown fences.
pub fn extract_json_tool_call(raw: &str) -> Option<RawToolCall> {
    let trimmed = raw.trim();
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed)
        .trim()
        .strip_suffix("```")
        .unwrap_or(trimmed)
        .trim();
    let start = unfenced.find('{')?;
    let end = unfenced.rfind('}')?;
    if end <= start {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&unfenced[start..=end]).ok()?;
    let obj = val.as_object()?;
    let name = obj
        .get("tool")
        .or_else(|| obj.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let args_val = obj
        .get("arguments")
        .or_else(|| obj.get("args"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let arguments = match args_val {
        serde_json::Value::String(s) => s,
        other => serde_json::to_string(&other).ok()?,
    };
    Some(RawToolCall {
        id: "fallback-tc-1".to_owned(),
        kind: "function".to_owned(),
        function: RawFunctionCall {
            name: name.to_owned(),
            arguments,
        },
    })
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
    if crate::config::is_local_model_host(host) {
        ProviderKind::LocalLoopback
    } else {
        ProviderKind::CloudRemote
    }
}

/// Strip secrets, bearer/API tokens, credential assignments, and URL query strings
/// from text before it can leave the local loopback boundary (Decision D6).
pub fn redact_for_cloud_egress(input: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next_token = false;

    for raw in input.split_whitespace() {
        if redact_next_token {
            tokens.push("[REDACTED_TOKEN]".to_owned());
            redact_next_token = false;
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower == "bearer" {
            tokens.push(raw.to_owned());
            redact_next_token = true;
            continue;
        }
        if lower.starts_with("http://") || lower.starts_with("https://") {
            if let Some((base, _query)) = raw.split_once('?') {
                tokens.push(format!("{base}?[REDACTED_QUERY]"));
            } else {
                tokens.push(raw.to_owned());
            }
            continue;
        }
        let trimmed = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
        if trimmed.starts_with("sk-")
            || trimmed.starts_with("ak_")
            || trimmed.starts_with("ghp_")
            || trimmed.starts_with("gho_")
            || trimmed.starts_with("xoxb-")
            || trimmed.starts_with("AIza")
            || trimmed.starts_with("AQ.")
        {
            tokens.push("[REDACTED_SECRET]".to_owned());
            continue;
        }
        if let Some((key, _val)) = raw.split_once('=') {
            let key_lower = key.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').to_ascii_lowercase();
            if matches!(
                key_lower.as_str(),
                "password" | "passwd" | "secret" | "api_key" | "apikey" | "token" | "access_token"
            ) {
                tokens.push(format!("{key}=[REDACTED]"));
                continue;
            }
        }
        tokens.push(raw.to_owned());
    }

    tokens.join(" ")
}

pub(crate) fn redact_messages_for_cloud_egress(messages: &[AgentChatMessage]) -> Vec<AgentChatMessage> {
    messages
        .iter()
        .map(|msg| {
            let mut copy = msg.clone();
            if let Some(content) = &copy.content {
                copy.content = Some(redact_for_cloud_egress(content));
            }
            copy
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use reqwest::{
        header::{HeaderMap, HeaderValue},
        Url,
    };

    use crate::config::{GatewayIdentity, Settings};

    use super::{
        classify_endpoint, extract_gateway_meta, extract_json_tool_call,
        is_tool_format_server_error, redact_for_cloud_egress, EgressClass, EgressPolicy,
        OpenAiCompatibleProvider, ProviderKind,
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

    #[test]
    fn rejects_plaintext_http_for_cloud_endpoints_and_checks_allowlist() {
        let http_cloud = Settings {
            base_url: Url::parse("http://api.example.com").unwrap(),
            model: "gpt-4o-mini".to_owned(),
            api_key: None,
            gateway: GatewayIdentity::default(),
        };
        assert!(OpenAiCompatibleProvider::new(http_cloud, EgressPolicy::LocalOnly).is_err());

        let https_cloud = Settings {
            base_url: Url::parse("https://api.example.com").unwrap(),
            model: "gpt-4o-mini".to_owned(),
            api_key: None,
            gateway: GatewayIdentity::default(),
        };
        let provider = OpenAiCompatibleProvider::new(https_cloud, EgressPolicy::LocalOnly)
            .unwrap()
            .with_allowed_cloud_hosts(vec!["allowed.example.com".to_owned()]);
        assert!(provider.check_cloud_host_allowlist().is_err());
    }

    #[test]
    fn redacts_secrets_tokens_and_query_strings_before_cloud_egress() {
        let raw = "Use Bearer tok12345 and sk-live-secret999 with api_key=abc123 at https://example.com/auth?code=xyz&state=1";
        let redacted = redact_for_cloud_egress(raw);
        assert!(!redacted.contains("tok12345"));
        assert!(!redacted.contains("sk-live-secret999"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("code=xyz"));
        assert!(redacted.contains("Bearer [REDACTED_TOKEN]"));
        assert!(redacted.contains("[REDACTED_SECRET]"));
        assert!(redacted.contains("api_key=[REDACTED]"));
        assert!(redacted.contains("https://example.com/auth?[REDACTED_QUERY]"));
    }

    #[test]
    fn detects_peg_tool_format_error_and_parses_json_fallback_tool_call() {
        assert!(is_tool_format_server_error(
            500,
            r#"{"error":{"code":500,"message":"The model produced output that does not match the expected peg-native format"}}"#
        ));
        assert!(!is_tool_format_server_error(503, "service unavailable"));

        let tc = extract_json_tool_call(
            "```json\n{\"tool\":\"shell.run\",\"arguments\":{\"command\":\"df -h\"}}\n```",
        )
        .unwrap();
        assert_eq!(tc.function.name, "shell.run");
        assert!(tc.function.arguments.contains("df -h"));

        assert!(extract_json_tool_call("Sure, I can help with that!").is_none());
    }
}
