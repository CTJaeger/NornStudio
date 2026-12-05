//! Minimal server-sent-events line splitter.
//!
//! Feeds raw byte chunks from an HTTP stream and yields complete `data:`
//! payloads. Deliberately tiny: all three backends speak the same SSE
//! framing but different JSON bodies, so only the framing is shared.

/// Accumulates partial lines across chunks and emits complete data payloads.
pub struct SseReader {
    buf: String,
}

impl SseReader {
    pub fn new() -> Self {
        Self { buf: String::new() }
    }

    /// Feeds one chunk; returns every complete `data:` payload in order.
    ///
    /// Incomplete trailing lines stay buffered until the next chunk. SSE
    /// comment lines (`:` prefix) and empty lines are skipped; a payload may
    /// span multiple lines per the spec, which is folded with newlines.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, String> {
        self.buf.push_str(
            &String::from_utf8_lossy(chunk),
        );
        let mut out = Vec::new();
        let mut pending: Option<String> = None;

        // Process complete lines only; keep the tail for the next chunk.
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_string();
            self.buf.drain(..pos + 1);

            if line.is_empty() {
                // Event boundary: flush a multi-line payload if any.
                if let Some(payload) = pending.take() {
                    out.push(payload);
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix(':') {
                let _ = rest; // comment line, ignore
                continue;
            }
            if let Some(data) = line.strip_prefix("data:") {
                let data = data.trim_start();
                pending = Some(match pending {
                    Some(prev) => format!("{prev}\n{data}"),
                    None => data.to_string(),
                });
            }
            // Other fields (event:, id:, retry:) are not needed.
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_complete_data_lines() {
        let mut r = SseReader::new();
        let payloads = r.push(b"data: {\"a\":1}\n\ndata: [DONE]\n\n").unwrap();
        assert_eq!(payloads, vec!["{\"a\":1}".to_string(), "[DONE]".to_string()]);
    }

    #[test]
    fn keeps_partial_line_buffered() {
        let mut r = SseReader::new();
        assert!(r.push(b"data: {\"partial\"").unwrap().is_empty());
        let payloads = r.push(b":1}\n\n").unwrap();
        assert_eq!(payloads, vec!["{\"partial\":1}".to_string()]);
    }
}