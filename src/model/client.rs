use anyhow::{Context, Result};
use reqwest::{Client, Url};
use std::time::Duration;

use crate::{
    config::Settings,
    planning::{PlanRequest, PlanResponse},
};

use super::protocol::{ChatCompletionRequest, ChatCompletionResponse, ChatMessage};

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
        let response = self.authorize(self.client.get(url)).send().await
            .context("Could not reach the configured model server")?;
        if !response.status().is_success() {
            anyhow::bail!("Model server health check failed with HTTP {}", response.status());
        }
        Ok(())
    }

    pub async fn plan(&self, task: &str) -> Result<PlanResponse> {
        let request = ChatCompletionRequest {
            model: &self.model,
            messages: vec![
                ChatMessage {
                    role: "system",
                    content: PlanRequest::SYSTEM_PROMPT,
                },
                ChatMessage {
                    role: "user",
                    content: task,
                },
            ],
            temperature: 0.1,
            stream: false,
        };
        let url = self.endpoint("v1/chat/completions")?;
        let response = self.authorize(self.client.post(url).json(&request))
            .send()
            .await
            .context("Could not reach the configured model server")?;
        if !response.status().is_success() {
            anyhow::bail!(
                "Model server returned HTTP {} for configured model '{}'",
                response.status(),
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
        serde_json::from_str(content).context("Model response was not a valid structured plan")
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
