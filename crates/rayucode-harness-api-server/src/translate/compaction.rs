//! How a compaction ended, for clients that only see the harness API.

use super::{ApiEvent, ServerFrame, Value};

/// Translate the daemon's `compaction` (applied) and `compaction_failed`.
pub(super) fn ended(session_id: String, event: &Value) -> ServerFrame {
    let succeeded = event["type"] != "compaction_failed";
    let pre_tokens = event["pre_tokens"].as_u64();
    let post_tokens = event["post_tokens"].as_u64();
    let message = if succeeded {
        match (pre_tokens, post_tokens) {
            (Some(pre), Some(post)) => format!(
                "Context compacted: about {} → {} tokens.",
                thousands(pre),
                thousands(post)
            ),
            _ => "Context compacted.".to_string(),
        }
    } else {
        format!(
            "Compaction failed: {}. Nothing was changed.",
            event["message"]
                .as_str()
                .unwrap_or("no reason given")
                .trim_end_matches('.')
        )
    };
    ServerFrame::event(ApiEvent::CompactionEnded {
        session_id,
        succeeded,
        trigger: event["trigger"].as_str().unwrap_or("unknown").to_string(),
        pre_tokens,
        post_tokens,
        message,
    })
}

fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(event: Value) -> (bool, String) {
        match ended("ses_1".into(), &event).event {
            ApiEvent::CompactionEnded {
                session_id,
                succeeded,
                message,
                ..
            } => {
                assert_eq!(session_id, "ses_1");
                (succeeded, message)
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn an_applied_summary_tells_how_much_room_it_made() {
        let applied = json!({
            "type": "compaction", "trigger": "manual",
            "pre_tokens": 1_150_000, "post_tokens": 20_500,
        });
        assert_eq!(
            message(applied),
            (
                true,
                "Context compacted: about 1,150,000 → 20,500 tokens.".into()
            )
        );
        // Emergency compactions may not know the sizes.
        assert_eq!(
            message(json!({"type": "compaction", "trigger": "hard_compact"})),
            (true, "Context compacted.".into())
        );
    }

    #[test]
    fn a_failed_summary_tells_why_and_that_nothing_changed() {
        let failed = json!({
            "type": "compaction_failed", "trigger": "manual",
            "message": "the AI returned an empty summary",
        });
        assert_eq!(
            message(failed),
            (
                false,
                "Compaction failed: the AI returned an empty summary. Nothing was changed.".into()
            )
        );
    }
}
