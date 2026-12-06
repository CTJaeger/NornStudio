//! Anthropic Messages API (streaming SSE).

use super::{sse::SseReader, ChatEvent, ChatMessage, ProviderConfig};

const ANTHROPIC_VERSION: &str = "2023-06-01";

fn base(config: &ProviderConfig) -> String {
    config
        .base_url
        .clone()
        .unwrap_or_else(|| super::default_base_url(config.kind).to_string())
        .trim_end_matches('/')
        .to_string()
}

/// Attaches authentication according to the secret type:
/// - `sk-ant-api…` — a standard API key → `x-api-key` header.
/// - anything else (e.g. `sk-ant-oat…`, the OAuth access token of a Claude
///   subscription) → `Authorization: Bearer`.
///
/// Subscription OAuth is auto-detected by prefix so no extra config field is
/// needed; the token is stored like any other secret and never logged.
fn with_auth(request: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
    if key.starts_with("sk-ant-api") {
        request.header("x-api-key", key)
    } else {
        request.bearer_auth(key)
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

pub async fn stream(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<(), String> {
    let key = api_key.ok_or("Anthropic provider requires an API key")?;
    let client = client()?;
    let body = serde_json::json!({
        "model": config.model,
        "max_tokens": 8192,
        "messages": messages,
        "stream": true,
    });
    let response = with_auth(
        client
            .post(format!("{}/v1/messages", base(config)))
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body),
        key,
    )
    .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(format!(
            "backend returned {status}: {}",
            super::cap_error_body(text)
        ));
    }

    let mut stream = response.bytes_stream();
    let mut reader = SseReader::new();
    let mut usage = super::Usage::default();

    use futures_util::StreamExt;
    loop {
        let next = tokio::time::timeout(super::STREAM_IDLE_TIMEOUT, stream.next()).await;
        let chunk = match next {
            Ok(Some(chunk)) => chunk.map_err(|e| format!("stream interrupted: {e}"))?,
            Ok(None) => break,
            Err(_) => return Err("stream stalled: no data within the idle timeout".to_string()),
        };
        for payload in reader.push(&chunk)? {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload) else {
                continue;
            };
            match value.get("type").and_then(|t| t.as_str()) {
                Some("content_block_delta") => {
                    if let Some(text) = value
                        .get("delta")
                        .and_then(|d| d.get("text"))
                        .and_then(|v| v.as_str())
                    {
                        on_event(ChatEvent::Delta { text: text.to_string() });
                    }
                }
                Some("message_start") => {
                    if let Some(u) = value.get("message").and_then(|m| m.get("usage")) {
                        usage.input_tokens = u.get("input_tokens").and_then(|v| v.as_u64());
                    }
                }
                Some("message_delta") => {
                    if let Some(u) = value.get("usage") {
                        usage.output_tokens = u.get("output_tokens").and_then(|v| v.as_u64());
                    }
                }
                Some("error") => {
                    let msg = value
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown API error");
                    return Err(format!("Anthropic error: {msg}"));
                }
                _ => {}
            }
        }
    }
    on_event(ChatEvent::Done {
        usage: Some(usage),
    });
    Ok(())
}

pub async fn list_models(config: &ProviderConfig, api_key: Option<&str>) -> Result<Vec<String>, String> {
    let key = api_key.ok_or("Anthropic provider requires an API key")?;
    let client = client()?;
    let response = with_auth(
        client
            .get(format!("{}/v1/models", base(config)))
            .header("anthropic-version", ANTHROPIC_VERSION),
        key,
    )
    .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(format!(
            "backend returned {status}: {}",
            super::cap_error_body(text)
        ));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("invalid model list: {e}"))?;
    Ok(value
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|v| v.as_str()))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default())
}