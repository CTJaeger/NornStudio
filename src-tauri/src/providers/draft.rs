//! Live progress of what a model is producing before it becomes visible:
//! tool-call arguments still streaming in, and reasoning text. Fragments
//! arrive per token, so they are batched before they cross to the UI.

use std::time::{Duration, Instant};

use super::ChatEvent;

/// Minimum spacing of two progress events.
const FLUSH_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Tool { index: usize, name: String },
    Reasoning,
}

pub struct DraftEmitter {
    source: Option<Source>,
    buffer: String,
    last_flush: Option<Instant>,
}

impl DraftEmitter {
    pub fn new() -> Self {
        Self {
            source: None,
            buffer: String::new(),
            last_flush: None,
        }
    }

    /// A fragment of tool call `index`'s JSON arguments (may be empty: the
    /// call was announced, its arguments follow).
    pub fn tool(&mut self, index: usize, name: &str, part: &str, on_event: &dyn Fn(ChatEvent)) {
        let source = Source::Tool {
            index,
            name: name.to_string(),
        };
        self.push(source, part, on_event);
    }

    pub fn reasoning(&mut self, part: &str, on_event: &dyn Fn(ChatEvent)) {
        if !part.is_empty() {
            self.push(Source::Reasoning, part, on_event);
        }
    }

    fn push(&mut self, source: Source, part: &str, on_event: &dyn Fn(ChatEvent)) {
        let switched = self.source.as_ref() != Some(&source);
        if switched {
            self.flush(on_event);
            self.source = Some(source);
        }
        self.buffer.push_str(part);
        if switched
            || self
                .last_flush
                .is_none_or(|at| at.elapsed() >= FLUSH_INTERVAL)
        {
            self.send(on_event);
        }
    }

    /// Sends whatever is still batched; call it when the stream ends.
    pub fn flush(&mut self, on_event: &dyn Fn(ChatEvent)) {
        if !self.buffer.is_empty() {
            self.send(on_event);
        }
    }

    fn send(&mut self, on_event: &dyn Fn(ChatEvent)) {
        let text = std::mem::take(&mut self.buffer);
        match &self.source {
            Some(Source::Tool { index, name }) => on_event(ChatEvent::ToolDraft {
                index: *index,
                name: name.clone(),
                text,
            }),
            Some(Source::Reasoning) => on_event(ChatEvent::Reasoning { text }),
            None => {}
        }
        self.last_flush = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn fragments_are_batched_and_nothing_is_lost() {
        let seen = RefCell::new(Vec::new());
        let on_event = |ev: ChatEvent| {
            if let ChatEvent::ToolDraft { index, name, text } = ev {
                seen.borrow_mut().push((index, name, text));
            }
        };
        let mut draft = DraftEmitter::new();
        draft.tool(0, "write_file", "", &on_event);
        for part in ["{\"path\"", ":\"a\"", "}"] {
            draft.tool(0, "write_file", part, &on_event);
        }
        draft.tool(1, "list_dir", "{}", &on_event);
        draft.flush(&on_event);

        let seen = seen.into_inner();
        let joined = |i: usize| -> String {
            seen.iter()
                .filter(|(index, _, _)| *index == i)
                .map(|(_, _, text)| text.as_str())
                .collect()
        };
        assert_eq!(joined(0), "{\"path\":\"a\"}");
        assert_eq!(joined(1), "{}");
        assert_eq!(seen[0], (0, "write_file".to_string(), String::new()));
    }
}
