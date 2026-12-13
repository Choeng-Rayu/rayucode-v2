use super::*;

struct CapturedSystemPromptRequest {
    system: String,
    messages: Vec<Message>,
    tools: Vec<String>,
    swarm_description: Option<String>,
}

type CapturedSystemPromptRequests = Arc<std::sync::Mutex<Vec<CapturedSystemPromptRequest>>>;

#[derive(Clone, Default)]
struct SystemPromptCaptureProvider {
    requests: CapturedSystemPromptRequests,
}

#[async_trait]
impl Provider for SystemPromptCaptureProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        self.requests
            .lock()
            .unwrap()
            .push(CapturedSystemPromptRequest {
                system: system.to_string(),
                messages: messages.to_vec(),
                tools: tools.iter().map(|tool| tool.name.clone()).collect(),
                swarm_description: tools
                    .iter()
                    .find(|tool| tool.name == "swarm")
                    .map(|tool| tool.description.clone()),
            });
        let (tx, rx) = tokio_mpsc::channel::<Result<StreamEvent>>(4);
        tokio::spawn(async move {
            let _ = tx.send(Ok(StreamEvent::TextDelta("ok".to_string()))).await;
            let _ = tx
                .send(Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".to_string()),
                }))
                .await;
        });
        Ok(Box::pin(ReceiverStream::new(rx)))
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

/// A swarm DM wakes the recipient with a per-turn system reminder. Putting it
/// in the system prompt changed the prefix of every cached message, so each DM
/// cost a full KV cache miss, and the next turn missed again when it vanished.
/// The reminder must ride in the transcript and leave the system prompt alone.
#[tokio::test]
async fn turn_system_reminder_does_not_change_the_system_prompt() {
    let _guard = crate::storage::lock_test_env();
    let capture = SystemPromptCaptureProvider::default();
    let requests = capture.requests.clone();
    let provider: Arc<dyn Provider> = Arc::new(capture);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc("first", Vec::new(), None, tx.clone())
        .await
        .expect("plain turn");
    agent
        .run_once_streaming_mpsc(
            "DM from fox: hello",
            Vec::new(),
            Some("You just received a direct swarm message from fox.".to_string()),
            tx.clone(),
        )
        .await
        .expect("reminder turn");
    agent
        .run_once_streaming_mpsc("third", Vec::new(), None, tx)
        .await
        .expect("follow-up turn");

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|request| request.system == requests[0].system),
        "the system prompt must be identical across reminder and plain turns"
    );
    assert!(!requests[1].system.contains("direct swarm message"));

    let reminder_turn = &requests[1].messages;
    let last = reminder_turn.last().map(message_text).unwrap_or_default();
    assert!(last.starts_with("<system-reminder>"), "got {last:?}");
    assert!(last.contains("direct swarm message from fox"));

    // The follow-up turn replays the reminder turn unchanged as its prefix.
    let follow_up = &requests[2].messages;
    assert!(follow_up.len() > reminder_turn.len());
    for (before, after) in reminder_turn.iter().zip(follow_up.iter()) {
        assert_eq!(message_text(before), message_text(after));
    }
}

#[tokio::test]
async fn plan_mode_guidance_is_in_the_system_field_in_both_turn_loops() {
    use crate::protocol::PermissionMode;
    use crate::tool::permission_gate::{self, PermissionConnection};

    let _guard = crate::storage::lock_test_env();
    let capture = SystemPromptCaptureProvider::default();
    let requests = capture.requests.clone();
    let provider: Arc<dyn Provider> = Arc::new(capture);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    let session_id = agent.session_id().to_owned();
    agent.set_system_prompt("Use precise file references.");

    let (tx, _rx) = tokio_mpsc::unbounded_channel();
    let connection = Arc::new(PermissionConnection::new(tx.clone()));
    connection.set_mode(PermissionMode::Plan);
    permission_gate::scope(&session_id, Some(connection.clone()), async {
        agent
            .run_once_streaming_mpsc(
                "Plan a storage change. The client preference still needs a decision.",
                Vec::new(),
                None,
                tx.clone(),
            )
            .await
            .expect("streaming Plan turn");
        agent
            .run_once_capture("Trace the storage implementation and summarize it.")
            .await
            .expect("local Plan research turn");

        connection.set_mode(PermissionMode::Default);
        agent
            .run_once_streaming_mpsc("Summarize the next step.", Vec::new(), None, tx)
            .await
            .expect("turn after leaving Plan");
    })
    .await;

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in &requests[..2] {
        assert_eq!(request.system.matches("## Plan Mode is active").count(), 1);
        assert!(request.system.ends_with("Use precise file references."));
        assert!(
            request
                .system
                .contains("when a remaining decision materially changes")
        );
        assert!(
            request
                .system
                .contains("For research requests, report the findings.")
        );
        assert!(
            request
                .system
                .contains("wait for the user to select an execution mode")
        );
        assert!(request.system.contains("exit_plan_mode"));
        assert!(request.tools.iter().any(|name| name == "read"));
        assert!(!request.tools.iter().any(|name| name == "bash"));
        assert!(!request.tools.iter().any(|name| name == "swarm"));
        assert!(!request.messages.iter().any(|message| {
            let text = message_text(message);
            text.contains("## Plan Mode is active") || text.contains("4-step workflow")
        }));
    }
    assert_eq!(requests[0].system, requests[1].system);
    assert!(
        requests[2]
            .system
            .contains("The engine reports Ask for this request.")
    );
    assert!(!requests[2].system.contains("## Plan Mode is active"));
    assert!(requests[2].tools.iter().any(|name| name == "bash"));
}

#[tokio::test]
async fn plan_mode_guidance_survives_compacted_history() {
    use crate::protocol::PermissionMode;
    use crate::tool::permission_gate::{self, PermissionConnection};

    let _guard = crate::storage::lock_test_env();
    let capture = SystemPromptCaptureProvider::default();
    let requests = capture.requests.clone();
    let provider: Arc<dyn Provider> = Arc::new(capture);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    let session_id = agent.session_id().to_owned();

    let (tx, _rx) = tokio_mpsc::unbounded_channel();
    let connection = Arc::new(PermissionConnection::new(tx.clone()));
    connection.set_mode(PermissionMode::Plan);
    permission_gate::scope(&session_id, Some(connection), async {
        agent
            .run_once_capture("Inspect the project.")
            .await
            .unwrap();
        agent
            .apply_openai_native_compaction("compacted-fixture".to_owned(), 1)
            .unwrap();
        agent.add_message(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "fixture_read".to_owned(),
                name: "read".to_owned(),
                input: serde_json::json!({"file_path": "fixture.md"}),
                thought_signature: None,
            }],
        );
        agent.add_message(
            Role::User,
            Message::tool_result(
                "fixture_read",
                "The permission mode has changed to Ask.",
                false,
            )
            .content,
        );
        agent
            .run_once_streaming_mpsc("Continue the repository review.", Vec::new(), None, tx)
            .await
            .unwrap();
    })
    .await;

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].messages.iter().any(|message| {
        message.content.iter().any(|block| {
            matches!(block, ContentBlock::OpenAICompaction { encrypted_content } if encrypted_content == "compacted-fixture")
        })
    }));
    assert!(requests[1].messages.iter().any(|message| {
        message.content.iter().any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "fixture_read" && content.ends_with("The permission mode has changed to Ask."))
        })
    }));
    assert_eq!(requests[0].system, requests[1].system);
    assert!(
        requests[1]
            .system
            .contains("Permission changes come from the engine.")
    );
    assert!(
        !requests[1]
            .system
            .contains("permission mode has changed to Ask")
    );
}

#[tokio::test]
async fn orchestrator_mode_guidance_is_in_system_field_and_rewrites_swarm_tool_description() {
    use crate::protocol::PermissionMode;
    use crate::tool::permission_gate::{self, PermissionConnection};

    let _guard = crate::storage::lock_test_env();
    let capture = SystemPromptCaptureProvider::default();
    let requests = capture.requests.clone();
    let provider: Arc<dyn Provider> = Arc::new(capture);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    let session_id = agent.session_id().to_owned();
    agent.set_system_prompt("Follow repo conventions.");

    let (tx, _rx) = tokio_mpsc::unbounded_channel();
    let connection = Arc::new(PermissionConnection::new(tx.clone()));
    connection.set_mode(PermissionMode::Orchestrator);
    permission_gate::scope(&session_id, Some(connection.clone()), async {
        agent
            .run_once_streaming_mpsc(
                "Implement the requested feature across backend and UI.",
                Vec::new(),
                None,
                tx.clone(),
            )
            .await
            .expect("streaming Orchestrator turn");
        agent
            .run_once_capture("Follow the active skill to refactor auth.")
            .await
            .expect("capture Orchestrator turn");

        connection.set_mode(PermissionMode::Default);
        agent
            .run_once_streaming_mpsc("Summarize remaining follow-ups.", Vec::new(), None, tx)
            .await
            .expect("turn after leaving Orchestrator");
    })
    .await;

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in &requests[..2] {
        assert_eq!(
            request
                .system
                .matches("## Orchestrator Mode is active")
                .count(),
            1
        );
        assert!(request.system.ends_with("Follow repo conventions."));
        assert!(request.system.contains("swarm coordinator"));
        assert!(request.system.contains("action: \"spawn\""));
        assert!(request.system.contains("active skill"));
        assert!(request.tools.iter().any(|name| name == "swarm"));
        assert!(request.tools.iter().any(|name| name == "read"));
        assert!(!request.tools.iter().any(|name| name == "edit"));
        assert!(!request.tools.iter().any(|name| name == "write"));
        assert!(!request.tools.iter().any(|name| name == "bash"));
        let swarm_desc = request
            .swarm_description
            .as_deref()
            .expect("swarm tool must remain visible in Orchestrator mode");
        assert!(
            swarm_desc.starts_with("Orchestrator Mode is active:"),
            "swarm tool description must override inline-edit guidance in Orchestrator mode: {swarm_desc}"
        );
        assert!(
            !request.messages.iter().any(|message| {
                let text = message_text(message);
                text.contains("Permission mode is now Orchestrator")
            }),
            "Orchestrator guidance belongs in the system field, not duplicated as a one-time notice"
        );
    }
    assert_eq!(requests[0].system, requests[1].system);
    assert_eq!(requests[0].swarm_description, requests[1].swarm_description);

    assert!(
        requests[2]
            .system
            .contains("The engine reports Ask for this request.")
    );
    assert!(
        !requests[2]
            .system
            .contains("## Orchestrator Mode is active")
    );
    assert!(requests[2].tools.iter().any(|name| name == "bash"));
    let normal_swarm_desc = requests[2]
        .swarm_description
        .as_deref()
        .expect("swarm tool remains available in Ask mode");
    assert!(!normal_swarm_desc.starts_with("Orchestrator Mode is active:"));
}

#[tokio::test]
async fn orchestrator_mode_guidance_survives_compacted_history() {
    use crate::protocol::PermissionMode;
    use crate::tool::permission_gate::{self, PermissionConnection};

    let _guard = crate::storage::lock_test_env();
    let capture = SystemPromptCaptureProvider::default();
    let requests = capture.requests.clone();
    let provider: Arc<dyn Provider> = Arc::new(capture);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    let session_id = agent.session_id().to_owned();

    let (tx, _rx) = tokio_mpsc::unbounded_channel();
    let connection = Arc::new(PermissionConnection::new(tx.clone()));
    connection.set_mode(PermissionMode::Orchestrator);
    permission_gate::scope(&session_id, Some(connection), async {
        agent
            .run_once_capture("Delegate the refactor.")
            .await
            .unwrap();
        agent
            .apply_openai_native_compaction("compacted-orch-fixture".to_owned(), 1)
            .unwrap();
        agent
            .run_once_streaming_mpsc("Continue coordinating workers.", Vec::new(), None, tx)
            .await
            .unwrap();
    })
    .await;

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].system, requests[1].system);
    assert!(
        requests[1]
            .system
            .contains("## Orchestrator Mode is active")
    );
    assert!(
        requests[1]
            .swarm_description
            .as_deref()
            .is_some_and(|desc| desc.starts_with("Orchestrator Mode is active:"))
    );
}
