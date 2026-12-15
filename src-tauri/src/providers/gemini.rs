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

/// Maps one history message to a Gemini `contents` entry.
///
/// Tool-calling history rides Gemini's function wire: an assistant turn with
/// tool_calls becomes `functionCall` parts on a `model` turn, and a `tool`
/// result becomes a `functionResponse` part on a `user` turn. Gemini has no
/// per-call ids, so the loop's synthesized call id carries the function name
/// (`name#seq`) and the response name is parsed back out of the id.
fn content_for(m: &ChatMessage) -> serde_json::Value {
    use serde_json::{Value, json};
    if m.role == "assistant" && m.tool_calls.as_deref().is_some_and(|c| !c.is_empty()) {
        let parts: Vec<_> = m
            .tool_calls
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|call| {
                // Malformed streamed args degrade to an empty object rather
                // than killing the turn — the model gets an error result back.
                let args: Value =
                    serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
                json!({ "functionCall": { "name": call.name, "args": args } })
            })
            .collect();
        return json!({ "role": "model", "parts": parts });
    }
    if m.role == "tool" {
        // The id is synthesized `name#seq` by stream(); a missing one means
        // the history was tampered with — log it and let the backend reject
        // the turn rather than silently answering some other function.
        let name = match m
            .tool_call_id
            .as_deref()
            .and_then(|id| id.split_once('#').map(|(n, _)| n))
        {
            Some(name) => name,
            None => {
                log::warn!("gemini: tool result carries no function-call id");
                "unknown"
            }
        };
        let response: Value = serde_json::from_str(&m.content)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({ "result": m.content }));
        let mut parts = vec![json!({ "functionResponse": { "name": name, "response": response } })];
        if let Some(atts) = m.attachments.as_deref() {
            parts.extend(attachment_parts(atts));
        }
        return json!({ "role": "user", "parts": parts });
    }
    let mut parts = vec![serde_json::json!({ "text": m.content })];
    if let Some(atts) = m.attachments.as_deref() {
        parts.extend(attachment_parts(atts));
    }
    serde_json::json!({
        "role": gemini_role(&m.role),
        "parts": parts,
    })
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
    if let Some(note) = super::picture_order_note(atts) {
        out.push(json!({ "text": note }));
    }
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

/// Streams a chat completion; emits Delta events per token and collects any
/// `functionCall` parts into the outcome's tool_calls (Phase 3a function
/// calling — the shared tool loop dispatches them like every other provider).
pub async fn stream(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    system: Option<&str>,
    tools: Option<&[super::ToolSpec]>,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<super::StreamOutcome, String> {
    let key = api_key.ok_or("Gemini provider requires an API key")?;
    let client = client()?;
    let contents: Vec<serde_json::Value> = messages.iter().map(content_for).collect();
    let mut body = serde_json::json!({ "contents": contents });
    if let Some(tools) = tools.filter(|t| !t.is_empty()) {
        use serde_json::json;
        body["tools"] = json!([{
            "functionDeclarations": tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }))
                .collect::<Vec<_>>()
        }]);
    }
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
    let mut tool_calls: Vec<super::ToolCall> = Vec::new();
    let mut call_seq = 0u32;
    let mut cut_off = false;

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
            cut_off |= hit_output_limit(&value);
            apply_chunk(
                &value,
                &mut usage,
                &mut tool_calls,
                &mut call_seq,
                &on_event,
            );
        }
    }
    Ok(super::StreamOutcome {
        usage,
        tool_calls,
        cut_off,
    })
}

fn hit_output_limit(value: &serde_json::Value) -> bool {
    value
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("finishReason"))
        .and_then(|v| v.as_str())
        == Some("MAX_TOKENS")
}

/// Folds one parsed SSE chunk into the turn state: usage, text deltas (via
/// `on_event`) and `functionCall` parts. Pure so the wire shape can be pinned
/// by tests without a server.
fn apply_chunk(
    value: &serde_json::Value,
    usage: &mut Option<super::Usage>,
    tool_calls: &mut Vec<super::ToolCall>,
    call_seq: &mut u32,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) {
    if let Some(u) = value.get("usageMetadata").filter(|u| !u.is_null()) {
        *usage = Some(super::Usage {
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
        return;
    };
    for part in parts {
        // Gemini has no call ids: synthesize `name#seq` so the tool result
        // can be matched back to the function on the next turn.
        if let Some(fc) = part.get("functionCall") {
            let name = fc.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = fc
                .get("args")
                .filter(|a| !a.is_null())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            tool_calls.push(super::ToolCall {
                id: format!("{name}#{call_seq}"),
                name: name.to_string(),
                arguments: args.to_string(),
            });
            *call_seq += 1;
            continue;
        }
        if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
            on_event(ChatEvent::Delta {
                text: text.to_string(),
            });
        }
    }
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
    use super::{apply_chunk, attachment_parts, content_for};
    use crate::providers::{Attachment, ChatEvent, ChatMessage, ToolCall};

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

    /// Tool history rides the function wire: assistant tool_calls become
    /// `functionCall` parts on a `model` turn; a `tool` result becomes a
    /// `functionResponse` whose name is parsed from the synthesized id.
    #[test]
    fn tool_history_maps_to_the_function_wire() {
        let assistant = ChatMessage {
            role: "assistant".into(),
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "search#0".into(),
                name: "search".into(),
                arguments: r#"{"pattern":"let x"}"#.into(),
            }]),
            tool_call_id: None,
            attachments: None,
        };
        let v = content_for(&assistant);
        assert_eq!(v["role"], "model");
        assert_eq!(v["parts"][0]["functionCall"]["name"], "search");
        assert_eq!(v["parts"][0]["functionCall"]["args"]["pattern"], "let x");

        let tool = ChatMessage {
            role: "tool".into(),
            content: "a.rs:1: let x = 1;".into(),
            tool_calls: None,
            tool_call_id: Some("search#0".into()),
            attachments: None,
        };
        let v = content_for(&tool);
        assert_eq!(v["role"], "user");
        assert_eq!(v["parts"][0]["functionResponse"]["name"], "search");
        assert_eq!(
            v["parts"][0]["functionResponse"]["response"]["result"],
            "a.rs:1: let x = 1;"
        );
    }

    /// One streamed chunk folds usage, text deltas and `functionCall` parts
    /// into the turn state; call ids are synthesized `name#seq`.
    #[test]
    fn chunk_folds_usage_text_and_function_calls() {
        use std::sync::{Arc, Mutex};
        let deltas: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = deltas.clone();
        let on_event = move |ev: ChatEvent| {
            if let ChatEvent::Delta { text } = ev {
                sink.lock().unwrap().push(text);
            }
        };
        let value = serde_json::json!({
            "candidates": [{ "content": { "parts": [
                { "text": "looking" },
                { "functionCall": { "name": "search", "args": { "pattern": "let x" } } },
                { "functionCall": { "name": "search" } },
            ] } }],
            "usageMetadata": { "promptTokenCount": 7, "candidatesTokenCount": 3 },
        });
        let mut usage = None;
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut seq = 0u32;
        apply_chunk(&value, &mut usage, &mut calls, &mut seq, &on_event);
        assert_eq!(usage.unwrap().input_tokens, Some(7));
        assert_eq!(deltas.lock().unwrap().clone(), vec!["looking".to_string()]);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "search#0");
        assert_eq!(calls[0].name, "search");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&calls[0].arguments).unwrap()["pattern"],
            "let x"
        );
        // A part without `args` still produces a call with empty arguments.
        assert_eq!(calls[1].id, "search#1");
        assert_eq!(calls[1].arguments, "{}");
    }
}
