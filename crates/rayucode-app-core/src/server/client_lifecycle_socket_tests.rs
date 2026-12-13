use super::*;

#[derive(Clone, Default)]
struct SdkCallbackProvider {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
#[async_trait]
impl Provider for SdkCallbackProvider {
    async fn complete(
        &self,
        _: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read");
        assert_eq!(tools[0].description, "SDK read callback");
        let events = if self.calls.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
            vec![
                StreamEvent::ToolUseStart {
                    id: "model-call".into(),
                    name: "read".into(),
                },
                StreamEvent::ToolInputDelta("{}".into()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        } else {
            vec![
                StreamEvent::TextDelta("callback completed".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
    fn name(&self) -> &str {
        "sdk-callback-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[derive(Clone, Default)]
struct TerminalSocketProvider {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    first_started: Arc<tokio::sync::Notify>,
    finish_first: Arc<tokio::sync::Notify>,
    fail_catalog: Arc<std::sync::atomic::AtomicBool>,
    churn_catalog: Arc<std::sync::atomic::AtomicBool>,
    catalog_revision: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Provider for TerminalSocketProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.first_started.notify_one();
            self.finish_first.notified().await;
        }
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::TextDelta("completed".into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }

    fn name(&self) -> &str {
        "terminal-socket-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    fn available_models_display(&self) -> Vec<String> {
        assert!(
            !self.fail_catalog.load(Ordering::SeqCst),
            "injected catalog worker failure"
        );
        vec![self.model()]
    }

    fn catalog_sharing_identity(&self) -> Option<String> {
        if self.churn_catalog.load(Ordering::SeqCst) {
            self.catalog_revision.fetch_add(1, Ordering::SeqCst);
        }
        Some(format!(
            "terminal-socket/{:p}/{}",
            Arc::as_ptr(&self.calls),
            self.catalog_revision.load(Ordering::SeqCst)
        ))
    }
}

#[tokio::test]
async fn terminal_done_then_immediate_message_socket_dispatches_next_turn() {
    sdk_socket_workflow(false, true, false).await;
}

#[tokio::test]
async fn sdk_socket_configure_list_callback_and_busy_rejection() {
    sdk_socket_workflow(false, false, false).await;
}

#[tokio::test]
async fn user_response_socket_registration_follows_explicit_capability() {
    sdk_socket_workflow(true, false, false).await;
}

#[tokio::test]
async fn scoped_and_legacy_socket_subscribers_receive_compatible_turn_streams() {
    sdk_socket_workflow(false, true, true).await;
}

#[tokio::test]
async fn scoped_cancel_socket_immediately_dispatches_next_prompt() {
    sdk_socket_cancel_workflow(false, true, true, true, false, false, false).await;
}

#[tokio::test]
async fn idle_soft_interrupt_without_client_id_is_picked_up_before_cancel() {
    sdk_socket_cancel_workflow(false, true, true, true, true, false, false).await;
}

#[tokio::test]
async fn catalog_failure_preserves_remote_socket_owner_and_next_turn() {
    sdk_socket_cancel_workflow(false, true, true, false, false, true, false).await;
}

async fn sdk_socket_workflow(response_only: bool, terminal_race: bool, identity_capability: bool) {
    sdk_socket_cancel_workflow(
        response_only,
        terminal_race,
        identity_capability,
        false,
        false,
        false,
        false,
    )
    .await;
}

async fn sdk_socket_cancel_workflow(
    response_only: bool,
    terminal_race: bool,
    identity_capability: bool,
    cancel_first: bool,
    idle_soft_interrupt: bool,
    catalog_failure: bool,
    questions: bool,
) {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let terminal_provider = TerminalSocketProvider::default();
    let question_provider = QuestionSocketProvider::default();
    let provider_template: Arc<dyn Provider> = if questions {
        Arc::new(question_provider.clone())
    } else if terminal_race {
        Arc::new(terminal_provider.clone())
    } else {
        Arc::new(SdkCallbackProvider::default())
    };

    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let global_session_id = Arc::new(RwLock::new(String::new()));
    let client_count = Arc::new(RwLock::new(0usize));
    let client_connections = Arc::new(RwLock::new(HashMap::new()));
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let shared_context = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let file_touch = FileTouchService::new();
    let channel_subscriptions = Arc::new(RwLock::new(HashMap::new()));
    let channel_subscriptions_by_session = Arc::new(RwLock::new(HashMap::new()));
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
    let (_debug_response_tx, _) = broadcast::channel(8);
    let event_history = Arc::new(RwLock::new(std::collections::VecDeque::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _) = broadcast::channel(8);
    let (_global_event_tx, _) = broadcast::channel(8);
    let global_is_processing = Arc::new(RwLock::new(false));
    let shutdown_signals = Arc::new(RwLock::new(HashMap::new()));
    let soft_interrupt_queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());

    let connect = || {
        let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
        let server_task = tokio::spawn(handle_client(
            server_stream,
            Arc::clone(&sessions),
            _global_event_tx.clone(),
            provider_template.clone(),
            global_is_processing.clone(),
            global_session_id.clone(),
            client_count.clone(),
            Arc::clone(&client_connections),
            swarm_members.clone(),
            swarms_by_id.clone(),
            shared_context.clone(),
            swarm_plans.clone(),
            swarm_coordinators.clone(),
            file_touch.clone(),
            channel_subscriptions.clone(),
            channel_subscriptions_by_session.clone(),
            client_debug_state.clone(),
            _debug_response_tx.clone(),
            event_history.clone(),
            event_counter.clone(),
            swarm_event_tx.clone(),
            "rayu-test".to_string(),
            "🧪".to_string(),
            mcp_pool.clone(),
            shutdown_signals.clone(),
            soft_interrupt_queues.clone(),
            AwaitMembersRuntime::default(),
            SwarmMutationRuntime::default(),
        ));
        (server_task, client_stream)
    };
    let (server_task, client_stream) = connect();

    let (client_reader, mut client_writer) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_reader);

    async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn until(
        reader: &mut BufReader<crate::transport::ReadHalf>,
        predicate: impl Fn(&ServerEvent) -> bool,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("daemon event timeout")
    }
    use serde_json::json;
    send(
        &mut client_writer,
        json!({"type":"subscribe","id":1,"working_dir":home._home.path(),"supports_turn_identity":identity_capability,"supports_user_questions":questions}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 1 })
    })
    .await;
    send(&mut client_writer, json!({"type":"get_history","id":99})).await;
    let saw_bootstrap = std::cell::Cell::new(false);
    until(&mut client_reader, |e| {
        if matches!(e, ServerEvent::TurnState { .. }) {
            saw_bootstrap.set(true);
        }
        matches!(e, ServerEvent::History { id: 99, .. })
    })
    .await;
    assert_eq!(
        saw_bootstrap.get(),
        identity_capability,
        "bootstrap must be negotiated"
    );
    if questions {
        let send_prompt = |id, content| json!({"type":"message","id":id,"content":content});
        send(
            &mut client_writer,
            send_prompt(2, "Choose a storage format"),
        )
        .await;
        let ServerEvent::QuestionRequest {
            session_id,
            request_id,
            tool_call_id,
            questions,
        } = until(&mut client_reader, |event| {
            matches!(event, ServerEvent::QuestionRequest { .. })
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!(tool_call_id, "question-call");
        assert_eq!(questions[0].header, "Format");
        assert_eq!(question_provider.calls.load(Ordering::SeqCst), 1);

        send(&mut client_writer, json!({"type":"background_tool","id":3})).await;
        assert!(matches!(
            until(&mut client_reader, |event| matches!(
                event,
                ServerEvent::BackgroundToolResult { id: 3, .. }
            ))
            .await,
            ServerEvent::BackgroundToolResult { moved: false, .. }
        ));

        let question_response = |id, session_id: &str, index| {
            json!({
                "type": "question_response", "id": id, "session_id": session_id, "request_id": request_id,
                "response": {"kind":"answered","answers":{"Which format?":{"selected":[index],"notes":"human note"}}},
            })
        };
        send(&mut client_writer, question_response(4, "other-session", 0)).await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Error { id: 4, .. })
        })
        .await;
        let (observer_task, observer) = connect();
        let (observer_reader, mut observer_writer) = observer.into_split();
        let mut observer_reader = BufReader::new(observer_reader);
        send(
            &mut observer_writer,
            json!({
                "type":"subscribe", "id":21, "working_dir":home._home.path(),
                "target_session_id":session_id, "supports_user_questions":true,
            }),
        )
        .await;
        until(&mut observer_reader, |event| {
            matches!(event, ServerEvent::Done { id: 21 })
        })
        .await;
        send(&mut observer_writer, question_response(22, &session_id, 0)).await;
        until(&mut observer_reader, |event| {
            matches!(event, ServerEvent::Error { id: 22, .. })
        })
        .await;

        send(
            &mut client_writer,
            json!({"type":"persist_session","id":23}),
        )
        .await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Ack { id: 23 })
        })
        .await;
        for (id, request) in [
            (
                24,
                json!({"type":"resume_session","id":24,"session_id":session_id}),
            ),
            (
                25,
                json!({"type":"subscribe","id":25,"target_session_id":session_id}),
            ),
        ] {
            send(&mut client_writer, request).await;
            until(
                &mut client_reader,
                |event| matches!(event, ServerEvent::Error { id: rejected, .. } if *rejected == id),
            )
            .await;
        }

        send(&mut client_writer, question_response(5, &session_id, 8)).await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Error { id: 5, .. })
        })
        .await;
        assert_eq!(question_provider.calls.load(Ordering::SeqCst), 1);
        send(&mut client_writer, question_response(6, &session_id, 0)).await;
        let answer_count = std::cell::Cell::new(0);
        let saved = std::cell::Cell::new(false);
        let turn_done = std::cell::Cell::new(false);
        until(&mut client_reader, |event| {
            if matches!(
                event,
                ServerEvent::QuestionClosed {
                    reason: rayucode_tool_types::questions::QuestionCloseReason::Answered,
                    ..
                }
            ) {
                answer_count.set(answer_count.get() + 1);
            }
            match event {
                ServerEvent::Done { id: 2 } => turn_done.set(true),
                ServerEvent::Done { id: 23 } => saved.set(true),
                ServerEvent::Error {
                    id: 23, message, ..
                } => panic!("save failed: {message}"),
                _ => {}
            }
            turn_done.get() && saved.get()
        })
        .await;
        assert_eq!(answer_count.get(), 1);
        assert_eq!(question_provider.calls.load(Ordering::SeqCst), 2);
        send(&mut client_writer, question_response(7, &session_id, 0)).await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Error { id: 7, .. })
        })
        .await;

        // The same persisted agent accepts another turn with the capability absent.
        send(
            &mut client_writer,
            json!({"type":"subscribe","id":8,"working_dir":home._home.path()}),
        )
        .await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Done { id: 8 })
        })
        .await;
        send(&mut client_writer, send_prompt(9, "The format is JSON")).await;
        let terminal = until(&mut client_reader, |event| {
            matches!(
                event,
                ServerEvent::Done { id: 9 } | ServerEvent::Error { id: 9, .. }
            )
        })
        .await;
        assert!(
            matches!(terminal, ServerEvent::Done { id: 9 }),
            "{terminal:?}"
        );

        send(&mut client_writer, json!({
            "type":"subscribe","id":10,"working_dir":home._home.path(),"supports_user_questions":true,
        })).await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Done { id: 10 })
        })
        .await;
        send(&mut client_writer, send_prompt(11, "Choose a format again")).await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::QuestionRequest { .. })
        })
        .await;
        send(&mut client_writer, json!({"type":"cancel","id":12})).await;
        until(&mut client_reader, |event| {
            matches!(
                event,
                ServerEvent::QuestionClosed {
                    reason: rayucode_tool_types::questions::QuestionCloseReason::Cancelled,
                    ..
                }
            )
        })
        .await;
        sessions.clear_for_test().await;
        drop(client_writer);
        drop(client_reader);
        drop(observer_writer);
        drop(observer_reader);
        for task in [server_task, observer_task] {
            tokio::time::timeout(Duration::from_secs(8), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        return;
    }

    if catalog_failure {
        let session_id = sessions.read().await.keys().next().unwrap().clone();
        terminal_provider
            .catalog_revision
            .fetch_add(1, Ordering::SeqCst);
        terminal_provider.fail_catalog.store(true, Ordering::SeqCst);
        send(
            &mut client_writer,
            json!({"type":"get_model_catalog","id":100}),
        )
        .await;
        let error = until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Error { id: 100, .. })
        })
        .await;
        assert!(matches!(error, ServerEvent::Error { message, .. }
            if message.contains("Could not refresh model catalog")));
        terminal_provider
            .fail_catalog
            .store(false, Ordering::SeqCst);
        terminal_provider
            .churn_catalog
            .store(true, Ordering::SeqCst);
        send(
            &mut client_writer,
            json!({"type":"get_model_catalog","id":102}),
        )
        .await;
        let error = until(&mut client_reader, |event| {
            matches!(event, ServerEvent::Error { id: 102, .. })
        })
        .await;
        assert!(matches!(error, ServerEvent::Error { message, .. }
            if message.contains("changed repeatedly")));
        terminal_provider
            .churn_catalog
            .store(false, Ordering::SeqCst);
        assert!(sessions.read().await.contains_key(&session_id));
        assert!(
            client_connections
                .read()
                .await
                .values()
                .any(|connection| connection.session_id == session_id)
        );
        // Reuse this exact socket, not a reconnect that could restore a closed
        // session and replay an interrupted cloud continuation. The workflow
        // below must still stream two fresh model turns from this owner.
        send(
            &mut client_writer,
            json!({"type":"get_model_catalog","id":101}),
        )
        .await;
        until(&mut client_reader, |event| {
            matches!(event, ServerEvent::History { id: 101, .. })
        })
        .await;
    }
    if identity_capability {
        let session_id = sessions.read().await.keys().next().unwrap().clone();
        let (legacy_task, legacy_stream) = connect();
        let (legacy_reader, mut legacy_writer) = legacy_stream.into_split();
        let mut legacy_reader = BufReader::new(legacy_reader);
        send(
            &mut legacy_writer,
            json!({"type":"subscribe","id":1,"target_session_id":session_id}),
        )
        .await;
        until(&mut legacy_reader, |event| {
            assert!(
                !matches!(
                    event,
                    ServerEvent::TurnState { .. }
                        | ServerEvent::TurnStarted { .. }
                        | ServerEvent::TurnEvent { .. }
                ),
                "legacy attach cannot receive identity protocol"
            );
            matches!(event, ServerEvent::Done { id: 1 })
        })
        .await;
        send(
            &mut client_writer,
            json!({"type":if idle_soft_interrupt { "soft_interrupt" } else { "message" },"id":2,"content":"one shared turn"}),
        )
        .await;
        tokio::time::timeout(
            Duration::from_secs(5),
            terminal_provider.first_started.notified(),
        )
        .await
        .unwrap();
        if idle_soft_interrupt {
            until(&mut client_reader, |event| {
                matches!(event, ServerEvent::SoftInterruptInjected { content, point, client_ids, .. }
                    if content == "one shared turn" && point == "turn_start" && client_ids.is_empty())
            })
            .await;
        }
        if cancel_first {
            send(&mut client_writer, json!({"type":"cancel","id":3})).await;
        } else {
            terminal_provider.finish_first.notify_one();
        }
        let mut interrupted = false;
        let mut active = None;
        let mut scoped_text = false;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut line = String::new();
                assert!(client_reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                match event {
                    ServerEvent::TurnStarted { identity } => {
                        assert!(active.replace(identity).is_none());
                    }
                    ServerEvent::TurnEvent { identity, event } => {
                        if idle_soft_interrupt && active.is_none() {
                            // The pickup wait may already have consumed the
                            // asynchronous TurnStarted notification.
                            active = Some(identity.clone());
                        }
                        assert_eq!(
                            active.as_ref(),
                            Some(&identity),
                            "every emission belongs to accepted runtime turn"
                        );
                        match *event {
                            ServerEvent::TextDelta { ref text } if text == "completed" => {
                                scoped_text = true
                            }
                            ServerEvent::Interrupted => {
                                interrupted = true;
                            }
                            ServerEvent::Done { id: 2 } => {
                                if !cancel_first || interrupted {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    ServerEvent::TextDelta { .. }
                    | ServerEvent::Done { id: 2 }
                    | ServerEvent::Error { id: 2, .. } => {
                        panic!("identity client received unscoped turn output")
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        if cancel_first {
            assert!(
                interrupted,
                "cancel completion must be scoped, not lost until the UI timeout"
            );
            send(
                &mut client_writer,
                json!({"type":"message","id":4,"content":"next prompt"}),
            )
            .await;
            until(&mut client_reader, |event| match event {
                ServerEvent::TurnEvent { identity, event } => {
                    assert_ne!(Some(identity), active.as_ref());
                    assert!(!matches!(event.as_ref(), ServerEvent::Error { .. }));
                    matches!(event.as_ref(), ServerEvent::Done { id: 4 })
                }
                _ => false,
            })
            .await;
            assert_eq!(terminal_provider.calls.load(Ordering::SeqCst), 2);
        } else {
            assert!(scoped_text);
        }
        let legacy_text = std::cell::Cell::new(false);
        if !cancel_first {
            until(&mut legacy_reader, |event| {
                assert!(
                    !matches!(
                        event,
                        ServerEvent::TurnState { .. }
                            | ServerEvent::TurnStarted { .. }
                            | ServerEvent::TurnEvent { .. }
                    ),
                    "legacy observer receives flat events only"
                );
                if matches!(event, ServerEvent::TextDelta { text } if text == "completed") {
                    legacy_text.set(true);
                }
                matches!(event, ServerEvent::Done { id: 2 })
            })
            .await;
            assert!(legacy_text.get());
            assert_eq!(terminal_provider.calls.load(Ordering::SeqCst), 1);
        }
        sessions.clear_for_test().await;
        drop(client_writer);
        drop(client_reader);
        drop(legacy_writer);
        drop(legacy_reader);
        for task in [server_task, legacy_task] {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        return;
    }
    if terminal_race {
        send(
            &mut client_writer,
            json!({"type":"message","id":2,"content":"first turn"}),
        )
        .await;
        tokio::time::timeout(
            Duration::from_secs(5),
            terminal_provider.first_started.notified(),
        )
        .await
        .unwrap();
        // Park the actor inside GetState, independently of the processing task
        // and event fanout. Its Ack proves it has already selected this request.
        let sessions_guard = sessions.write_for_test().await;
        send(&mut client_writer, json!({"type":"state","id":3})).await;
        until(&mut client_reader, |e| {
            matches!(e, ServerEvent::Ack { id: 3 })
        })
        .await;
        terminal_provider.finish_first.notify_one();
        until(&mut client_reader, |e| {
            matches!(e, ServerEvent::Done { id: 2 })
        })
        .await;
        // Queue input while the actor cannot consume completion. On release,
        // both channels are ready and biased select must choose Message first.
        send(
            &mut client_writer,
            json!({"type":"message","id":4,"content":"acceptance back on laptop"}),
        )
        .await;
        drop(sessions_guard);
        let terminal = until(&mut client_reader, |e| {
            matches!(
                e,
                ServerEvent::Done { id: 4 } | ServerEvent::Error { id: 4, .. }
            )
        })
        .await;
        assert!(
            matches!(terminal, ServerEvent::Done { id: 4 }),
            "next prompt must reach model: {terminal:?}"
        );
        assert_eq!(terminal_provider.calls.load(Ordering::SeqCst), 2);
        sessions.clear_for_test().await;
        drop(client_writer);
        drop(client_reader);
        tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        return;
    }
    if response_only {
        // Exercise actual Desktop/TUI Subscribe snapshots, including disabling
        // the tool again on a repeated subscription rather than retaining it.
        for (index, capability) in [false, true, false].into_iter().enumerate() {
            let id = 100 + index as u64 * 2;
            send(
                &mut client_writer,
                json!({
                    "type": "subscribe",
                    "id": id,
                    "working_dir": home._home.path(),
                    "supports_pdf_panels": true,
                    "supports_user_response": capability,
                }),
            )
            .await;
            until(
                &mut client_reader,
                |e| matches!(e, ServerEvent::Done { id: done } if *done == id),
            )
            .await;
            send(&mut client_writer, json!({"type":"list_tools","id":id + 1})).await;
            let ServerEvent::Tools { tools, .. } = until(
                &mut client_reader,
                |e| matches!(e, ServerEvent::Tools { id: listed, .. } if *listed == id + 1),
            )
            .await
            else {
                panic!("expected tool list")
            };
            assert_eq!(tools.iter().any(|t| t.name == "user_response"), capability);
        }
        // This test exercises catalog gating, not the 30-second retention of
        // idle unsaved sessions. Remove the isolated fixture before detaching.
        sessions.clear_for_test().await;
        drop(client_writer);
        drop(client_reader);
        tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        return;
    }
    send(&mut client_writer, json!({"type":"configure_tools","id":2,"tools":{"enabled":[],"custom":[{"name":"read","description":"SDK read callback","parameters":{"type":"object"}}]}})).await;
    let configured = until(&mut client_reader, |e| {
        matches!(
            e,
            ServerEvent::Ack { id: 2 } | ServerEvent::Error { id: 2, .. }
        )
    })
    .await;
    assert!(
        matches!(configured, ServerEvent::Ack { .. }),
        "{configured:?}"
    );
    send(&mut client_writer, json!({"type":"list_tools","id":3})).await;
    let ServerEvent::Tools { tools, .. } = until(&mut client_reader, |e| {
        matches!(
            e,
            ServerEvent::Tools { id: 3, .. } | ServerEvent::Error { id: 3, .. }
        )
    })
    .await
    else {
        panic!("expected tools")
    };
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "read");
    send(
        &mut client_writer,
        json!({"type":"message","id":4,"content":"call read"}),
    )
    .await;
    let ServerEvent::ToolCall { call_id, name, .. } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::ToolCall { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(name, "read");
    send(
        &mut client_writer,
        json!({"type":"configure_tools","id":5,"tools":{}}),
    )
    .await;
    let busy = until(&mut client_reader, |e| {
        matches!(
            e,
            ServerEvent::Ack { id: 5 } | ServerEvent::Error { id: 5, .. }
        )
    })
    .await;
    assert!(
        matches!(busy, ServerEvent::Error { .. }),
        "must not ack invalid/busy config: {busy:?}"
    );
    send(
        &mut client_writer,
        json!({"type":"tool_result","id":6,"call_id":call_id,"output":"SDK read output"}),
    )
    .await;
    let acknowledged = until(&mut client_reader, |e| {
        matches!(
            e,
            ServerEvent::Ack { id: 6 } | ServerEvent::Error { id: 6, .. }
        )
    })
    .await;
    assert!(
        matches!(acknowledged, ServerEvent::Ack { .. }),
        "{acknowledged:?}"
    );
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 4 })
    })
    .await;

    let session_a = sessions.read().await.keys().next().unwrap().clone();
    let (observer_task, observer_stream) = connect();
    let (observer_reader, mut observer_writer) = observer_stream.into_split();
    let mut observer_reader = BufReader::new(observer_reader);
    send(&mut observer_writer, json!({"type":"subscribe","id":20,"working_dir":home._home.path(),"target_session_id":session_a})).await;
    until(&mut observer_reader, |e| {
        matches!(e, ServerEvent::Done { id: 20 })
    })
    .await;

    // Explicit detach releases SDK ownership even while the socket stays open.
    send(
        &mut client_writer,
        json!({"type":"prepare_disconnect","id":21}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 21 })
    })
    .await;
    let tools = json!({"enabled":[],"custom":[{"name":"read","description":"SDK read callback","parameters":{"type":"object"}}]});
    send(
        &mut observer_writer,
        json!({"type":"configure_tools","id":22,"tools":tools}),
    )
    .await;
    let ack = until(&mut observer_reader, |e| {
        matches!(
            e,
            ServerEvent::Ack { id: 22 } | ServerEvent::Error { id: 22, .. }
        )
    })
    .await;
    assert!(
        matches!(ack, ServerEvent::Ack { .. }),
        "detach must release owner: {ack:?}"
    );

    // Switching the owner to B must leave A unavailable, not route A's
    // callback to B. The first client keeps A's Agent alive throughout.
    let mut other_session =
        crate::session::Session::create_with_id("sdk_other_session".into(), None, None);
    other_session.working_dir = Some(home._home.path().to_string_lossy().into_owned());
    // An existing session, not an empty panel: empty untitled sessions are
    // never written to disk and get a 30s reconnect grace on disconnect.
    other_session.title = Some("sdk other session".into());
    for index in 0..8 {
        other_session.append_stored_message(crate::session::StoredMessage {
            id: format!("history-{index}"),
            role: if index % 2 == 0 {
                crate::message::Role::User
            } else {
                crate::message::Role::Assistant
            },
            content: vec![ContentBlock::Text {
                text: format!("history {index}"),
                cache_control: None,
            }],
            display_role: None,
            timestamp: None,
            tool_duration_ms: None,
            token_usage: None,
        });
    }
    other_session.save().unwrap();
    assert!(crate::session::session_exists("sdk_other_session"));
    let other_registry = Registry::new(provider_template.clone()).await;
    sessions.write_for_test().await.insert(
        "sdk_other_session".into(),
        Arc::new(Mutex::new(Agent::new_with_session(
            provider_template.clone(),
            other_registry,
            other_session,
            None,
        ))),
    );
    if identity_capability && terminal_race {
        // Exercise actual dispatch, not just the history handlers. A subsequent
        // Subscribe is authoritative and clears an earlier opt-in for legacy clients.
        let (history_task, history_stream) = connect();
        let (reader, mut writer) = history_stream.into_split();
        let mut reader = BufReader::new(reader);
        for recent in [None, Some(2), None, Some(3)] {
            let mut subscribe =
                json!({"type":"subscribe","id":101,"working_dir":home._home.path()});
            if let Some(size) = recent {
                // Deliberately stale prefix state must not leak into later requests.
                subscribe["history_base"] =
                    json!({"count":4,"fingerprint":123,"recent_messages":size});
            }
            send(&mut writer, subscribe).await;
            until(&mut reader, |e| matches!(e, ServerEvent::Done { id: 101 })).await;
            send(
                &mut writer,
                json!({"type":"resume_session","id":102,"session_id":"sdk_other_session"}),
            )
            .await;
            let event = until(&mut reader, |e| {
                matches!(e, ServerEvent::History { id: 102, .. })
            })
            .await;
            let expected = recent.map_or(8, |size| size + 1);
            let ServerEvent::History {
                messages,
                messages_base_count,
                ..
            } = event
            else {
                unreachable!()
            };
            assert_eq!(messages.len(), expected, "resume recent={recent:?}");
            assert_eq!(messages_base_count, None);
            assert_eq!(messages.last().unwrap().content, "history 7");
            until(&mut reader, |e| matches!(e, ServerEvent::Done { id: 102 })).await;
            send(&mut writer, json!({"type":"get_history","id":103})).await;
            let event = until(&mut reader, |e| {
                matches!(e, ServerEvent::History { id: 103, .. })
            })
            .await;
            let ServerEvent::History {
                messages,
                messages_base_count,
                ..
            } = event
            else {
                unreachable!()
            };
            assert_eq!(messages.len(), expected, "get_history recent={recent:?}");
            assert_eq!(messages_base_count, None);
        }
        drop(writer);
        drop(reader);
        tokio::time::timeout(Duration::from_secs(10), history_task)
            .await
            .expect("history client disconnect")
            .unwrap()
            .unwrap();
    }
    send(
        &mut observer_writer,
        json!({"type":"resume_session","id":23,"session_id":"sdk_other_session"}),
    )
    .await;
    until(&mut observer_reader, |e| {
        matches!(e, ServerEvent::Done { id: 23 })
    })
    .await;
    send(
        &mut client_writer,
        json!({"type":"message","id":24,"content":"call read after owner switch"}),
    )
    .await;
    until(&mut client_reader, |e| {
        assert!(
            !matches!(e, ServerEvent::ToolCall { .. }),
            "disconnected owner must not receive callback"
        );
        matches!(e, ServerEvent::Done { id: 24 })
    })
    .await;
    send(&mut observer_writer, json!({"type":"list_tools","id":25})).await;
    until(&mut observer_reader, |e| {
        assert!(
            !matches!(e, ServerEvent::ToolCall { .. }),
            "A callback must never reach B's owner connection"
        );
        matches!(e, ServerEvent::Tools { id: 25, .. })
    })
    .await;

    // A new owner can configure retained A after the prior owner switches.
    send(
        &mut client_writer,
        json!({"type":"configure_tools","id":26,"tools":tools}),
    )
    .await;
    let ack = until(&mut client_reader, |e| {
        matches!(
            e,
            ServerEvent::Ack { id: 26 } | ServerEvent::Error { id: 26, .. }
        )
    })
    .await;
    assert!(
        matches!(ack, ServerEvent::Ack { .. }),
        "session switch must release owner: {ack:?}"
    );
    send(
        &mut client_writer,
        json!({"type":"message","id":7,"content":"call read again"}),
    )
    .await;
    let event = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::ToolCall { .. })
    })
    .await;
    assert!(matches!(event, ServerEvent::ToolCall { session_id, .. } if session_id == session_a));
    drop(observer_writer);
    drop(observer_reader);
    tokio::time::timeout(Duration::from_secs(5), observer_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // Disconnect with a pending callback must not wait for the 120s deadline.
    drop(client_writer);
    drop(client_reader);
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[derive(Clone, Default)]
struct QuestionSocketProvider {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Provider for QuestionSocketProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        use rayucode_tool_types::questions::ASK_USER_QUESTION;
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            tools.iter().any(|tool| tool.name == ASK_USER_QUESTION),
            call != 2
        );
        let events = match call {
            0 | 3 => vec![
                StreamEvent::ToolUseStart { id: "question-call".into(), name: ASK_USER_QUESTION.into() },
                StreamEvent::ToolInputDelta(serde_json::json!({
                    "intent":"Resolve format",
                    "questions":[{
                        "question":"Which format?", "header":"Format", "options":[
                            {"label":"JSON","description":"Machine-readable","preview":r#"{"value":1}"#},
                            {"label":"Markdown","description":"Readable document"}
                        ]
                    }]
                }).to_string()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd { stop_reason: Some("tool_use".into()) },
            ],
            _ => {
                if call == 1 {
                    assert!(messages.iter().flat_map(|message| &message.content).any(|block| {
                        matches!(block, crate::message::ContentBlock::ToolResult { tool_use_id, content, .. }
                            if tool_use_id == "question-call" && content.contains("human note")
                            && content.contains("JSON") && content.contains("preview"))
                    }));
                }
                vec![
                    StreamEvent::TextDelta("format ready".into()),
                    StreamEvent::MessageEnd { stop_reason: Some("end_turn".into()) },
                ]
            }
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }

    fn name(&self) -> &str {
        "question-socket-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn question_socket_round_trip_reaches_the_model_and_enforces_ownership() {
    sdk_socket_cancel_workflow(false, false, false, false, false, false, true).await;
}

#[derive(Clone, Default)]
struct PermissionSocketProvider {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Provider for PermissionSocketProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = match call {
            // Turn 1 (Plan mode): edit/bash must be hidden from definitions; model tries bash anyway.
            0 => {
                assert!(
                    !tools
                        .iter()
                        .any(|t| matches!(t.name.as_str(), "edit" | "write" | "bash")),
                    "Plan mode must hide edit/write/bash from tool definitions"
                );
                assert!(
                    tools.iter().any(|t| t.name == "read"),
                    "Plan mode must keep read tool"
                );
                vec![
                    StreamEvent::ToolUseStart {
                        id: "perm-call-plan".into(),
                        name: "bash".into(),
                    },
                    StreamEvent::ToolInputDelta(r#"{"command":"echo nope"}"#.into()),
                    StreamEvent::ToolUseEnd,
                    StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".into()),
                    },
                ]
            }
            1 => {
                assert!(messages.iter().flat_map(|m| &m.content).any(|block| {
                    matches!(
                        block,
                        ContentBlock::ToolResult { tool_use_id, content, is_error }
                            if tool_use_id == "perm-call-plan"
                                && *is_error == Some(true)
                                && content.contains("Blocked by Plan mode (read-only)")
                    )
                }));
                vec![
                    StreamEvent::TextDelta("plan blocked bash".into()),
                    StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".into()),
                    },
                ]
            }
            // Turn 2 (Default mode): bash is visible again, prompts, and is denied via fast path.
            2 => {
                assert!(
                    tools.iter().any(|t| t.name == "bash"),
                    "Default mode must restore bash tool definition"
                );
                vec![
                    StreamEvent::ToolUseStart {
                        id: "perm-call-deny".into(),
                        name: "bash".into(),
                    },
                    StreamEvent::ToolInputDelta(r#"{"command":"echo denied"}"#.into()),
                    StreamEvent::ToolUseEnd,
                    StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".into()),
                    },
                ]
            }
            3 => {
                assert!(messages.iter().flat_map(|m| &m.content).any(|block| {
                    matches!(
                        block,
                        ContentBlock::ToolResult { tool_use_id, content, is_error }
                            if tool_use_id == "perm-call-deny"
                                && *is_error == Some(true)
                                && content.contains("Denied by user")
                    )
                }));
                vec![
                    StreamEvent::TextDelta("ask denied bash".into()),
                    StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".into()),
                    },
                ]
            }
            _ => vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ],
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }

    fn name(&self) -> &str {
        "permission-socket-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn permission_socket_round_trip_enforces_modes_and_fast_path_response() {
    use serde_json::json;

    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let provider_template: Arc<dyn Provider> = Arc::new(PermissionSocketProvider::default());
    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
    let server_task = tokio::spawn(handle_client(
        server_stream,
        Arc::clone(&sessions),
        broadcast::channel(8).0,
        provider_template,
        Arc::new(RwLock::new(false)),
        Arc::new(RwLock::new(String::new())),
        Arc::new(RwLock::new(0usize)),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        FileTouchService::new(),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(ClientDebugState::default())),
        broadcast::channel(8).0,
        Arc::new(RwLock::new(std::collections::VecDeque::new())),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        broadcast::channel(8).0,
        "rayu-test".to_string(),
        "T".to_string(),
        Arc::new(crate::mcp::SharedMcpPool::from_default_config()),
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(HashMap::new())),
        AwaitMembersRuntime::default(),
        SwarmMutationRuntime::default(),
    ));

    let (client_reader, mut client_writer) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_reader);

    async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn until(
        reader: &mut BufReader<crate::transport::ReadHalf>,
        predicate: impl Fn(&ServerEvent) -> bool,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("daemon event timeout")
    }

    send(
        &mut client_writer,
        json!({
            "type": "subscribe",
            "id": 1,
            "working_dir": home._home.path(),
            "supports_permissions": true,
        }),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 1 })
    })
    .await;

    // 1. Switch to Plan mode via fast path and verify ListTools hides mutating tools.
    send(
        &mut client_writer,
        json!({"type": "set_permission_mode", "id": 2, "mode": "plan"}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Ack { id: 2 })
    })
    .await;

    send(&mut client_writer, json!({"type": "list_tools", "id": 3})).await;
    let ServerEvent::Tools { tools, .. } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Tools { id: 3, .. })
    })
    .await
    else {
        unreachable!();
    };
    assert!(tools.iter().any(|t| t.name == "read"));
    assert!(
        !tools
            .iter()
            .any(|t| matches!(t.name.as_str(), "edit" | "write" | "bash"))
    );

    // Plan mode blocks bash without emitting PermissionRequest.
    send(
        &mut client_writer,
        json!({"type": "message", "id": 4, "content": "try bash in plan mode"}),
    )
    .await;
    until(&mut client_reader, |e| {
        assert!(
            !matches!(e, ServerEvent::PermissionRequest { .. }),
            "Plan mode must block immediately without prompting"
        );
        matches!(e, ServerEvent::Done { id: 4 })
    })
    .await;

    // 2. Switch to Default (Ask) mode; bash is restored, prompts, and unblocks via fast path.
    send(
        &mut client_writer,
        json!({"type": "set_permission_mode", "id": 5, "mode": "default"}),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Ack { id: 5 })
    })
    .await;

    send(
        &mut client_writer,
        json!({"type": "message", "id": 6, "content": "try bash in default mode"}),
    )
    .await;
    let ServerEvent::PermissionRequest {
        session_id,
        request_id,
        tool_name,
        ..
    } = until(&mut client_reader, |e| {
        matches!(e, ServerEvent::PermissionRequest { .. })
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(tool_name, "bash");

    // Respond on the SAME connection while the turn holds the Agent lock.
    send(
        &mut client_writer,
        json!({
            "type": "permission_response",
            "id": 7,
            "session_id": session_id,
            "request_id": request_id,
            "decision": "deny",
        }),
    )
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Ack { id: 7 })
    })
    .await;
    until(&mut client_reader, |e| {
        matches!(e, ServerEvent::Done { id: 6 })
    })
    .await;

    drop(client_writer);
    drop(client_reader);
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server task shutdown")
        .unwrap()
        .unwrap();
}

#[derive(Clone)]
struct TelegramSocketProvider {
    model: Arc<std::sync::Mutex<String>>,
}

impl Default for TelegramSocketProvider {
    fn default() -> Self {
        Self {
            model: Arc::new(std::sync::Mutex::new("model-a".into())),
        }
    }
}

#[async_trait]
impl Provider for TelegramSocketProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::TextDelta("telegram ok".into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }

    fn name(&self) -> &str {
        "telegram-socket-test"
    }

    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }

    fn set_model(&self, model: &str) -> Result<()> {
        *self.model.lock().unwrap() = model.to_string();
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            model: Arc::new(std::sync::Mutex::new(self.model())),
        })
    }
}

#[tokio::test]
async fn telegram_socket_rejects_missing_session_fans_out_set_route_and_restores_peer_stdin() {
    use serde_json::json;

    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let provider_template: Arc<dyn Provider> = Arc::new(TelegramSocketProvider::default());
    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let global_session_id = Arc::new(RwLock::new(String::new()));
    let client_count = Arc::new(RwLock::new(0usize));
    let client_connections = Arc::new(RwLock::new(HashMap::new()));
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let shared_context = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let file_touch = FileTouchService::new();
    let channel_subscriptions = Arc::new(RwLock::new(HashMap::new()));
    let channel_subscriptions_by_session = Arc::new(RwLock::new(HashMap::new()));
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
    let event_history = Arc::new(RwLock::new(std::collections::VecDeque::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _) = broadcast::channel(16);
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());
    let shutdown_signals = Arc::new(RwLock::new(HashMap::new()));
    let soft_interrupt_queues = Arc::new(RwLock::new(HashMap::new()));

    let spawn_conn = |stream: crate::transport::Stream| {
        tokio::spawn(handle_client(
            stream,
            Arc::clone(&sessions),
            broadcast::channel(8).0,
            Arc::clone(&provider_template),
            Arc::new(RwLock::new(false)),
            Arc::clone(&global_session_id),
            Arc::clone(&client_count),
            Arc::clone(&client_connections),
            Arc::clone(&swarm_members),
            Arc::clone(&swarms_by_id),
            Arc::clone(&shared_context),
            Arc::clone(&swarm_plans),
            Arc::clone(&swarm_coordinators),
            file_touch.clone(),
            Arc::clone(&channel_subscriptions),
            Arc::clone(&channel_subscriptions_by_session),
            Arc::clone(&client_debug_state),
            broadcast::channel(8).0,
            Arc::clone(&event_history),
            Arc::clone(&event_counter),
            swarm_event_tx.clone(),
            "rayu-test".to_string(),
            "T".to_string(),
            Arc::clone(&mcp_pool),
            Arc::clone(&shutdown_signals),
            Arc::clone(&soft_interrupt_queues),
            AwaitMembersRuntime::default(),
            SwarmMutationRuntime::default(),
        ))
    };

    async fn send(writer: &mut crate::transport::WriteHalf, value: serde_json::Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn until(
        reader: &mut BufReader<crate::transport::ReadHalf>,
        predicate: impl Fn(&ServerEvent) -> bool,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).await.unwrap();
                assert!(n > 0, "unexpected EOF before expected daemon event");
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("daemon event timeout")
    }

    // 1a. Missing target without working_dir is rejected immediately before provisional setup.
    {
        let (srv, cli) = crate::transport::Stream::pair().expect("socket pair");
        let task = spawn_conn(srv);
        let (r, mut w) = cli.into_split();
        let mut r = BufReader::new(r);
        send(
            &mut w,
            json!({
                "type": "subscribe",
                "id": 1,
                "target_session_id": "session_missing_on_daemon",
                "client_name": "rayu-telegram",
            }),
        )
        .await;
        let ServerEvent::Error { id, message, .. } =
            until(&mut r, |e| matches!(e, ServerEvent::Error { id: 1, .. })).await
        else {
            unreachable!();
        };
        assert_eq!(id, 1);
        assert!(
            message.contains("Unknown session") || message.contains("no longer available"),
            "unexpected rejection error: {message}"
        );
        drop(w);
        drop(r);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("missing-session telegram task shutdown")
            .unwrap()
            .unwrap();
        assert!(
            sessions.read().await.is_empty(),
            "rejected telegram subscribe must not leak a provisional session"
        );
    }

    // 1b. DC-2: Missing target WITH working_dir hits the `else if is_telegram_client` branch
    //     and flushes ServerEvent::Error directly before teardown (never raw EOF), cleaning up
    //     the temporary placeholder session immediately.
    {
        let (srv, cli) = crate::transport::Stream::pair().expect("socket pair");
        let task = spawn_conn(srv);
        let (r, mut w) = cli.into_split();
        let mut r = BufReader::new(r);
        send(
            &mut w,
            json!({
                "type": "subscribe",
                "id": 1,
                "working_dir": home._home.path(),
                "target_session_id": "session_missing_with_dir",
                "client_name": "rayu-telegram",
            }),
        )
        .await;
        let ServerEvent::Error { id, message, .. } =
            until(&mut r, |e| matches!(e, ServerEvent::Error { id: 1, .. })).await
        else {
            unreachable!();
        };
        assert_eq!(id, 1);
        assert!(
            message.contains("no longer available"),
            "unexpected DC-2 rejection error: {message}"
        );
        drop(w);
        drop(r);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("missing-session-with-dir telegram task shutdown")
            .unwrap()
            .unwrap();
        assert!(
            sessions.read().await.is_empty(),
            "rejected telegram subscribe with working_dir must not leak a provisional session"
        );
    }

    // 2. Open an interactive session on client 1 and record its stdin_request_tx.
    let (srv1, cli1) = crate::transport::Stream::pair().expect("socket pair");
    let task1 = spawn_conn(srv1);
    let (r1, mut w1) = cli1.into_split();
    let mut r1 = BufReader::new(r1);
    send(
        &mut w1,
        json!({
            "type": "subscribe",
            "id": 1,
            "working_dir": home._home.path(),
        }),
    )
    .await;
    let ServerEvent::SessionId { session_id } =
        until(&mut r1, |e| matches!(e, ServerEvent::SessionId { .. })).await
    else {
        unreachable!();
    };
    until(&mut r1, |e| matches!(e, ServerEvent::Done { id: 1 })).await;

    let agent = sessions
        .read()
        .await
        .get(&session_id)
        .cloned()
        .expect("interactive session registered");
    let interactive_stdin = agent
        .lock()
        .await
        .stdin_request_tx_for_tests()
        .expect("interactive stdin_request_tx set");

    // Configure an active local Telegram link so ticket validation succeeds.
    let mut link = crate::telegram_remote::Link::new(
        "test_bot".into(),
        rayucode_base::telegram::remote::Mode::BotFather {
            token: "123:abc".into(),
            bot_id: 123,
        },
    );
    link.owner = Some(42);
    assert!(crate::telegram_remote::replace(None, Some(&link)).unwrap());

    // 3. Attach rayu-telegram to the live interactive session.
    let (srv2, cli2) = crate::transport::Stream::pair().expect("socket pair");
    let task2 = spawn_conn(srv2);
    let (r2, mut w2) = cli2.into_split();
    let mut r2 = BufReader::new(r2);
    send(
        &mut w2,
        json!({
            "type": "subscribe",
            "id": 1,
            "target_session_id": session_id,
            "client_name": "rayu-telegram",
        }),
    )
    .await;
    let ServerEvent::SessionId {
        session_id: attached_id,
    } = until(&mut r2, |e| matches!(e, ServerEvent::SessionId { .. })).await
    else {
        unreachable!();
    };
    assert_eq!(attached_id, session_id);

    // Subscribe must NOT hijack the interactive client's stdin forwarder.
    let after_subscribe_stdin = agent
        .lock()
        .await
        .stdin_request_tx_for_tests()
        .expect("stdin_request_tx still present");
    assert!(
        after_subscribe_stdin.same_channel(&interactive_stdin),
        "rayu-telegram Subscribe must not hijack interactive stdin_request_tx"
    );

    // 4. DC-6: Request::SetRoute from rayu-telegram fans out ModelChanged (id=0) to client 1.
    send(
        &mut w2,
        serde_json::to_value(Request::SetRoute {
            id: 2,
            selection: crate::provider::RouteSelection {
                model: "model-b".into(),
                runtime_key: rayucode_provider_core::RuntimeKey::Current,
                api_method: "current".into(),
                provider_label: "Telegram Socket Test".into(),
                detail: String::new(),
            },
            automatic_failover: false,
        })
        .unwrap(),
    )
    .await;
    let ServerEvent::ModelChanged {
        id: tg_id,
        model: tg_model,
        error: tg_err,
        ..
    } = until(&mut r2, |e| {
        matches!(e, ServerEvent::ModelChanged { id: 2, .. })
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(tg_id, 2);
    assert_eq!(tg_model, "model-b");
    assert!(tg_err.is_none());

    let ServerEvent::ModelChanged {
        id: peer_id,
        model: peer_model,
        error: peer_err,
        ..
    } = until(&mut r1, |e| matches!(e, ServerEvent::ModelChanged { .. })).await
    else {
        unreachable!();
    };
    assert_eq!(peer_id, 0);
    assert_eq!(peer_model, "model-b");
    assert!(peer_err.is_none());

    // 5. DC-7: Run a Telegram turn (borrowing stdin) and disconnect; interactive
    //    client's stdin_request_tx must be restored afterward.
    let ticket = crate::telegram_remote::ticket(&session_id, link.generation);
    send(
        &mut w2,
        json!({
            "type": "message",
            "id": 3,
            "content": "hello from telegram",
            "system_reminder": ticket,
        }),
    )
    .await;
    until(&mut r2, |e| matches!(e, ServerEvent::Done { id: 3 })).await;

    drop(w2);
    drop(r2);
    tokio::time::timeout(Duration::from_secs(5), task2)
        .await
        .expect("telegram client task shutdown")
        .unwrap()
        .unwrap();

    let after_turn_stdin = agent
        .lock()
        .await
        .stdin_request_tx_for_tests()
        .expect("interactive stdin_request_tx restored after Telegram turn");
    assert!(
        after_turn_stdin.same_channel(&interactive_stdin),
        "interactive stdin_request_tx must be restored after Telegram turn finishes"
    );

    drop(w1);
    drop(r1);
    tokio::time::timeout(Duration::from_secs(5), task1)
        .await
        .expect("interactive client task shutdown")
        .unwrap()
        .unwrap();
}

/// Regression test for post-reload missing-session Subscribe deadlock:
/// When auto-update reloads a client whose previous idle session was never
/// persisted to disk, the re-execed client sends a target-aware `Subscribe`
/// with `target_session_id: Some(missing_id)` and does NOT send a separate
/// `GetHistory`. The server must fall back to a fresh session, bind its
/// `working_dir`, send bootstrap `ServerEvent::History` BEFORE `Done`, emit
/// `PermissionModeChanged`, and immediately accept prompts on that session.
#[tokio::test]
async fn target_aware_subscribe_missing_session_sends_bootstrap_history_and_accepts_messages() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let provider_template: Arc<dyn Provider> = Arc::new(TerminalSocketProvider {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
        ..Default::default()
    });

    let sessions: SessionAgents =
        Arc::new(crate::server::SessionManager::from_agents(HashMap::new()));
    let global_session_id = Arc::new(RwLock::new(String::new()));
    let client_count = Arc::new(RwLock::new(0usize));
    let client_connections = Arc::new(RwLock::new(HashMap::new()));
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::new()));
    let shared_context = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = Arc::new(RwLock::new(HashMap::new()));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let file_touch = FileTouchService::new();
    let channel_subscriptions = Arc::new(RwLock::new(HashMap::new()));
    let channel_subscriptions_by_session = Arc::new(RwLock::new(HashMap::new()));
    let client_debug_state = Arc::new(RwLock::new(ClientDebugState::default()));
    let (debug_response_tx, _) = broadcast::channel(8);
    let event_history = Arc::new(RwLock::new(std::collections::VecDeque::new()));
    let event_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (swarm_event_tx, _) = broadcast::channel(8);
    let (global_event_tx, _) = broadcast::channel(8);
    let global_is_processing = Arc::new(RwLock::new(false));
    let shutdown_signals = Arc::new(RwLock::new(HashMap::new()));
    let soft_interrupt_queues: SessionInterruptQueues = Arc::new(RwLock::new(HashMap::new()));
    let mcp_pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());

    let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
    let server_task = tokio::spawn(handle_client(
        server_stream,
        Arc::clone(&sessions),
        global_event_tx,
        provider_template,
        global_is_processing,
        global_session_id,
        client_count,
        Arc::clone(&client_connections),
        swarm_members,
        swarms_by_id,
        shared_context,
        swarm_plans,
        swarm_coordinators,
        file_touch,
        channel_subscriptions,
        channel_subscriptions_by_session,
        client_debug_state,
        debug_response_tx,
        event_history,
        event_counter,
        swarm_event_tx,
        "rayu-test".to_string(),
        "🧪".to_string(),
        mcp_pool,
        shutdown_signals,
        soft_interrupt_queues,
        AwaitMembersRuntime::default(),
        SwarmMutationRuntime::default(),
    ));

    let (client_reader, mut client_writer) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_reader);

    use serde_json::json;
    let missing_id = "session_unsaved_before_update_reload";
    let sub = json!({
        "type": "subscribe",
        "id": 1,
        "working_dir": home._home.path(),
        "target_session_id": missing_id,
        "supports_turn_identity": true,
        "supports_permissions": true,
        "default_permission_mode": "plan",
    });
    client_writer
        .write_all(format!("{sub}\n").as_bytes())
        .await
        .unwrap();

    let mut history_session_id: Option<String> = None;
    let mut bound_session_id: Option<String> = None;
    let mut saw_permission_mode = false;
    let mut saw_done_before_history = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut line = String::new();
            assert!(client_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::History {
                    id: 1, session_id, ..
                } => {
                    history_session_id = Some(session_id);
                }
                ServerEvent::SessionId { session_id } => {
                    bound_session_id = Some(session_id);
                }
                ServerEvent::PermissionModeChanged { mode, .. }
                    if mode == crate::protocol::PermissionMode::Plan =>
                {
                    saw_permission_mode = true;
                }
                ServerEvent::Done { id: 1 } => {
                    if history_session_id.is_none() {
                        saw_done_before_history = true;
                    }
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("subscribe should complete with History + Done");

    let fallback_id = history_session_id.expect(
        "missing-target Subscribe must emit bootstrap ServerEvent::History for fallback session",
    );
    assert!(
        !saw_done_before_history,
        "ServerEvent::History must arrive before Subscribe Done"
    );
    assert_ne!(
        fallback_id, missing_id,
        "fallback session must have a fresh session id"
    );
    assert_eq!(bound_session_id.as_deref(), Some(fallback_id.as_str()));

    // PermissionModeChanged is queued right after handle_subscribe; drain it if
    // it arrived after Done on the channel, then send an interactive prompt.
    let msg = json!({"type": "message", "id": 2, "content": "hello after auto-update reload"});
    client_writer
        .write_all(format!("{msg}\n").as_bytes())
        .await
        .unwrap();
    let mut saw_text = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut line = String::new();
            assert!(client_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::PermissionModeChanged { mode, .. }
                    if mode == crate::protocol::PermissionMode::Plan =>
                {
                    saw_permission_mode = true;
                }
                ServerEvent::TurnEvent { identity, event } => {
                    assert!(identity.turn_id > 0);
                    match *event {
                        ServerEvent::TextDelta { text } if text.contains("completed") => {
                            saw_text = true;
                        }
                        ServerEvent::Done { id: 2 } => break,
                        _ => {}
                    }
                }
                ServerEvent::TextDelta { text } if text.contains("completed") => {
                    saw_text = true;
                }
                ServerEvent::Done { id: 2 } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("prompt after missing-target Subscribe fallback should complete");
    assert!(
        saw_text,
        "assistant response must stream on fallback session"
    );
    assert!(
        saw_permission_mode,
        "requested permission mode must apply to fallback session"
    );

    drop(client_writer);
    drop(client_reader);
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server task shutdown")
        .unwrap()
        .unwrap();
}

#[derive(Clone)]
struct ProductTrackingProvider {
    product: Arc<std::sync::Mutex<rayucode_core::product::Product>>,
}

impl ProductTrackingProvider {
    fn new() -> Self {
        Self {
            product: Arc::new(std::sync::Mutex::new(
                rayucode_core::product::Product::current(),
            )),
        }
    }
}

#[async_trait]
impl Provider for ProductTrackingProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let p = self.client_product();
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::TextDelta(format!("reply-for-{}", p.as_str()))),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }

    fn name(&self) -> &str {
        "product-tracking-test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            product: Arc::new(std::sync::Mutex::new(self.client_product())),
        })
    }

    fn set_client_product(&self, product: rayucode_core::product::Product) {
        *self.product.lock().unwrap_or_else(|e| e.into_inner()) = product;
    }

    fn client_product(&self) -> rayucode_core::product::Product {
        *self.product.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct SharedDaemonTestHarness {
    sessions: SessionAgents,
    global_event_tx: broadcast::Sender<ServerEvent>,
    provider_template: Arc<dyn Provider>,
    global_is_processing: Arc<RwLock<bool>>,
    global_session_id: Arc<RwLock<String>>,
    client_count: Arc<RwLock<usize>>,
    client_connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    swarm_members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    shared_context: Arc<RwLock<HashMap<String, HashMap<String, SharedContext>>>>,
    swarm_plans: Arc<RwLock<HashMap<String, VersionedPlan>>>,
    swarm_coordinators: Arc<RwLock<HashMap<String, String>>>,
    file_touch: FileTouchService,
    channel_subscriptions: ChannelSubscriptions,
    channel_subscriptions_by_session: ChannelSubscriptions,
    client_debug_state: Arc<RwLock<ClientDebugState>>,
    debug_response_tx: broadcast::Sender<(u64, String)>,
    event_history: Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: broadcast::Sender<SwarmEvent>,
    mcp_pool: Arc<crate::mcp::SharedMcpPool>,
    shutdown_signals: Arc<RwLock<HashMap<String, crate::agent::InterruptSignal>>>,
    soft_interrupt_queues: SessionInterruptQueues,
}

impl SharedDaemonTestHarness {
    fn new(provider_template: Arc<dyn Provider>) -> Self {
        let (debug_response_tx, _) = broadcast::channel(8);
        let (swarm_event_tx, _) = broadcast::channel(8);
        let (global_event_tx, _) = broadcast::channel(8);
        Self {
            sessions: Arc::new(crate::server::SessionManager::from_agents(HashMap::new())),
            global_event_tx,
            provider_template,
            global_is_processing: Arc::new(RwLock::new(false)),
            global_session_id: Arc::new(RwLock::new(String::new())),
            client_count: Arc::new(RwLock::new(0)),
            client_connections: Arc::new(RwLock::new(HashMap::new())),
            swarm_members: Arc::new(RwLock::new(HashMap::new())),
            swarms_by_id: Arc::new(RwLock::new(HashMap::new())),
            shared_context: Arc::new(RwLock::new(HashMap::new())),
            swarm_plans: Arc::new(RwLock::new(HashMap::new())),
            swarm_coordinators: Arc::new(RwLock::new(HashMap::new())),
            file_touch: FileTouchService::new(),
            channel_subscriptions: Arc::new(RwLock::new(HashMap::new())),
            channel_subscriptions_by_session: Arc::new(RwLock::new(HashMap::new())),
            client_debug_state: Arc::new(RwLock::new(ClientDebugState::default())),
            debug_response_tx,
            event_history: Arc::new(RwLock::new(std::collections::VecDeque::new())),
            event_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            swarm_event_tx,
            mcp_pool: Arc::new(crate::mcp::SharedMcpPool::from_default_config()),
            shutdown_signals: Arc::new(RwLock::new(HashMap::new())),
            soft_interrupt_queues: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn connect(
        &self,
    ) -> (
        BufReader<crate::transport::ReadHalf>,
        crate::transport::WriteHalf,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (server_stream, client_stream) = crate::transport::Stream::pair().expect("socket pair");
        let task = tokio::spawn(handle_client(
            server_stream,
            Arc::clone(&self.sessions),
            self.global_event_tx.clone(),
            Arc::clone(&self.provider_template),
            Arc::clone(&self.global_is_processing),
            Arc::clone(&self.global_session_id),
            Arc::clone(&self.client_count),
            Arc::clone(&self.client_connections),
            Arc::clone(&self.swarm_members),
            Arc::clone(&self.swarms_by_id),
            Arc::clone(&self.shared_context),
            Arc::clone(&self.swarm_plans),
            Arc::clone(&self.swarm_coordinators),
            self.file_touch.clone(),
            Arc::clone(&self.channel_subscriptions),
            Arc::clone(&self.channel_subscriptions_by_session),
            Arc::clone(&self.client_debug_state),
            self.debug_response_tx.clone(),
            Arc::clone(&self.event_history),
            Arc::clone(&self.event_counter),
            self.swarm_event_tx.clone(),
            "rayu-shared-test".to_string(),
            "🧪".to_string(),
            Arc::clone(&self.mcp_pool),
            Arc::clone(&self.shutdown_signals),
            Arc::clone(&self.soft_interrupt_queues),
            AwaitMembersRuntime::default(),
            SwarmMutationRuntime::default(),
        ));
        let (reader, writer) = client_stream.into_split();
        (BufReader::new(reader), writer, task)
    }

    async fn ping(&self) -> (Vec<String>, HashMap<String, Vec<String>>) {
        let (mut reader, mut writer, task) = self.connect();
        let req = serde_json::json!({"type": "ping", "id": 9001});
        writer
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if let ServerEvent::Pong {
                    capabilities,
                    session_active_products,
                    ..
                } = event
                {
                    return (capabilities, session_active_products.unwrap_or_default());
                }
            }
        })
        .await
        .expect("pong timeout");
        drop(writer);
        drop(reader);
        let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
        res
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn shared_daemon_multi_ui_mirroring_active_products_and_peer_messages() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let prev_gate = std::env::var_os("USE_RAYU_OAUTH");
    crate::env::set_var("USE_RAYU_OAUTH", "0");
    struct RestoreGate(Option<std::ffi::OsString>);
    impl Drop for RestoreGate {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => crate::env::set_var("USE_RAYU_OAUTH", v),
                None => crate::env::remove_var("USE_RAYU_OAUTH"),
            }
        }
    }
    let _restore_gate = RestoreGate(prev_gate);
    let _allow_other = crate::rayu::scoped_other_providers_enabled_for_tests(true);

    let harness = SharedDaemonTestHarness::new(Arc::new(ProductTrackingProvider::new()));

    // 1. Desktop subscribes and opens a new session.
    let (mut desktop_reader, mut desktop_writer, desktop_task) = harness.connect();
    let desktop_sub = serde_json::json!({
        "type": "subscribe",
        "id": 1,
        "working_dir": home._home.path(),
        "supports_permissions": true,
        "default_permission_mode": "default",
        "client_product": "desktop",
        "client_instance_id": "win-desktop-1",
    });
    desktop_writer
        .write_all(format!("{desktop_sub}\n").as_bytes())
        .await
        .unwrap();

    let mut session_id = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(desktop_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::SessionId { session_id: sid } => session_id = sid,
                ServerEvent::Done { id: 1 } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("desktop subscribe");
    assert!(!session_id.is_empty());

    // 2. VS Code attaches to the SAME live session (even with allow_session_takeover=true).
    // Cross-product clients MUST coexist instead of disconnecting Desktop.
    let (mut vscode_reader, mut vscode_writer, vscode_task) = harness.connect();
    let vscode_sub = serde_json::json!({
        "type": "subscribe",
        "id": 10,
        "working_dir": home._home.path(),
        "target_session_id": session_id,
        "allow_session_takeover": true,
        "supports_permissions": true,
        "default_permission_mode": "default",
        "client_product": "vscode",
        "client_instance_id": "win-vscode-1",
    });
    vscode_writer
        .write_all(format!("{vscode_sub}\n").as_bytes())
        .await
        .unwrap();

    let mut vscode_bound_id = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(vscode_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::History {
                    session_id: sid, ..
                }
                | ServerEvent::SessionId { session_id: sid } => vscode_bound_id = sid,
                ServerEvent::Done { id: 10 } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("vscode target attach");
    assert_eq!(vscode_bound_id, session_id);

    // 3. Ping reports shared capabilities + sorted active products ["desktop", "vscode"].
    let (caps, active_map) = harness.ping().await;
    assert!(caps.iter().any(|c| c == "shared_daemon_v1"));
    assert!(caps.iter().any(|c| c == "multi_product_sessions"));
    assert_eq!(
        active_map.get(&session_id).cloned(),
        Some(vec!["desktop".to_string(), "vscode".to_string()])
    );
    assert_eq!(
        crate::storage::session_active_products(&session_id),
        vec![
            rayucode_core::product::Product::Desktop,
            rayucode_core::product::Product::Vscode,
        ]
    );

    // 4. Desktop sends a prompt; VS Code mirrors PeerUserMessage(product="desktop") + reply + Done.
    let msg = serde_json::json!({"type": "message", "id": 2, "content": "hello from desktop"});
    desktop_writer
        .write_all(format!("{msg}\n").as_bytes())
        .await
        .unwrap();

    let mut saw_peer_prompt = false;
    let mut saw_peer_reply = false;
    let mut saw_peer_done = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(saw_peer_prompt && saw_peer_reply && saw_peer_done) {
            let mut line = String::new();
            assert!(vscode_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::PeerUserMessage { content, product } => {
                    assert_eq!(content, "hello from desktop");
                    assert_eq!(product.as_deref(), Some("desktop"));
                    saw_peer_prompt = true;
                }
                ServerEvent::TextDelta { text } if text.contains("reply-for-desktop") => {
                    saw_peer_reply = true;
                }
                ServerEvent::Done { id: 2 } => {
                    saw_peer_done = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("vscode should mirror desktop turn live");

    // Drain Desktop's own turn completion.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(desktop_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            if matches!(event, ServerEvent::Done { id: 2 }) {
                break;
            }
        }
    })
    .await
    .expect("desktop turn done");

    // 5. Closing Desktop leaves VS Code connected and updates active_products -> ["vscode"].
    drop(desktop_writer);
    drop(desktop_reader);
    tokio::time::timeout(Duration::from_secs(5), desktop_task)
        .await
        .expect("desktop disconnect cleanup")
        .unwrap()
        .unwrap();

    let (_, after_disconnect) = harness.ping().await;
    assert_eq!(
        after_disconnect.get(&session_id).cloned(),
        Some(vec!["vscode".to_string()])
    );

    // VS Code can still run its own turn on the preserved live session.
    let vs_msg =
        serde_json::json!({"type": "message", "id": 11, "content": "follow up from vscode"});
    vscode_writer
        .write_all(format!("{vs_msg}\n").as_bytes())
        .await
        .unwrap();
    let mut saw_vscode_reply = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(vscode_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::TextDelta { text } if text.contains("reply-for-vscode") => {
                    saw_vscode_reply = true;
                }
                ServerEvent::Done { id: 11 } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("vscode turn after desktop closed");
    assert!(saw_vscode_reply);

    drop(vscode_writer);
    drop(vscode_reader);
    let _ = tokio::time::timeout(Duration::from_secs(5), vscode_task).await;
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn shared_daemon_sec3_cli_full_manage_never_escalates_desktop_default_session() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let harness = SharedDaemonTestHarness::new(Arc::new(ProductTrackingProvider::new()));

    // Desktop opens session in Default (Ask) mode.
    let (mut desktop_reader, mut desktop_writer, desktop_task) = harness.connect();
    let desktop_sub = serde_json::json!({
        "type": "subscribe",
        "id": 1,
        "working_dir": home._home.path(),
        "supports_permissions": true,
        "default_permission_mode": "default",
        "client_product": "desktop",
    });
    desktop_writer
        .write_all(format!("{desktop_sub}\n").as_bytes())
        .await
        .unwrap();

    let mut session_id = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(desktop_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::SessionId { session_id: sid } => session_id = sid,
                ServerEvent::Done { id: 1 } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("desktop subscribe");

    // CLI attaches requesting FullManage default -> must stay Default and be told via PermissionModeChanged.
    let (mut cli_reader, mut cli_writer, cli_task) = harness.connect();
    let cli_sub = serde_json::json!({
        "type": "subscribe",
        "id": 2,
        "working_dir": home._home.path(),
        "target_session_id": session_id,
        "supports_permissions": true,
        "default_permission_mode": "full_manage",
        "client_product": "cli",
    });
    cli_writer
        .write_all(format!("{cli_sub}\n").as_bytes())
        .await
        .unwrap();

    let mut observed_mode = None;
    let mut saw_done = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(saw_done && observed_mode.is_some()) {
            let mut line = String::new();
            assert!(cli_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::PermissionModeChanged { mode, .. } => observed_mode = Some(mode),
                ServerEvent::Done { id: 2 } => saw_done = true,
                _ => {}
            }
        }
    })
    .await
    .expect("cli attach should receive PermissionModeChanged(Default)");
    assert_eq!(
        observed_mode,
        Some(crate::protocol::PermissionMode::Default),
        "SEC-3: attaching FullManage CLI must never silently escalate a Default Ask Desktop session"
    );

    drop(cli_writer);
    drop(cli_reader);
    drop(desktop_writer);
    drop(desktop_reader);
    let _ = tokio::time::timeout(Duration::from_secs(5), cli_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), desktop_task).await;
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn shared_daemon_sec6_auth_gate_and_sec8_invalid_product_rejection() {
    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let keys = [
        "RAYU_AUTH_CONFIG_DIR",
        "USE_RAYU_OAUTH",
        "RAYU_PRODUCT",
        "RAYU_API_KEY",
    ];
    let saved: Vec<(&str, Option<std::ffi::OsString>)> =
        keys.iter().map(|k| (*k, std::env::var_os(k))).collect();
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(val) => crate::env::set_var(k, val),
                    None => crate::env::remove_var(k),
                }
            }
        }
    }
    let _restore = RestoreEnv(saved);
    crate::env::set_var("RAYU_AUTH_CONFIG_DIR", home._home.path());
    crate::env::set_var("USE_RAYU_OAUTH", "1");
    crate::env::remove_var("RAYU_PRODUCT");
    crate::env::remove_var("RAYU_API_KEY");

    // Sign in Desktop ONLY; VS Code has no session.
    let desktop_session = crate::rayu::RayuSession {
        access_token: "desktop-only-token".into(),
        refresh_token: "desktop-only-refresh".into(),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        user: crate::rayu::RayuSessionUser {
            id: 42,
            email: Some("desktop@example.invalid".into()),
            display_name: Some("Desktop User".into()),
            avatar_url: None,
            role: "user".into(),
        },
    };
    crate::rayu::write_session_for(rayucode_core::product::Product::Desktop, &desktop_session)
        .expect("write desktop session");
    assert!(!crate::rayu::auth_gate_active_for(
        rayucode_core::product::Product::Desktop
    ));
    assert!(crate::rayu::auth_gate_active_for(
        rayucode_core::product::Product::Vscode
    ));

    let harness = SharedDaemonTestHarness::new(Arc::new(ProductTrackingProvider::new()));

    // SEC-8: Malformed client_product is rejected immediately.
    let (mut bad_reader, mut bad_writer, bad_task) = harness.connect();
    let bad_sub = serde_json::json!({
        "type": "subscribe",
        "id": 99,
        "working_dir": home._home.path(),
        "client_product": "../../etc/passwd",
    });
    bad_writer
        .write_all(format!("{bad_sub}\n").as_bytes())
        .await
        .unwrap();
    let mut bad_line = String::new();
    tokio::time::timeout(Duration::from_secs(5), bad_reader.read_line(&mut bad_line))
        .await
        .expect("bad product error")
        .unwrap();
    let bad_event: ServerEvent = serde_json::from_str(&bad_line).unwrap();
    assert!(
        matches!(bad_event, ServerEvent::Error { id: 99, ref message, .. } if message.contains("Invalid client_product")),
        "expected SEC-8 Invalid client_product error, got {bad_event:?}"
    );
    drop(bad_writer);
    drop(bad_reader);
    let _ = tokio::time::timeout(Duration::from_secs(3), bad_task).await;

    // SEC-6: Desktop turn succeeds; signed-out VS Code turn on the SAME session is blocked before Ack.
    let (mut desktop_reader, mut desktop_writer, desktop_task) = harness.connect();
    let desktop_sub = serde_json::json!({
        "type": "subscribe",
        "id": 1,
        "working_dir": home._home.path(),
        "client_product": "desktop",
    });
    desktop_writer
        .write_all(format!("{desktop_sub}\n").as_bytes())
        .await
        .unwrap();
    let mut session_id = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(desktop_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::SessionId { session_id: sid } => session_id = sid,
                ServerEvent::Done { id: 1 } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("desktop subscribe");

    let desktop_msg = serde_json::json!({"type": "message", "id": 2, "content": "desktop allowed"});
    desktop_writer
        .write_all(format!("{desktop_msg}\n").as_bytes())
        .await
        .unwrap();
    let mut saw_desktop_done = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(desktop_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            if matches!(event, ServerEvent::Done { id: 2 }) {
                saw_desktop_done = true;
                break;
            }
        }
    })
    .await
    .expect("desktop prompt should succeed");
    assert!(saw_desktop_done);

    // Now signed-out VS Code attaches to the SAME session and tries to send a message.
    let (mut vscode_reader, mut vscode_writer, vscode_task) = harness.connect();
    let vscode_sub = serde_json::json!({
        "type": "subscribe",
        "id": 10,
        "working_dir": home._home.path(),
        "target_session_id": session_id,
        "client_product": "vscode",
    });
    vscode_writer
        .write_all(format!("{vscode_sub}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(vscode_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            if matches!(event, ServerEvent::Done { id: 10 }) {
                break;
            }
        }
    })
    .await
    .expect("vscode subscribe");

    let vscode_msg =
        serde_json::json!({"type": "message", "id": 11, "content": "should be blocked"});
    vscode_writer
        .write_all(format!("{vscode_msg}\n").as_bytes())
        .await
        .unwrap();
    let mut saw_auth_gate_error = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(vscode_reader.read_line(&mut line).await.unwrap() > 0);
            let event: ServerEvent = serde_json::from_str(&line).unwrap();
            match event {
                ServerEvent::Ack { id: 11 } => {
                    panic!("SEC-6: signed-out VS Code must be rejected BEFORE Ack");
                }
                ServerEvent::Error {
                    id: 11, message, ..
                } => {
                    assert_eq!(message, crate::rayu::auth_gate_error_message());
                    saw_auth_gate_error = true;
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("vscode auth gate error");
    assert!(saw_auth_gate_error);

    drop(vscode_writer);
    drop(vscode_reader);
    drop(desktop_writer);
    drop(desktop_reader);
    let _ = tokio::time::timeout(Duration::from_secs(5), vscode_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), desktop_task).await;
}
