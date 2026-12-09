//! Google Gemini generateContent (streaming SSE).
//!
//! The key is sent via the `x-goog-api-key` header — never as a URL query
//! parameter, so it cannot leak into logs or error strings.

use super::{Attachment, ChatEvent, ChatMessage, ProviderConfig, fenced_file_text, sse::SseReader};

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
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

/// Maps our roles to Gemini's `user` / `model` role names.
fn gemini_role(role: &str) -> &'static str {
    match role {
        "assistant" => "model",
        _ => "user",
    }
}

/// Maps one attachment to Gemini `inlineData` parts (Phase 1g): images ride
/// as base64 inline data with their mime; text files decode into fenced,
/// named text parts. PDFs are Anthropic-only this phase — the send boundary
/// rejects them elsewhere with a clear error, and the warn-and-skip below
/// only guards a path that check makes unreachable. Payload-less placeholders
/// are skipped (the boundary rejects them before they get this far).
fn attachment_parts(atts: &[Attachment]) -> Vec<serde_json::Value> {
    use serde_json::json;
    let mut out = Vec::new();
    for a in atts {
        let Some(data) = a.data.as_deref() else {
            continue;
        };
        if a.mime.starts_with("image/") {
            out.push(json!({
                "inlineData": { "mimeType": a.mime, "data": data },
            }));
        } else if a.mime == "application/pdf" {
            log::warn!(
                "gemini: PDF attachment dropped (Anthropic-only this phase): {}",
                a.name
            );
        } else {
            out.push(json!({ "text": fenced_file_text(&a.name, &a.mime, data) }));
        }
    }
    out
}

/// Streams a chat completion; emits Delta events per token. Gemini's
/// function-calling wire shape is NOT wired up yet: `tools` is accepted for
/// the shared signature and ignored, so a tool-loop turn simply gets plain
/// text back from Gemini.
pub async fn stream(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    system: Option<&str>,
    _tools: Option<&[super::ToolSpec]>,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<super::StreamOutcome, String> {
    let key = api_key.ok_or("Gemini provider requires an API key")?;
    let client = client()?;
    let contents: Vec<serde_json::Value> = messages
        .iter()
        .map(|m| {
            let mut parts = vec![serde_json::json!({ "text": m.content })];
            if let Some(atts) = m.attachments.as_deref() {
                parts.extend(attachment_parts(atts));
            }
            serde_json::json!({
                "role": gemini_role(&m.role),
                "parts": parts,
            })
        })
        .collect();
    let mut body = serde_json::json!({ "contents": contents });
    // Rules (Phase 1e) go out as Gemini's dedicated systemInstruction field.
    if let Some(rules) = system.filter(|s| !s.trim().is_empty()) {
        body["systemInstruction"] = serde_json::json!({ "parts": [{ "text": rules }] });
    }
    let url = format!(
        "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
        base(config),
        config.model
    );
    let response = client
        .post(&url)
        .header("x-goog-api-key", key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        log::warn!("gemini {status}: {}", super::cap_error_body(text.clone()));
        return Err(super::error_message(status, &text));
    }

    let mut stream = response.bytes_stream();
    let mut reader = SseReader::new();
    let mut usage = None;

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
            if let Some(u) = value.get("usageMetadata").filter(|u| !u.is_null()) {
                usage = Some(super::Usage {
                    input_tokens: u.get("promptTokenCount").and_then(|v| v.as_u64()),
                    output_tokens: u.get("candidatesTokenCount").and_then(|v| v.as_u64()),
                });
            }
            let Some(parts) = value
                .get("candidates")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
            else {
                continue;
            };
            for part in parts {
                if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                    on_event(ChatEvent::Delta {
                        text: text.to_string(),
                    });
                }
            }
        }
    }
    Ok(super::StreamOutcome {
        usage,
        tool_calls: Vec::new(),
    })
}

pub async fn list_models(
    config: &ProviderConfig,
    api_key: Option<&str>,
) -> Result<Vec<String>, String> {
    let key = api_key.ok_or("Gemini provider requires an API key")?;
    let client = client()?;
    let response = client
        .get(format!("{}/v1beta/models", base(config)))
        .header("x-goog-api-key", key)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        log::warn!("gemini {status}: {}", super::cap_error_body(text.clone()));
        return Err(super::error_message(status, &text));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("invalid model list: {e}"))?;
    Ok(value
        .get("models")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("name").and_then(|v| v.as_str()))
                .map(|name| name.strip_prefix("models/").unwrap_or(name).to_string())
                .collect()
        })
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::{Attachment, attachment_parts};

    fn att(kind: &str, name: &str, mime: &str, data: Option<&str>) -> Attachment {
        Attachment {
            kind: kind.into(),
            name: name.into(),
            mime: mime.into(),
            data: data.map(Into::into),
        }
    }

    /// Images ride as `inlineData` parts with their mime; text files decode
    /// into fenced text parts; payload-less placeholders map to nothing.
    #[test]
    fn attachments_map_to_inline_data_and_text_parts() {
        let parts = attachment_parts(&[
            att("image", "shot.png", "image/png", Some("aGk=")),
            att("file", "notes.txt", "text/plain", Some("aGk=")),
            att("image", "gone.png", "image/png", None),
        ]);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["inlineData"]["mimeType"], "image/png");
        assert_eq!(parts[0]["inlineData"]["data"], "aGk=");
        assert!(parts[1]["text"].as_str().unwrap().contains("notes.txt"));
    }
}
