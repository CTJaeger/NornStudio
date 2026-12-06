//! Minimal server-sent-events line splitter.
//!
//! Feeds raw byte chunks from an HTTP stream and yields complete `data:`
//! payloads. Deliberately tiny: all three backends speak the same SSE
//! framing but different JSON bodies, so only the framing is shared.
//!
//! Correctness notes (review 2026-12-05):
//! - The buffer is raw **bytes**, decoded per *complete* line. Decoding per
//!   chunk would corrupt multi-byte UTF-8 characters split across chunk
//!   boundaries (German umlauts, CJK) — a complete line never splits a rune.
//! - A single SSE line is capped at 1 MiB; a backend streaming more without
//!   a newline is treated as misbehaving and the stream errors out instead
//!   of growing memory without bound.
//! - The buffer is drained once per `push` (index scan, no per-line `drain`),
//!   so parsing stays O(n) overall.

/// Cap for one SSE line (payloads are JSON events; 1 MiB is generous).
const MAX_LINE: usize = 1 << 20;

/// Accumulates partial lines across chunks and emits complete data payloads.
pub struct SseReader {
    buf: Vec<u8>,
    pending: Option<String>,
}

impl SseReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            pending: None,
        }
    }

    /// Feeds one chunk; returns every complete `data:` payload in order.
    ///
    /// Incomplete trailing lines stay buffered until the next chunk. SSE
    /// comment lines (`:` prefix) and empty lines are skipped; a payload may
    /// span multiple lines per the spec, which is folded with newlines.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        // `consumed` marks the start of the not-yet-processed (possibly
        // incomplete) trailing line; complete lines are processed in place.
        let mut consumed = 0usize;

        while let Some(rel) = self.buf[consumed..].iter().position(|&b| b == b'\n') {
            let pos = consumed + rel;
            if pos - consumed > MAX_LINE {
                return Err(format!("SSE line exceeds {MAX_LINE} bytes"));
            }
            // Complete line: every byte of a multi-byte character inside it
            // is present, so decoding here is lossless.
            let line = String::from_utf8_lossy(&self.buf[consumed..pos])
                .trim_end_matches('\r')
                .to_string();
            consumed = pos + 1;

            if line.is_empty() {
                // Event boundary: flush a multi-line payload if any.
                if let Some(payload) = self.pending.take() {
                    out.push(payload);
                }
                continue;
            }
            if line.starts_with(':') {
                continue; // comment line (incl. keep-alives), ignore
            }
            if let Some(data) = line.strip_prefix("data:") {
                let data = data.trim_start();
                self.pending = Some(match self.pending.take() {
                    Some(prev) => format!("{prev}\n{data}"),
                    None => data.to_string(),
                });
            }
            // Other fields (event:, id:, retry:) are not needed.
        }

        // Bound the incomplete tail too: a stream that never sends a newline
        // must not grow the buffer without limit.
        if self.buf.len() - consumed > MAX_LINE {
            return Err(format!("SSE line exceeds {MAX_LINE} bytes"));
        }
        self.buf.drain(..consumed);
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
        assert_eq!(
            payloads,
            vec!["{\"a\":1}".to_string(), "[DONE]".to_string()]
        );
    }

    #[test]
    fn keeps_partial_line_buffered() {
        let mut r = SseReader::new();
        assert!(r.push(b"data: {\"partial\"").unwrap().is_empty());
        let payloads = r.push(b":1}\n\n").unwrap();
        assert_eq!(payloads, vec!["{\"partial\":1}".to_string()]);
    }

    #[test]
    fn multi_byte_utf8_split_across_chunks_survives() {
        let mut r = SseReader::new();
        // "ä" is 0xC3 0xA4 in UTF-8; split exactly between its bytes.
        let full = "data: {\"t\":\"ä€ü\"}\n\n".as_bytes();
        let split = full.iter().position(|&b| b == 0xa4).unwrap();
        let payloads = r.push(&full[..split]).unwrap();
        assert!(payloads.is_empty());
        let payloads = r.push(&full[split..]).unwrap();
        assert_eq!(payloads, vec!["{\"t\":\"ä€ü\"}".to_string()]);
    }

    #[test]
    fn rejects_runaway_lines() {
        let mut r = SseReader::new();
        let huge = vec![b'x'; MAX_LINE + 1];
        assert!(r.push(&huge).is_err());
    }
}
