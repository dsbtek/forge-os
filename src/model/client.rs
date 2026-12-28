use anyhow::{Context, Result};
use reqwest::{Client, Url};
use std::time::{Duration, Instant};
use tracing::{debug, error, info_span, warn, Instrument};

use crate::{
    config::Settings,
    observability::{format_error_chain, redact_url_for_log},
    planning::{PlanRequest, PlanResponse},
    skills::RetrievedSkill,
};

use super::protocol::{
    ChatCompletionRequest, ChatCompletionResponse, ChatMessage, EmbeddingRequest, EmbeddingResponse,
};

pub struct ModelClient {
    client: Client,
    base_url: Url,
    model: String,
    api_key: Option<String>,
}

impl ModelClient {
    pub fn new(settings: Settings) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Could not initialize the model HTTP client")?;
        Ok(Self {
            client,
            base_url: settings.base_url,
            model: settings.model,
            api_key: settings.api_key,
        })
    }

    pub async fn check_health(&self) -> Result<()> {
        let url = self.endpoint("health")?;
        let safe_url = redact_url_for_log(&url);
        let span = info_span!("model.health", endpoint = %safe_url);
        async move {
            let started = Instant::now();
            let response = self
                .authorize(self.client.get(url))
                .send()
                .await
                .context("Could not reach the configured model server")
                .inspect_err(|err| {
                    error!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Model server health check failed"
                    );
                })?;
            let status = response.status();
            if !status.is_success() {
                warn!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Model server health check returned non-success status"
                );
                anyhow::bail!("Model server health check failed with HTTP {status}");
            }
            debug!(
                status = status.as_u16(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Model server health check succeeded"
            );
            Ok(())
        }
        .instrument(span)
        .await
    }

    pub async fn plan(
        &self,
        task: &str,
        retrieved_skills: &[RetrievedSkill],
    ) -> Result<PlanResponse> {
        let url = self.endpoint("v1/chat/completions")?;
        let safe_url = redact_url_for_log(&url);
        let span = info_span!(
            "model.plan",
            endpoint = %safe_url,
            model = %self.model,
            retrieved_skills = retrieved_skills.len(),
        );
        async move {
            let started = Instant::now();
            let system_prompt = PlanRequest::build_system_prompt(retrieved_skills);
            let request = ChatCompletionRequest {
                model: &self.model,
                messages: vec![
                    ChatMessage {
                        role: "system",
                        content: &system_prompt,
                    },
                    ChatMessage {
                        role: "user",
                        content: task,
                    },
                ],
                temperature: 0.1,
                stream: false,
            };
            let response = self
                .authorize(
                    self.client
                        .post(url)
                        .header("X-Memory-Mode", "off")
                        .json(&request),
                )
                .send()
                .await
                .context("Could not reach the configured model server")
                .inspect_err(|err| {
                    error!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(err),
                        "Model plan HTTP request failed"
                    );
                })?;
            if !response.status().is_success() {
                let status = response.status();
                error!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Model server returned non-success status for plan"
                );
                anyhow::bail!(
                    "Model server returned HTTP {} for configured model '{}'",
                    status,
                    self.model
                );
            }

            let completion: ChatCompletionResponse = response
                .json()
                .await
                .context("Model server returned an invalid chat-completion response")?;
            let content = completion
                .choices
                .first()
                .map(|choice| choice.message.content.as_str())
                .filter(|content| !content.trim().is_empty())
                .context("Model server returned no plan content")?;
            let cleaned = strip_markdown_json_fence(content);
            let parsed = serde_json::from_str(cleaned)
                .context("Model response was not a valid structured plan")?;
            debug!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Model plan request succeeded"
            );
            Ok(parsed)
        }
        .instrument(span)
        .await
    }

    pub async fn embed_batch(&self, model: &str, inputs: &[&str]) -> Result<Vec<Vec<f32>>> {
        let url = self.endpoint("v1/embeddings")?;
        let safe_url = redact_url_for_log(&url);
        let span = info_span!(
            "model.embed_batch",
            endpoint = %safe_url,
            model = model,
            batch_size = inputs.len(),
        );
        async move {
            let started = Instant::now();
            let request = EmbeddingRequest {
                model,
                input: inputs.to_vec(),
            };
            let response = self
                .authorize(
                    self.client
                        .post(url)
                        .header("X-Memory-Mode", "off")
                        .json(&request),
                )
                .send()
                .await
                .context("Could not reach the configured model server for embeddings")
                .inspect_err(|err| {
                    warn!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        "Model embeddings HTTP request failed"
                    );
                })?;
            if !response.status().is_success() {
                let status = response.status();
                warn!(
                    status = status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Model embeddings returned non-success status"
                );
                anyhow::bail!(
                    "Model server embeddings returned HTTP {} for model '{}'",
                    status,
                    model
                );
            }
            let mut parsed: EmbeddingResponse = response
                .json()
                .await
                .context("Model server returned an invalid embeddings response")?;
            parsed.data.sort_by_key(|item| item.index);
            debug!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                embeddings = parsed.data.len(),
                "Model embeddings batch succeeded"
            );
            Ok(parsed.data.into_iter().map(|item| item.embedding).collect())
        }
        .instrument(span)
        .await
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
    use super::strip_markdown_json_fence;

    #[test]
    fn strips_optional_markdown_json_fences() {
        assert_eq!(
            strip_markdown_json_fence("```json\n{\"status\":\"ready\"}\n```"),
            "{\"status\":\"ready\"}"
        );
        assert_eq!(
            strip_markdown_json_fence("```\n{\"status\":\"ready\"}\n```"),
            "{\"status\":\"ready\"}"
        );
        assert_eq!(
            strip_markdown_json_fence("  {\"status\":\"ready\"}  "),
            "{\"status\":\"ready\"}"
        );
    }
}
