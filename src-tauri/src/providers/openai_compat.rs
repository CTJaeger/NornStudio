//! OpenAI-compatible chat completions (streaming SSE).
//!
//! Covers OpenAI proper, Ollama `/v1`, llama.cpp server, LM Studio and any
//! other endpoint speaking the OpenAI wire protocol.

use super::{ChatEvent, ChatMessage, ProviderConfig, sse::SseReader};

fn base(config: &ProviderConfig) -> String {
    config
        .base_url
        .clone()
        .unwrap_or_else(|| super::default_base_url(config.kind).to_string())
        .trim_end_matches('/')
        .to_string()
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        // Streaming responses must not be cut by a total timeout; only the
        // connect phase is bounded.
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

fn auth_header(api_key: Option<&str>) -> Option<String> {
    api_key.map(|k| format!("Bearer {k}"))
}

/// Streams a chat completion; emits Delta events per token and one Done with
/// the final usage (backends that report it).
pub async fn stream(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<(), String> {
    let client = client()?;
    let body = serde_json::json!({
        "model": config.model,
        "messages": messages,
        "stream": true,
        // Ask for token usage in the final chunk where the backend supports it.
        "stream_options": { "include_usage": true },
    });

    let mut request = client
        .post(format!("{}/chat/completions", base(config)))
        .json(&body);
    if let Some(auth) = auth_header(api_key) {
        request = request.header("Authorization", auth);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        log::warn!(
            "openai_compat {status}: {}",
            super::cap_error_body(text.clone())
        );
        return Err(super::error_message(status, &text));
    }

    let mut stream = response.bytes_stream();
    let mut reader = SseReader::new();
    let mut usage = None;

    use futures_util::StreamExt;
    // `[DONE]` ends the stream even if the server keeps the connection open;
    // an idle timeout bounds servers that stall mid-stream (review finding 7).
    'events: loop {
        let next = tokio::time::timeout(super::STREAM_IDLE_TIMEOUT, stream.next()).await;
        let chunk = match next {
            Ok(Some(chunk)) => chunk.map_err(|e| format!("stream interrupted: {e}"))?,
            Ok(None) => break,
            Err(_) => return Err("stream stalled: no data within the idle timeout".to_string()),
        };
        for payload in reader.push(&chunk)? {
            if payload == "[DONE]" {
                break 'events;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload) else {
                continue; // skip malformed keep-alive payloads
            };
            if let Some(u) = value.get("usage").filter(|u| !u.is_null()) {
                usage = Some(super::Usage {
                    input_tokens: u.get("prompt_tokens").and_then(|v| v.as_u64()),
                    output_tokens: u.get("completion_tokens").and_then(|v| v.as_u64()),
                });
            }
            if let Some(text) = value
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(|v| v.as_str())
            {
                on_event(ChatEvent::Delta {
                    text: text.to_string(),
                });
            }
        }
    }
    on_event(ChatEvent::Done { usage });
    Ok(())
}

/// Lists model ids (`GET /models`). Also used as the connection health check.
pub async fn list_models(
    config: &ProviderConfig,
    api_key: Option<&str>,
) -> Result<Vec<String>, String> {
    let client = client()?;
    let mut request = client.get(format!("{}/models", base(config)));
    if let Some(auth) = auth_header(api_key) {
        request = request.header("Authorization", auth);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        log::warn!(
            "openai_compat {status}: {}",
            super::cap_error_body(text.clone())
        );
        return Err(super::error_message(status, &text));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("invalid model list: {e}"))?;
    let models = value
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|v| v.as_str()))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    Ok(models)
}
