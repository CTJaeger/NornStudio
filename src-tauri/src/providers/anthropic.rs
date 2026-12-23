//! Anthropic Messages API (streaming SSE).

use super::{
    Attachment, ChatEvent, ChatMessage, MAX_429_RETRIES, ProviderConfig, StreamOutcome, ToolCall,
    ToolSpec, error_message, fenced_file_text, sse::SseReader,
};

/// Maps one attachment to its Anthropic content block(s): images become
/// `image` blocks, PDFs `document` blocks (the API's native document type),
/// text files decode into fenced, named text blocks. Payload-less
/// placeholders are skipped — the send boundary rejects them before they get
/// this far, so the skip only ever guards a defensive path.
fn attachment_blocks(atts: &[Attachment]) -> Vec<serde_json::Value> {
    use serde_json::json;
    let mut out = Vec::new();
    if let Some(note) = super::picture_order_note(atts) {
        out.push(json!({ "type": "text", "text": note }));
    }
    for a in atts {
        let Some(data) = a.data.as_deref() else {
            continue;
        };
        if a.mime.starts_with("image/") {
            out.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": a.mime, "data": data },
            }));
        } else if a.mime == "application/pdf" {
            out.push(json!({
                "type": "document",
                "source": { "type": "base64", "media_type": "application/pdf", "data": data },
            }));
        } else {
            out.push(json!({
                "type": "text",
                "text": fenced_file_text(&a.name, &a.mime, data),
            }));
        }
    }
    out
}

/// Maps one internal message to the Anthropic wire shape: tool calls become
/// `tool_use` content blocks on the assistant turn, tool results become
/// `tool_result` blocks in a user turn, attachments become image/document/
/// text blocks (Phase 1g).
fn wire_messages(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    use serde_json::{Value, json};
    let mut out = Vec::new();
    for m in messages {
        if m.role == "tool" {
            // A preview screenshot rides inside the result.
            let content = match m.attachments.as_deref() {
                Some(atts) if !atts.is_empty() => {
                    let mut blocks = vec![json!({ "type": "text", "text": m.content })];
                    blocks.extend(attachment_blocks(atts));
                    Value::Array(blocks)
                }
                _ => Value::String(m.content.clone()),
            };
            out.push(json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id,
                    "content": content,
                }],
            }));
            continue;
        }
        let mut blocks = Vec::new();
        if !m.content.trim().is_empty() {
            blocks.push(json!({ "type": "text", "text": m.content }));
        }
        if let Some(atts) = m.attachments.as_deref() {
            blocks.extend(attachment_blocks(atts));
        }
        if let Some(calls) = &m.tool_calls {
            for c in calls {
                let input: Value = serde_json::from_str(&c.arguments).unwrap_or_else(|_| json!({}));
                blocks.push(json!({
                    "type": "tool_use",
                    "id": c.id,
                    "name": c.name,
                    "input": input,
                }));
            }
        }
        // A turn stopped before its first word leaves an answer with
        // nothing in it. The API refuses an empty text block, and with it
        // every later request of the conversation: the turn is left out.
        if blocks.is_empty() {
            continue;
        }
        out.push(json!({ "role": m.role, "content": blocks }));
    }
    out
}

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
/// would re-introduce the endless 429 loop the block exists to prevent.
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

/// Marks where the request may be cached: the end of the fixed part (tool
/// list and rules) and the end of the history. A tool loop sends the same
/// growing request round after round; with the marks every round after the
/// first reads what it already sent from the cache instead of paying for it
/// in full. A request too short to cache is simply not cached.
fn mark_cache_points(body: &mut serde_json::Value, rules_block: bool) {
    let mark = serde_json::json!({ "type": "ephemeral" });
    // The system block comes after the tools, so one mark covers both. The
    // billing block is never marked: it has to stay exactly as it is.
    // (`get_mut`, not indexing: indexing would add the field as null.)
    let fixed = body
        .get_mut(if rules_block { "system" } else { "tools" })
        .and_then(|v| v.as_array_mut())
        .and_then(|b| b.last_mut());
    if let Some(block) = fixed {
        block["cache_control"] = mark.clone();
    }
    let last = body
        .get_mut("messages")
        .and_then(|v| v.as_array_mut())
        .and_then(|m| m.last_mut())
        .and_then(|m| m.get_mut("content"))
        .and_then(|v| v.as_array_mut())
        .and_then(|c| c.last_mut())
        // An empty text block cannot carry a mark, and neither can thinking.
        .filter(|b| match b["type"].as_str() {
            Some("text") => b["text"].as_str().is_some_and(|t| !t.is_empty()),
            Some("thinking" | "redacted_thinking") => false,
            _ => true,
        });
    if let Some(block) = last {
        block["cache_control"] = mark;
    }
}

/// The whole prompt in tokens. With caching, `input_tokens` counts only the
/// part that was neither read from nor written to the cache; the context
/// display needs all three.
fn total_input_tokens(usage: &serde_json::Value) -> Option<u64> {
    let part = |key: &str| usage.get(key).and_then(|v| v.as_u64());
    let fresh = part("input_tokens")?;
    Some(
        fresh
            + part("cache_creation_input_tokens").unwrap_or(0)
            + part("cache_read_input_tokens").unwrap_or(0),
    )
}

/// How much one answer may hold. The API wants a number and refuses one above
/// the model's own limit; every Claude since generation 4 takes 32k, for the
/// rest the old value stays.
fn max_output_tokens(model: &str) -> u32 {
    let model = model.trim().to_ascii_lowercase();
    if model.starts_with("claude-") && !model.starts_with("claude-3") && model[7..].contains('-') {
        32_000
    } else {
        8192
    }
}

/// Streams a chat completion; emits Delta events per token. The caller owns
/// the `Done` event (a tool-loop turn streams several completions).
pub async fn stream(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    system: Option<&str>,
    tools: Option<&[ToolSpec]>,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<StreamOutcome, String> {
    let key = api_key.ok_or("Anthropic provider requires an API key")?;
    let client = client()?;
    let mut body = serde_json::json!({
        "model": config.model,
        "max_tokens": max_output_tokens(&config.model),
        "messages": wire_messages(messages),
        "stream": true,
    });
    if let Some(specs) = tools.filter(|t| !t.is_empty()) {
        body["tools"] = serde_json::Value::Array(
            specs
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.input_schema,
                    })
                })
                .collect(),
        );
    }
    // System content is a block list: the billing block stays FIRST (the
    // subscription gate only accepts it in that position), then the
    // assembled rules text (Phase 1e). API-key turns without rules send no
    // system field at all.
    let mut system_blocks: Vec<serde_json::Value> = Vec::new();
    if is_oauth_secret(key) {
        system_blocks.extend(billing_system_blocks());
    }
    let rules = system.filter(|s| !s.trim().is_empty());
    if let Some(rules) = rules {
        system_blocks.push(serde_json::json!({ "type": "text", "text": rules }));
    }
    if !system_blocks.is_empty() {
        body["system"] = serde_json::Value::Array(system_blocks);
    }
    mark_cache_points(&mut body, rules.is_some());
    // 429s are retried with backoff (honouring `retry-after` when present):
    // burst limits clear in seconds, and the user's first subscription turn
    // hit one.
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
    let mut cut_off = false;
    // Tool-use blocks accumulate here: (id, name, arguments JSON). The index
    // tracks the block currently receiving input_json_delta fragments.
    let mut tools_acc: Vec<(String, String, String)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut draft = super::draft::DraftEmitter::new();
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
            match value.get("type").and_then(|t| t.as_str()) {
                Some("content_block_start") => {
                    progress.mark();
                    let block = value.get("content_block");
                    if block.and_then(|b| b.get("type")).and_then(|v| v.as_str())
                        == Some("tool_use")
                    {
                        tools_acc.push((
                            block
                                .and_then(|b| b.get("id"))
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            block
                                .and_then(|b| b.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            String::new(),
                        ));
                        let idx = tools_acc.len() - 1;
                        current = Some(idx);
                        draft.tool(idx, &tools_acc[idx].1, "", on_event);
                    }
                }
                Some("content_block_delta") => {
                    progress.mark();
                    let delta = value.get("delta");
                    if delta.and_then(|d| d.get("type")).and_then(|v| v.as_str())
                        == Some("input_json_delta")
                        && let Some(idx) = current
                        && let Some(part) = delta
                            .and_then(|d| d.get("partial_json"))
                            .and_then(|v| v.as_str())
                    {
                        tools_acc[idx].2.push_str(part);
                        draft.tool(idx, &tools_acc[idx].1, part, on_event);
                    }
                    if let Some(text) = delta
                        .and_then(|d| d.get("thinking"))
                        .and_then(|v| v.as_str())
                    {
                        draft.reasoning(text, on_event);
                    }
                    if let Some(text) = delta.and_then(|d| d.get("text")).and_then(|v| v.as_str()) {
                        // The rest of the reasoning goes out before the
                        // answer it led to, not after it.
                        draft.flush(on_event);
                        on_event(ChatEvent::Delta {
                            text: text.to_string(),
                        });
                    }
                }
                Some("message_start") => {
                    if let Some(u) = value.get("message").and_then(|m| m.get("usage")) {
                        usage.input_tokens = total_input_tokens(u);
                    }
                }
                Some("message_delta") => {
                    if value
                        .get("delta")
                        .and_then(|d| d.get("stop_reason"))
                        .and_then(|v| v.as_str())
                        == Some("max_tokens")
                    {
                        cut_off = true;
                    }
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
    draft.flush(on_event);
    let tool_calls = tools_acc
        .into_iter()
        .filter(|(id, name, _)| !id.is_empty() && !name.is_empty())
        .map(|(id, name, arguments)| ToolCall {
            id,
            name,
            arguments,
        })
        .collect();
    Ok(StreamOutcome {
        usage: Some(usage),
        tool_calls,
        cut_off,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(content: &str, atts: Vec<Attachment>) -> ChatMessage {
        ChatMessage {
            role: "user".into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: Some(atts),
        }
    }

    fn att(kind: &str, name: &str, mime: &str, data: Option<&str>) -> Attachment {
        Attachment {
            kind: kind.into(),
            name: name.into(),
            mime: mime.into(),
            data: data.map(Into::into),
        }
    }

    /// An image rides as a base64 `image` block, a PDF as a `document`
    /// block, a text file as a fenced named text block — in that order,
    /// after the turn's own text.
    #[test]
    fn attachments_map_to_typed_blocks() {
        let messages = msg(
            "what is this?",
            vec![
                att("image", "shot.png", "image/png", Some("aGk=")),
                att("file", "doc.pdf", "application/pdf", Some("aGk=")),
                att("file", "notes.txt", "text/plain", Some("aGk=")),
            ],
        );
        let out = wire_messages(&[messages]);
        assert_eq!(out.len(), 1);
        let blocks = out[0]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], "what is this?");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["source"]["data"], "aGk=");
        assert_eq!(blocks[2]["type"], "document");
        assert_eq!(blocks[2]["source"]["media_type"], "application/pdf");
        assert_eq!(blocks[3]["type"], "text");
        assert!(blocks[3]["text"].as_str().unwrap().contains("notes.txt"));
        assert!(blocks[3]["text"].as_str().unwrap().contains("hi"));
    }

    /// A payload-less placeholder produces NO block: the send boundary
    /// rejects those before they get here, and a defensive skip must not
    /// invent content.
    #[test]
    fn payload_less_placeholders_map_to_nothing() {
        let messages = msg("x", vec![att("image", "gone.png", "image/png", None)]);
        let out = wire_messages(&[messages]);
        let blocks = out[0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "text");
    }

    /// The marks sit on the rules block and on the last block of the
    /// history; the billing block and an empty text block stay unmarked.
    #[test]
    fn cache_points_mark_the_fixed_part_and_the_history_end() {
        use serde_json::json;
        let mark = json!({ "type": "ephemeral" });
        let mut body = json!({
            "tools": [{ "name": "a" }, { "name": "b" }],
            "system": [{ "type": "text", "text": "billing" }, { "type": "text", "text": "rules" }],
            "messages": [
                { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "t", "content": "ok" },
                ] },
            ],
        });
        mark_cache_points(&mut body, true);
        assert!(body["system"][0].get("cache_control").is_none());
        assert_eq!(body["system"][1]["cache_control"], mark);
        assert!(body["tools"][1].get("cache_control").is_none());
        assert!(
            body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(body["messages"][1]["content"][0]["cache_control"], mark);

        // No rules: the tool list ends the fixed part, the billing block
        // stays untouched.
        let mut body = json!({
            "tools": [{ "name": "a" }],
            "system": [{ "type": "text", "text": "billing" }],
            "messages": [{ "role": "assistant", "content": [{ "type": "text", "text": "" }] }],
        });
        mark_cache_points(&mut body, false);
        assert_eq!(body["tools"][0]["cache_control"], mark);
        assert!(body["system"][0].get("cache_control").is_none());
        assert!(
            body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );

        // Nothing to mark is fine and adds no fields.
        let mut body = json!({ "messages": [] });
        mark_cache_points(&mut body, false);
        assert_eq!(body, json!({ "messages": [] }));
    }

    #[test]
    fn input_tokens_include_what_the_cache_served() {
        use serde_json::json;
        let cached = json!({
            "input_tokens": 12,
            "cache_creation_input_tokens": 300,
            "cache_read_input_tokens": 5000,
        });
        assert_eq!(total_input_tokens(&cached), Some(5312));
        assert_eq!(total_input_tokens(&json!({ "input_tokens": 40 })), Some(40));
        assert_eq!(total_input_tokens(&json!({})), None);
    }

    #[test]
    fn an_empty_answer_is_left_out() {
        let turn = |role: &str, content: &str| ChatMessage {
            role: role.into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        };
        let out = wire_messages(&[
            turn("user", "first"),
            turn("assistant", "  "),
            turn("user", "second"),
        ]);
        assert_eq!(out.len(), 2);
        for m in &out {
            assert_eq!(m["role"], "user");
            assert_ne!(m["content"][0]["text"], "");
        }
    }

    /// A turn WITHOUT attachments keeps the plain single-text-block shape —
    /// the attachment path must not perturb ordinary traffic.
    #[test]
    fn plain_turns_are_untouched() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "hello".into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }];
        let out = wire_messages(&messages);
        let blocks = out[0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0],
            serde_json::json!({ "type": "text", "text": "hello" })
        );
    }
}
