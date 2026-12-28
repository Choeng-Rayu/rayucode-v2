#[test]
fn abnormal_incomplete_stop_excludes_natural_completion() {
    for reason in [None, Some("end_turn"), Some("stop")] {
        assert!(super::incomplete_turn_stop(reason).is_none());
    }
    for reason in ["max_tokens", "length", "tool_use"] {
        assert!(
            matches!(super::incomplete_turn_stop(Some(reason)), Some(crate::protocol::ServerEvent::TurnStopped {
            reason: crate::protocol::TurnStopReason::LimitReached,
            provider_stop_reason: Some(raw), ..
        }) if raw == reason)
        );
    }
}

use super::*;
use serde_json::json;

fn tool_call(name: &str, input: serde_json::Value) -> ToolCall {
    ToolCall {
        id: "toolu_test".to_string(),
        name: name.to_string(),
        input,
        intent: None,
        thought_signature: None,
    }
}

#[test]
fn reload_interrupted_bg_wait_is_non_error_and_resumable() {
    let tc = tool_call(
        "bg",
        json!({"action": "wait", "task_id": "bg-123", "max_wait_seconds": 300}),
    );

    let (message, is_error) = reload_interrupted_tool_result(&tc, 1.2);

    assert!(!is_error);
    assert!(message.contains("Resume the wait"));
    assert!(message.contains("\"task_id\":\"bg-123\""));
}

#[test]
fn reload_interrupted_non_wait_tool_remains_error() {
    let tc = tool_call("bash", json!({"command": "sleep 10"}));

    let (message, is_error) = reload_interrupted_tool_result(&tc, 1.2);

    assert!(is_error);
    assert!(message.contains("interrupted by server reload"));
}

#[derive(Clone)]
struct ScriptedToolCountProvider {
    rounds_to_emit_tool: usize,
    call_index: Arc<std::sync::atomic::AtomicUsize>,
    seen_todo_nudge_at_round: Arc<std::sync::Mutex<Option<usize>>>,
}

#[async_trait::async_trait]
impl crate::provider::Provider for ScriptedToolCountProvider {
    async fn complete(
        &self,
        messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        let round = self
            .call_index
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let has_todo_nudge = messages.iter().any(|msg| {
            msg.content.iter().any(|block| match block {
                crate::message::ContentBlock::Text { text, .. } => text.contains(Agent::TODO_NUDGE),
                _ => false,
            })
        });
        if has_todo_nudge {
            let mut slot = self.seen_todo_nudge_at_round.lock().unwrap();
            if slot.is_none() {
                *slot = Some(round);
            }
        }

        let (tx, rx) = tokio::sync::mpsc::channel::<anyhow::Result<crate::message::StreamEvent>>(8);
        let emit_tool = round < self.rounds_to_emit_tool;
        tokio::spawn(async move {
            if emit_tool {
                let id = format!("call_{round}");
                let _ = tx
                    .send(Ok(crate::message::StreamEvent::ToolUseStart {
                        id: id.clone(),
                        name: "noop_probe".to_string(),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(crate::message::StreamEvent::ToolInputDelta(
                        r#"{"intent":"probe"}"#.to_string(),
                    )))
                    .await;
                let _ = tx.send(Ok(crate::message::StreamEvent::ToolUseEnd)).await;
                let _ = tx
                    .send(Ok(crate::message::StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".to_string()),
                    }))
                    .await;
            } else {
                let _ = tx
                    .send(Ok(crate::message::StreamEvent::TextDelta(
                        "done".to_string(),
                    )))
                    .await;
                let _ = tx
                    .send(Ok(crate::message::StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }))
                    .await;
            }
        });
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(self.clone())
    }
}

struct NoopProbeTool;

#[async_trait::async_trait]
impl crate::tool::Tool for NoopProbeTool {
    fn name(&self) -> &str {
        "noop_probe"
    }

    fn description(&self) -> &str {
        "No-op probe tool for turn counting tests"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(
        &self,
        _input: serde_json::Value,
        _ctx: crate::tool::ToolContext,
    ) -> anyhow::Result<crate::tool::ToolOutput> {
        Ok(crate::tool::ToolOutput::new("ok"))
    }
}

/// Regression test for the streaming turn loop double-counting `turn_tool_calls`
/// (which caused `TODO_NUDGE` to fire after 11 calls instead of after >20 calls).
#[tokio::test]
async fn streaming_turn_loop_counts_tool_calls_once_for_todo_nudge() {
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().expect("tempdir");
    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => crate::env::set_var("RAYU_HOME", v),
                None => crate::env::remove_var("RAYU_HOME"),
            }
        }
    }
    let _restore = RestoreHome(std::env::var_os("RAYU_HOME"));
    crate::env::set_var("RAYU_HOME", home.path());

    // 15 single-tool rounds must NOT trigger TODO_NUDGE (threshold is > 20).
    let under_provider = ScriptedToolCountProvider {
        rounds_to_emit_tool: 15,
        call_index: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        seen_todo_nudge_at_round: Arc::new(std::sync::Mutex::new(None)),
    };
    let under_nudge = under_provider.seen_todo_nudge_at_round.clone();
    let provider_arc: Arc<dyn crate::provider::Provider> = Arc::new(under_provider);
    let registry = Registry::new(provider_arc.clone()).await;
    registry
        .register("noop_probe".to_string(), Arc::new(NoopProbeTool))
        .await;
    let mut agent = Agent::new(provider_arc, registry);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc("probe 15", Vec::new(), None, tx)
        .await
        .expect("15-round streaming turn should succeed");
    assert_eq!(
        *under_nudge.lock().unwrap(),
        None,
        "15 tool calls must not trigger TODO_NUDGE (threshold is > {})",
        Agent::TOOL_CALLS_BEFORE_TODO_NUDGE
    );

    // 21 single-tool rounds MUST trigger TODO_NUDGE on round 21 (right after 21 calls completed).
    let over_provider = ScriptedToolCountProvider {
        rounds_to_emit_tool: 21,
        call_index: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        seen_todo_nudge_at_round: Arc::new(std::sync::Mutex::new(None)),
    };
    let over_nudge = over_provider.seen_todo_nudge_at_round.clone();
    let provider_arc: Arc<dyn crate::provider::Provider> = Arc::new(over_provider);
    let registry = Registry::new(provider_arc.clone()).await;
    registry
        .register("noop_probe".to_string(), Arc::new(NoopProbeTool))
        .await;
    let mut agent = Agent::new(provider_arc, registry);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc("probe 21", Vec::new(), None, tx)
        .await
        .expect("21-round streaming turn should succeed");
    assert_eq!(
        *over_nudge.lock().unwrap(),
        Some(Agent::TOOL_CALLS_BEFORE_TODO_NUDGE + 1),
        "TODO_NUDGE should trigger only once more than {} tool calls have executed",
        Agent::TOOL_CALLS_BEFORE_TODO_NUDGE
    );
}

/// An AI that sends one short text in pieces, faster than the tail of an agent is sent.
struct FastTalker;

#[async_trait::async_trait]
impl crate::provider::Provider for FastTalker {
    async fn complete(
        &self,
        _messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        use crate::message::StreamEvent;
        let pieces = ["I look at th", "e project f", "irst."]
            .map(|text| Ok(StreamEvent::TextDelta(text.to_string())));
        let end = Ok(StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".to_string()),
        });
        Ok(Box::pin(futures::stream::iter(
            pieces.into_iter().chain([end]),
        )))
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}

/// The board shows the last words of an agent, for minutes if it waits for a permission.
#[tokio::test]
async fn the_last_words_of_an_agent_are_sent_whole() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider: Arc<dyn crate::provider::Provider> = Arc::new(FastTalker);
    let mut agent = Agent::new(provider.clone(), Registry::new(provider).await);
    agent.set_inline_output_tap(true);
    let mut events = crate::bus::Bus::global().subscribe();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc("Start", Vec::new(), None, tx)
        .await
        .unwrap();
    let mut words = None;
    while let Ok(event) = events.try_recv() {
        if let crate::bus::BusEvent::SwarmOutputTail(tail) = event
            && tail.session_id == agent.session_id()
        {
            words = Some(tail.tail);
        }
    }
    assert_eq!(words.as_deref(), Some("I look at the project first."));
}

/// An AI behind a gateway that only sends keepalives before the first words.
struct SlowStarter;

#[async_trait::async_trait]
impl crate::provider::Provider for SlowStarter {
    async fn complete(
        &self,
        _messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        use crate::message::{ConnectionPhase, StreamEvent};
        let keepalive = || {
            Ok(StreamEvent::ConnectionPhase {
                phase: ConnectionPhase::Streaming,
            })
        };
        Ok(Box::pin(futures::stream::iter([
            keepalive(),
            Ok(StreamEvent::TextDelta("Hi".to_string())),
            keepalive(),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".to_string()),
            }),
        ])))
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}

/// Clients show "Thinking..." when they hear nothing, so the turn says what it waits for.
#[tokio::test]
async fn a_turn_says_what_it_waits_for_until_the_first_words() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider: Arc<dyn crate::provider::Provider> = Arc::new(SlowStarter);
    let mut agent = Agent::new(provider.clone(), Registry::new(provider).await);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc("hi", Vec::new(), None, tx)
        .await
        .unwrap();
    let mut seen = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            crate::protocol::ServerEvent::ConnectionPhase { phase } => seen.push(phase),
            crate::protocol::ServerEvent::TextDelta { text } => seen.push(format!("text: {text}")),
            _ => {}
        }
    }
    assert_eq!(
        seen,
        [
            "connecting",
            "waiting for response",
            "waiting for response", // a keepalive is not an answer
            "streaming",
            "text: Hi",
            "streaming",
        ]
    );
}
