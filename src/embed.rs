//! Gemini embedding API client.
//!
//! Calls `gemini-embedding-2` via Google's REST API to produce 768-dimensional
//! float vectors. Uses the existing `reqwest` client (0.12, json + rustls-tls).

use std::time::Duration;

use anyhow::{anyhow, Result};
use reqwest::Client;
use serde_json::json;

/// Default embedding model. Must be listed by the Gemini `models` endpoint
/// and support the `embedContent` method.
pub const DEFAULT_EMBED_MODEL: &str = "gemini-embedding-2";

/// Maximum bytes of text to send in a single embedding request.
/// Keeps us well within the 2048-token API limit.
const MAX_TEXT_BYTES: usize = 8_000;

/// Embedding dimension. We request 768 via `outputDimensionality` to match
/// the pgvector column width and stay compatible across model upgrades.
const EMBED_DIMS: usize = 768;

/// Call the Gemini embedding API and return a 768-dimensional embedding vector.
///
/// # Arguments
/// * `api_key` - Gemini REST API key (from `ANANSI_GEMINI_API_KEY`)
/// * `text`    - Text to embed; truncated to `MAX_TEXT_BYTES` bytes if longer
/// * `model`   - Model name (e.g. `gemini-embedding-2`)
///
/// # Errors
/// Returns `Err` on HTTP failure, non-200 response, or unexpected vector dimension.
pub async fn gemini_embed(api_key: &str, text: &str, model: &str) -> Result<Vec<f32>> {
    // Truncate at a UTF-8 boundary to stay within the API token limit
    let text = if text.len() > MAX_TEXT_BYTES {
        let mut end = MAX_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };

    let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:embedContent");

    let body = json!({
        "model": format!("models/{model}"),
        "content": {
            "parts": [{ "text": text }]
        },
        "taskType": "RETRIEVAL_DOCUMENT",
        "outputDimensionality": EMBED_DIMS
    });

    static CLIENT: std::sync::LazyLock<Client> = std::sync::LazyLock::new(Client::new);
    let client = &*CLIENT;
    let response = client
        .post(url)
        .header("x-goog-api-key", api_key)
        .json(&body)
        .timeout(Duration::from_secs(120))
        .send()
        .await?;
    let json: serde_json::Value = {
        let bytes = response.bytes().await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| anyhow!("Gemini embed: invalid JSON response: {e}"))?
    };
    let values = json["embedding"]["values"]
        .as_array()
        .ok_or_else(|| anyhow!("Gemini embed response missing embedding.values field"))?;

    let vec: Vec<f32> = values
        .iter()
        .map(|v| v.as_f64().unwrap_or(0.0) as f32)
        .collect();

    if vec.len() != EMBED_DIMS {
        return Err(anyhow!(
            "Unexpected embedding dimension: expected {EMBED_DIMS}, got {}",
            vec.len()
        ));
    }

    Ok(vec)
}


/// Ollama embed request/response via the standard `/api/embed` endpoint.
/// Dimension is fixed by the chosen model; nomic-embed-text returns 768,
/// which matches the pgvector column in this deployment.
pub struct OllamaEmbed {
    pub url: String,
    pub model: String,
    pub timeout_s: u64,
}

/// One model identity for generation, DB upsert and similarity lookup.
pub fn embed_model(config: &crate::config::LlmConfig) -> String {
    if let Some(e) = &config.embed {
        return e.model.clone();
    }
    match config.backend.as_str() {
        "gemini" => DEFAULT_EMBED_MODEL.to_string(),
        _ => "nomic-embed-text".to_string(),
    }
}

/// Route to the configured embed backend: an explicit `[llm.embed]` section when
/// present, otherwise follow the text-generation backend as before.
pub async fn embed_text(config: &crate::config::LlmConfig, text: &str) -> Result<Vec<f32>> {
    let model = embed_model(config);
    if let Some(e) = &config.embed {
        return match e.backend.as_str() {
            "gemini" => {
                let api_key = e.api_key.as_ref()
                    .or_else(|| config.gemini.as_ref().and_then(|g| g.api_key.as_ref()))
                    .cloned()
                    .ok_or_else(|| anyhow!("embed backend 'gemini' requires an API key"))?;
                gemini_embed(&api_key, text, &model).await
            }
            _ => OllamaEmbed {
                url: e.url.clone(),
                model: model.clone(),
                timeout_s: e.timeout_s.unwrap_or(120),
            }
            .embed(text)
            .await,
        };
    }
    if config.backend == "gemini" {
        let api_key = config.gemini.as_ref().and_then(|g| g.api_key.clone())
            .ok_or_else(|| anyhow!("gemini backend requires ANANSI_GEMINI_API_KEY"))?;
        return gemini_embed(&api_key, text, &model).await;
    }
    OllamaEmbed { url: config.url.clone(), model, timeout_s: 120 }.embed(text).await
}

impl OllamaEmbed {
    pub async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let text = if text.len() > MAX_TEXT_BYTES {
            let mut end = MAX_TEXT_BYTES;
            while !text.is_char_boundary(end) { end -= 1; }
            &text[..end]
        } else { text };

        let body = json!({ "model": self.model, "input": text });
        static CLIENT: std::sync::LazyLock<Client> = std::sync::LazyLock::new(Client::new);
        let client = &*CLIENT;
        let response = client
            .post(format!("{}/api/embed", self.url))
            .json(&body)
            .timeout(Duration::from_secs(self.timeout_s))
            .send()
            .await?;
        let json: serde_json::Value = {
            let bytes = response.bytes().await?;
            serde_json::from_slice(&bytes)
                .map_err(|e| anyhow!("Ollama embed: invalid JSON response: {e}"))?
        };
        let rows = json["embeddings"].as_array()
            .ok_or_else(|| anyhow!("Ollama embed response missing embeddings array"))?;
        let row = rows[0].as_array()
            .ok_or_else(|| anyhow!("Ollama embed missing vector row"))?;
        let vec: Vec<f32> = row.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect();
        if vec.len() != EMBED_DIMS {
            return Err(anyhow!("Unexpected embedding dimension: expected {EMBED_DIMS}, got {}", vec.len()));
        }
        Ok(vec)
    }
}
