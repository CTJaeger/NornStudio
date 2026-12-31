//! The step list a model keeps for a longer task: it names the steps once
//! and marks them as it goes; the chat shows the list under the running
//! turn. Display only — nothing runs from it.

use serde_json::json;

use crate::providers::{PlanState, PlanStep, ToolSpec};

pub const TOOL_NAME: &str = "update_plan";

/// More steps than this no longer read as a list at a glance.
const MAX_STEPS: usize = 12;
/// A step is one line in the chat.
const MAX_STEP_CHARS: usize = 120;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: TOOL_NAME.to_string(),
        description: "Show the user the steps of a longer task as a list they can follow. \
                      Use it for work that takes three or more distinct steps: call it \
                      first with the whole list, and again each time a step is finished, \
                      always sending the whole list. Exactly one step is \"running\" while \
                      you work, finished steps are \"done\", the rest \"pending\". Each \
                      step is a short phrase in the user's language. Leave it out for \
                      questions and small tasks. It shows the list and does nothing else."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": { "type": "string", "description": "The step, a short phrase" },
                            "state": { "type": "string", "enum": ["pending", "running", "done"] }
                        },
                        "required": ["text", "state"]
                    },
                    "description": "The whole list, in order"
                }
            },
            "required": ["steps"]
        }),
    }
}

#[derive(serde::Deserialize)]
struct Args {
    steps: Vec<PlanStep>,
}

/// The list as the chat shows it: empty steps left out, each cut to one
/// line, and only the first running step kept as running.
pub fn parse(arguments: &str) -> Result<Vec<PlanStep>, String> {
    let args: Args = serde_json::from_str(arguments).map_err(|e| {
        format!(
            "malformed tool call: invalid {TOOL_NAME} arguments: {e} — expected \"steps\", an \
             array of objects with \"text\" and \"state\" (pending, running or done)"
        )
    })?;
    let mut running = false;
    let steps: Vec<PlanStep> = args
        .steps
        .into_iter()
        .filter_map(|step| {
            let text: String = step
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(MAX_STEP_CHARS)
                .collect();
            if text.is_empty() {
                return None;
            }
            let state = match step.state {
                PlanState::Running if running => PlanState::Pending,
                state => state,
            };
            running |= state == PlanState::Running;
            Some(PlanStep { text, state })
        })
        .collect();
    if steps.is_empty() {
        return Err(format!("{TOOL_NAME} needs at least one step"));
    }
    if steps.len() > MAX_STEPS {
        return Err(format!(
            "{TOOL_NAME} takes at most {MAX_STEPS} steps: merge the small ones"
        ));
    }
    Ok(steps)
}

/// What the model reads back.
pub fn ack(steps: &[PlanStep]) -> String {
    let done = steps.iter().filter(|s| s.state == PlanState::Done).count();
    format!("list shown: {done} of {} steps done", steps.len())
}

#[cfg(test)]
mod tests {
    use super::{ack, parse};
    use crate::providers::PlanState;

    #[test]
    fn a_list_comes_through_in_order_with_its_states() {
        let steps = parse(
            r#"{"steps":[{"text":"Read the models","state":"done"},
                         {"text":" Check  for\nupdates ","state":"running"},
                         {"text":"Sum up","state":"pending"}]}"#,
        )
        .unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1].text, "Check for updates");
        assert_eq!(
            steps.iter().map(|s| s.state).collect::<Vec<_>>(),
            [PlanState::Done, PlanState::Running, PlanState::Pending]
        );
        assert_eq!(ack(&steps), "list shown: 1 of 3 steps done");
    }

    #[test]
    fn other_common_state_words_and_a_missing_state_are_read() {
        let steps = parse(
            r#"{"steps":[{"text":"a","state":"completed"},
                         {"text":"b","state":"in_progress"},
                         {"text":"c"}]}"#,
        )
        .unwrap();
        assert_eq!(
            steps.iter().map(|s| s.state).collect::<Vec<_>>(),
            [PlanState::Done, PlanState::Running, PlanState::Pending]
        );
    }

    #[test]
    fn only_the_first_running_step_stays_running() {
        let steps =
            parse(r#"{"steps":[{"text":"a","state":"running"},{"text":"b","state":"running"}]}"#)
                .unwrap();
        assert_eq!(steps[0].state, PlanState::Running);
        assert_eq!(steps[1].state, PlanState::Pending);
    }

    #[test]
    fn empty_steps_are_left_out_and_long_ones_cut() {
        let long = "x".repeat(300);
        let steps = parse(&format!(
            r#"{{"steps":[{{"text":"  ","state":"done"}},{{"text":"{long}","state":"pending"}}]}}"#
        ))
        .unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].text.chars().count(), 120);
    }

    #[test]
    fn a_list_without_steps_too_long_or_broken_is_refused() {
        assert!(parse(r#"{"steps":[]}"#).is_err());
        assert!(parse(r#"{"steps":[{"text":"a","state":"someday"}]}"#).is_err());
        assert!(
            parse("not json")
                .unwrap_err()
                .starts_with("malformed tool call")
        );
        let many = (0..13)
            .map(|i| format!(r#"{{"text":"s{i}","state":"pending"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse(&format!(r#"{{"steps":[{many}]}}"#)).is_err());
    }
}
