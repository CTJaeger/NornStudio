//! Anthropic Messages API (streaming SSE).

use super::{
    ChatEvent, ChatMessage, MAX_429_RETRIES, ProviderConfig, error_message, sse::SseReader,
};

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

/// Whether the secret is a subscription OAuth token rather than an API key.
fn is_oauth_secret(key: &str) -> bool {
    !key.starts_with("sk-ant-api")
}

/// Anthropic gates subscription (OAuth) `POST /v1/messages` on a
/// billing-attribution system block: without it the API answers 429 even
/// while the subscription still has quota (bisected 2026-12-06 — the block
/// is the *only* requirement; no CLI headers, beta flags or `?beta=true`
/// are needed). Claude Code sends its own `x-anthropic-billing-header`
/// block; any entrypoint value is accepted, so we attribute the app
/// honestly instead of posing as the CLI. API keys (`sk-ant-api…`) are
/// billed per key and need no block.
/// The billing block as a block list (not a JSON Value): the caller appends
/// it to the system blocks directly, so a future shape change here cannot
/// silently drop the gate block through a failed `as_array()` unpack — that
/// would re-introduce the endless 429 loop the block exists to prevent
/// (review finding).
fn billing_system_blocks() -> Vec<serde_json::Value> {
    vec![serde_json::json!({
        "type": "text",
        "text": format!(
            "x-anthropic-billing-header: cc_version={}; cc_entrypoint=norn;",
            env!("CARGO_PKG_VERSION")
        )
    })]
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
    system: Option<&str>,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<(), String> {
    let key = api_key.ok_or("Anthropic provider requires an API key")?;
    let client = client()?;
    let mut body = serde_json::json!({
        "model": config.model,
        "max_tokens": 8192,
        "messages": messages,
        "stream": true,
    });
    // System content is a block list: the billing block stays FIRST (the
    // subscription gate only accepts it in that position), then the
    // assembled rules text (Phase 1e). API-key turns without rules send no
    // system field at all.
    let mut system_blocks: Vec<serde_json::Value> = Vec::new();
    if is_oauth_secret(key) {
        system_blocks.extend(billing_system_blocks());
    }
    if let Some(rules) = system.filter(|s| !s.trim().is_empty()) {
        system_blocks.push(serde_json::json!({ "type": "text", "text": rules }));
    }
    if !system_blocks.is_empty() {
        body["system"] = serde_json::Value::Array(system_blocks);
    }
    // 429s are retried with backoff (honouring `retry-after` when present):
    // burst limits clear in seconds, and the user's first subscription turn
    // hit one (user report 2026-12-06).
    let url = format!("{}/v1/messages", base(config));
    let mut attempt = 0u32;
    let response = loop {
        let sent = with_auth(
            client
                .post(&url)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&body),
            key,
        )
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
        if sent.status().as_u16() == 429 && attempt < MAX_429_RETRIES {
            let retry_after = sent
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            let text = sent.text().await.unwrap_or_default();
            log::warn!(
                "anthropic rate limited (429), attempt {attempt}: {}",
                super::cap_error_body(text)
            );
            attempt += 1;
            let wait = retry_after.unwrap_or(3 * 4u64.pow(attempt - 1)).min(30);
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            continue;
        }
        break sent;
    };
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        log::warn!(
            "anthropic {status}: {}",
            super::cap_error_body(text.clone())
        );
        return Err(error_message(status, &text));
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
                        on_event(ChatEvent::Delta {
                            text: text.to_string(),
                        });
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
    on_event(ChatEvent::Done { usage: Some(usage) });
    Ok(())
}

pub async fn list_models(
    config: &ProviderConfig,
    api_key: Option<&str>,
) -> Result<Vec<String>, String> {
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
        log::warn!(
            "anthropic list_models {status}: {}",
            super::cap_error_body(text.clone())
        );
        return Err(error_message(status, &text));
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
