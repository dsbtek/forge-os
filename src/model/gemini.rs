use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, error, info, info_span, warn, Instrument};

use crate::{
    config::GeminiSettings,
    observability::{
        debug_payloads_enabled, format_error_chain, redact_url_for_log, truncate_for_debug,
    },
    planning::{PlanRequest, PlanResponse},
    skills::RetrievedSkill,
};

use super::{
    protocol::{
        AgentChatMessage, GatewayResponseMeta, RawFunctionCall, RawToolCall, TokenUsage,
        ToolDefinition,
    },
    provider::{
        classify_endpoint, redact_for_cloud_egress, redact_messages_for_cloud_egress, BoxFuture,
        EgressClass, EgressPolicy, ModelProvider, ProviderKind, ProviderTurn,
    },
};

const DEFAULT_GEMINI_MAX_OUTPUT_TOKENS: u32 = 1024;
const DOT_ESCAPE: &str = "__";

#[derive(Default)]
struct InteractionState {
    previous_interaction_id: Option<String>,
    sent_messages: usize,
    call_id_to_sanitized_name: HashMap<String, String>,
}

/// Model provider backed by Google's Gemini Interactions API (`POST /v1beta/interactions`).
pub struct GeminiInteractionsProvider {
    client: Client,
    base_url: Url,
    model: String,
    api_key: String,
    kind: ProviderKind,
    egress_policy: EgressPolicy,
    provider_id: String,
    state: Mutex<InteractionState>,
}

impl GeminiInteractionsProvider {
    pub fn new(settings: GeminiSettings, egress_policy: EgressPolicy) -> Result<Self> {
        let kind = classify_endpoint(&settings.base_url);
        if kind == ProviderKind::CloudRemote && settings.base_url.scheme() != "https" {
            bail!(
                "Blocked Gemini endpoint: non-loopback endpoints must use HTTPS (got '{}')",
                settings.base_url.scheme()
            );
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Could not initialize the Gemini HTTP client")?;
        let provider_id = format!("gemini:{}", settings.model);
        Ok(Self {
            client,
            base_url: settings.base_url,
            model: settings.model,
            api_key: settings.api_key,
            kind,
            egress_policy,
            provider_id,
            state: Mutex::new(InteractionState::default()),
        })
    }

    fn interactions_endpoint(&self) -> Result<Url> {
        let mut endpoint = self.base_url.clone();
        let base_path = endpoint.path().trim_end_matches('/');
        if base_path.ends_with("/v1beta/interactions") {
            return Ok(endpoint);
        }
        if base_path.ends_with("/v1beta") {
            endpoint.set_path(&format!("{base_path}/interactions"));
        } else {
            endpoint.set_path(&format!("{base_path}/v1beta/interactions"));
        }
        Ok(endpoint)
    }

    /// Lightweight connectivity & auth check for `forgeos check-model`.
    pub async fn check_health(&self) -> Result<()> {
        let url = self.interactions_endpoint()?;
        let safe_url = redact_url_for_log(&url);
        let span = info_span!("model.gemini.health", endpoint = %safe_url, model = %self.model);
        async move {
            let started = Instant::now();
            let payload = json!({
                "model": self.model,
                "input": "Reply with ok",
                "generation_config": {
                    "max_output_tokens": 16
                }
            });
            let response = self
                .client
                .post(url)
                .header("x-goog-api-key", &self.api_key)
                .json(&payload)
                .send()
                .await
                .context("Could not reach the Gemini Interactions API")
                .inspect_err(|err| {
                    error!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Gemini health check HTTP request failed"
                    );
                })?;
            let status = response.status();
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                let snippet = truncate_for_debug(&body, 240);
                warn!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Gemini health check returned non-success status"
                );
                if snippet.is_empty() {
                    bail!("Gemini health check failed with HTTP {status}");
                }
                bail!("Gemini health check failed with HTTP {status}: {snippet}");
            }
            debug!(
                status = status.as_u16(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Gemini health check succeeded"
            );
            Ok(())
        }
        .instrument(span)
        .await
    }

    /// Structured plan generation for `forgeos plan "<task>"`.
    pub async fn plan(
        &self,
        task: &str,
        retrieved_skills: &[RetrievedSkill],
    ) -> Result<PlanResponse> {
        self.egress_policy.check(self.kind, &[EgressClass::TaskText])?;
        let url = self.interactions_endpoint()?;
        let safe_url = redact_url_for_log(&url);
        let span = info_span!(
            "model.gemini.plan",
            endpoint = %safe_url,
            model = %self.model,
            retrieved_skills = retrieved_skills.len(),
        );
        async move {
            let started = Instant::now();
            let system_prompt = PlanRequest::build_system_prompt(retrieved_skills);
            let redacted_task = redact_for_cloud_egress(task);
            let payload = json!({
                "model": self.model,
                "system_instruction": system_prompt,
                "input": redacted_task,
                "generation_config": {
                    "temperature": 0.1,
                    "max_output_tokens": DEFAULT_GEMINI_MAX_OUTPUT_TOKENS
                }
            });
            let response = self
                .client
                .post(url)
                .header("x-goog-api-key", &self.api_key)
                .json(&payload)
                .send()
                .await
                .context("Could not reach the Gemini Interactions API for planning")
                .inspect_err(|err| {
                    error!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Gemini plan HTTP request failed"
                    );
                })?;
            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                let snippet = truncate_for_debug(&body, 240);
                error!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Gemini plan returned non-success HTTP status"
                );
                bail!("Gemini returned HTTP {status} for model '{}': {snippet}", self.model);
            }
            let parsed: InteractionResponse = response
                .json()
                .await
                .context("Gemini returned an invalid Interactions JSON response")?;
            let (content, _, _) = parse_interaction_outputs(&parsed, &HashMap::new());
            let raw = content
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .context("Gemini returned no plan content")?;
            let cleaned = strip_markdown_json_fence(raw);
            let plan = serde_json::from_str(cleaned)
                .context("Gemini response was not a valid structured plan")?;
            debug!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Gemini plan request succeeded"
            );
            Ok(plan)
        }
        .instrument(span)
        .await
    }
}

impl ModelProvider for GeminiInteractionsProvider {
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
            "model.gemini.interactions",
            provider_id = %self.provider_id,
            model = %self.model,
            messages_count = messages.len(),
            tools_count = tools.len(),
        );
        Box::pin(
            async move {
                let started = Instant::now();
                if let Err(err) = self.egress_policy.check(self.kind, egress_classes) {
                    warn!(error = %err, "Blocked Gemini request by egress policy");
                    return Err(err);
                }

                let redacted_messages = redact_messages_for_cloud_egress(messages);
                let (gemini_tools, decode_map) = build_gemini_tools(tools);

                let (prev_id, prev_sent, call_name_map) = {
                    let st = self.state.lock().unwrap();
                    (
                        st.previous_interaction_id.clone(),
                        st.sent_messages,
                        st.call_id_to_sanitized_name.clone(),
                    )
                };

                let request_body = build_interaction_request(
                    &self.model,
                    &redacted_messages,
                    &gemini_tools,
                    prev_id.as_deref(),
                    prev_sent,
                    &call_name_map,
                )?;

                let url = self.interactions_endpoint()?;
                let safe_url = redact_url_for_log(&url);
                let response = self
                    .client
                    .post(url)
                    .header("x-goog-api-key", &self.api_key)
                    .json(&request_body)
                    .send()
                    .await
                    .context("Could not reach the Gemini Interactions API")
                    .inspect_err(|err| {
                        error!(
                            endpoint = %safe_url,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            error = %err,
                            error_chain = %format_error_chain(err),
                            "Gemini Interactions HTTP request failed"
                        );
                    })?;

                if !response.status().is_success() {
                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();
                    let snippet = truncate_for_debug(&body, 240);
                    error!(
                        endpoint = %safe_url,
                        status = status.as_u16(),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "Gemini Interactions API returned non-success HTTP status"
                    );
                    if debug_payloads_enabled() && !snippet.is_empty() {
                        debug!(
                            body_preview = %snippet,
                            "Gemini error body preview"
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
                let parsed: InteractionResponse = response
                    .json()
                    .await
                    .context("Gemini returned an invalid Interactions JSON response")
                    .inspect_err(|err| {
                        error!(
                            endpoint = %safe_url,
                            status,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            error = %err,
                            error_chain = %format_error_chain(err),
                            "Failed to deserialize Gemini Interactions response"
                        );
                    })?;

                let (content, tool_calls, new_call_names) =
                    parse_interaction_outputs(&parsed, &decode_map);
                let usage = parsed.usage.as_ref().map(InteractionUsage::to_token_usage);

                {
                    let mut st = self.state.lock().unwrap();
                    if let Some(id) = parsed.id.clone() {
                        st.previous_interaction_id = Some(id);
                    }
                    st.sent_messages = messages.len();
                    for (cid, sanitized) in new_call_names {
                        st.call_id_to_sanitized_name.insert(cid, sanitized);
                    }
                }

                info!(
                    endpoint = %safe_url,
                    status,
                    interaction_id = parsed.id.as_deref().unwrap_or("none"),
                    tool_calls = tool_calls.len(),
                    total_tokens = usage.map(|u| u.total_tokens).unwrap_or(0),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Gemini Interactions turn completed"
                );

                Ok(ProviderTurn {
                    content,
                    tool_calls,
                    usage,
                    meta: GatewayResponseMeta {
                        routed_model: Some(self.model.clone()),
                        finish_reason: parsed.status.clone(),
                        ..GatewayResponseMeta::default()
                    },
                })
            }
            .instrument(span),
        )
    }
}

/// Convert a ForgeOS dotted primitive name (e.g. `app.launch`) to a Gemini-safe identifier (`app__launch`).
pub fn encode_tool_name(name: &str) -> String {
    name.replace('.', DOT_ESCAPE)
}

/// Convert a Gemini-safe identifier back to the original ForgeOS primitive name using the request map,
/// falling back to replacing `__` with `.`.
pub fn decode_tool_name(sanitized: &str, decode_map: &HashMap<String, String>) -> String {
    decode_map
        .get(sanitized)
        .cloned()
        .unwrap_or_else(|| sanitized.replace(DOT_ESCAPE, "."))
}

#[derive(Clone, Debug, Serialize)]
struct GeminiFunctionTool {
    #[serde(rename = "type")]
    kind: &'static str,
    name: String,
    description: String,
    parameters: Value,
}

fn build_gemini_tools(
    tools: &[ToolDefinition],
) -> (Vec<GeminiFunctionTool>, HashMap<String, String>) {
    let mut out = Vec::with_capacity(tools.len());
    let mut decode_map = HashMap::with_capacity(tools.len());
    for t in tools {
        let encoded = encode_tool_name(&t.function.name);
        decode_map.insert(encoded.clone(), t.function.name.clone());
        out.push(GeminiFunctionTool {
            kind: "function",
            name: encoded,
            description: t.function.description.clone(),
            parameters: t.function.parameters.clone(),
        });
    }
    (out, decode_map)
}

fn build_interaction_request(
    model: &str,
    messages: &[AgentChatMessage],
    tools: &[GeminiFunctionTool],
    previous_interaction_id: Option<&str>,
    sent_messages: usize,
    call_id_to_sanitized_name: &HashMap<String, String>,
) -> Result<Value> {
    let mut body = serde_json::Map::new();
    body.insert("model".to_owned(), json!(model));

    if let Some(prev_id) = previous_interaction_id {
        body.insert("previous_interaction_id".to_owned(), json!(prev_id));
        let delta = if sent_messages <= messages.len() {
            &messages[sent_messages..]
        } else {
            messages
        };

        let mut input_items: Vec<Value> = Vec::new();
        for msg in delta {
            match msg.role.as_str() {
                "tool" => {
                    let call_id = msg.tool_call_id.as_deref().unwrap_or("call-unknown");
                    let name = call_id_to_sanitized_name
                        .get(call_id)
                        .cloned()
                        .unwrap_or_else(|| "tool".to_owned());
                    let result_text = msg.content.as_deref().unwrap_or_default();
                    input_items.push(json!({
                        "type": "function_result",
                        "call_id": call_id,
                        "name": name,
                        "result": result_text,
                    }));
                }
                "user" => {
                    if let Some(text) = msg.content.as_deref() {
                        input_items.push(json!({
                            "type": "text",
                            "text": text,
                        }));
                    }
                }
                _ => {}
            }
        }

        if input_items.len() == 1 && input_items[0].get("type").and_then(Value::as_str) == Some("text") {
            body.insert(
                "input".to_owned(),
                input_items[0]
                    .get("text")
                    .cloned()
                    .unwrap_or_else(|| json!("")),
            );
        } else {
            body.insert("input".to_owned(), Value::Array(input_items));
        }
    } else {
        let system_parts: Vec<&str> = messages
            .iter()
            .filter(|m| m.role == "system")
            .filter_map(|m| m.content.as_deref())
            .collect();
        if !system_parts.is_empty() {
            body.insert("system_instruction".to_owned(), json!(system_parts.join("\n\n")));
        }
        let user_parts: Vec<&str> = messages
            .iter()
            .filter(|m| m.role == "user")
            .filter_map(|m| m.content.as_deref())
            .collect();
        let initial_input = user_parts.join("\n\n");
        body.insert("input".to_owned(), json!(initial_input));
    }

    if !tools.is_empty() {
        body.insert("tools".to_owned(), serde_json::to_value(tools)?);
    }
    body.insert(
        "generation_config".to_owned(),
        json!({
            "temperature": 0.15,
            "max_output_tokens": DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        }),
    );

    Ok(Value::Object(body))
}

#[derive(Debug, Default, Deserialize)]
struct InteractionResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "steps")]
    outputs: Vec<Value>,
    #[serde(default)]
    usage: Option<InteractionUsage>,
}

#[derive(Debug, Default, Deserialize)]
struct InteractionUsage {
    #[serde(default, alias = "total_input_tokens", alias = "input_tokens")]
    prompt_tokens: u32,
    #[serde(
        default,
        alias = "total_output_tokens",
        alias = "candidates_tokens",
        alias = "output_tokens"
    )]
    completion_tokens: u32,
    #[serde(default)]
    total_tokens: u32,
}

impl InteractionUsage {
    fn to_token_usage(&self) -> TokenUsage {
        let total = if self.total_tokens > 0 {
            self.total_tokens
        } else {
            self.prompt_tokens.saturating_add(self.completion_tokens)
        };
        TokenUsage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            total_tokens: total,
        }
    }
}

fn parse_interaction_outputs(
    response: &InteractionResponse,
    decode_map: &HashMap<String, String>,
) -> (Option<String>, Vec<RawToolCall>, Vec<(String, String)>) {
    let mut text_chunks: Vec<String> = Vec::new();
    let mut tool_calls: Vec<RawToolCall> = Vec::new();
    let mut call_name_pairs: Vec<(String, String)> = Vec::new();

    for (idx, item) in response.outputs.iter().enumerate() {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
        match item_type {
            "text" => {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        text_chunks.push(t.to_owned());
                    }
                }
            }
            "function_call" => {
                let sanitized_name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if sanitized_name.is_empty() {
                    continue;
                }
                let call_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("gemini-call-{idx}"));
                let arguments = match item.get("arguments") {
                    Some(Value::String(s)) => s.clone(),
                    Some(val) if !val.is_null() => {
                        serde_json::to_string(val).unwrap_or_else(|_| "{}".to_owned())
                    }
                    _ => "{}".to_owned(),
                };
                let decoded_name = decode_tool_name(&sanitized_name, decode_map);
                call_name_pairs.push((call_id.clone(), sanitized_name));
                tool_calls.push(RawToolCall {
                    id: call_id,
                    kind: "function".to_owned(),
                    function: RawFunctionCall {
                        name: decoded_name,
                        arguments,
                    },
                });
            }
            _ => {}
        }
    }

    let content = if text_chunks.is_empty() {
        None
    } else {
        Some(text_chunks.join("\n"))
    };
    (content, tool_calls, call_name_pairs)
}

fn strip_markdown_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        if let Some(inner) = rest.strip_suffix("```") {
            return inner.trim();
        }
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        if let Some(inner) = rest.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use crate::{
        config::GeminiSettings,
        model::{
            protocol::{AgentChatMessage, ToolDefinition},
            provider::{EgressClass, EgressPolicy, ModelProvider},
        },
    };

    use super::{
        build_gemini_tools, build_interaction_request, decode_tool_name, encode_tool_name,
        parse_interaction_outputs, GeminiInteractionsProvider, InteractionResponse,
    };

    #[test]
    fn encodes_and_decodes_dotted_tool_names_bijectively() {
        let tools = vec![
            ToolDefinition::function("app.launch", "Launch app", json!({"type": "object"})),
            ToolDefinition::function("browser.navigate", "Open URL", json!({"type": "object"})),
            ToolDefinition::function("task.complete", "Finish task", json!({"type": "object"})),
        ];
        let (gem_tools, decode_map) = build_gemini_tools(&tools);
        assert_eq!(gem_tools[0].name, "app__launch");
        assert_eq!(gem_tools[1].name, "browser__navigate");
        assert_eq!(gem_tools[2].name, "task__complete");
        assert_eq!(decode_tool_name("app__launch", &decode_map), "app.launch");
        assert_eq!(
            decode_tool_name(&encode_tool_name("workspace.read"), &decode_map),
            "workspace.read"
        );
    }

    #[test]
    fn builds_initial_and_followup_interaction_requests() {
        let tools = vec![ToolDefinition::function(
            "workspace.read",
            "Read file",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )];
        let (gem_tools, _) = build_gemini_tools(&tools);
        let msgs = vec![
            AgentChatMessage::system("You are ForgeOS."),
            AgentChatMessage::user("Read Cargo.toml"),
        ];

        let req1 = build_interaction_request(
            "gemini-4-hydrogen",
            &msgs,
            &gem_tools,
            None,
            0,
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(req1["model"], "gemini-4-hydrogen");
        assert_eq!(req1["system_instruction"], "You are ForgeOS.");
        assert_eq!(req1["input"], "Read Cargo.toml");
        assert_eq!(req1["tools"][0]["name"], "workspace__read");

        let mut msgs2 = msgs;
        msgs2.push(AgentChatMessage::tool_result("call_1", "file contents"));
        let mut call_map = HashMap::new();
        call_map.insert("call_1".to_owned(), "workspace__read".to_owned());

        let req2 = build_interaction_request(
            "gemini-4-hydrogen",
            &msgs2,
            &gem_tools,
            Some("inter_123"),
            2,
            &call_map,
        )
        .unwrap();
        assert_eq!(req2["previous_interaction_id"], "inter_123");
        assert_eq!(req2["input"][0]["type"], "function_result");
        assert_eq!(req2["input"][0]["call_id"], "call_1");
        assert_eq!(req2["input"][0]["name"], "workspace__read");
        assert_eq!(req2["input"][0]["result"], "file contents");
    }

    #[test]
    fn parses_text_function_call_and_usage_outputs() {
        let raw = json!({
            "id": "inter_abc",
            "status": "completed",
            "outputs": [
                { "type": "text", "text": "Opening Firefox." },
                {
                    "type": "function_call",
                    "id": "fc_1",
                    "name": "browser__navigate",
                    "arguments": { "url": "https://example.com" }
                }
            ],
            "usage": {
                "total_input_tokens": 120,
                "total_output_tokens": 30,
                "total_tokens": 150
            }
        });
        let resp: InteractionResponse = serde_json::from_value(raw).unwrap();
        let mut decode_map = HashMap::new();
        decode_map.insert("browser__navigate".to_owned(), "browser.navigate".to_owned());

        let (content, calls, pairs) = parse_interaction_outputs(&resp, &decode_map);
        assert_eq!(content.as_deref(), Some("Opening Firefox."));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "fc_1");
        assert_eq!(calls[0].function.name, "browser.navigate");
        assert!(calls[0].function.arguments.contains("https://example.com"));
        assert_eq!(pairs, vec![("fc_1".to_owned(), "browser__navigate".to_owned())]);

        let usage = resp.usage.unwrap().to_token_usage();
        assert_eq!(usage.prompt_tokens, 120);
        assert_eq!(usage.completion_tokens, 30);
        assert_eq!(usage.total_tokens, 150);
    }

    #[tokio::test]
    async fn enforces_egress_policy_blocking_screenshots_by_default() {
        let settings = GeminiSettings::from_values(
            "https://generativelanguage.googleapis.com",
            "gemini-4-hydrogen",
            "AQ.test-key".to_owned(),
        )
        .unwrap();
        let provider = GeminiInteractionsProvider::new(
            settings,
            EgressPolicy::CloudOptIn {
                allow_task_text: true,
                allow_redacted_snapshots: true,
                allow_screenshots: false,
            },
        )
        .unwrap();
        let res = provider
            .chat_with_tools(&[], &[], &[EgressClass::Screenshot])
            .await;
        assert!(res.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_http_health_plan_and_multi_turn_tool_loop() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_ref = Arc::clone(&captured_requests);

        let responses = vec![
            // 1. check_health
            json!({
                "id": "inter_health",
                "status": "completed",
                "outputs": [{ "type": "text", "text": "ok" }]
            })
            .to_string(),
            // 2. chat_with_tools turn 1 -> function_call
            json!({
                "id": "inter_turn1",
                "status": "requires_action",
                "outputs": [{
                    "type": "function_call",
                    "id": "fc_42",
                    "name": "workspace__read",
                    "arguments": { "path": "Cargo.toml" }
                }],
                "usage": { "total_input_tokens": 50, "total_output_tokens": 12, "total_tokens": 62 }
            })
            .to_string(),
            // 3. chat_with_tools turn 2 -> final text
            json!({
                "id": "inter_turn2",
                "status": "completed",
                "outputs": [{ "type": "text", "text": "Read Cargo.toml successfully." }],
                "usage": { "total_input_tokens": 80, "total_output_tokens": 15, "total_tokens": 95 }
            })
            .to_string(),
        ];

        let server = std::thread::spawn(move || {
            for resp_body in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut buf = vec![0u8; 16384];
                let n = stream.read(&mut buf).unwrap_or(0);
                captured_ref
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                stream.write_all(http.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let settings = GeminiSettings::from_values(
            &format!("http://{addr}"),
            "gemini-4-hydrogen",
            "AQ.mock-secret-key".to_owned(),
        )
        .unwrap();
        let provider = GeminiInteractionsProvider::new(
            settings,
            EgressPolicy::CloudOptIn {
                allow_task_text: true,
                allow_redacted_snapshots: true,
                allow_screenshots: false,
            },
        )
        .unwrap();

        // 1. Health check
        provider.check_health().await.unwrap();

        // 2. Multi-turn chat_with_tools
        let tools = vec![ToolDefinition::function(
            "workspace.read",
            "Read a workspace file",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )];
        let mut messages = vec![
            AgentChatMessage::system("System prompt"),
            AgentChatMessage::user("Read Cargo.toml using AQ.should-be-redacted"),
        ];
        let turn1 = provider
            .chat_with_tools(&messages, &tools, &[EgressClass::TaskText])
            .await
            .unwrap();
        assert_eq!(turn1.tool_calls.len(), 1);
        assert_eq!(turn1.tool_calls[0].id, "fc_42");
        assert_eq!(turn1.tool_calls[0].function.name, "workspace.read");
        assert_eq!(turn1.usage.unwrap().total_tokens, 62);

        messages.push(AgentChatMessage::assistant(None, turn1.tool_calls));
        messages.push(AgentChatMessage::tool_result("fc_42", "[package]\nname = \"forgeos\""));

        let turn2 = provider
            .chat_with_tools(&messages, &tools, &[EgressClass::TaskText])
            .await
            .unwrap();
        assert!(turn2.tool_calls.is_empty());
        assert_eq!(
            turn2.content.as_deref(),
            Some("Read Cargo.toml successfully.")
        );

        server.join().unwrap();

        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        // Verify endpoint path and x-goog-api-key header on all requests.
        for r in reqs.iter() {
            assert!(r.starts_with("POST /v1beta/interactions HTTP/1.1"));
            assert!(r.to_ascii_lowercase().contains("x-goog-api-key: aq.mock-secret-key"));
        }
        // Verify AQ. secret was redacted in turn 1 body and tool name was sanitized.
        assert!(!reqs[1].contains("AQ.should-be-redacted"));
        assert!(reqs[1].contains("[REDACTED_SECRET]"));
        assert!(reqs[1].contains("\"workspace__read\""));
        // Verify turn 2 used previous_interaction_id and function_result.
        assert!(reqs[2].contains("\"previous_interaction_id\":\"inter_turn1\""));
        assert!(reqs[2].contains("\"type\":\"function_result\""));
        assert!(reqs[2].contains("\"call_id\":\"fc_42\""));
    }
}
