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

/// Splits a synthesized call id `name#seq[#signature]` into the function
/// name and the thought signature Gemini sent with the call.
fn split_call_id(id: &str) -> Option<(&str, Option<&str>)> {
    let (name, rest) = id.split_once('#')?;
    let signature = rest
        .split_once('#')
        .map(|(_, s)| s)
        .filter(|s| !s.is_empty());
    Some((name, signature))
}

/// Maps one history message to a Gemini `contents` entry; `None` for a
/// message with nothing in it (a stopped turn leaves an empty assistant
/// slot, and an entry without content is refused).
///
/// Tool-calling history rides Gemini's function wire: an assistant turn with
/// tool_calls becomes `functionCall` parts on a `model` turn, and a `tool`
/// result becomes a `functionResponse` part on a `user` turn. Gemini has no
/// per-call ids, so the loop's synthesized call id carries the function name
/// (`name#seq`) and the response name is parsed back out of the id.
fn content_for(m: &ChatMessage) -> Option<serde_json::Value> {
    use serde_json::{Value, json};
    if m.role == "assistant" && m.tool_calls.as_deref().is_some_and(|c| !c.is_empty()) {
        let mut parts = Vec::new();
        // What the model said before calling: it reads its own announcement
        // again in the next round.
        if !m.content.trim().is_empty() {
            parts.push(json!({ "text": m.content }));
        }
        for call in m.tool_calls.as_deref().unwrap_or(&[]) {
            // Malformed streamed args degrade to an empty object rather
            // than killing the turn — the model gets an error result back.
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
            let mut part = json!({ "functionCall": { "name": call.name, "args": args } });
            // Newer models check the signature they sent with a call when
            // the call comes back in the history.
            if let Some((_, Some(signature))) = split_call_id(&call.id) {
                part["thoughtSignature"] = json!(signature);
            }
            parts.push(part);
        }
        return Some(json!({ "role": "model", "parts": parts }));
    }
    if m.role == "tool" {
        // The id is synthesized `name#seq` by stream(); a missing one means
        // the history was tampered with — log it and let the backend reject
        // the turn rather than silently answering some other function.
        let name = match m.tool_call_id.as_deref().and_then(split_call_id) {
            Some((name, _)) => name,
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
        return Some(json!({ "role": "user", "parts": parts }));
    }
    let mut parts = Vec::new();
    if !m.content.trim().is_empty() {
        parts.push(json!({ "text": m.content }));
    }
    if let Some(atts) = m.attachments.as_deref() {
        parts.extend(attachment_parts(atts));
    }
    if parts.is_empty() {
        return None;
    }
    Some(json!({
        "role": gemini_role(&m.role),
        "parts": parts,
    }))
}

/// The history in wire shape. The results of one round's tool calls share
/// ONE user entry: Gemini wants as many `functionResponse` parts in the
/// entry after a model turn as that turn has `functionCall` parts, and
/// refuses the request when they arrive as separate entries.
fn wire_contents(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut after_tool = false;
    for m in messages {
        let Some(mut entry) = content_for(m) else {
            continue;
        };
        let is_tool = m.role == "tool";
        if is_tool
            && after_tool
            && let Some(previous) = out.last_mut().and_then(|e| e["parts"].as_array_mut())
            && let Some(parts) = entry["parts"].as_array_mut()
        {
            // The responses stay together at the front; a result's
            // screenshot follows them.
            let at = previous
                .iter()
                .take_while(|p| p.get("functionResponse").is_some())
                .count();
            let mut rest = parts.split_off(1.min(parts.len()));
            previous.splice(at..at, parts.drain(..));
            previous.append(&mut rest);
            continue;
        }
        after_tool = is_tool;
        out.push(entry);
    }
    out
}

/// The schema keywords Gemini's `parameters` field knows. Anything else an
/// MCP server puts into its tool schema (`$schema`, `additionalProperties`,
/// …) makes Gemini refuse the whole request.
const SCHEMA_KEYS: [&str; 13] = [
    "type",
    "format",
    "description",
    "nullable",
    "enum",
    "properties",
    "required",
    "items",
    "minItems",
    "maxItems",
    "minimum",
    "maximum",
    "anyOf",
];
/// The `format` values Gemini takes; every other one is refused.
const SCHEMA_FORMATS: [&str; 6] = ["enum", "date-time", "int32", "int64", "float", "double"];

/// A tool's JSON Schema reduced to what Gemini accepts. Dropping a keyword
/// only loses a hint for the model; the tool itself still validates its
/// arguments.
fn gemini_schema(schema: &serde_json::Value) -> serde_json::Value {
    use serde_json::{Map, Value, json};
    let Some(source) = schema.as_object() else {
        return json!({});
    };
    let mut out = Map::new();
    for (key, value) in source {
        // `oneOf` reads like `anyOf` for a model choosing arguments.
        let key = if key == "oneOf" {
            "anyOf"
        } else {
            key.as_str()
        };
        if !SCHEMA_KEYS.contains(&key) {
            continue;
        }
        let value = match key {
            // `["string", "null"]` is spelled `nullable` here.
            "type" => match value {
                Value::Array(types) => {
                    if types.iter().any(|t| t == "null") {
                        out.insert("nullable".into(), json!(true));
                    }
                    match types.iter().find(|t| *t != "null") {
                        Some(first) => first.clone(),
                        None => continue,
                    }
                }
                other => other.clone(),
            },
            "format" => match value.as_str() {
                Some(f) if SCHEMA_FORMATS.contains(&f) => value.clone(),
                _ => continue,
            },
            // Keys are property names here, not keywords.
            "properties" => match value.as_object() {
                Some(props) => Value::Object(
                    props
                        .iter()
                        .map(|(name, sub)| (name.clone(), gemini_schema(sub)))
                        .collect(),
                ),
                None => continue,
            },
            "items" => gemini_schema(value),
            "anyOf" => match value.as_array() {
                Some(options) => Value::Array(options.iter().map(gemini_schema).collect()),
                None => continue,
            },
            _ => value.clone(),
        };
        out.insert(key.to_string(), value);
    }
    // A required name without a property is refused as well.
    if let Some(Value::Array(required)) = out.get("required").cloned() {
        let known: Vec<Value> = match out.get("properties").and_then(Value::as_object) {
            Some(props) => required
                .into_iter()
                .filter(|name| name.as_str().is_some_and(|n| props.contains_key(n)))
                .collect(),
            None => Vec::new(),
        };
        if known.is_empty() {
            out.remove("required");
        } else {
            out.insert("required".into(), Value::Array(known));
        }
    }
    Value::Object(out)
}

/// The model name as one path segment. It goes into the address of a
/// request that carries the key, so nothing in it may change the path or
/// the query.
fn model_segment(model: &str) -> Result<&str, String> {
    let name = model.trim();
    let name = name.strip_prefix("models/").unwrap_or(name);
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain {
        Ok(name)
    } else {
        Err("invalid Gemini model name: only letters, digits, '.', '_' and '-' are allowed".into())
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
    let model = model_segment(&config.model)?;
    let contents = wire_contents(messages);
    let mut body = serde_json::json!({ "contents": contents });
    if let Some(tools) = tools.filter(|t| !t.is_empty()) {
        use serde_json::json;
        body["tools"] = json!([{
            "functionDeclarations": tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": gemini_schema(&t.input_schema),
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
        model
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
    let mut finish: Option<String> = None;
    let mut produced = false;
    let mut progress = super::StreamProgress::new();

    use futures_util::StreamExt;
    loop {
        progress.check()?;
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
            if let Some(message) = stream_error(&value) {
                return Err(message);
            }
            cut_off |= hit_output_limit(&value);
            if let Some(reason) = finish_reason(&value) {
                finish = Some(reason.to_string());
            }
            if apply_chunk(
                &value,
                &mut usage,
                &mut tool_calls,
                &mut call_seq,
                &on_event,
            ) {
                produced = true;
                progress.mark();
            }
        }
    }
    if let Some(message) = finish.as_deref().and_then(|r| stop_error(r, produced)) {
        return Err(message);
    }
    Ok(super::StreamOutcome {
        usage,
        tool_calls,
        cut_off,
    })
}

fn finish_reason(value: &serde_json::Value) -> Option<&str> {
    value
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("finishReason"))
        .and_then(|v| v.as_str())
}

fn hit_output_limit(value: &serde_json::Value) -> bool {
    finish_reason(value) == Some("MAX_TOKENS")
}

/// A chunk that reports a failure instead of content: an error object in
/// the stream, or a request the service refused to answer. Without this the
/// turn would end empty and without a reason.
fn stream_error(value: &serde_json::Value) -> Option<String> {
    if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
        let message = error
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        return Some(format!("Gemini error: {}", super::cap_error_body(message)));
    }
    let reason = value
        .get("promptFeedback")
        .and_then(|f| f.get("blockReason"))
        .and_then(|v| v.as_str())?;
    Some(format!("Gemini refused the request ({reason})"))
}

/// The error for an answer Gemini ended for another reason than being done
/// or out of room. The reasons that mean "withheld" always count; an unknown
/// one only when nothing arrived, so a new harmless reason cannot fail a
/// turn that did deliver.
fn stop_error(reason: &str, produced: bool) -> Option<String> {
    const WITHHELD: [&str; 9] = [
        "SAFETY",
        "RECITATION",
        "LANGUAGE",
        "BLOCKLIST",
        "PROHIBITED_CONTENT",
        "SPII",
        "MALFORMED_FUNCTION_CALL",
        "UNEXPECTED_TOOL_CALL",
        "IMAGE_SAFETY",
    ];
    if matches!(reason, "STOP" | "MAX_TOKENS" | "FINISH_REASON_UNSPECIFIED") {
        return None;
    }
    (WITHHELD.contains(&reason) || !produced)
        .then(|| format!("Gemini ended the answer early ({reason})"))
}

/// Folds one parsed SSE chunk into the turn state: usage, text deltas (via
/// `on_event`) and `functionCall` parts. Pure so the wire shape can be pinned
/// by tests without a server. Returns whether the chunk carried content.
fn apply_chunk(
    value: &serde_json::Value,
    usage: &mut Option<super::Usage>,
    tool_calls: &mut Vec<super::ToolCall>,
    call_seq: &mut u32,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> bool {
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
        return false;
    };
    let mut produced = false;
    for part in parts {
        // Gemini has no call ids: synthesize `name#seq` so the tool result
        // can be matched back to the function on the next turn. The thought
        // signature of the call rides in the id as well: it has to come back
        // with the call, and the id is the one field that travels with it.
        if let Some(fc) = part.get("functionCall") {
            let name = fc.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = fc
                .get("args")
                .filter(|a| !a.is_null())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            let signature = part
                .get("thoughtSignature")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty() && !s.contains('#'));
            let id = match signature {
                Some(signature) => format!("{name}#{call_seq}#{signature}"),
                None => format!("{name}#{call_seq}"),
            };
            produced = true;
            tool_calls.push(super::ToolCall {
                id,
                name: name.to_string(),
                arguments: args.to_string(),
            });
            *call_seq += 1;
            continue;
        }
        if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
            produced |= !text.is_empty();
            on_event(ChatEvent::Delta {
                text: text.to_string(),
            });
        }
    }
    produced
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
    use super::{
        apply_chunk, attachment_parts, content_for, gemini_schema, model_segment, stop_error,
        stream_error, wire_contents,
    };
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
        let v = content_for(&assistant).unwrap();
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
        let v = content_for(&tool).unwrap();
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

    fn plain(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }
    }

    fn result(id: &str, content: &str, atts: Option<Vec<Attachment>>) -> ChatMessage {
        ChatMessage {
            role: "tool".into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: Some(id.into()),
            attachments: atts,
        }
    }

    /// The results of one round share one user entry, responses first; the
    /// next round starts a new one. An empty assistant slot sends nothing.
    #[test]
    fn results_of_one_round_share_one_entry() {
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: "{}".into(),
        };
        let mut round = plain("assistant", "reading both");
        round.tool_calls = Some(vec![call("read#0"), call("read#1")]);
        let mut next = plain("assistant", "");
        next.tool_calls = Some(vec![call("read#0")]);
        let shot = att("image", "shot.png", "image/png", Some("aGk="));
        let out = wire_contents(&[
            plain("user", "go"),
            plain("assistant", ""),
            round,
            result("read#0", "a", Some(vec![shot])),
            result("read#1", "b", None),
            next,
            result("read#0", "c", None),
        ]);
        assert_eq!(out.len(), 5, "{out:?}");
        // The announcement stays in front of the calls.
        assert_eq!(out[1]["parts"][0]["text"], "reading both");
        assert!(out[1]["parts"][2].get("functionCall").is_some());
        let parts = out[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["functionResponse"]["response"]["result"], "a");
        assert_eq!(parts[1]["functionResponse"]["response"]["result"], "b");
        assert!(parts[2].get("inlineData").is_some());
        assert_eq!(out[3]["parts"].as_array().unwrap().len(), 1);
        assert_eq!(out[4]["parts"].as_array().unwrap().len(), 1);
    }

    /// The signature Gemini sends with a call comes back with that call and
    /// never becomes part of the function name.
    #[test]
    fn thought_signature_returns_with_its_call() {
        let on_event = |_: ChatEvent| {};
        let value = serde_json::json!({
            "candidates": [{ "content": { "parts": [
                { "functionCall": { "name": "search", "args": {} }, "thoughtSignature": "c2ln" },
                { "functionCall": { "name": "search", "args": {} } },
            ] } }],
        });
        let mut usage = None;
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut seq = 0u32;
        assert!(apply_chunk(
            &value, &mut usage, &mut calls, &mut seq, &on_event
        ));
        let mut assistant = plain("assistant", "");
        assistant.tool_calls = Some(calls.clone());
        let v = content_for(&assistant).unwrap();
        assert_eq!(v["parts"][0]["thoughtSignature"], "c2ln");
        assert!(v["parts"][1].get("thoughtSignature").is_none());
        let answer = content_for(&result(&calls[0].id, "ok", None)).unwrap();
        assert_eq!(answer["parts"][0]["functionResponse"]["name"], "search");
    }

    /// A refused request or an error in the stream is a readable failure,
    /// not an empty answer; a finished or merely long answer is neither.
    #[test]
    fn refusals_and_stream_errors_are_reported() {
        let error = serde_json::json!({ "error": { "code": 503, "message": "overloaded" } });
        assert!(stream_error(&error).unwrap().contains("overloaded"));
        let blocked = serde_json::json!({ "promptFeedback": { "blockReason": "SAFETY" } });
        assert!(stream_error(&blocked).unwrap().contains("SAFETY"));
        let fine = serde_json::json!({ "candidates": [{ "finishReason": "STOP" }] });
        assert!(stream_error(&fine).is_none());

        assert!(stop_error("STOP", false).is_none());
        assert!(stop_error("MAX_TOKENS", false).is_none());
        assert!(
            stop_error("RECITATION", true)
                .unwrap()
                .contains("RECITATION")
        );
        assert!(stop_error("SOMETHING_NEW", true).is_none());
        assert!(stop_error("SOMETHING_NEW", false).is_some());
    }

    /// What an MCP server puts into a schema beyond Gemini's subset goes,
    /// at every depth; property names are never taken for keywords.
    #[test]
    fn tool_schemas_are_reduced_to_what_gemini_takes() {
        let schema = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "format": { "type": ["string", "null"], "format": "uri", "default": "x" },
                "when": { "type": "string", "format": "date-time" },
                "list": { "type": "array", "items": { "type": "object", "title": "Row",
                    "properties": { "n": { "oneOf": [{ "type": "integer", "const": 1 }] } } } },
            },
            "required": ["format", "missing"],
        });
        assert_eq!(
            gemini_schema(&schema),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "format": { "type": "string", "nullable": true },
                    "when": { "type": "string", "format": "date-time" },
                    "list": { "type": "array", "items": { "type": "object",
                        "properties": { "n": { "anyOf": [{ "type": "integer" }] } } } },
                },
                "required": ["format"],
            })
        );
    }

    #[test]
    fn model_name_is_one_plain_path_segment() {
        assert_eq!(model_segment("gemini-2.5-pro"), Ok("gemini-2.5-pro"));
        assert_eq!(
            model_segment(" models/gemini-2.5-pro "),
            Ok("gemini-2.5-pro")
        );
        for bad in ["", "models/", "a/b", "x?key=1", "x#y", "../x", "a b", "x:y"] {
            assert!(model_segment(bad).is_err(), "{bad}");
        }
    }
}
