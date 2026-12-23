//! OpenAI-compatible chat completions (streaming SSE).
//!
//! Covers OpenAI proper, Ollama `/v1`, llama.cpp server, LM Studio and any
//! other endpoint speaking the OpenAI wire protocol.

use super::{
    Attachment, ChatEvent, ChatMessage, ProviderConfig, StreamOutcome, ToolCall, ToolSpec,
    draft::DraftEmitter, fenced_file_text, sse::SseReader,
};

/// One tool call accumulating its streamed argument fragments.
struct PendingToolCall {
    /// The `index` the server gave the call's fragments.
    wire_index: u64,
    id: Option<String>,
    name: String,
    arguments: String,
}

/// Folds one streamed `tool_calls` entry into the pending calls and returns
/// the call it belongs to plus the argument piece it carried.
///
/// Fragments of one call share an `index`. Some servers send every call
/// whole and under the same (or no) index: a different id on a taken index
/// is therefore a new call — folding it into the old one would overwrite the
/// id and glue two argument objects into broken JSON.
fn fold_tool_call<'a>(
    pending: &mut Vec<PendingToolCall>,
    call: &'a serde_json::Value,
) -> (usize, &'a str) {
    let wire_index = call.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
    let id = call
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty());
    let known = pending
        .iter()
        .rposition(|p| p.wire_index == wire_index)
        .filter(|&at| match (pending[at].id.as_deref(), id) {
            (Some(old), Some(new)) => old == new,
            _ => true,
        });
    let at = known.unwrap_or_else(|| {
        pending.push(PendingToolCall {
            wire_index,
            id: None,
            name: String::new(),
            arguments: String::new(),
        });
        pending.len() - 1
    });
    let slot = &mut pending[at];
    if let Some(id) = id {
        slot.id = Some(id.to_string());
    }
    let function = call.get("function");
    if let Some(name) = function
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())
        .filter(|name| !name.is_empty())
    {
        slot.name = name.to_string();
    }
    let args = function
        .and_then(|f| f.get("arguments"))
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    slot.arguments.push_str(args);
    (at, args)
}

/// The finished calls of one answer. A call the server sent without an id
/// gets one: the model did ask for the tool, and dropping the call would end
/// the turn without a word.
fn finish_tool_calls(pending: Vec<PendingToolCall>) -> Vec<ToolCall> {
    pending
        .into_iter()
        .enumerate()
        .filter(|(_, p)| !p.name.is_empty())
        .map(|(n, p)| ToolCall {
            id: p.id.unwrap_or_else(|| format!("call_{n}")),
            name: p.name,
            arguments: p.arguments,
        })
        .collect()
}

/// An error object a server sends inside the stream (llama.cpp, OpenRouter
/// and others report a failure after the 200 that way).
fn stream_error(value: &serde_json::Value) -> Option<String> {
    let error = value.get("error").filter(|e| !e.is_null())?;
    let message = error
        .get("message")
        .and_then(|v| v.as_str())
        .or_else(|| error.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| error.to_string());
    Some(format!("backend error: {}", super::cap_error_body(message)))
}

/// Maps one attachment to its OpenAI content part(s): images become
/// `image_url` parts carrying a data URL (the form every OpenAI-compatible
/// server — OpenAI, Ollama, llama.cpp with mmproj, LM Studio — accepts);
/// text files decode into fenced, named text parts. PDFs have no part shape
/// on this protocol this phase: the send boundary rejects them with a clear
/// error before they reach here, and the warn-and-skip below only guards a
/// path that check makes unreachable. Payload-less placeholders are skipped
/// for the same reason as in the Anthropic mapper.
fn attachment_parts(atts: &[Attachment]) -> Vec<serde_json::Value> {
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
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{data}", a.mime) },
            }));
        } else if a.mime == "application/pdf" {
            log::warn!(
                "openai_compat: PDF attachment dropped (no wire shape this phase): {}",
                a.name
            );
        } else {
            out.push(json!({
                "type": "text",
                "text": fenced_file_text(&a.name, &a.mime, data),
            }));
        }
    }
    out
}

/// Maps one internal message to the OpenAI wire shape (the internal
/// `ChatMessage` fields are protocol-neutral; only this function knows the
/// OpenAI spelling of tool calls, tool results and attachments). Without
/// attachments the content stays the plain string every backend expects;
/// with them it becomes the multimodal part array.
/// The messages in wire shape. A tool result cannot carry an image here: a
/// preview screenshot follows the round's results as a user message.
fn wire_messages(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    use serde_json::json;
    let mut out = Vec::new();
    let mut shots: Vec<serde_json::Value> = Vec::new();
    for m in messages {
        if m.role != "tool" && !shots.is_empty() {
            out.push(json!({ "role": "user", "content": std::mem::take(&mut shots) }));
        }
        out.push(wire_message(m));
        if m.role == "tool"
            && let Some(atts) = m.attachments.as_deref().filter(|a| !a.is_empty())
        {
            if shots.is_empty() {
                shots.push(json!({ "type": "text", "text": "Screenshot of the preview:" }));
            }
            shots.extend(attachment_parts(atts));
        }
    }
    if !shots.is_empty() {
        out.push(json!({ "role": "user", "content": shots }));
    }
    for message in &mut out {
        defuse_media_markers(message);
    }
    out
}

/// llama.cpp with a vision model takes its media marker (`<__media__>`, in
/// newer builds `<__media_<random>__>`) for an attached image wherever it
/// stands in a text, and refuses the whole request with "Failed to tokenize
/// prompt" when no image belongs to it. The marker gets into a conversation
/// as soon as the model reads the server's own `/props`. Images travel as
/// `image_url` parts, never as this text, so a marker in a text is always
/// just text: it is spelled apart before it goes out.
fn defuse_media_markers(value: &mut serde_json::Value) {
    static MARKER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new("<__media((?:_[A-Za-z0-9]+)?__>)").expect("a fixed pattern")
    });
    match value {
        serde_json::Value::String(text) if text.contains("<__media") => {
            *text = MARKER.replace_all(text, "<_ _media$1").into_owned();
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(defuse_media_markers),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(defuse_media_markers),
        _ => {}
    }
}

fn wire_message(m: &ChatMessage) -> serde_json::Value {
    use serde_json::json;
    if m.role == "tool" {
        return json!({
            "role": "tool",
            "tool_call_id": m.tool_call_id,
            "content": m.content,
        });
    }
    let atts: &[Attachment] = m.attachments.as_deref().unwrap_or_default();
    let content = if atts.is_empty() {
        serde_json::Value::String(m.content.clone())
    } else {
        let mut parts = Vec::new();
        if !m.content.trim().is_empty() {
            parts.push(json!({ "type": "text", "text": m.content }));
        }
        parts.extend(attachment_parts(atts));
        // An attachment-only turn still needs at least one part.
        if parts.is_empty() {
            parts.push(json!({ "type": "text", "text": "" }));
        }
        serde_json::Value::Array(parts)
    };
    let mut value = json!({ "role": m.role, "content": content });
    if let Some(calls) = &m.tool_calls {
        value["tool_calls"] = serde_json::Value::Array(
            calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments },
                    })
                })
                .collect(),
        );
    }
    value
}

/// Output ceiling sent to SELF-HOSTED OpenAI-compatible servers (Phase 3c):
/// llama.cpp, Ollama and LM Studio default to effectively unlimited
/// generation, so a thinking-mode model can run until the slot is full and
/// starve the server's other slots. 32k mirrors the Anthropic cap for the
/// reasoning-generation class; servers with a smaller window clamp
/// generation to the remaining context themselves. A turn that reaches the
/// ceiling ends with finish_reason "length", which the stream already maps
/// to the cut-off state — the user continues like anywhere else.
///
/// OFFICIAL OpenAI endpoints deliberately get NO max_tokens: their reasoning
/// generations reject the field (they want `max_completion_tokens`), and the
/// cloud caps output server-side — the unbounded-slot problem is a local one.
const MAX_LOCAL_OUTPUT_TOKENS: u32 = 32_768;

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

/// True only when the base URL's *host* is exactly `api.openai.com`.
///
/// Substring-matching the whole URL (the previous approach) misrouted any
/// lookalike host — e.g. a corporate gateway at
/// `https://gw.corp.example/api.openai.com/v1` — into the `developer` role,
/// which most non-OpenAI backends reject with a 400. Host
/// comparison is case-insensitive (DNS is); userinfo, ports and paths are
/// ignored, and an unparseable URL is treated as "not OpenAI" (the safe
/// default: `system` works on every backend, `developer` does not).
pub(crate) fn is_official_openai(base: &str) -> bool {
    reqwest::Url::parse(base)
        .map(|url| {
            url.host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("api.openai.com"))
        })
        .unwrap_or(false)
}

/// The ONE grammar for "is this an o-series (reasoning) generation model":
/// a leading `o<digit>` segment — o1 … o9 today, any future o10-style
/// generation included. Shared with the context-window table in
/// commands/context.rs: two copies could drift, leaving role selection
/// (developer vs system) and the compaction trigger disagreeing about
/// which generation a model belongs to.
pub(crate) fn is_o_series_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    let first = m.split(['-', '.', ':']).next().unwrap_or("");
    first.len() >= 2
        && first.starts_with('o')
        && first[1..].bytes().all(|b| b.is_ascii_digit())
        // No leading zero: "o0" is not a generation, and neither are "o00"/
        // "o01"-style ids — the old `!= "0"` check only caught the literal
        // "o0". Excluding them falls back to `system`/
        // unknown-window, the safe defaults.
        && !first[1..].starts_with('0')
}

/// The OpenAI model names whose endpoint expects the `developer` role over
/// `system`: the reasoning generation (o series, gpt-5 onward).
///
/// The host alone is not enough: `system` is the legacy
/// role OpenAI accepts on *every* model for backwards compatibility, while
/// `developer` is only guaranteed from the reasoning generation up — so a
/// gpt-4o provider on api.openai.com must keep `system` or every rules-
/// carrying turn 400s. The o-series check is the shared grammar above
/// (forward-looking by construction: any future `o<digit>` generation
/// matches); an unknown new model falls back to `system`, the universally
/// accepted spelling.
fn is_reasoning_generation_model(model: &str) -> bool {
    if is_o_series_model(model) {
        return true;
    }
    // gpt-5 onward: a prefix list — the gpt family has no segment grammar
    // to share with the window table.
    const GPT_REASONING_PREFIXES: [&str; 2] = ["gpt-5", "gpt-6"];
    let id = model.trim().to_ascii_lowercase();
    GPT_REASONING_PREFIXES.iter().any(|p| id.starts_with(p))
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
    let client = client()?;
    // Rules (Phase 1e) ride as a leading system-style message. The role name
    // differs across the family: reasoning-era OpenAI
    // models (o1/o3/gpt-5 generation) expect `developer`, while everything
    // else — Ollama, llama.cpp, LM Studio, proxies, and even older models on
    // api.openai.com — takes the traditional `system` spelling, which OpenAI
    // accepts on every model. The protocol does not expose which role a
    // backend wants, so host *and* model decide together.
    let system_role =
        if is_official_openai(&base(config)) && is_reasoning_generation_model(&config.model) {
            "developer"
        } else {
            "system"
        };
    // Serialize the history once and prepend the rules entry, instead of
    // cloning every message into an intermediate Vec (the clone doubled
    // transient allocation on long conversations). Going through
    // `wire_message` keeps the wire shape (tool calls, tool results) from
    // drifting per call site.
    let mut message_values = wire_messages(messages);
    if let Some(rules) = system.filter(|s| !s.trim().is_empty()) {
        message_values.insert(
            0,
            serde_json::json!({ "role": system_role, "content": rules }),
        );
    }
    let mut body = serde_json::json!({
        "model": config.model,
        "messages": message_values,
        "stream": true,
        // Ask for token usage in the final chunk where the backend supports it.
        "stream_options": { "include_usage": true },
    });
    if !is_official_openai(&base(config)) {
        // Phase 3c: bound unbounded local generation (see the constant).
        body["max_tokens"] = serde_json::json!(MAX_LOCAL_OUTPUT_TOKENS);
    }
    if let Some(specs) = tools.filter(|t| !t.is_empty()) {
        body["tools"] = serde_json::Value::Array(
            specs
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                        },
                    })
                })
                .collect(),
        );
    }

    let url = format!("{}/chat/completions", base(config));
    let auth = auth_header(api_key);
    let response = super::send_patiently("openai-compatible", || {
        let request = client.post(&url).json(&body);
        match &auth {
            Some(auth) => request.header("Authorization", auth),
            None => request,
        }
    })
    .await?;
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
    let mut cut_off = false;
    let mut pending: Vec<PendingToolCall> = Vec::new();
    let mut draft = DraftEmitter::new();

    use futures_util::StreamExt;
    // `[DONE]` ends the stream even if the server keeps the connection open;
    // an idle timeout bounds servers that stall mid-stream; the progress
    // cap bounds servers that stay open with keep-alives and never deliver.
    let mut progress = super::StreamProgress::new();
    'events: loop {
        progress.check()?;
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
            if let Some(message) = stream_error(&value) {
                return Err(message);
            }
            if let Some(u) = value.get("usage").filter(|u| !u.is_null()) {
                usage = Some(super::Usage {
                    input_tokens: u.get("prompt_tokens").and_then(|v| v.as_u64()),
                    output_tokens: u.get("completion_tokens").and_then(|v| v.as_u64()),
                });
            }
            let choice = value.get("choices").and_then(|c| c.get(0));
            match choice
                .and_then(|c| c.get("finish_reason"))
                .and_then(|v| v.as_str())
            {
                Some("length") => cut_off = true,
                // Withheld by the provider: say so instead of ending empty.
                Some("content_filter") => {
                    return Err("the provider's content filter withheld the answer".to_string());
                }
                _ => {}
            }
            let delta = choice.and_then(|c| c.get("delta"));
            // llama.cpp and DeepSeek say `reasoning_content`, Ollama and
            // OpenRouter say `reasoning`.
            if let Some(text) = delta
                .and_then(|d| d.get("reasoning_content").or_else(|| d.get("reasoning")))
                .and_then(|v| v.as_str())
            {
                draft.reasoning(text, on_event);
                progress.mark();
            }
            if let Some(text) = delta
                .and_then(|d| d.get("content"))
                .and_then(|v| v.as_str())
                .filter(|text| !text.is_empty())
            {
                // The rest of the reasoning goes out before the answer it
                // led to, not after it.
                draft.flush(on_event);
                progress.mark();
                on_event(ChatEvent::Delta {
                    text: text.to_string(),
                });
            }
            // Tool calls arrive as indexed fragments: id and name once, the
            // JSON arguments in several pieces. Accumulate by index.
            if let Some(calls) = delta
                .and_then(|d| d.get("tool_calls"))
                .and_then(|v| v.as_array())
            {
                for call in calls {
                    let (at, args) = fold_tool_call(&mut pending, call);
                    draft.tool(at, &pending[at].name, args, on_event);
                    progress.mark();
                }
            }
        }
    }
    draft.flush(on_event);
    let tool_calls = finish_tool_calls(pending);
    Ok(StreamOutcome {
        usage,
        tool_calls,
        cut_off,
    })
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

#[cfg(test)]
mod tests {
    use super::{
        Attachment, ChatMessage, is_o_series_model, is_official_openai,
        is_reasoning_generation_model, wire_message, wire_messages,
    };
    use super::{finish_tool_calls, fold_tool_call, stream_error};

    fn fold_all(fragments: serde_json::Value) -> Vec<super::ToolCall> {
        let mut pending = Vec::new();
        for call in fragments.as_array().unwrap() {
            fold_tool_call(&mut pending, call);
        }
        finish_tool_calls(pending)
    }

    /// The usual stream: id and name once, the arguments in pieces, two
    /// calls told apart by their index.
    #[test]
    fn fragments_of_a_call_are_joined_by_index() {
        let calls = fold_all(serde_json::json!([
            { "index": 0, "id": "call_a", "function": { "name": "read", "arguments": "{\"p\":" } },
            { "index": 1, "id": "call_b", "function": { "name": "list", "arguments": "" } },
            { "index": 0, "function": { "arguments": "1}" } },
            { "index": 1, "id": "call_b", "function": { "arguments": "{}" } },
        ]));
        assert_eq!(calls.len(), 2);
        assert_eq!(
            (calls[0].id.as_str(), calls[0].arguments.as_str()),
            ("call_a", "{\"p\":1}")
        );
        assert_eq!(
            (calls[1].id.as_str(), calls[1].arguments.as_str()),
            ("call_b", "{}")
        );
    }

    /// Whole calls under one index stay two calls, and a call without an
    /// id is kept under a made-up one.
    #[test]
    fn whole_calls_on_one_index_stay_apart_and_missing_ids_are_filled() {
        let calls = fold_all(serde_json::json!([
            { "index": 0, "id": "call_a", "function": { "name": "read", "arguments": "{\"a\":1}" } },
            { "index": 0, "id": "call_b", "function": { "name": "read", "arguments": "{\"b\":2}" } },
        ]));
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].arguments, "{\"a\":1}");
        assert_eq!(calls[1].arguments, "{\"b\":2}");

        let calls = fold_all(serde_json::json!([
            { "function": { "name": "read", "arguments": "{}" } },
            { "function": { "arguments": "" } },
        ]));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_0");
        assert_eq!(calls[0].name, "read");
    }

    #[test]
    fn an_error_object_in_the_stream_is_reported() {
        let object = serde_json::json!({ "error": { "message": "slot unavailable", "code": 503 } });
        assert_eq!(
            stream_error(&object).unwrap(),
            "backend error: slot unavailable"
        );
        let text = serde_json::json!({ "error": "model crashed" });
        assert_eq!(stream_error(&text).unwrap(), "backend error: model crashed");
        let fine = serde_json::json!({ "choices": [], "error": null });
        assert!(stream_error(&fine).is_none());
    }

    fn att(kind: &str, name: &str, mime: &str, data: Option<&str>) -> Attachment {
        Attachment {
            kind: kind.into(),
            name: name.into(),
            mime: mime.into(),
            data: data.map(Into::into),
        }
    }

    /// With attachments the content becomes the multimodal part array: text
    /// first (when non-empty), then one `image_url` data-URL part per image,
    /// fenced text parts for files.
    #[test]
    fn attachments_become_part_array() {
        let m = ChatMessage {
            role: "user".into(),
            content: "describe".into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: Some(vec![
                att("image", "shot.png", "image/png", Some("aGk=")),
                att("file", "notes.txt", "text/plain", Some("aGk=")),
            ]),
        };
        let value = wire_message(&m);
        let parts = value["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "describe");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(
            parts[1]["image_url"]["url"],
            "data:image/png;base64,aGk=".to_string()
        );
        assert_eq!(parts[2]["type"], "text");
        assert!(parts[2]["text"].as_str().unwrap().contains("notes.txt"));
    }

    /// Without attachments the content stays the plain string every backend
    /// expects — the multimodal path must not leak into ordinary traffic.
    #[test]
    fn plain_content_stays_a_string() {
        let m = ChatMessage {
            role: "user".into(),
            content: "hello".into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        };
        let value = wire_message(&m);
        assert_eq!(value["content"], serde_json::json!("hello"));
    }

    /// A media marker in a text would be taken for an image by llama.cpp and
    /// fail the request: it goes out spelled apart, wherever it stands.
    #[test]
    fn a_media_marker_in_a_text_goes_out_spelled_apart() {
        let msg = |role: &str, content: &str| ChatMessage {
            role: role.into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: (role == "tool").then(|| "c1".to_string()),
            attachments: None,
        };
        let wire = wire_messages(&[
            msg("user", "see <__media__> and <__media_XMhPh9Gq__> here"),
            msg("tool", "{\"media_marker\":\"<__media_XMhPh9Gq__>\"}"),
            msg("assistant", "a <__mediaplayer> tag and <__media_ x__> stay"),
        ]);
        assert_eq!(
            wire[0]["content"],
            "see <_ _media__> and <_ _media_XMhPh9Gq__> here"
        );
        assert_eq!(
            wire[1]["content"],
            "{\"media_marker\":\"<_ _media_XMhPh9Gq__>\"}"
        );
        assert_eq!(
            wire[2]["content"],
            "a <__mediaplayer> tag and <__media_ x__> stay"
        );
        assert!(
            !serde_json::to_string(&wire)
                .unwrap()
                .contains("<__media_XMhPh9Gq__>")
        );
    }

    /// Regression: the developer-vs-system role decision
    /// must key on the URL *host*, not a substring of the whole URL — a
    /// lookalike gateway path must not be misrouted.
    #[test]
    fn only_the_exact_openai_host_gets_developer() {
        assert!(is_official_openai("https://api.openai.com/v1"));
        assert!(is_official_openai("https://API.OpenAI.com"));
        // Lookalikes: substring in the path, lookalike domain, subdomain.
        assert!(!is_official_openai(
            "https://gw.corp.example/api.openai.com/v1"
        ));
        assert!(!is_official_openai(
            "https://api.openai.com.evil.example/v1"
        ));
        assert!(!is_official_openai("https://evil.example/api.openai.com"));
        assert!(!is_official_openai("https://sub.api.openai.com/v1"));
        // Local and unparseable bases stay on the traditional `system`.
        assert!(!is_official_openai("http://localhost:1234/v1"));
        assert!(!is_official_openai("not a url"));
    }

    /// Regression: the `developer` role is only for the
    /// reasoning generation; older models on api.openai.com keep `system`,
    /// which OpenAI accepts universally.
    #[test]
    fn reasoning_generation_models_take_developer() {
        assert!(is_reasoning_generation_model("o3"));
        assert!(is_reasoning_generation_model("o3-mini"));
        assert!(is_reasoning_generation_model("o4-mini"));
        assert!(is_reasoning_generation_model("GPT-5.1"));
        assert!(is_reasoning_generation_model("gpt-5-codex"));
        assert!(!is_reasoning_generation_model("gpt-4o"));
        assert!(!is_reasoning_generation_model("gpt-4o-mini"));
        assert!(!is_reasoning_generation_model("chatgpt-4o-latest"));
        assert!(!is_reasoning_generation_model("gpt-3.5-turbo"));
        assert!(!is_reasoning_generation_model("llama3.1"));
    }

    /// The shared o-series grammar: ONE predicate for role
    /// AND window — a future two-digit generation (o10) matches by
    /// construction instead of accidentally via the "o1" prefix.
    #[test]
    fn o_series_grammar_is_shared_and_general() {
        assert!(is_o_series_model("o1"));
        assert!(is_o_series_model("o9-mini"));
        assert!(is_o_series_model("O10"));
        assert!(is_o_series_model("o12:mini"));
        assert!(!is_o_series_model("o0"));
        // Leading-zero ids are not generations either: the
        // old `!= "0"` check let "o00"/"o01" through as o-series.
        assert!(!is_o_series_model("o00"));
        assert!(!is_o_series_model("o01"));
        assert!(!is_o_series_model("chatgpt-4o"));
        assert!(!is_o_series_model("gpt-4o"));
        assert!(!is_o_series_model("ollama3.1"));
    }
}
