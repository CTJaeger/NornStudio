//! Phase 1d — Web access tools on the provider bus: `web_search` (keyless
//! DuckDuckGo HTML endpoint) and `web_fetch` (page → clean markdown-ish text).
//! Both ride the 0.7.0 tool loop; results re-enter the turn as tool results.
//!
//! Outbound posture (global rule §5C, roadmap Phase 1d):
//! - **URL guard**: http/https only, no embedded credentials; the host is
//!   DNS-resolved and EVERY answer must be globally routable — loopback,
//!   private, link-local (incl. the 169.254.169.254 cloud-metadata address),
//!   CGNAT, documentation/test nets, multicast and reserved space are
//!   refused. The first non-blocked address is PINNED on the connection
//!   (reqwest `resolve`), closing the DNS-rebind window between check and
//!   connect.
//! - **Redirects**: followed manually, capped, and EVERY hop re-guarded — a
//!   public page redirecting to a blocked range dies at the hop.
//! - **Caps**: download size, extracted-text size (and the page-supplied
//!   title/URL head fields), search-result count, request and DNS timeouts.
//!   No cookie store, no auth of any kind leaks outbound;
//!   the client carries a plain browser User-Agent (the DDG endpoint blocks
//!   default bot UAs) and nothing else.
//! - **Best-effort by contract**: every failure returns Err(text) which the
//!   tool loop feeds back to the model — a blocked or broken fetch never
//!   fails the turn.

use std::net::IpAddr;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use url::Url;

use crate::providers::ToolSpec;

/// Download cap per fetch: one page of HTML, not a binary dump.
const MAX_DOWNLOAD_BYTES: usize = 2 * 1024 * 1024;
/// Extracted-text cap: matches the file tools' read cap so one tool cannot
/// flood the model's context.
const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Redirect hops per request; every hop is re-guarded.
const MAX_REDIRECTS: u32 = 3;
/// Per-request bound: a hung host must not tie up a tool round forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound for the guard-time DNS resolution: REQUEST_TIMEOUT only covers the
/// HTTP client, and a blackholed authoritative NS would otherwise stall the
/// tool round for the resolver's full OS-default wait, once per redirect hop.
const DNS_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap for the short head fields (title, source URL) echoed before the page
/// body: both come from the page, so a crafted one could otherwise smuggle
/// megabytes past the body cap into the model's context.
const MAX_HEAD_BYTES: usize = 1024;
/// Parse bound for extracted text: html5ever's scope handling is quadratic
/// in nesting depth, so a hostile page (deeply nested divs) can outlast the
/// download cap and wedge the fetch. The bound turns the hang into a clean
/// error; the abandoned parse task runs to completion in the background but
/// can no longer block the tool loop.
const PARSE_TIMEOUT: Duration = Duration::from_secs(10);
/// Search results returned per query.
const MAX_SEARCH_RESULTS: usize = 8;
/// Query length cap: a model-supplied query is percent-encoded into the
/// outbound URL, so an unbounded one could put a large blob on the wire
/// before the backend rejects it (global rule §5C payload bounds).
const MAX_QUERY_CHARS: usize = 512;
/// Keyless search endpoint (user decision 2026-12-07). No stability
/// guarantee: on any failure the tool reports it to the model and the turn
/// continues — the model can fall back to `web_fetch` on a direct URL.
const SEARCH_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
/// The DDG HTML endpoint answers browsers, not bots; a plain UA reads as a
/// scraper failure. No cookies, no auth — identification only.
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

/// Element tags whose subtree is never page content (chrome, media, input).
const STRIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "canvas", "iframe", "object", "embed",
    "form", "button", "input", "select", "textarea", "nav", "header", "footer", "aside", "video",
    "audio",
];

/// The web tool set offered to the model (when the conversation has web
/// tools on). The descriptions steer citation: fetched/searched URLs are the
/// only sources the model may link.
pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "web_search".to_string(),
            description: "Search the web with a query; returns titled results with URLs and \
                          snippets. Cite the result URLs you actually used in your answer — \
                          never invent URLs."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The search query" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "web_fetch".to_string(),
            description: "Fetch a web page and return its readable text (links kept as \
                          markdown). Use after web_search to read a result, or for any \
                          http(s) URL the user or answer names. Cite the page URL — never \
                          invent URLs."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The http(s) page URL to fetch" }
                },
                "required": ["url"]
            }),
        },
    ]
}

/// Executes one web tool call; the returned string is fed back to the model
/// as the tool result (errors included, as text — the loop keeps going).
pub async fn execute(name: &str, arguments: &str) -> Result<String, String> {
    let args: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    match name {
        "web_search" => search(&args).await,
        "web_fetch" => fetch(&args).await,
        other => Err(format!("unknown tool: {other}")),
    }
}

// ---------------------------------------------------------------------------
// Outbound URL guard
// ---------------------------------------------------------------------------

/// A guard pass: the URL plus the address the connection MUST go to.
struct Guarded {
    url: Url,
    /// `(host, socket-addr)` for the client's DNS pin; None when the host is
    /// already an IP literal (nothing to pin).
    pin: Option<(String, std::net::SocketAddr)>,
}

/// True for every address a web tool must not connect to: loopback,
/// private, link-local (incl. the 169.254.169.254 cloud-metadata address),
/// CGNAT, documentation/test nets, multicast and reserved space.
/// `IpAddr::is_global` would express this in one call but is still
/// unstable (rust-lang#27709), so the ranges are spelled out — explicit is
/// also what a security review can audit. The v6 branch adds the forms
/// that smuggle a v4 address past the v4 predicates (mapped, 6to4, NAT64).
fn ip_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => ip_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return ip_blocked_v4(mapped);
            }
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local (ULA)
                || s[0] == 0x2002 // 2002::/16 6to4 — embeds a v4
                || (s[0] == 0x0064 && s[1] == 0xff9b) // 64:ff9b::/96 NAT64 — embeds a v4
                || s[0] == 0x0100 // 100::/64 discard-only
                || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 documentation
                || (s[0] == 0x2001 && s[1] == 0x0000) // 2001::/32 Teredo — obfuscated v4
                || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
        }
    }
}

fn ip_blocked_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || o[0] == 0 // 0.0.0.0/8 "this host on this network"
        || o[0] >= 224 // 224.0.0.0/4 multicast + 240.0.0.0/4 reserved
        || (o[0] == 100 && (o[1] & 0xc0) == 0x40) // 100.64.0.0/10 CGNAT (RFC 6598)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF protocol assignments
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // 192.0.2.0/24 TEST-NET-1
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // 198.51.100.0/24 TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // 203.0.113.0/24 TEST-NET-3
}

/// Guards one URL: scheme, credentials, host resolution and the IP rule.
/// Used for the initial request AND every redirect hop.
async fn guard_url(url: &Url) -> Result<Guarded, String> {
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!("scheme '{other}' is not allowed (http/https only)"));
        }
    }
    // Embedded credentials would leak into the outbound request (and into
    // error strings); no legitimate page fetch needs them.
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with embedded credentials are not allowed".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip_blocked(ip) {
            return Err(format!("host {host} is in a blocked address range"));
        }
        return Ok(Guarded {
            url: url.clone(),
            pin: None,
        });
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let resolved = tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| format!("resolving {host} exceeded {}s", DNS_TIMEOUT.as_secs()))?
        .map_err(|e| format!("cannot resolve {host}: {e}"))?;
    let addrs: Vec<IpAddr> = resolved.map(|sa| sa.ip()).collect();
    // Pick the FIRST non-blocked answer and pin it: a DNS response mixing
    // public and private addresses must not let the connection land on the
    // private one, and a name resolving ONLY to blocked space is refused.
    let ip = addrs
        .iter()
        .copied()
        .find(|ip| !ip_blocked(*ip))
        .ok_or_else(|| format!("host {host} resolves only to blocked address ranges"))?;
    // The pin carries the port too: reqwest's resolve() takes a SocketAddr.
    let socket = std::net::SocketAddr::new(ip, port);
    Ok(Guarded {
        url: url.clone(),
        pin: Some((host.to_string(), socket)),
    })
}

/// Guards a raw model-supplied URL string.
async fn guard(raw: &str) -> Result<Guarded, String> {
    let url = Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    guard_url(&url).await
}

/// The fetch client for one guarded URL: pinned DNS, no automatic redirects
/// (the manual loop re-guards every hop), no cookie store, timeout bound.
fn client_for(g: &Guarded) -> Result<reqwest::Client, String> {
    // No cookie store: the `cookies` feature is not enabled, so the client
    // never persists or sends cookies — outbound carries identification
    // (UA) and nothing else.
    let mut builder = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT);
    if let Some((host, addr)) = &g.pin {
        builder = builder.resolve(host, *addr);
    }
    builder.build().map_err(|e| format!("http client: {e}"))
}

/// Reads a response body with a hard size cap. A hostile or broken page must
/// not force a large allocation before the cap fires, so the stream is
/// drained chunk by chunk and refused the moment it would exceed `cap`.
/// Shared by fetch() and search() so the cap logic lives in one place.
pub(crate) async fn read_capped_stream(
    resp: reqwest::Response,
    cap: usize,
    ctx: &str,
) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("{ctx} read failed: {e}"))?;
        if buf.len() + chunk.len() > cap {
            return Err(format!("{ctx} exceeds the {cap} byte download cap"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Response types that are never "a page": reading them as text produces
/// garbage in the model's context, so the tool refuses them.
fn is_binary_content_type(value: &str) -> bool {
    let mime = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    mime.starts_with("image/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/")
        || mime.starts_with("font/")
        || matches!(
            mime.as_str(),
            "application/pdf" | "application/zip" | "application/gzip" | "application/octet-stream"
        )
}

// ---------------------------------------------------------------------------
// web_fetch
// ---------------------------------------------------------------------------

async fn fetch(args: &Value) -> Result<String, String> {
    let raw = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or invalid 'url' argument".to_string())?;
    let mut guarded = guard(raw).await?;
    let mut hops = 0u32;
    loop {
        let client = client_for(&guarded)?;
        let resp = client
            .get(guarded.url.clone())
            .send()
            .await
            .map_err(|e| format!("fetch failed: {e}"))?;
        let status = resp.status();
        if status.is_redirection() {
            let Some(loc) = resp.headers().get(reqwest::header::LOCATION) else {
                return Err(format!("redirect with no Location header ({status})"));
            };
            let loc = loc
                .to_str()
                .map_err(|_| "redirect Location is not valid UTF-8".to_string())?;
            let next = guarded
                .url
                .join(loc)
                .map_err(|e| format!("cannot resolve redirect target: {e}"))?;
            if hops >= MAX_REDIRECTS {
                return Err(format!("too many redirects (>{MAX_REDIRECTS})"));
            }
            hops += 1;
            guarded = guard_url(&next).await?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("page returned {status}"));
        }
        if let Some(ct) = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            && is_binary_content_type(ct)
        {
            return Err(format!("page is not text ({ct})"));
        }
        let buf = read_capped_stream(resp, MAX_DOWNLOAD_BYTES, "page").await?;
        let html = String::from_utf8_lossy(&buf).into_owned();
        let parsed = tokio::time::timeout(
            PARSE_TIMEOUT,
            tokio::task::spawn_blocking(move || extract(&html)),
        )
        .await
        .map_err(|_| {
            format!(
                "page too complex: parsing exceeded {}s",
                PARSE_TIMEOUT.as_secs()
            )
        })?;
        let (title, text) = parsed.map_err(|e| format!("page parse task failed: {e}"))??;
        // Byte-based cap matching the file tools' read cap: a char-based cap
        // would let a multibyte (CJK/emoji) page push up to 4x the bytes into
        // the model's context. Whole chars only — never split one.
        let (capped, text_truncated) = cap_utf8(&text, MAX_TEXT_BYTES);
        // The head fields are page-supplied too (a crafted <title> or an
        // oversized URL must not smuggle megabytes past the body cap), so
        // they get the same char-safe bound.
        let source = cap_utf8(guarded.url.as_str(), MAX_HEAD_BYTES).0;
        let title = cap_utf8(&title, MAX_HEAD_BYTES).0;
        let mut out = format!("Source: {source}\n");
        if !title.is_empty() {
            out.push_str(&format!("Title: {title}\n"));
        }
        out.push('\n');
        out.push_str(&capped);
        if text_truncated {
            out.push_str(&format!("\n[truncated at {MAX_TEXT_BYTES} bytes]"));
        }
        return Ok(out);
    }
}

/// Cuts `s` down to at most `cap` bytes without splitting a UTF-8 char.
/// Returns the capped string and whether anything was dropped.
fn cap_utf8(s: &str, cap: usize) -> (String, bool) {
    let mut out = String::new();
    let mut used = 0usize;
    let mut truncated = false;
    for ch in s.chars() {
        let n = ch.len_utf8();
        if used + n > cap {
            truncated = true;
            break;
        }
        used += n;
        out.push(ch);
    }
    (out, truncated)
}

// ---------------------------------------------------------------------------
// Page extraction (scraper DOM → markdown-ish text)
// ---------------------------------------------------------------------------

/// Tags that never have children; the nesting scan must not count them.
const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Linear scan of the maximum element nesting depth in the raw markup.
///
/// The html5ever/scraper pipeline is not safe against extreme nesting
/// (quadratic scope handling in the parser, stack recursion in the drop),
/// so pathological pages are refused BEFORE parsing instead of being fed to
/// a pipeline that could hang or abort the process. Approximate by design:
/// a false rejection is harmless, a false accept is what matters, and this
/// errs strict (e.g. a `<` inside a CDATA section or script body).
fn max_nesting_depth(html: &str) -> usize {
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut max = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Comment: skip to the real "-->" terminator (a first '>' inside the
        // comment would otherwise end the skip early and miscount tags).
        if bytes[i..].starts_with(b"<!--") {
            match html[i + 4..].find("-->") {
                Some(rel) => i = i + 4 + rel + 3,
                None => break,
            }
            continue;
        }
        let closing = i + 1 < bytes.len() && bytes[i + 1] == b'/';
        let mut j = i + 1 + usize::from(closing);
        if j >= bytes.len() || !bytes[j].is_ascii_alphabetic() {
            // Not a tag: plain text (e.g. "5 < 10") — stay a text scan.
            i += 1;
            continue;
        }
        while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let name = html[i + 1 + usize::from(closing)..j].to_ascii_lowercase();
        // script/style bodies are raw text: inline JS like `i<n` would
        // otherwise inflate the depth. Skip open tag + body + close tag.
        if !closing && (name == "script" || name == "style") {
            let close = format!("</{name}");
            match html[j..].to_ascii_lowercase().find(&close) {
                Some(rel) => {
                    i = j + rel + close.len();
                    continue;
                }
                None => break,
            }
        }
        // Advance to the tag end, skipping quoted attribute values.
        i = j;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let c = bytes[i];
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == b'"' || c == b'\'' => quote = Some(c),
                None if c == b'>' => break,
                None => {}
            }
            i += 1;
        }
        i += 1;
        if closing {
            depth = depth.saturating_sub(1);
        } else if !VOID_TAGS.contains(&name.as_str()) {
            depth += 1;
            max = max.max(depth);
        }
    }
    max
}

/// Extracts `(title, text)` from a page: structure kept as lightweight
/// markdown (headings, lists, links, fenced code), chrome stripped.
fn extract(html: &str) -> Result<(String, String), String> {
    use scraper::{Html, Selector};

    if max_nesting_depth(html) > MAX_NESTING_DEPTH {
        return Err(format!(
            "page too complex: nesting exceeds {MAX_NESTING_DEPTH} levels"
        ));
    }
    let doc = Html::parse_document(html);
    let title = Selector::parse("title").map_err(|e| format!("title selector: {e}"))?;
    let title = doc
        .select(&title)
        .next()
        .map(|el| el.text().collect::<String>().trim().to_string())
        .unwrap_or_default();

    let mut out = String::new();
    // root_element() is an ElementRef, which derefs to the tree's NodeRef —
    // the walker starts one level in so the <html> node itself is skipped.
    walk(&doc.root_element(), &mut out, 0);
    // Collapse runs of blank lines the walker leaves between blocks.
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    Ok((title, out.trim().to_string()))
}

/// Heading level of an `h1`..`h6` tag, None for anything else. (A string
/// range pattern would read nicer but is not stable on this toolchain.)
fn heading_level(tag: &str) -> Option<usize> {
    match tag {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

/// Concatenates all descendant text WITHOUT whitespace collapsing — for
/// `<pre>` blocks, where the layout IS the content. Iterative (explicit
/// stack): a hostile page can nest thousands of elements deep and recursion
/// would overflow the thread stack (which aborts the process).
fn collect_text(node: &ego_tree::NodeRef<'_, scraper::Node>, out: &mut String) {
    let mut stack: Vec<ego_tree::NodeRef<'_, scraper::Node>> = vec![*node];
    while let Some(cur) = stack.pop() {
        if let scraper::Node::Text(t) = cur.value() {
            out.push_str(t);
        }
        stack.extend(cur.children());
    }
}

/// Pushes inline content, keeping exactly one space of separation from
/// preceding text (block markers like "- " or "# " carry their own spacing,
/// and collapsed text nodes lose their trailing space).
fn push_inline(out: &mut String, s: &str) {
    if s.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str(s);
}

/// Refusal bound for raw nesting depth (see [`max_nesting_depth`]): real
/// pages nest far below this; anything above is refused before parsing.
const MAX_NESTING_DEPTH: usize = 200;

/// Recursion-depth bound for the DOM walk: defense in depth below the
/// nesting refusal — beyond the bound the subtree is flattened by the
/// iterative text collector instead of recursing.
const MAX_WALK_DEPTH: usize = 512;

/// Recursive DOM walk. `depth` tracks list nesting for indentation.
fn walk(node: &ego_tree::NodeRef<'_, scraper::Node>, out: &mut String, depth: usize) {
    use scraper::Node;

    if depth > MAX_WALK_DEPTH {
        collect_text(node, out);
        return;
    }

    match node.value() {
        Node::Text(t) => {
            let collapsed = t.split_whitespace().collect::<Vec<_>>().join(" ");
            push_inline(out, &collapsed);
        }
        Node::Element(el) => {
            let tag = el.name();
            if STRIP_TAGS.contains(&tag) {
                return;
            }
            if let Some(level) = heading_level(tag) {
                out.push('\n');
                for _ in 0..level {
                    out.push('#');
                }
                out.push(' ');
                for child in node.children() {
                    walk(&child, out, depth);
                }
                out.push_str("\n\n");
                return;
            }
            match tag {
                "p" => {
                    out.push('\n');
                    for child in node.children() {
                        walk(&child, out, depth);
                    }
                    out.push_str("\n\n");
                }
                "li" => {
                    out.push_str(&"  ".repeat(depth));
                    out.push_str("- ");
                    for child in node.children() {
                        walk(&child, out, depth);
                    }
                    out.push('\n');
                }
                "ul" | "ol" => {
                    out.push('\n');
                    for child in node.children() {
                        walk(&child, out, depth + 1);
                    }
                    out.push('\n');
                }
                "pre" => {
                    let mut code = String::new();
                    collect_text(node, &mut code);
                    out.push_str("\n```\n");
                    out.push_str(code.trim_end());
                    out.push_str("\n```\n\n");
                }
                "blockquote" => {
                    out.push('\n');
                    for child in node.children() {
                        walk(&child, out, depth);
                    }
                    out.push_str("\n\n");
                }
                "hr" => out.push_str("\n---\n\n"),
                "br" => out.push('\n'),
                "a" => {
                    // Links become markdown only with a usable href;
                    // javascript:/data: hrefs are tracker or injection bait.
                    let href = el.attr("href").unwrap_or_default();
                    let usable = href.starts_with("http://") || href.starts_with("https://");
                    let text: String = {
                        let mut s = String::new();
                        for child in node.children() {
                            walk(&child, &mut s, depth);
                        }
                        s.trim().to_string()
                    };
                    if usable && !text.is_empty() {
                        push_inline(out, &format!("[{text}]({href})"));
                    } else {
                        push_inline(out, &text);
                    }
                }
                "img" => {
                    // Alt text is the accessible content; the image binary
                    // itself never enters the model's context.
                    let alt = el.attr("alt").unwrap_or_default().trim();
                    if !alt.is_empty() {
                        push_inline(out, &format!("[image: {alt}]"));
                    }
                }
                "td" | "th" => {
                    out.push_str(" | ");
                    for child in node.children() {
                        walk(&child, out, depth);
                    }
                }
                "tr" => {
                    for child in node.children() {
                        walk(&child, out, depth);
                    }
                    out.push('\n');
                }
                // Inline tags and containers (div/section/article/main/
                // body/table...) are both transparent: recurse, keep text.
                _ => {
                    for child in node.children() {
                        walk(&child, out, depth);
                    }
                }
            }
        }
        Node::Document | Node::Fragment => {
            for child in node.children() {
                walk(&child, out, depth);
            }
        }
        Node::Doctype(_) | Node::Comment(_) | Node::ProcessingInstruction(_) => {}
    }
}

// ---------------------------------------------------------------------------
// web_search (keyless DuckDuckGo HTML endpoint)
// ---------------------------------------------------------------------------

/// One parsed search result.
pub(crate) struct SearchResult {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) snippet: String,
}

/// The model's search text, checked: present, not empty, within the cap.
pub(crate) fn query_arg(args: &Value) -> Result<&str, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or invalid 'query' argument".to_string())?
        .trim();
    if query.is_empty() {
        return Err("query must not be empty".to_string());
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(format!("query exceeds the {MAX_QUERY_CHARS} character cap"));
    }
    Ok(query)
}

/// Numbered result list as the model reads it.
pub(crate) fn format_results(results: &[SearchResult]) -> String {
    let mut out = String::new();
    for (i, r) in results.iter().enumerate() {
        out.push_str(&format!("{}.\n   {}\n", i + 1, r.url));
        out.push_str(&format!("   {}\n", r.title));
        if !r.snippet.is_empty() {
            out.push_str(&format!("   {}\n", r.snippet));
        }
        out.push('\n');
    }
    out.push_str("Cite the URLs above when you use these results.");
    out
}

async fn search(args: &Value) -> Result<String, String> {
    let query = query_arg(args)?;
    Ok(format_results(&duckduckgo(query).await?))
}

/// The keyless DuckDuckGo search; an error when nothing parseable came back.
pub(crate) async fn duckduckgo(query: &str) -> Result<Vec<SearchResult>, String> {
    // The endpoint itself goes through the same guard as fetched pages.
    let endpoint = Url::parse(SEARCH_ENDPOINT).map_err(|e| format!("endpoint URL: {e}"))?;
    let guarded = guard_url(&endpoint).await?;
    let client = client_for(&guarded)?;
    let resp = client
        .get(guarded.url)
        .query(&[("q", query)])
        .send()
        .await
        .map_err(|e| format!("search request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("search backend returned {status}"));
    }
    let buf = read_capped_stream(resp, MAX_DOWNLOAD_BYTES, "search response").await?;
    let html = String::from_utf8_lossy(&buf).into_owned();
    let results = parse_search_html(&html)?;
    if results.is_empty() {
        // No parseable results: either a genuinely empty query or the
        // backend answered with an anomaly/challenge page. Say so plainly —
        // the model can retry or fetch a direct URL instead.
        return Err(
            "search backend returned no results (empty query or rate-limited/challenge page); \
             retry, or use web_fetch with a direct URL"
                .to_string(),
        );
    }
    Ok(results)
}

/// Parses DDG's HTML result list into `(title, url, snippet)` rows. Kept
/// separate from the network call so the parsing is unit-testable offline.
fn parse_search_html(html: &str) -> Result<Vec<SearchResult>, String> {
    use scraper::{Html, Selector};

    let doc = Html::parse_document(html);
    let card = Selector::parse("div.result").map_err(|e| format!("selector: {e}"))?;
    let title_sel = Selector::parse("a.result__a").map_err(|e| format!("selector: {e}"))?;
    let snip_sel = Selector::parse(".result__snippet").map_err(|e| format!("selector: {e}"))?;

    let mut results: Vec<SearchResult> = Vec::new();
    let mut seen_urls: Vec<String> = Vec::new();
    for card_el in doc.select(&card) {
        if results.len() >= MAX_SEARCH_RESULTS {
            break;
        }
        let Some(title_el) = card_el.select(&title_sel).next() else {
            continue;
        };
        let Some(raw_href) = title_el.attr("href") else {
            continue;
        };
        let url = decode_ddg_href(raw_href);
        // DDG repeats some URLs across cards; keep the first occurrence.
        if url.is_empty() || seen_urls.contains(&url) {
            continue;
        }
        let title = title_el.text().collect::<String>().trim().to_string();
        let snippet = card_el
            .select(&snip_sel)
            .next()
            .map(|el| {
                el.text()
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        seen_urls.push(url.clone());
        results.push(SearchResult {
            title,
            url,
            snippet,
        });
    }
    Ok(results)
}

/// DDG wraps result links in its own redirector
/// (`//duckduckgo.com/l/?uddg=<pct-encoded>&rut=...`); unwrap to the real
/// URL, else fall back to the raw href (made absolute if relative).
fn decode_ddg_href(raw: &str) -> String {
    let absolute = if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_string()
    };
    if let Ok(parsed) = Url::parse(&absolute) {
        let is_ddg_redirect = parsed.host_str() == Some("duckduckgo.com");
        if is_ddg_redirect {
            for (key, value) in parsed.query_pairs() {
                if key == "uddg" {
                    let decoded = value.into_owned();
                    // Only trust the unwrapped URL through the same guard
                    // posture: http(s), no credentials.
                    if decoded.starts_with("http://") || decoded.starts_with("https://") {
                        return decoded;
                    }
                }
            }
        } else if parsed.scheme() == "http" || parsed.scheme() == "https" {
            return absolute;
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// open_external_url (citation chips)
// ---------------------------------------------------------------------------

/// Opens a URL in the user's default browser after the SAME guard a fetch
/// gets: http/https only, no embedded credentials, no blocked address range.
/// Handing a URL to the desktop environment can block on a slow session bus,
/// so the open runs off the async runtime.
#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), String> {
    let guarded = guard(&url).await?;
    let target = guarded.url.to_string();
    tokio::task::spawn_blocking(move || open::that(&target))
        .await
        .map_err(|e| format!("open task failed: {e}"))?
        .map_err(|e| format!("could not open the URL: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- IP guard ------------------------------------------------------------

    /// The guard is the only thing between a model and the local network /
    /// cloud metadata: pin the blocked ranges and the allowed ones.
    #[test]
    fn blocked_address_ranges() {
        let blocked = [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254", // cloud metadata
            "100.64.0.1",      // CGNAT
            "192.0.2.1",       // documentation
            "198.51.100.1",
            "203.0.113.1",
            "0.0.0.0",
            "224.0.0.1", // multicast
            "240.0.0.1", // reserved
            "::1",       // v6 loopback
            "fe80::1",   // v6 link-local
            "fc00::1",   // v6 unique-local
            "fd12:3456::1",
            "::ffff:127.0.0.1", // v4-mapped loopback
            "::ffff:10.0.0.1",  // v4-mapped private
            "2002:7f00:0001::", // 6to4 carrying 127.0.0.1
            "2001:db8::1",      // v6 documentation
            "2001::1",          // Teredo prefix
            "fec0::1",          // v6 site-local (deprecated)
        ];
        for ip in blocked {
            let parsed = ip.parse::<IpAddr>().unwrap();
            assert!(ip_blocked(parsed), "{ip} must be blocked");
        }
    }

    #[test]
    fn public_addresses_are_allowed() {
        let allowed = [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700::1111",
            "2001:4860:4860::8888",
        ];
        for ip in allowed {
            let parsed = ip.parse::<IpAddr>().unwrap();
            assert!(!ip_blocked(parsed), "{ip} must be allowed");
        }
    }

    // -- URL guard (sync part: scheme + credentials) --------------------------

    #[test]
    fn scheme_and_credential_gates() {
        // The async resolve step is not exercised here; guard_url's sync
        // checks run first, so these reject before any DNS.
        let rt = tokio::runtime::Runtime::new().unwrap();
        for bad in [
            "ftp://example.com/file",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:pass@example.com/",
        ] {
            let url = Url::parse(bad).unwrap();
            assert!(
                rt.block_on(guard_url(&url)).is_err(),
                "{bad} must be rejected"
            );
        }
        // A public host passes the sync gates (DNS may still fail offline —
        // that is an Err too, so only assert the rejected-kind behaviour).
        let url = Url::parse("http://127.0.0.1/").unwrap();
        assert!(rt.block_on(guard_url(&url)).is_err());
    }

    // -- DDG href decoding ----------------------------------------------------

    #[test]
    fn ddg_redirector_unwraps_to_the_real_url() {
        let wrapped = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fpage&rut=abc";
        assert_eq!(decode_ddg_href(wrapped), "https://example.com/page");
        // A plain result link passes through unchanged.
        assert_eq!(
            decode_ddg_href("https://example.com/direct"),
            "https://example.com/direct"
        );
        // Non-http schemes and junk unwrap to nothing (never trusted).
        assert_eq!(decode_ddg_href("javascript:alert(1)"), "");
        assert_eq!(
            decode_ddg_href("//duckduckgo.com/l/?uddg=ftp%3A%2F%2Fx"),
            ""
        );
    }

    // -- DDG result parsing ---------------------------------------------------

    #[test]
    fn search_html_parses_titles_urls_and_snippets() {
        let html = r##"
        <html><body>
        <div class="result">
          <h2 class="result__title"><a rel="nofollow" class="result__a"
            href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fone&rut=1">One</a></h2>
          <a class="result__snippet" href="#">First   result snippet</a>
        </div>
        <div class="result">
          <h2 class="result__title"><a class="result__a" href="https://example.org/two">Two</a></h2>
          <a class="result__snippet" href="#">Second snippet</a>
        </div>
        <div class="result">
          <h2 class="result__title"><a class="result__a" href="https://example.com/one">One again</a></h2>
          <a class="result__snippet" href="#">Duplicate URL, dropped</a>
        </div>
        </body></html>"##;
        let results = parse_search_html(html).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "One");
        assert_eq!(results[0].url, "https://example.com/one");
        assert_eq!(results[0].snippet, "First result snippet");
        assert_eq!(results[1].url, "https://example.org/two");
    }

    #[test]
    fn deep_nesting_is_refused_before_parsing() {
        // The parser and the DOM drop both recurse per nesting level, so a
        // pathological page must be refused by the linear pre-scan before it
        // ever reaches them — otherwise a hostile fetch could hang or abort
        // the process (stack overflow).
        let deep = nested_html(10_000);
        let err = extract(&deep).unwrap_err();
        assert!(err.contains("too complex"), "{err}");
        // Under the refusal bound the walker still handles deep input.
        let (_t, text) = extract(&nested_html(150)).unwrap();
        assert!(text.contains("deep"));
    }

    fn nested_html(depth: usize) -> String {
        let mut html = String::with_capacity(depth * 12 + 64);
        html.push_str("<html><body>");
        for _ in 0..depth {
            html.push_str("<div>");
        }
        html.push_str("deep");
        for _ in 0..depth {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        html
    }

    #[test]
    fn nesting_scan_ignores_text_voids_and_attributes() {
        // Bare `<` in text must not count as a tag start ("5 < 10").
        assert_eq!(max_nesting_depth("a < b and 5 < 10 > 3"), 0);
        // Void elements never open a level.
        assert_eq!(max_nesting_depth("<br><img src=x><hr>"), 0);
        // Plain nesting counts, closing tags unwind.
        assert_eq!(
            max_nesting_depth("<html><body><div><section><p>hi</p></section></div></body></html>"),
            5
        );
        // A `<` inside a quoted attribute value is not a tag.
        assert_eq!(max_nesting_depth("<div title=\"<b>\">x</div>"), 1);
        // Comments are skipped to their real terminator.
        assert_eq!(max_nesting_depth("<!-- <div><div> --><span>ok</span>"), 1);
        // Raw-text bodies (inline JS with bare `<`) must not inflate depth.
        assert_eq!(
            max_nesting_depth("<div><script>if (a<b&&c) {}</script></div>"),
            1
        );
    }

    #[test]
    fn challenge_page_yields_no_results() {
        // An anomaly/challenge page has no result cards: the caller turns
        // "empty" into a plain retry hint for the model.
        let results = parse_search_html("<html><body>anomaly-modal</body></html>").unwrap();
        assert!(results.is_empty());
    }

    // -- page extraction ------------------------------------------------------

    #[test]
    fn extraction_keeps_structure_and_strips_chrome() {
        let html = r##"
        <html><head><title>Test Page</title>
        <style>body{color:red}</style><script>var x = 1;</script></head>
        <body>
          <nav><a href="/home">Home</a><a href="/about">About</a></nav>
          <header><h1>Site chrome</h1></header>
          <main>
            <h1>Real Heading</h1>
            <p>First paragraph with a <a href="https://ex.com/a">link</a> inside.</p>
            <ul><li>alpha</li><li>beta</li></ul>
            <pre><code>fn main() {}</code></pre>
            <p>unsafe href: <a href="javascript:void(0)">bad link</a> stays text.</p>
          </main>
          <footer><p>copyright</p></footer>
        </body></html>"##;
        let (title, text) = extract(html).unwrap();
        assert_eq!(title, "Test Page");
        assert!(text.contains("# Real Heading"));
        assert!(text.contains("First paragraph with a [link](https://ex.com/a) inside."));
        assert!(text.contains("- alpha"));
        assert!(text.contains("- beta"));
        assert!(text.contains("fn main() {}"));
        // chrome stripped
        assert!(!text.contains("Site chrome"));
        assert!(!text.contains("copyright"));
        assert!(!text.contains("var x"));
        // javascript: href demoted to plain text — the href payload itself
        // must never reach the output.
        assert!(text.contains("bad link"));
        assert!(!text.contains("void"));
    }

    #[test]
    fn tables_keep_their_cells() {
        let html = r##"<html><head><title>T</title></head><body><main>
          <table>
            <thead><tr><th>Model</th><th>Price</th></tr></thead>
            <tbody>
              <tr><td>Small</td><td>3 <a href="https://ex.com/p">USD</a></td></tr>
              <tr><td>Large</td><td>15 USD</td></tr>
            </tbody>
          </table>
        </main></body></html>"##;
        let (_, text) = extract(html).unwrap();
        let rows: Vec<&str> = text.lines().filter(|l| l.contains('|')).collect();
        assert_eq!(rows.len(), 3, "{text}");
        assert!(rows[0].contains("Model") && rows[0].contains("Price"));
        assert!(rows[1].contains("Small") && rows[1].contains("[USD](https://ex.com/p)"));
        assert!(rows[2].contains("Large") && rows[2].contains("15 USD"));
    }

    // -- live smoke (opt-in, NOT part of the default suite) -------------------

    /// Exercises the real network path end to end: guard → DNS pin → TLS →
    /// capped read → extraction. Skipped by `cargo test`; run explicitly with
    /// `cargo test --lib web_live -- --ignored` when the network is up.
    #[test]
    #[ignore]
    fn web_live_fetch_example_com() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let args = serde_json::json!({ "url": "https://example.com/" });
        let out = rt
            .block_on(fetch(&args))
            .expect("fetching a public page must succeed");
        assert!(out.contains("Source: https://example.com/"));
        assert!(out.contains("Example Domain"));
    }

    /// The search endpoint has no stability guarantee (see module doc). The
    /// test asserts the CONTRACT, not a result count: either real results
    /// come back, or the tool degrades to the retry/fetch hint — it must
    /// never panic or hang. Run with `cargo test --lib web_live -- --ignored`.
    #[test]
    #[ignore]
    fn web_live_search_degrades_gracefully() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let args = serde_json::json!({ "query": "rust programming" });
        match rt.block_on(search(&args)) {
            Ok(out) => {
                assert!(out.contains("Cite the URLs above"));
                assert!(out.contains("http"));
            }
            Err(e) => {
                // The graceful-degradation path: a clear, actionable message.
                assert!(e.contains("no results") || e.contains("search backend"));
            }
        }
    }

    #[test]
    fn cap_utf8_never_splits_a_char() {
        // Exactly at the cap: nothing dropped.
        let (out, truncated) = cap_utf8("abc", 3);
        assert_eq!(out, "abc");
        assert!(!truncated);
        // A multibyte char straddling the cap is dropped whole, never split:
        // 'ä' is 2 bytes, cap 3 keeps "ab" and drops it.
        let (out, truncated) = cap_utf8("abä", 3);
        assert_eq!(out, "ab");
        assert!(truncated);
        // Byte-for-byte: a CJK run is cut at a char boundary ('世' is 3
        // bytes; cap 5 keeps one and drops the second whole).
        let (out, truncated) = cap_utf8("世世世", 5);
        assert_eq!(out, "世");
        assert!(truncated);
        assert!(out.len() <= 5);
    }
}
