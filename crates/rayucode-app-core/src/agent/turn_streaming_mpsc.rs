use super::response_recovery::MalformedToolCallInfo;
use super::*;

use super::streaming::StreamUsageRecorder;

#[path = "tool_handoff.rs"]
mod tool_handoff;
pub(super) use tool_handoff::execute_with_background;
use tool_handoff::{
    auto_background_allowed, incomplete_turn_stop, reload_interrupted_tool_result,
    wait_for_tool_handoff,
};
impl Agent {
    pub(super) async fn run_turn_streaming_mpsc(
        &mut self,
        event_tx: mpsc::UnboundedSender<ServerEvent>,
    ) -> Result<()> {
        let initial_file_changes_rev = crate::file_changes::session_revision(&self.session.id);
        let result = self
            .run_turn_streaming_mpsc_inner(event_tx.clone(), initial_file_changes_rev)
            .await;
        // Always publish the authoritative file-changes snapshot before turn
        // completion (`Done`, cancel/interrupted, or error) whenever this turn
        // mutated any file or pending review items exist.
        let final_rev = crate::file_changes::session_revision(&self.session.id);
        let snapshot = crate::file_changes::snapshot_for_session(&self.session.id);
        if final_rev != initial_file_changes_rev || snapshot.total_pending_files > 0 {
            let _ = event_tx.send(ServerEvent::FileChangesState { snapshot });
        }
        result
    }

    async fn run_turn_streaming_mpsc_inner(
        &mut self,
        event_tx: mpsc::UnboundedSender<ServerEvent>,
        initial_file_changes_rev: u64,
    ) -> Result<()> {
        let _runtime_activity =
            crate::runtime_activity::global().try_enter_session(&self.session.id)?;
        self.ensure_session_lease()?;
        self.set_log_context();
        let usage_turn_id = self.model_usage_turn_id();
        let mut last_emitted_file_changes_rev = initial_file_changes_rev;
        // Mark this session as actively streaming for presence UIs (e.g. the
        // macOS menu bar indicator). Cleared automatically on every exit path.
        let _streaming_guard = crate::session::StreamingGuard::new(self.session.id.clone());
        // Register this turn's cancel signal in the process-global registry so
        // a cancel routed through *any* control handle for this session (even a
        // stale one built for a different agent object, e.g. after a
        // reattach/reload) aborts this in-flight stream immediately (issue #428).
        let _turn_cancel_guard = crate::turn_cancel_registry::register_active_turn(
            &self.session.id,
            self.graceful_shutdown.clone(),
        );
        let trace = trace_enabled();
        let telegram_turn = crate::telegram_remote::is_remote(self.session_id());
        let mut context_limit_retries = 0u32;
        let mut incomplete_continuations = 0u32;
        let mut empty_post_tool_continuations = 0u32;
        let mut fable_guardrail_reconsiderations = 0u32;
        let mut sequential_single_tool_rounds = 0u32;
        let mut batch_nudge_pending = false;
        let mut turn_tool_calls = 0usize;
        let mut todo_nudge_sent = false;
        let mut repeated_failures = super::turn_loops::RepeatedFailureTracker::default();
        let mut stuck_loop_nudge_pending = false;
        let mut consecutive_malformed_tool_rounds = 0u32;
        let mut turn_rayu_credits = rayucode_message_types::RayuCreditsAccumulator::new();
        let mut pending_unpersisted_rayu_credits =
            rayucode_message_types::RayuCreditsAccumulator::new();
        let mut turn_model_fallback_announced: Option<(String, String)> = None;
        self.last_turn_rayu_credits = None;

        'turn_loop: loop {
            // Never open a new provider request after a cancel. Several paths
            // `continue` this loop (compaction retry, incomplete/stranded
            // continuation, empty-response recovery, soft-interrupt injection),
            // and without this check an Esc that landed during a stream could
            // be followed by another full request, which looks to the user like
            // the interrupt was ignored (issue #732, regression of #428).
            if self.is_graceful_shutdown() {
                logging::info("Cancel observed at turn-loop head - not starting another request");
                break;
            }
            if let Some(block) = self.session.migration_lease_block() {
                logging::info(&format!(
                    "Session migrated mid-turn - stopping local turn loop: {block}"
                ));
                break;
            }
            let repaired = self.repair_missing_tool_outputs();
            if repaired > 0 {
                logging::warn(&format!(
                    "Recovered {} missing tool output(s) before API call",
                    repaired
                ));
            }
            // If `SetPermissionMode` arrived while the previous round held the
            // Agent mutex, clear the locked tool snapshot before rebuilding tool
            // definitions for the next provider request.
            if crate::tool::permission_gate::take_tools_invalidated(&self.session.id) {
                self.invalidate_sdk_tools();
            }
            // Keep transition notices in the transcript. The request's system
            // prompt carries the active permission mode.
            if let Some(notice) = crate::tool::permission_gate::take_mode_notice(&self.session.id) {
                self.add_message_with_display_role(
                    Role::User,
                    vec![ContentBlock::Text {
                        text: format!("<system-reminder>\n{notice}\n</system-reminder>"),
                        cache_control: None,
                    }],
                    Some(crate::session::StoredDisplayRole::System),
                );
            }
            // Start provider transport setup before deriving and potentially
            // compacting the request history. This is the first point where the
            // stable request settings are available.
            let (mut tools, mut split_prompt, request_mode, mut prompt_context_info) =
                self.provider_request_context().await;
            self.provider
                .prewarm(&tools, &split_prompt.static_part)
                .await;
            let (messages, compaction_event) = self.messages_for_provider_async().await;
            let compacted = compaction_event.is_some();
            if let Some(event) = compaction_event {
                // Reset cache tracker and tool lock on compaction since the message history changes
                self.cache_tracker.reset();
                self.kv_cache_monitor.reset();
                self.locked_tools = None;
                logging::info(&format!(
                    "Context compacted ({}{})",
                    event.trigger,
                    event
                        .pre_tokens
                        .map(|t| format!(" {} tokens", t))
                        .unwrap_or_default()
                ));
                let _ = event_tx.send(ServerEvent::Compaction {
                    trigger: event.trigger.clone(),
                    pre_tokens: event.pre_tokens,
                    post_tokens: event.post_tokens,
                    tokens_saved: event.tokens_saved,
                    duration_ms: event.duration_ms,
                    messages_dropped: event.messages_dropped,
                    messages_compacted: event.messages_compacted,
                    summary_chars: event.summary_chars,
                    active_messages: event.active_messages,
                });
            }
            if compacted
                || crate::tool::permission_gate::current_mode(&self.session.id) != request_mode
            {
                (tools, split_prompt, _, prompt_context_info) =
                    self.provider_request_context().await;
            }

            let messages: std::sync::Arc<[Message]> = messages.into();
            // Bounded non-blocking turn-1 local project BM25 memory recall + extraction hook
            let memory_pending = self
                .build_memory_prompt_for_turn_shared(
                    std::sync::Arc::clone(&messages),
                    Some(std::sync::Arc::new({
                        let event_tx = event_tx.clone();
                        move |event| {
                            let _ = event_tx.send(event);
                        }
                    })),
                )
                .await;
            // Use split prompt for better caching - static content cached, dynamic not
            self.log_prompt_prefix_accounting(&split_prompt, &tools, &prompt_context_info);

            // Check for client-side cache violations before memory injection.
            // Memory is an ephemeral suffix that changes each turn; tracking it would cause
            // false-positive violations every turn (prior turn's memory ≠ current history prefix).
            self.record_client_cache_request(&messages);

            // `messages` now owns the provider-facing request snapshot. Do not
            // retain the session's second, derived copy for the entire network
            // wait and response stream.
            self.session.release_provider_messages_cache();

            let mut cache_signature_messages =
                if crate::config::config().features.message_timestamps {
                    Message::with_timestamps(&messages)
                } else {
                    messages.iter().cloned().collect()
                };
            let mut ephemeral_signature_messages = Vec::new();

            // Inject memory as a user message at the end (preserves cache prefix)
            let mut messages_with_memory: Vec<Message> = messages.iter().cloned().collect();
            if let Some(memory) = memory_pending.as_ref() {
                let memory_count = memory.count.max(1);
                let computed_age_ms = memory.computed_at.elapsed().as_millis() as u64;
                crate::memory::record_injected_prompt(
                    &memory.prompt,
                    memory_count,
                    computed_age_ms,
                );
                self.record_memory_injection_in_session(memory);
                let _ = event_tx.send(ServerEvent::MemoryInjected {
                    count: memory_count,
                    prompt: memory.prompt.clone(),
                    display_prompt: memory.display_prompt.clone(),
                    prompt_chars: memory.prompt.chars().count(),
                    computed_age_ms,
                });
                let (memory_msg, persisted) = self.prepare_memory_injection_message(memory);
                if !persisted {
                    ephemeral_signature_messages.push(memory_msg.clone());
                } else {
                    cache_signature_messages.push(memory_msg.clone());
                }
                messages_with_memory.push(memory_msg);
            }
            if Self::should_inject_batch_nudge(
                batch_nudge_pending,
                tools.iter().any(|tool| tool.name == "batch"),
            ) {
                let nudge = Message::user(Self::BATCH_NUDGE);
                ephemeral_signature_messages.push(nudge.clone());
                messages_with_memory.push(nudge);
                batch_nudge_pending = false;
                sequential_single_tool_rounds = 0;
            }
            if Self::should_inject_todo_nudge(
                todo_nudge_sent,
                turn_tool_calls,
                tools.iter().any(|tool| tool.name == "todo"),
                crate::todo::load_todos(&self.session.id)
                    .map(|t| t.is_empty())
                    .unwrap_or(false),
            ) {
                let nudge = Message::user(Self::TODO_NUDGE);
                ephemeral_signature_messages.push(nudge.clone());
                messages_with_memory.push(nudge);
                todo_nudge_sent = true;
            }
            if stuck_loop_nudge_pending {
                let nudge = Message::user(Self::REPEATED_FAILURE_NUDGE);
                ephemeral_signature_messages.push(nudge.clone());
                messages_with_memory.push(nudge);
                stuck_loop_nudge_pending = false;
                repeated_failures.reset();
            }
            logging::info(&format!(
                "API call starting: {} messages, {} tools",
                messages_with_memory.len(),
                tools.len()
            ));
            let api_start = Instant::now();

            let stamped = crate::config::config()
                .features
                .message_timestamps
                .then(|| Message::with_timestamps(&messages_with_memory));
            let send_messages = stamped.as_deref().unwrap_or(&messages_with_memory);
            let prompt_has_recent_tool_result = Self::messages_end_with_tool_result(send_messages);
            let provider = Arc::clone(&self.provider);
            // Capture the model id the request was issued with. A provider may
            // transparently switch models mid-request (e.g. Anthropic's retired
            // `claude-fable-5` falls back to `claude-opus-4-8`). When that
            // happens the provider mutates its own model state, but the session
            // and clients still believe they are on the originally requested
            // model. Compare against this after the stream so we can emit a
            // `ModelChanged` and resync the UI/context-limit.
            let model_at_request_start = provider.model().to_string();
            let credential_at_request_start = provider.active_resolved_credential();
            let oauth_account_label_at_request_start = provider.serving_oauth_account_label();
            let oauth_email_at_request_start =
                crate::server::provider_oauth_email(provider.as_ref());
            let resume_session_id = self.provider_session_id.clone();
            self.last_status_detail = None;
            // Hash the whole system prompt, not only the static block.
            // Providers place the dynamic block ahead of the transcript (in
            // the system param or right after the latest user prompt), so a
            // change there is a harness-caused miss and must be attributed.
            let system_signature_text = if split_prompt.dynamic_part.is_empty() {
                std::borrow::Cow::Borrowed(split_prompt.static_part.as_str())
            } else {
                std::borrow::Cow::Owned(format!(
                    "{}\n\n{}",
                    split_prompt.static_part, split_prompt.dynamic_part
                ))
            };
            let kv_request = kv_cache_request_event(
                &cache_signature_messages,
                &tools,
                &system_signature_text,
                &ephemeral_signature_messages,
            );
            drop(system_signature_text);
            self.begin_kv_cache_monitor_request(&kv_request, &model_at_request_start);
            if let Err(error) = event_tx.send(kv_request) {
                logging::debug(&format!("KV request event receiver disconnected: {error}"));
            }
            // These vectors are only needed to build the cache telemetry event.
            // Explicitly release their deeply cloned transcript strings before
            // waiting for the provider stream.
            drop(cache_signature_messages);
            drop(ephemeral_signature_messages);
            let mut keepalive = stream_keepalive_ticker();
            let mut stream = {
                provider.set_session_id(&self.session.id);
                let mut complete_future = std::pin::pin!(provider.complete_split(
                    send_messages,
                    &tools,
                    &split_prompt.static_part,
                    &split_prompt.dynamic_part,
                    resume_session_id.as_deref(),
                ));
                loop {
                    tokio::select! {
                        _ = keepalive.tick() => {
                            send_stream_keepalive_mpsc(&event_tx);
                        }
                        _ = self.graceful_shutdown.notified() => {
                            logging::info(
                                "Graceful shutdown/cancel before API stream opened - stopping turn",
                            );
                            return Ok(());
                        }
                        result = &mut complete_future => {
                            self.sync_bound_account_route();
                            match result {
                                Ok(stream) => break stream,
                                Err(e) => {
                                    self.record_failed_account_route(&e.to_string());
                                    if self.try_auto_compact_after_context_limit(&e.to_string()) {
                                        context_limit_retries += 1;
                                        if context_limit_retries > Self::MAX_CONTEXT_LIMIT_RETRIES {
                                            logging::warn(
                                                "Context-limit compaction retry limit reached; giving up",
                                            );
                                            let _ = event_tx.send(ServerEvent::TurnStopped {
                                                reason: crate::protocol::TurnStopReason::LimitReached,
                                                message: format!("Context limit exceeded after {} compaction retries", Self::MAX_CONTEXT_LIMIT_RETRIES),
                                                provider_stop_reason: None,
                                                notice: None,
                                            });
                                            return Err(anyhow::anyhow!(
                                                "Context limit exceeded after {} compaction retries",
                                                Self::MAX_CONTEXT_LIMIT_RETRIES
                                            ));
                                        }
                                        let _ = event_tx.send(self.take_recovery_compaction_event());
                                        continue 'turn_loop;
                                    }
                                    return Err(e);
                                }
                            }
                        }
                    }
                }
            };

            // `complete_split` has consumed the request and returned an owned
            // response stream. Keeping these full transcript snapshots alive
            // while tokens arrive needlessly multiplies active-session memory.
            drop(stamped);
            drop(messages_with_memory);
            drop(memory_pending);
            drop(messages);
            drop(split_prompt);

            // Successful API call - reset retry counter
            context_limit_retries = 0;

            logging::info(&format!(
                "API stream opened in {:.2}s",
                api_start.elapsed().as_secs_f64()
            ));
            log_agent_provider_stream_lifecycle(
                logging::LogLevel::Info,
                self,
                "stream_opened",
                api_start,
                vec![("mode", "mpsc".to_string())],
            );

            let mut text_content = String::new();
            // Inline swarm worker output tap: publish a throttled tail of the
            // in-progress assistant text to the bus so a coordinator can render
            // a live inline gallery viewport.
            let inline_output_tap = self.inline_output_tap();
            let mut inline_tap_last = Instant::now()
                .checked_sub(std::time::Duration::from_millis(1000))
                .unwrap_or_else(Instant::now);
            // Throttled "this session is alive" marks while tokens stream, so
            // swarm status can distinguish a busy worker from a dead one
            // without paying a registry lock per token.
            let mut activity_mark_last = Instant::now()
                .checked_sub(std::time::Duration::from_secs(10))
                .unwrap_or_else(Instant::now);
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut current_tool: Option<String> = None;
            let mut streaming_tools: HashMap<String, (ToolCall, String)> = HashMap::new();
            let mut generated_image_contexts: Vec<Vec<ContentBlock>> = Vec::new();
            let mut usage_input: Option<u64> = None;
            let mut usage_output: Option<u64> = None;
            let mut usage_cache_read: Option<u64> = None;
            let mut usage_cache_creation: Option<u64> = None;
            let mut call_rayu_charge: Option<rayucode_message_types::RayuRequestCharge> = None;
            let mut usage_recorder = StreamUsageRecorder::new(&self.session.id);
            let mut saw_message_end = false;
            let mut stop_reason: Option<String> = None;
            let mut sdk_tool_results: std::collections::HashMap<String, (String, bool)> =
                std::collections::HashMap::new();
            let provider_name = self.provider.name().to_string();
            let store_reasoning_content =
                crate::provider::stores_reasoning_content_for_context(&provider_name);
            let mut reasoning_content = String::new();
            let mut reasoning_signature = String::new();
            // Whether a live reasoning region is currently streaming to the client.
            // Raw reasoning deltas are sent as `ReasoningDelta`; the client owns the
            // dim/italic styling and live partial-line rendering. We close the region
            // (via `ReasoningDone`) before real output or a tool call begins.
            let mut reasoning_open = false;
            // Last time hidden (non-displayed) reasoning activity was relayed
            // to clients as a keepalive; throttles issue #451 keepalives.
            let mut hidden_activity_last = Instant::now();
            let mut openai_reasoning_items: Vec<ContentBlock> = Vec::new();
            // Provider-executed tool items (e.g. native web search), stored
            // verbatim at their position in the response for exact replay.
            let mut provider_native_items =
                rayucode_message_types::provider_native::ProviderNativeItems::default();
            let mut provider_native_tracker =
                rayucode_message_types::provider_native::ProviderNativeTracker::default();
            let mut openai_native_compaction: Option<(String, usize, Option<u64>, String)> = None;
            let mut tool_id_to_name: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();

            let mut retry_after_compaction = false;
            let mut keepalive = stream_keepalive_ticker();
            loop {
                let next_event = std::pin::pin!(stream.next());
                let event = tokio::select! {
                    _ = keepalive.tick() => {
                        send_stream_keepalive_mpsc(&event_tx);
                        continue;
                    }
                    _ = self.graceful_shutdown.notified() => {
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Warn,
                            self,
                            "stream_cancelled",
                            api_start,
                            vec![
                                ("mode", "mpsc".to_string()),
                                ("reason", "graceful_shutdown".to_string()),
                            ],
                        );
                        logging::info(
                            "Graceful shutdown/cancel while waiting for API stream event - stopping stream",
                        );
                        break;
                    }
                    event = next_event => event,
                };

                if activity_mark_last.elapsed() >= std::time::Duration::from_secs(2) {
                    activity_mark_last = Instant::now();
                    crate::session_metrics::record_activity(&self.session.id);
                }
                let Some(event) = event else {
                    log_agent_provider_stream_lifecycle(
                        if saw_message_end {
                            logging::LogLevel::Info
                        } else {
                            logging::LogLevel::Warn
                        },
                        self,
                        "stream_eof",
                        api_start,
                        vec![
                            ("mode", "mpsc".to_string()),
                            ("saw_message_end", saw_message_end.to_string()),
                        ],
                    );
                    break;
                };
                let event = match event {
                    Ok(event) => event,
                    Err(e) => {
                        self.record_failed_account_route(&e.to_string());
                        usage_recorder.finish();
                        let err_str = e.to_string();
                        if self.try_auto_compact_after_context_limit(&err_str) {
                            log_agent_provider_stream_lifecycle(
                                logging::LogLevel::Warn,
                                self,
                                "stream_error_retry_after_compaction",
                                api_start,
                                vec![
                                    ("mode", "mpsc".to_string()),
                                    ("error", err_str.clone()),
                                    (
                                        "context_limit_retries",
                                        (context_limit_retries + 1).to_string(),
                                    ),
                                ],
                            );
                            context_limit_retries += 1;
                            if context_limit_retries > Self::MAX_CONTEXT_LIMIT_RETRIES {
                                logging::warn(
                                    "Context-limit compaction retry limit reached; giving up",
                                );
                                let _ = event_tx.send(ServerEvent::TurnStopped {
                                    reason: crate::protocol::TurnStopReason::LimitReached,
                                    message: format!(
                                        "Context limit exceeded after {} compaction retries",
                                        Self::MAX_CONTEXT_LIMIT_RETRIES
                                    ),
                                    provider_stop_reason: None,
                                    notice: None,
                                });
                                return Err(anyhow::anyhow!(
                                    "Context limit exceeded after {} compaction retries",
                                    Self::MAX_CONTEXT_LIMIT_RETRIES
                                ));
                            }
                            retry_after_compaction = true;
                            let _ = event_tx.send(self.take_recovery_compaction_event());
                            break;
                        }
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Error,
                            self,
                            "stream_error",
                            api_start,
                            vec![("mode", "mpsc".to_string()), ("error", err_str)],
                        );
                        return Err(e);
                    }
                };

                let input_tool_id = match &event {
                    StreamEvent::ToolInputDeltaFor { id, .. }
                    | StreamEvent::ToolUseEndFor { id } => Some(id.clone()),
                    _ => current_tool.clone(),
                };
                match event {
                    StreamEvent::ThinkingStart => {
                        // Reasoning tokens are counted in provider output usage even when
                        // `display.show_thinking` hides the text. Let remote clients start
                        // their TPS timer without forcing hidden reasoning into the transcript.
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: crate::message::ConnectionPhase::Streaming.to_string(),
                        });
                    }
                    StreamEvent::ThinkingEnd => {}
                    StreamEvent::ThinkingSignatureDelta(signature) => {
                        if store_reasoning_content {
                            reasoning_signature.push_str(&signature);
                        }
                    }
                    StreamEvent::ThinkingDelta(thinking_text) => {
                        // Always stream reasoning to clients. Whether to *render*
                        // it is a per-client presentation choice (the TUI keys off
                        // `display.reasoning_display`, the desktops off their own
                        // mode); gating it here would let one shared daemon config
                        // decide what every attached client is allowed to see.
                        if !thinking_text.is_empty() {
                            reasoning_open = true;
                            let _ = event_tx.send(ServerEvent::ReasoningDelta {
                                text: thinking_text.clone(),
                            });
                        } else if hidden_activity_last.elapsed()
                            >= std::time::Duration::from_secs(5)
                        {
                            // An empty delta carries provider activity but no
                            // event, so a long silent thinking phase would look
                            // identical to a dead connection and the client stall
                            // guard would cancel a healthy stream (issue #451).
                            hidden_activity_last = Instant::now();
                            send_stream_keepalive_mpsc(&event_tx);
                        }
                        // Always capture reasoning text so it can be persisted as a
                        // history-only trace, regardless of provider replay support.
                        reasoning_content.push_str(&thinking_text);
                    }
                    StreamEvent::ThinkingDone { duration_secs } => {
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: Some(duration_secs),
                            });
                        }
                    }
                    StreamEvent::TextDone => {
                        let _ = event_tx.send(ServerEvent::TextDone);
                    }
                    StreamEvent::TextSuffixReplace { old_text, new_text } => {
                        if provider_native_items.replace_text_suffix(
                            &mut text_content,
                            &old_text,
                            &new_text,
                        ) {
                            if inline_output_tap {
                                self.inline_tail.set_live(&text_content);
                                self.publish_inline_tail();
                            }
                            let _ = event_tx
                                .send(ServerEvent::TextSuffixReplace { old_text, new_text });
                        }
                    }
                    StreamEvent::ProviderNative { provider, item } => {
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        // Render as a regular tool row: start, input, exec, done.
                        use rayucode_message_types::provider_native::ProviderNativeToolEvent;
                        let already_open =
                            rayucode_message_types::provider_native::provider_native_display(
                                &provider, &item,
                            )
                            .is_some_and(|display| provider_native_tracker.is_started(&display.id));
                        match provider_native_tracker.observe(&provider, &item) {
                            Some(ProviderNativeToolEvent::Started { id, name, input }) => {
                                let _ = event_tx.send(ServerEvent::ToolStart {
                                    id: id.clone(),
                                    name: name.clone(),
                                });
                                let _ = event_tx.send(ServerEvent::ToolInput {
                                    id: Some(id.clone()),
                                    delta: input.to_string(),
                                });
                                let _ = event_tx.send(ServerEvent::ToolExec { id, name });
                            }
                            Some(ProviderNativeToolEvent::Completed {
                                id,
                                name,
                                input,
                                output,
                                is_error,
                            }) => {
                                if already_open
                                    && provider == rayucode_message_types::provider_native::PROVIDER_NATIVE_OPENAI
                                {
                                    // OpenAI only supplies action/query metadata in
                                    // the final snapshot, after execution started.
                                    let _ = event_tx.send(ServerEvent::ToolInput {
                                        id: Some(id.clone()),
                                        delta: input.to_string(),
                                    });
                                }
                                if !already_open {
                                    // Result without a start (e.g. OpenAI items
                                    // arrive whole): open the row first.
                                    let _ = event_tx.send(ServerEvent::ToolStart {
                                        id: id.clone(),
                                        name: name.clone(),
                                    });
                                    let _ = event_tx.send(ServerEvent::ToolInput {
                                        id: Some(id.clone()),
                                        delta: input.to_string(),
                                    });
                                    let _ = event_tx.send(ServerEvent::ToolExec {
                                        id: id.clone(),
                                        name: name.clone(),
                                    });
                                }
                                let _ = event_tx.send(ServerEvent::ToolDone {
                                    tool_duration_ms: None,
                                    id,
                                    name,
                                    output,
                                    error: is_error.then(|| "Provider tool error".to_string()),
                                });
                            }
                            None => {}
                        }
                        if let Some(display) =
                            rayucode_message_types::provider_native::provider_native_display(
                                &provider, &item,
                            )
                        {
                            tool_id_to_name.insert(display.id, display.name);
                        }
                        provider_native_items.push(text_content.len(), provider, item);
                    }
                    StreamEvent::TextDelta(text) => {
                        // Close any open reasoning region before real output so the
                        // answer renders as a normal paragraph rather than as reasoning.
                        if reasoning_open && !text.trim().is_empty() {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        text_content.push_str(&text);
                        if inline_output_tap {
                            self.inline_tail.set_live(&text_content);
                            if inline_tap_last.elapsed() >= std::time::Duration::from_millis(200) {
                                inline_tap_last = Instant::now();
                                self.publish_inline_tail();
                            }
                        }
                        let _ = event_tx.send(ServerEvent::TextDelta { text: text.clone() });
                        if self.is_user_cancel() {
                            logging::info(
                                "User cancel during streaming - stopping partial response",
                            );
                            break;
                        }
                        if self.is_graceful_shutdown() {
                            logging::info(
                                "Graceful shutdown during streaming - checkpointing partial response",
                            );
                            let _ = event_tx.send(ServerEvent::TextDelta {
                                text: "\n\n[generation interrupted - server reloading]".to_string(),
                            });
                            text_content
                                .push_str("\n\n[generation interrupted - server reloading]");
                            break;
                        }
                    }
                    StreamEvent::ToolUseStart { id, name } => {
                        if streaming_tools.contains_key(&id)
                            || tool_calls.iter().any(|tool: &ToolCall| tool.id == id)
                        {
                            continue;
                        }
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        let _ = event_tx.send(ServerEvent::ToolStart {
                            id: id.clone(),
                            name: name.clone(),
                        });
                        tool_id_to_name.insert(id.clone(), name.clone());
                        current_tool = Some(id.clone());
                        streaming_tools.entry(id.clone()).or_insert_with(|| {
                            (
                                ToolCall {
                                    id,
                                    name,
                                    input: serde_json::Value::Null,
                                    intent: None,
                                    thought_signature: None,
                                },
                                String::new(),
                            )
                        });
                    }
                    StreamEvent::ToolInputDelta(delta)
                    | StreamEvent::ToolInputDeltaFor { delta, .. } => {
                        let _ = event_tx.send(ServerEvent::ToolInput {
                            id: input_tool_id.clone(),
                            delta: delta.clone(),
                        });
                        if let Some((_, input)) = input_tool_id
                            .as_ref()
                            .and_then(|id| streaming_tools.get_mut(id))
                        {
                            input.push_str(&delta);
                        }
                    }
                    StreamEvent::ToolUseEnd | StreamEvent::ToolUseEndFor { .. } => {
                        if let Some((mut tool, current_tool_input)) = input_tool_id
                            .as_ref()
                            .and_then(|id| streaming_tools.remove(id))
                        {
                            tool.input =
                                ToolCall::parse_streamed_input_to_object(&current_tool_input);
                            tool.refresh_intent_from_input();

                            if !telegram_turn {
                                let _ = event_tx.send(ServerEvent::ToolExec {
                                    id: tool.id.clone(),
                                    name: tool.name.clone(),
                                });
                            }

                            tool_calls.push(tool);
                            if current_tool == input_tool_id {
                                current_tool = None;
                            }
                        }
                    }
                    StreamEvent::ToolUseSignatureFor { id, signature } => {
                        if !signature.is_empty() {
                            if let Some((tool, _)) = streaming_tools.get_mut(&id) {
                                tool.thought_signature = Some(signature);
                            } else if let Some(tool) =
                                tool_calls.iter_mut().find(|tool| tool.id == id)
                            {
                                tool.thought_signature = Some(signature);
                            }
                        }
                    }
                    StreamEvent::ToolUseSignature(signature) => {
                        // Attach Gemini 3 thought signature to the most recent
                        // tool call so it can be persisted and replayed.
                        if let Some(tool) = tool_calls.last_mut()
                            && !signature.is_empty()
                        {
                            tool.thought_signature = Some(signature);
                        }
                    }
                    StreamEvent::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        let tool_name = tool_id_to_name
                            .get(&tool_use_id)
                            .cloned()
                            .unwrap_or_default();
                        let _ = event_tx.send(ServerEvent::ToolDone {
                            tool_duration_ms: None,
                            id: tool_use_id.clone(),
                            name: tool_name,
                            output: content.clone(),
                            error: if is_error {
                                Some("Tool error".to_string())
                            } else {
                                None
                            },
                        });
                        sdk_tool_results.insert(tool_use_id, (content, is_error));
                    }
                    StreamEvent::GeneratedImage {
                        id,
                        path,
                        metadata_path,
                        output_format,
                        revised_prompt,
                    } => {
                        let rendered_image = crate::message::generated_image_rendered_image(
                            &id,
                            &path,
                            &output_format,
                        );
                        if self.provider.supports_image_input() {
                            if let Some(blocks) =
                                crate::message::generated_image_visual_context_blocks(
                                    &path,
                                    metadata_path.as_deref(),
                                    &output_format,
                                    revised_prompt.as_deref(),
                                )
                            {
                                generated_image_contexts.push(blocks);
                            } else {
                                crate::logging::warn(&format!(
                                    "Generated image was not attached as visual context: {}",
                                    path
                                ));
                            }
                        }
                        let _ = event_tx.send(ServerEvent::GeneratedImage {
                            id,
                            path,
                            metadata_path,
                            output_format,
                            revised_prompt,
                        });
                        if let Some(image) = rendered_image {
                            let _ = event_tx.send(ServerEvent::SidePaneImages {
                                session_id: self.session.id.clone(),
                                images: vec![image],
                            });
                        }
                    }
                    StreamEvent::TokenUsage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    } => {
                        if let Some(input) = input_tokens {
                            usage_input = Some(input);
                        }
                        if let Some(output) = output_tokens {
                            usage_output = Some(output);
                        }
                        if cache_read_input_tokens.is_some() {
                            usage_cache_read = cache_read_input_tokens;
                        }
                        if cache_creation_input_tokens.is_some() {
                            usage_cache_creation = cache_creation_input_tokens;
                        }
                        // Publish observed counters immediately, not only when
                        // the response finishes. Do not manufacture a missing
                        // input or output count from context/session totals.
                        if let (Some(input), Some(output)) = (usage_input, usage_output) {
                            let _ = event_tx.send(ServerEvent::TokenUsage {
                                input,
                                output,
                                cache_read_input: usage_cache_read,
                                cache_creation_input: usage_cache_creation,
                                effective_budget: Some(self.effective_context_budget().await),
                            });
                        }
                        usage_recorder.observe(
                            provider.name(),
                            &provider.model(),
                            [
                                usage_input,
                                usage_output,
                                usage_cache_read,
                                usage_cache_creation,
                            ],
                        );
                        if let Some(input) = usage_input {
                            self.update_compaction_usage_from_stream(
                                input,
                                usage_cache_read,
                                usage_cache_creation,
                            );
                        }
                    }
                    StreamEvent::RayuCharge(charge) => {
                        call_rayu_charge = Some(charge);
                    }
                    StreamEvent::ConnectionType { connection } => {
                        crate::telemetry::record_connection_type(&connection);
                        self.last_connection_type = Some(connection.clone());
                        let _ = event_tx.send(ServerEvent::ConnectionType { connection });
                    }
                    StreamEvent::ConnectionPhase { phase } => {
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: phase.to_string(),
                        });
                    }
                    StreamEvent::StatusDetail { detail } => {
                        self.last_status_detail = Some(detail.clone());
                        let _ = event_tx.send(ServerEvent::StatusDetail { detail });
                    }
                    StreamEvent::ServiceTier { tier, requested } => {
                        let _ = event_tx.send(ServerEvent::ServiceTierReported { requested, tier });
                    }
                    StreamEvent::RetryRollback { attempt, max } => {
                        // A transient transport fault hit mid-stream after partial
                        // output was already emitted; the provider is replaying the
                        // request from the top. Discard everything accumulated for
                        // this attempt so the replay doesn't duplicate output, and
                        // tell the client to do the same.
                        logging::warn(&format!(
                            "Mid-stream retry rollback (attempt {}/{}): discarding partial output ({} text chars, {} tool calls)",
                            attempt,
                            max,
                            text_content.len(),
                            tool_calls.len(),
                        ));
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Warn,
                            self,
                            "retry_rollback",
                            api_start,
                            vec![
                                ("mode", "mpsc".to_string()),
                                ("attempt", attempt.to_string()),
                                ("max", max.to_string()),
                                ("text_chars", text_content.len().to_string()),
                                ("tool_calls", tool_calls.len().to_string()),
                            ],
                        );
                        text_content.clear();
                        if inline_output_tap {
                            // The provider replays from the top; drop the
                            // discarded partial from the live tail too.
                            self.inline_tail.clear_live();
                        }
                        tool_calls.clear();
                        current_tool = None;
                        streaming_tools.clear();
                        tool_id_to_name.clear();
                        sdk_tool_results.clear();
                        generated_image_contexts.clear();
                        reasoning_content.clear();
                        reasoning_signature.clear();
                        reasoning_open = false;
                        openai_reasoning_items.clear();
                        provider_native_items.clear();
                        provider_native_tracker.clear();
                        openai_native_compaction = None;
                        saw_message_end = false;
                        stop_reason = None;
                        call_rayu_charge = None;
                        let _ = event_tx.send(ServerEvent::RetryRollback { attempt, max });
                        let _ = event_tx.send(ServerEvent::ConnectionPhase {
                            phase: crate::message::ConnectionPhase::Retrying { attempt, max }
                                .to_string(),
                        });
                    }
                    StreamEvent::MessageEnd {
                        stop_reason: reason,
                    } => {
                        saw_message_end = true;
                        if inline_output_tap {
                            // Fold the finished text into the rolling tail so
                            // it survives the next turn/continuation.
                            self.inline_tail.set_live(&text_content);
                            self.inline_tail.commit_live();
                        }
                        // Close any still-open reasoning region (e.g. a reasoning-only
                        // step) so the client flushes its live partial line.
                        if reasoning_open {
                            reasoning_open = false;
                            let _ = event_tx.send(ServerEvent::ReasoningDone {
                                duration_secs: None,
                            });
                        }
                        if reason.is_some() {
                            stop_reason = reason;
                        }
                        let _ = event_tx.send(ServerEvent::MessageEnd {
                            stop_reason: stop_reason.clone(),
                        });
                    }
                    StreamEvent::SessionId(sid) => {
                        // This is the *provider's* session id (Gemini/Claude
                        // CLI/Grok resume handle). It must never be forwarded
                        // as `ServerEvent::SessionId`: the client treats that
                        // event as the rayu session id and rebinds
                        // `remote_session_id` to it, so the next reload or
                        // reconnect resumes a session that does not exist and
                        // the user lands in an empty new session while the
                        // real transcript sits untouched on disk.
                        self.provider_session_id = Some(sid.clone());
                        self.session.provider_session_id = Some(sid);
                    }
                    StreamEvent::OpenAIReasoning {
                        id,
                        summary,
                        encrypted_content,
                        status,
                    } => {
                        if store_reasoning_content {
                            openai_reasoning_items.push(ContentBlock::OpenAIReasoning {
                                id,
                                summary,
                                encrypted_content,
                                status,
                            });
                        }
                    }
                    StreamEvent::Compaction {
                        trigger,
                        pre_tokens,
                        openai_encrypted_content,
                    } => {
                        if let Some(encrypted_content) = openai_encrypted_content {
                            openai_native_compaction.get_or_insert((
                                encrypted_content,
                                self.session.messages.len(),
                                pre_tokens,
                                trigger,
                            ));
                        }
                    }
                    StreamEvent::NativeToolCall {
                        request_id,
                        tool_name,
                        input,
                    } => {
                        // Execute native tool and send result back to SDK bridge
                        let ctx = ToolContext {
                            session_id: self.session.id.clone(),
                            message_id: self.session.id.clone(),
                            tool_call_id: request_id.clone(),
                            working_dir: self.working_dir().map(PathBuf::from),
                            stdin_request_tx: self.stdin_request_tx.clone(),
                            graceful_shutdown_signal: Some(self.graceful_shutdown.clone()),
                            execution_mode: ToolExecutionMode::AgentTurn,
                        };
                        crate::telemetry::record_tool_call();
                        let tool_result = super::turn_streaming_mpsc::execute_with_background(
                            self.registry.clone(),
                            tool_name.clone(),
                            ToolCall::normalize_input_to_object(input),
                            ctx,
                        )
                        .await;
                        if tool_result.is_err() {
                            crate::telemetry::record_tool_failure();
                        }
                        let native_result = match tool_result {
                            Ok(output) => NativeToolResult::success(request_id, output.output),
                            Err(e) => NativeToolResult::error(
                                request_id,
                                Registry::provider_tool_error(self.session_id(), &e, &tools),
                            ),
                        };
                        if let Some(sender) = self.provider.native_result_sender() {
                            // The provider can end its stream before the tool completes.
                            // Keep the completed tool result in history, but expose the delivery failure.
                            if let Err(error) = sender.send(native_result).await {
                                logging::warn(&format!(
                                    "Could not deliver native tool result to provider: {error}"
                                ));
                            }
                        }
                        let current_rev = crate::file_changes::session_revision(&self.session.id);
                        if current_rev != last_emitted_file_changes_rev {
                            last_emitted_file_changes_rev = current_rev;
                            let snapshot =
                                crate::file_changes::snapshot_for_session(&self.session.id);
                            let _ = event_tx.send(ServerEvent::FileChangesState { snapshot });
                        }
                    }
                    StreamEvent::UpstreamProvider { provider } => {
                        self.last_upstream_provider = Some(provider.clone());
                        let _ = event_tx.send(ServerEvent::UpstreamProvider { provider });
                    }
                    StreamEvent::ModelFallback {
                        requested_model,
                        served_model,
                        served_model_label,
                        reason,
                    } => {
                        let key = (requested_model.clone(), served_model.clone());
                        if turn_model_fallback_announced.as_ref() != Some(&key) {
                            turn_model_fallback_announced = Some(key);
                            let message = rayucode_message_types::format_model_fallback_notice(
                                &requested_model,
                                &served_model,
                                served_model_label.as_deref(),
                            );
                            logging::info(&format!(
                                "Rayu model fallback: requested={} served={} reason={}",
                                requested_model,
                                served_model,
                                reason.as_deref().unwrap_or("provider_error")
                            ));
                            let _ = event_tx.send(ServerEvent::ModelFallback {
                                requested_model,
                                served_model,
                                served_model_label,
                                reason,
                                message,
                            });
                        }
                    }
                    StreamEvent::Error {
                        message,
                        retry_after_secs,
                        notice,
                    } => {
                        usage_recorder.finish();
                        if self.try_auto_compact_after_context_limit(&message) {
                            log_agent_provider_stream_lifecycle(
                                logging::LogLevel::Warn,
                                self,
                                "stream_event_retry_after_compaction",
                                api_start,
                                vec![
                                    ("mode", "mpsc".to_string()),
                                    ("error", message.clone()),
                                    (
                                        "context_limit_retries",
                                        (context_limit_retries + 1).to_string(),
                                    ),
                                ],
                            );
                            context_limit_retries += 1;
                            if context_limit_retries > Self::MAX_CONTEXT_LIMIT_RETRIES {
                                logging::warn(
                                    "Context-limit compaction retry limit reached; giving up",
                                );
                                let _ = event_tx.send(ServerEvent::TurnStopped {
                                    reason: crate::protocol::TurnStopReason::LimitReached,
                                    message: format!(
                                        "Context limit exceeded after {} compaction retries",
                                        Self::MAX_CONTEXT_LIMIT_RETRIES
                                    ),
                                    provider_stop_reason: None,
                                    notice: None,
                                });
                                return Err(anyhow::anyhow!(
                                    "Context limit exceeded after {} compaction retries",
                                    Self::MAX_CONTEXT_LIMIT_RETRIES
                                ));
                            }
                            retry_after_compaction = true;
                            let _ = event_tx.send(self.take_recovery_compaction_event());
                            break;
                        }
                        log_agent_provider_stream_lifecycle(
                            logging::LogLevel::Error,
                            self,
                            "stream_event_error",
                            api_start,
                            vec![
                                ("mode", "mpsc".to_string()),
                                ("error", message.clone()),
                                (
                                    "retry_after_secs",
                                    retry_after_secs
                                        .map(|seconds| seconds.to_string())
                                        .unwrap_or_else(|| "none".to_string()),
                                ),
                            ],
                        );
                        return Err(StreamError::with_notice(message, retry_after_secs, notice).into());
                    }
                }
            }

            usage_recorder.finish();
            if retry_after_compaction {
                log_agent_provider_stream_lifecycle(
                    logging::LogLevel::Info,
                    self,
                    "retry_after_compaction",
                    api_start,
                    vec![("mode", "mpsc".to_string())],
                );
                continue;
            }

            let api_elapsed = api_start.elapsed();
            logging::info(&format!(
                "API call complete in {:.2}s (input={} output={} cache_read={} cache_write={})",
                api_elapsed.as_secs_f64(),
                usage_input.unwrap_or(0),
                usage_output.unwrap_or(0),
                usage_cache_read.unwrap_or(0),
                usage_cache_creation.unwrap_or(0),
            ));
            log_agent_provider_stream_lifecycle(
                logging::LogLevel::Info,
                self,
                "stream_complete",
                api_start,
                vec![
                    ("mode", "mpsc".to_string()),
                    ("saw_message_end", saw_message_end.to_string()),
                    (
                        "stop_reason",
                        stop_reason.clone().unwrap_or_else(|| "none".to_string()),
                    ),
                    ("input_tokens", usage_input.unwrap_or(0).to_string()),
                    ("output_tokens", usage_output.unwrap_or(0).to_string()),
                    ("cache_read", usage_cache_read.unwrap_or(0).to_string()),
                    ("cache_write", usage_cache_creation.unwrap_or(0).to_string()),
                ],
            );

            if usage_input.is_some()
                || usage_output.is_some()
                || usage_cache_read.is_some()
                || usage_cache_creation.is_some()
            {
                crate::telemetry::record_token_usage(
                    usage_input.unwrap_or(0),
                    usage_output.unwrap_or(0),
                    usage_cache_read,
                    usage_cache_creation,
                );

                let input = usage_input.unwrap_or(0);
                let output = usage_output.unwrap_or(0);
                let total = self
                    .effective_context_tokens_from_usage(
                        input,
                        usage_cache_read,
                        usage_cache_creation,
                    )
                    .saturating_add(output);
                crate::session_metrics::record_token_usage(&self.session.id, total, output);
                if usage_input.is_some() {
                    crate::session_telemetry::save_context(
                        &self.session,
                        total.saturating_sub(output),
                        Some(self.effective_context_budget().await),
                        self.provider.name(),
                        self.provider.active_resolved_credential(),
                        self.provider.serving_oauth_account_label(),
                    );
                }
            }

            if usage_input.is_some()
                || usage_output.is_some()
                || usage_cache_read.is_some()
                || usage_cache_creation.is_some()
            {
                let _ = event_tx.send(ServerEvent::TokenUsage {
                    input: usage_input.unwrap_or(0),
                    output: usage_output.unwrap_or(0),
                    cache_read_input: usage_cache_read,
                    cache_creation_input: usage_cache_creation,
                    effective_budget: Some(self.effective_context_budget().await),
                });
                // Native compaction is applied and announced below, after
                // usage. Attribute this response's cache refresh now using
                // evidence from the completed stream, not the later event or
                // a heuristic based on a smaller prompt. RetryRollback clears
                // this item, so discarded attempts cannot explain a real miss.
                if openai_native_compaction.is_some() {
                    self.kv_cache_monitor.note_provider_compaction();
                }
                if let Some(miss) = self.finish_kv_cache_monitor_request(
                    usage_input.unwrap_or(0),
                    usage_cache_read,
                    usage_cache_creation,
                ) {
                    let _ = event_tx.send(miss);
                }
            }

            // Store usage for debug queries
            self.last_usage = TokenUsage {
                input_tokens: usage_input.unwrap_or(0),
                output_tokens: usage_output.unwrap_or(0),
                cache_read_input_tokens: usage_cache_read,
                cache_creation_input_tokens: usage_cache_creation,
            };
            if let Some(charge) = call_rayu_charge {
                turn_rayu_credits.record_charge(charge);
                let turn_total = turn_rayu_credits.total_credits().unwrap_or(charge.credits);
                self.last_turn_rayu_credits = Some(turn_total);
                let _ = event_tx.send(ServerEvent::RayuCredits {
                    credits: charge.credits,
                    turn_credits: turn_total,
                    billable_tokens: charge.billable_tokens,
                    tokens_per_credit: charge.tokens_per_credit,
                });
            }

            // Detect a transparent mid-request model switch (e.g. Anthropic's
            // retired `claude-fable-5` falling back to `claude-opus-4-8`). The
            // provider mutates its own model state during the stream, so the
            // session and clients would otherwise keep showing the originally
            // requested model with a stale context-limit. Resync the session and
            // notify clients with a `ModelChanged` so the header, picker, and
            // context budget all reflect the model that actually served.
            let model_after_stream = self.provider.model();
            if model_after_stream != model_at_request_start {
                logging::warn(&format!(
                    "Provider switched model mid-request: '{}' -> '{}' (resyncing session/UI)",
                    model_at_request_start, model_after_stream
                ));
                self.session.model = Some(self.provider_model());
                self.provider_runtime_state.apply(
                    crate::provider::ProviderStateEvent::RuntimeModelObserved {
                        model: model_after_stream.clone(),
                    },
                );
                self.persist_session_best_effort("model fallback");
            }
            // Refresh authoritative credential identity after every upstream
            // request, including auto credential resolution and OAuth failover.
            let oauth_email_after_stream =
                crate::server::provider_oauth_email(self.provider.as_ref());
            let credential_after_stream = self.provider.active_resolved_credential();
            let oauth_account_label_after_stream = self.provider.serving_oauth_account_label();
            if model_after_stream != model_at_request_start
                || credential_after_stream != credential_at_request_start
                || oauth_email_after_stream != oauth_email_at_request_start
                || oauth_account_label_after_stream != oauth_account_label_at_request_start
            {
                let _ = event_tx.send(ServerEvent::ModelChanged {
                    id: 0,
                    model: model_after_stream,
                    provider_name: Some(self.provider.display_name()),
                    context_window: Some(self.provider.context_window() as u64),
                    error: None,
                    resolved_credential: credential_after_stream,
                    provider_oauth_email: oauth_email_after_stream,
                    provider_oauth_account_label: oauth_account_label_after_stream,
                    reasoning_effort: self.provider.reasoning_effort(),
                });
            }

            // Add assistant message to history
            let mut content_blocks = Vec::new();
            if !provider_native_items.is_empty() {
                content_blocks.extend(provider_native_items.interleave(&text_content));
            } else if !text_content.is_empty() {
                content_blocks.push(ContentBlock::Text {
                    text: text_content.clone(),
                    cache_control: None,
                });
            }
            crate::message::push_reasoning_blocks(
                &mut content_blocks,
                &provider_name,
                &reasoning_content,
                Some(&reasoning_signature),
                store_reasoning_content,
            );
            if store_reasoning_content {
                content_blocks.extend(openai_reasoning_items.iter().cloned());
            }
            for tc in &tool_calls {
                content_blocks.push(tc.to_tool_use_block());
            }

            let assistant_message_id = if !content_blocks.is_empty() {
                crate::telemetry::record_assistant_response();
                if let Some(charge) = call_rayu_charge {
                    pending_unpersisted_rayu_credits.record_charge(charge);
                }
                let persisted_rayu_credits = pending_unpersisted_rayu_credits.total_credits();
                pending_unpersisted_rayu_credits.reset();
                let token_usage = crate::session::StoredTokenUsage::from_report(
                    self.effective_context_tokens_from_usage(
                        self.last_usage.input_tokens,
                        self.last_usage.cache_read_input_tokens,
                        self.last_usage.cache_creation_input_tokens,
                    ),
                    usage_input,
                    usage_output,
                    usage_cache_read,
                    usage_cache_creation,
                    persisted_rayu_credits,
                );
                let message_id =
                    self.add_message_ext(Role::Assistant, content_blocks, None, token_usage);
                self.push_embedding_snapshot_if_semantic(&text_content);
                self.session.save()?;
                self.record_model_turn_usage(&usage_turn_id);
                Some(message_id)
            } else {
                if let Some(charge) = call_rayu_charge {
                    pending_unpersisted_rayu_credits.record_charge(charge);
                }
                None
            };

            if let Some((encrypted_content, compacted_count, native_pre_tokens, native_trigger)) =
                openai_native_compaction.take()
            {
                let (estimated_pre_tokens, estimated_post_tokens) =
                    self.apply_openai_native_compaction(encrypted_content, compacted_count)?;
                // Native OpenAI compaction is applied after the provider stream,
                // so `messages_for_provider()` did not have an event to emit at
                // the top of this iteration. Notify clients now, before any
                // tool-driven continuation can enqueue its next KvCacheRequest.
                // The FIFO event ordering lets the TUI invalidate its old
                // append-only baseline before seeing the compacted signature.
                //
                // Prefer a provider-supplied pre-compaction count. Otherwise use
                // rayu's own context estimate, never the response's input usage,
                // which is not the pre-compaction context size (#1178).
                let pre_tokens = native_pre_tokens.or(estimated_pre_tokens);
                let post_tokens = estimated_post_tokens;
                let _ = event_tx.send(ServerEvent::Compaction {
                    trigger: native_trigger,
                    pre_tokens,
                    post_tokens,
                    tokens_saved: pre_tokens
                        .zip(post_tokens)
                        .map(|(pre, post)| pre.saturating_sub(post)),
                    duration_ms: None,
                    messages_dropped: None,
                    messages_compacted: Some(compacted_count),
                    summary_chars: None,
                    active_messages: None,
                });
            }

            // If stop_reason indicates truncation (e.g. max_tokens), discard tool calls
            // with null/empty inputs since they were likely truncated mid-generation.
            self.filter_truncated_tool_calls(
                stop_reason.as_deref(),
                &mut tool_calls,
                assistant_message_id.as_ref(),
            );

            if tool_calls.is_empty() && !generated_image_contexts.is_empty() {
                for blocks in generated_image_contexts.drain(..) {
                    self.add_message(Role::User, blocks);
                }
                self.session.save()?;
                logging::info(
                    "Continuing turn so model can inspect generated image visual context",
                );
                continue;
            }

            // If no tool calls, check for soft interrupt or exit
            // NOTE: We only inject here (Point B) when there are no tools.
            // Injecting before tool_results would break the API requirement that
            // tool_use must be immediately followed by tool_result.
            if tool_calls.is_empty() {
                if saw_message_end
                    && !self.is_graceful_shutdown()
                    && self.maybe_reconsider_fable_guardrail(
                        stop_reason.as_deref(),
                        &mut fable_guardrail_reconsiderations,
                    )?
                {
                    continue;
                }
                // Retry transient empty responses (dropped/empty upstream
                // streams) before surfacing anything, matching the
                // non-streaming loop's recovery behavior (issue #672).
                if saw_message_end
                    && !self.is_graceful_shutdown()
                    && self.maybe_continue_empty_post_tool_response(
                        text_content.trim().is_empty(),
                        prompt_has_recent_tool_result,
                        stop_reason.as_deref(),
                        &mut empty_post_tool_continuations,
                    )?
                {
                    continue;
                }
                match self.handle_streaming_no_tool_calls(
                    stop_reason.as_deref(),
                    &mut incomplete_continuations,
                )? {
                    NoToolCallOutcome::Break => {
                        if saw_message_end
                            && !self.is_graceful_shutdown()
                            && let Some(event) = incomplete_turn_stop(stop_reason.as_deref())
                        {
                            let _ = event_tx.send(event);
                        }
                        // Surface silent guardrail/refusal stops: the provider
                        // ended the turn with no visible output (e.g. Anthropic
                        // stop_reason "refusal", or a reasoning-only response).
                        // Only when the provider actually finished the message
                        // (saw_message_end) and the user did not cancel, so
                        // interrupted turns never show a spurious notice.
                        if saw_message_end
                            && !self.is_graceful_shutdown()
                            && let Some(notice) = Self::provider_guardrail_notice(
                                stop_reason.as_deref(),
                                text_content.trim().is_empty(),
                                !reasoning_content.trim().is_empty(),
                            )
                        {
                            logging::warn(&format!(
                                "{}: turn ended with no visible output (stop_reason={:?}, reasoning_chars={})",
                                Self::empty_turn_log_event(stop_reason.as_deref()),
                                stop_reason,
                                reasoning_content.len()
                            ));
                            let _ = event_tx.send(ServerEvent::ProviderGuardrail {
                                stop_reason: stop_reason.clone(),
                                message: notice,
                            });
                        }
                        break;
                    }
                    NoToolCallOutcome::ContinueWithoutEvent => continue,
                    NoToolCallOutcome::ContinueWithSoftInterrupt { injected, point } => {
                        if injected.iter().any(|item| {
                            item.source == rayucode_agent_runtime::SoftInterruptSource::User
                        }) {
                            turn_rayu_credits.reset();
                            pending_unpersisted_rayu_credits.reset();
                            self.last_turn_rayu_credits = None;
                        }
                        for event in Self::build_soft_interrupt_events(injected, point, None) {
                            let _ = event_tx.send(event);
                        }
                        continue;
                    }
                }
            }

            // If graceful shutdown was signaled during streaming and we have tool calls,
            // we need to provide tool results for them (API requires tool_use -> tool_result)
            // then exit cleanly
            if self.is_user_cancel() {
                logging::info(&format!(
                    "User cancel - skipping {} tool call(s)",
                    tool_calls.len()
                ));
                for tc in &tool_calls {
                    let _ = event_tx.send(ServerEvent::ToolDone {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: "[Skipped - interrupted by user]".to_string(),
                        error: Some("interrupted by user".to_string()),
                        tool_duration_ms: Some(0),
                    });
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: "[Skipped - interrupted by user]".to_string(),
                            is_error: Some(true),
                        }],
                    );
                }
                self.session.save()?;
                break;
            }
            if self.is_graceful_shutdown() {
                logging::info(&format!(
                    "Graceful shutdown - skipping {} tool call(s)",
                    tool_calls.len()
                ));
                for tc in &tool_calls {
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: "[Skipped - server reloading]".to_string(),
                            is_error: Some(true),
                        }],
                    );
                }
                self.session.save()?;
                break;
            }

            logging::info(&format!(
                "Turn has {} tool calls to execute",
                tool_calls.len()
            ));

            if self.provider.handles_tools_internally() {
                tool_calls.retain(|tc| RAYU_NATIVE_TOOLS.contains(&tc.name.as_str()));
                if tool_calls.is_empty() {
                    // === INJECTION POINT D: After provider-handled tools, before next API call ===
                    let injected = self.inject_soft_interrupts();
                    if !injected.is_empty() {
                        if injected.iter().any(|item| {
                            item.source == rayucode_agent_runtime::SoftInterruptSource::User
                        }) {
                            turn_rayu_credits.reset();
                            pending_unpersisted_rayu_credits.reset();
                            self.last_turn_rayu_credits = None;
                        }
                        for event in Self::build_soft_interrupt_events(injected, "D", None) {
                            let _ = event_tx.send(event);
                        }
                        // Don't break - continue loop to process injected message
                        continue;
                    }
                    break;
                }
            }

            turn_tool_calls += tool_calls.len();
            let used_batch = tool_calls.iter().any(|tc| tc.name == "batch");
            sequential_single_tool_rounds = Self::update_sequential_tool_rounds(
                sequential_single_tool_rounds,
                tool_calls.len(),
                used_batch,
            );
            if sequential_single_tool_rounds >= Self::SEQUENTIAL_TOOL_ROUNDS_BEFORE_BATCH_NUDGE {
                batch_nudge_pending = true;
            }

            // Execute tools and add results (running contiguous read-only waves
            // concurrently while keeping mutating/command calls strictly sequential)
            let tool_count = tool_calls.len();
            let mut malformed_calls: Vec<MalformedToolCallInfo> = Vec::new();
            let mut executed_valid_call = false;
            let mut tool_results_dirty = false;
            let mut skip_until = 0usize;
            for tool_index in 0..tool_count {
                if tool_index < skip_until {
                    continue;
                }
                // === INJECTION POINT C (before): Check for urgent abort before each tool (except first) ===
                if tool_index > 0 && self.has_urgent_interrupt() {
                    crate::telemetry::record_user_cancelled();
                    // Add tool_results for all remaining skipped tools to maintain valid history
                    for skipped_tc in &tool_calls[tool_index..] {
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: skipped_tc.id.clone(),
                                content: "[Skipped: user interrupted]".to_string(),
                                is_error: Some(true),
                            }],
                        );
                    }
                    let tools_remaining = tool_count - tool_index;
                    let injected = self.inject_soft_interrupts();
                    if !injected.is_empty() {
                        if injected.iter().any(|item| {
                            item.source == rayucode_agent_runtime::SoftInterruptSource::User
                        }) {
                            turn_rayu_credits.reset();
                            pending_unpersisted_rayu_credits.reset();
                            self.last_turn_rayu_credits = None;
                        }
                        for event in
                            Self::build_soft_interrupt_events(injected, "C", Some(tools_remaining))
                        {
                            let _ = event_tx.send(event);
                        }
                        // Add note about skipped tools for the AI
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::Text {
                                text: format!(
                                    "[User interrupted: {} remaining tool(s) skipped]",
                                    tools_remaining
                                ),
                                cache_control: None,
                            }],
                        );
                    }
                    self.persist_session_best_effort("streamed tool output");
                    break; // Skip remaining tools
                }

                // Detect a contiguous wave of >=2 valid, allowed, locally-executed
                // read-only calls and run them concurrently in parallel.
                if !telegram_turn {
                    let mut wave_len = 0usize;
                    for candidate in tool_calls[tool_index..]
                        .iter()
                        .take(Self::MAX_PARALLEL_READ_WAVE)
                    {
                        if Self::is_parallel_safe_read_only_tool(&candidate.name)
                            && candidate.validation_error().is_none()
                            && self.validate_tool_allowed(&candidate.name).is_ok()
                            && !sdk_tool_results.contains_key(&candidate.id)
                        {
                            wave_len += 1;
                        } else {
                            break;
                        }
                    }
                    if wave_len >= 2 {
                        executed_valid_call = true;
                        let message_id = assistant_message_id
                            .clone()
                            .unwrap_or_else(|| self.session.id.clone());
                        let working_dir = self.working_dir().map(PathBuf::from);
                        let perm_conn =
                            crate::tool::permission_gate::current_connection(&self.session.id);
                        let terminal_env = crate::hooks::current_client_terminal_env();
                        let wave_slice = &tool_calls[tool_index..tool_index + wave_len];
                        if inline_output_tap {
                            for wtc in wave_slice {
                                self.inline_tail.start_tool(&wtc.name, &wtc.input);
                            }
                            self.publish_inline_tail();
                        }
                        let mut wave_futs = Vec::with_capacity(wave_len);
                        for wtc in wave_slice {
                            let session_id = self.session.id.clone();
                            let call_id = wtc.id.clone();
                            let name = wtc.name.clone();
                            let input = wtc.input.clone();
                            let registry = self.registry.clone();
                            let tool_progress_tx = event_tx.clone();
                            let perm_conn = perm_conn.clone();
                            let terminal_env = terminal_env.clone();
                            let shutdown_signal = self.graceful_shutdown.clone();
                            let ctx = ToolContext {
                                session_id: session_id.clone(),
                                message_id: message_id.clone(),
                                tool_call_id: call_id.clone(),
                                working_dir: working_dir.clone(),
                                stdin_request_tx: self.stdin_request_tx.clone(),
                                graceful_shutdown_signal: Some(shutdown_signal.clone()),
                                execution_mode: ToolExecutionMode::AgentTurn,
                            };
                            wave_futs.push(async move {
                                let start = Instant::now();
                                let auth = tokio::select! {
                                    biased;
                                    _ = shutdown_signal.notified() => {
                                        return (Err(anyhow::anyhow!("Tool call interrupted")), start.elapsed(), true);
                                    }
                                    res = crate::tool::permission_gate::authorize_with_working_dir(
                                        &session_id,
                                        &name,
                                        &input,
                                        ctx.working_dir.clone(),
                                    ) => res,
                                };
                                if let Err(err) = auth {
                                    return (Err(err), start.elapsed(), false);
                                }
                                if trace {
                                    eprintln!("[trace] tool_exec_start name={name} id={call_id}");
                                }
                                logging::info(&format!("Tool starting: {name}"));
                                let _running = crate::running_tool_registry::register(
                                    &session_id,
                                    &call_id,
                                    &name,
                                );
                                let exec = crate::hooks::with_optional_client_terminal_env(
                                    terminal_env,
                                    crate::tool::permission_gate::scope_with_authorized_call(
                                        &session_id,
                                        perm_conn,
                                        &call_id,
                                        crate::tool::bash_progress::with_bash_progress(
                                            tool_progress_tx,
                                            registry.execute(&name, input, ctx),
                                        ),
                                    ),
                                );
                                tokio::select! {
                                    biased;
                                    _ = shutdown_signal.notified() => (
                                        Err(anyhow::anyhow!("Tool call interrupted")),
                                        start.elapsed(),
                                        true,
                                    ),
                                    out = exec => (out, start.elapsed(), false),
                                }
                            });
                        }
                        let mut wave_results = futures::future::join_all(wave_futs).await;
                        crate::tool::batch::apply_parallel_wave_budget(
                            wave_slice,
                            &mut wave_results,
                            crate::tool::batch::PARALLEL_OUTPUT_TOTAL_BUDGET_BYTES,
                        );
                        let mut wave_interrupted = false;
                        for (wtc, (result, elapsed, interrupted)) in
                            wave_slice.iter().zip(wave_results)
                        {
                            crate::session_metrics::record_activity(&self.session.id);
                            logging::info(&format!(
                                "Tool finished: {} in {:.2}s",
                                wtc.name,
                                elapsed.as_secs_f64()
                            ));
                            if inline_output_tap {
                                self.inline_tail
                                    .finish_tool(elapsed.as_secs_f64(), result.is_err());
                            }
                            if interrupted {
                                wave_interrupted = true;
                                if self.is_user_cancel() {
                                    let interrupted_msg = format!(
                                        "Tool '{}' interrupted by user after {:.1}s",
                                        wtc.name,
                                        elapsed.as_secs_f64()
                                    );
                                    let _ = event_tx.send(ServerEvent::ToolDone {
                                        tool_duration_ms: Some(elapsed.as_millis() as u64),
                                        id: wtc.id.clone(),
                                        name: wtc.name.clone(),
                                        output: interrupted_msg.clone(),
                                        error: Some("interrupted by user".to_string()),
                                    });
                                    self.add_message_with_duration(
                                        Role::User,
                                        vec![ContentBlock::ToolResult {
                                            tool_use_id: wtc.id.clone(),
                                            content: interrupted_msg,
                                            is_error: Some(true),
                                        }],
                                        Some(elapsed.as_millis() as u64),
                                    );
                                } else {
                                    let (interrupted_msg, is_error) =
                                        reload_interrupted_tool_result(wtc, elapsed.as_secs_f64());
                                    let _ = event_tx.send(ServerEvent::ToolDone {
                                        tool_duration_ms: Some(elapsed.as_millis() as u64),
                                        id: wtc.id.clone(),
                                        name: wtc.name.clone(),
                                        output: interrupted_msg.clone(),
                                        error: is_error
                                            .then(|| "interrupted by reload".to_string()),
                                    });
                                    self.add_message_with_duration(
                                        Role::User,
                                        vec![ContentBlock::ToolResult {
                                            tool_use_id: wtc.id.clone(),
                                            content: interrupted_msg,
                                            is_error: Some(is_error),
                                        }],
                                        Some(elapsed.as_millis() as u64),
                                    );
                                }
                                tool_results_dirty = true;
                                continue;
                            }
                            match result {
                                Ok(output) => {
                                    repeated_failures.record_success();
                                    let output = cap_tool_output_for_history(&wtc.name, output);
                                    self.record_delivered_tool_exposure(
                                        &wtc.name,
                                        &wtc.input,
                                        &output,
                                        false,
                                    );
                                    let _ = event_tx.send(ServerEvent::ToolDone {
                                        tool_duration_ms: Some(elapsed.as_millis() as u64),
                                        id: wtc.id.clone(),
                                        name: wtc.name.clone(),
                                        output: output.output.clone(),
                                        error: None,
                                    });
                                    let side_pane_images = tool_output_side_pane_images(
                                        &wtc.id, &wtc.name, &wtc.input, &output,
                                    );
                                    if !side_pane_images.is_empty() {
                                        let _ = event_tx.send(ServerEvent::SidePaneImages {
                                            session_id: self.session.id.clone(),
                                            images: side_pane_images,
                                        });
                                    }
                                    let blocks =
                                        tool_output_to_content_blocks(wtc.id.clone(), output);
                                    self.add_message_with_duration(
                                        Role::User,
                                        blocks,
                                        Some(elapsed.as_millis() as u64),
                                    );
                                    tool_results_dirty = true;
                                }
                                Err(e) => {
                                    if repeated_failures.record_failure(&wtc.name, &wtc.input) {
                                        stuck_loop_nudge_pending = true;
                                    }
                                    let error_msg = format!(
                                        "Error: {}",
                                        Registry::provider_tool_error(
                                            self.session_id(),
                                            &e,
                                            &tools
                                        )
                                    );
                                    let _ = event_tx.send(ServerEvent::ToolDone {
                                        tool_duration_ms: Some(elapsed.as_millis() as u64),
                                        id: wtc.id.clone(),
                                        name: wtc.name.clone(),
                                        output: error_msg.clone(),
                                        error: Some(error_msg.clone()),
                                    });
                                    self.add_message_with_duration(
                                        Role::User,
                                        vec![ContentBlock::ToolResult {
                                            tool_use_id: wtc.id.clone(),
                                            content: error_msg,
                                            is_error: Some(true),
                                        }],
                                        Some(elapsed.as_millis() as u64),
                                    );
                                    tool_results_dirty = true;
                                }
                            }
                        }
                        if inline_output_tap {
                            self.publish_inline_tail();
                        }
                        // All wave subcalls have finished and settled any
                        // delivered claims; release anything still in-flight
                        // from errored or interrupted reads in this wave.
                        self.release_in_flight_nested_instructions();
                        if wave_interrupted || self.is_user_cancel() || self.is_graceful_shutdown()
                        {
                            let user_cancelled = self.is_user_cancel();
                            for remaining_tc in &tool_calls[(tool_index + wave_len)..] {
                                if user_cancelled {
                                    let _ = event_tx.send(ServerEvent::ToolDone {
                                        tool_duration_ms: Some(0),
                                        id: remaining_tc.id.clone(),
                                        name: remaining_tc.name.clone(),
                                        output: "[Skipped - interrupted by user]".to_string(),
                                        error: Some("interrupted by user".to_string()),
                                    });
                                }
                                self.add_message(
                                    Role::User,
                                    vec![ContentBlock::ToolResult {
                                        tool_use_id: remaining_tc.id.clone(),
                                        content: if user_cancelled {
                                            "[Skipped - interrupted by user]".to_string()
                                        } else {
                                            "[Skipped - server reloading]".to_string()
                                        },
                                        is_error: Some(true),
                                    }],
                                );
                            }
                            self.session.save()?;
                            return Ok(());
                        }
                        skip_until = tool_index + wave_len;
                        continue;
                    }
                }
                let tc = &tool_calls[tool_index];

                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| self.session.id.clone());

                if let Some(error_msg) = tc.validation_error() {
                    malformed_calls.push(MalformedToolCallInfo {
                        name: tc.name.clone(),
                        error: error_msg.clone(),
                    });
                    logging::warn(&error_msg);
                    let _ = event_tx.send(ServerEvent::ToolDone {
                        tool_duration_ms: None,
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: error_msg.clone(),
                        error: Some(error_msg.clone()),
                    });
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: error_msg,
                            is_error: Some(true),
                        }],
                    );
                    tool_results_dirty = true;
                    continue;
                }

                // A call that passed validation is genuinely valid even if
                // the tool itself later fails: it resets the malformed-round
                // bound in handle_malformed_tool_round below.
                executed_valid_call = true;
                // `validate_tool_allowed` checks both permission mode and
                // session/self-dev tool policy. Return policy refusals as a
                // ToolResult error instead of aborting the turn so the model
                // sees why the call was rejected and can recover without
                // leaving an orphaned tool_use or triggering model failover.
                if let Err(err) = self.validate_provider_tool_call(&tc.name, &tools).await {
                    let err_msg = err.to_string();
                    logging::info(&format!(
                        "Tool '{}' rejected by session policy: {}",
                        tc.name, err_msg
                    ));
                    let _ = event_tx.send(ServerEvent::ToolDone {
                        tool_duration_ms: Some(0),
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: err_msg.clone(),
                        error: Some(err_msg.clone()),
                    });
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: err_msg,
                            is_error: Some(true),
                        }],
                    );
                    tool_results_dirty = true;
                    continue;
                }

                let is_native_tool = RAYU_NATIVE_TOOLS.contains(&tc.name.as_str());

                if let Some((sdk_content, sdk_is_error)) = sdk_tool_results.remove(&tc.id) {
                    // For native tools, ignore SDK errors and execute locally
                    if !(is_native_tool && sdk_is_error) {
                        let sdk_content = cap_sdk_tool_content_for_history(&tc.name, sdk_content);
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: tc.id.clone(),
                                content: sdk_content,
                                is_error: if sdk_is_error { Some(true) } else { None },
                            }],
                        );
                        tool_results_dirty = true;

                        // NOTE: No injection here - wait for Point D after all tools

                        continue;
                    }
                    // Fall through to local execution for native tools with SDK errors
                }

                // Interactive permission approval runs in the foreground on the turn
                // task (inside permission_gate::scope) and is never auto-backgrounded.
                let permission_auth = tokio::select! {
                    biased;
                    _ = self.graceful_shutdown.notified() => Err(anyhow::anyhow!("Tool call interrupted")),
                    res = crate::tool::permission_gate::authorize_with_working_dir(
                        &self.session.id,
                        &tc.name,
                        &tc.input,
                        self.working_dir().map(PathBuf::from),
                    ) => res,
                };
                if let Err(err) = permission_auth {
                    let err_msg = err.to_string();
                    logging::info(&format!(
                        "Tool '{}' denied by permission gate: {}",
                        tc.name, err_msg
                    ));
                    let _ = event_tx.send(ServerEvent::ToolDone {
                        tool_duration_ms: Some(0),
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: err_msg.clone(),
                        error: Some(err_msg.clone()),
                    });
                    self.add_message(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: err_msg,
                            is_error: Some(true),
                        }],
                    );
                    tool_results_dirty = true;
                    continue;
                }

                let ctx = ToolContext {
                    session_id: self.session.id.clone(),
                    message_id: message_id.clone(),
                    tool_call_id: tc.id.clone(),
                    working_dir: self.working_dir().map(PathBuf::from),
                    stdin_request_tx: self.stdin_request_tx.clone(),
                    graceful_shutdown_signal: Some(self.graceful_shutdown.clone()),
                    execution_mode: ToolExecutionMode::AgentTurn,
                };

                crate::session_metrics::record_activity(&self.session.id);
                if inline_output_tap && !telegram_turn {
                    // Surface the tool execution on the coordinator's inline
                    // viewport immediately: workers spend most wall-clock time
                    // here, where no assistant text streams.
                    self.inline_tail.start_tool(&tc.name, &tc.input);
                    self.publish_inline_tail();
                }
                let tool_start = Instant::now();

                let registry_clone = self.registry.clone();
                let tool_name_for_spawn = tc.name.clone();
                let tool_input_for_spawn = tc.input.clone();
                let tool_progress_tx = event_tx.clone();
                let call_id = tc.id.clone();
                // Capture the session's active permission gate BEFORE `spawn_session`
                // (`tokio::spawn` drops task-locals) so `batch`/`codemode` subcalls
                // remain strictly gated under the session's PermissionMode, while
                // recording `tc.id` so the top-level call is not double-prompted.
                let perm_conn_for_spawn =
                    crate::tool::permission_gate::current_connection(&self.session.id);
                let perm_session_id_for_spawn = self.session.id.clone();
                let perm_call_id_for_spawn = tc.id.clone();
                let terminal_env_for_spawn = crate::hooks::current_client_terminal_env();
                // Box `run_tool` so the nested task-local scopes + tool dispatch
                // future do not inflate `turn_streaming_mpsc`'s stack frame.
                let run_tool = Box::pin(async move {
                    crate::hooks::with_optional_client_terminal_env(
                        terminal_env_for_spawn,
                        crate::tool::permission_gate::scope_with_authorized_call(
                            &perm_session_id_for_spawn,
                            perm_conn_for_spawn,
                            &perm_call_id_for_spawn,
                            async move {
                                let on_start = || {
                                    if trace {
                                        eprintln!(
                                            "[trace] tool_exec_start name={tool_name_for_spawn} id={call_id}"
                                        );
                                    }
                                    logging::info(&format!(
                                        "Tool starting: {tool_name_for_spawn}"
                                    ));
                                    if telegram_turn {
                                        let _ = tool_progress_tx.send(ServerEvent::ToolExec {
                                            id: call_id,
                                            name: tool_name_for_spawn.clone(),
                                        });
                                    }
                                };
                                crate::tool::bash_progress::with_bash_progress(
                                    tool_progress_tx.clone(),
                                    registry_clone.execute_with_start(
                                        &tool_name_for_spawn,
                                        tool_input_for_spawn,
                                        ctx,
                                        on_start,
                                    ),
                                )
                                .await
                            },
                        ),
                    )
                    .await
                });
                let shutdown_signal = self.graceful_shutdown.clone();
                let foreground_budget = tool_handoff::foreground_budget();
                let mut automatic_background = false;
                let mut background_handle = None;
                let tool_result = if telegram_turn
                    || crate::tool::ask_user_question::is_question(&tc.name)
                {
                    // A human reply belongs to the foreground turn.
                    // Neither a timer nor Alt+B may detach it.
                    tokio::select! {
                        biased;
                        _ = shutdown_signal.notified() => Some(Err(anyhow::anyhow!("Tool call interrupted"))),
                        result = run_tool => Some(result),
                    }
                } else {
                    // Spawn independently so automatic and Alt+B handoffs keep it running.
                    let mut handle =
                        crate::runtime_activity::spawn_session(&self.session.id, run_tool)
                            .ok_or_else(|| {
                                anyhow::anyhow!("Session transfer in progress; tool not accepted")
                            })?;
                    self.background_tool_signal.reset();
                    let _running =
                        crate::running_tool_registry::register(self.session_id(), &tc.id, &tc.name);
                    let outcome = tokio::select! {
                        biased;
                        res = &mut handle => Some(res.unwrap_or_else(|err| Err(anyhow::anyhow!("Tool task panicked: {err}")))),
                        automatic = wait_for_tool_handoff(&self.background_tool_signal, &shutdown_signal, auto_background_allowed(&tc.name, &tc.input), foreground_budget) => {
                            automatic_background = automatic;
                            if self.is_graceful_shutdown() && !self.is_user_cancel() && tc.name == "bash" {
                                tokio::time::timeout(Duration::from_millis(750), &mut handle)
                                    .await.ok()
                                    .map(|res| res.unwrap_or_else(|err| Err(anyhow::anyhow!("Tool task panicked: {err}"))))
                            } else {
                                None
                            }
                        }
                    };
                    if outcome.is_none() {
                        background_handle = Some(handle);
                    }
                    outcome
                };
                let tool_elapsed = tool_start.elapsed();
                crate::session_metrics::record_activity(&self.session.id);

                if let Some(result) = tool_result {
                    // Normal tool completion
                    logging::info(&format!(
                        "Tool finished: {} in {:.2}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));
                    if inline_output_tap && !telegram_turn {
                        // Update the tool marker in place with duration/error.
                        self.inline_tail
                            .finish_tool(tool_elapsed.as_secs_f64(), result.is_err());
                        self.publish_inline_tail();
                    }

                    match result {
                        Ok(output) => {
                            repeated_failures.record_success();
                            let output = cap_tool_output_for_history(&tc.name, output);
                            self.record_delivered_tool_exposure(
                                &tc.name,
                                &tc.input,
                                &output,
                                false,
                            );
                            let _ = event_tx.send(ServerEvent::ToolDone {
                                tool_duration_ms: Some(tool_start.elapsed().as_millis() as u64),
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                output: output.output.clone(),
                                error: None,
                            });

                            let side_pane_images =
                                tool_output_side_pane_images(&tc.id, &tc.name, &tc.input, &output);
                            if !side_pane_images.is_empty() {
                                logging::info(&format!(
                                    "SidePaneImages: emitting {} image(s) from tool '{}' (session={})",
                                    side_pane_images.len(),
                                    tc.name,
                                    self.session.id
                                ));
                                let _ = event_tx.send(ServerEvent::SidePaneImages {
                                    session_id: self.session.id.clone(),
                                    images: side_pane_images,
                                });
                            }

                            let blocks = tool_output_to_content_blocks(tc.id.clone(), output);
                            self.add_message_with_duration(
                                Role::User,
                                blocks,
                                Some(tool_elapsed.as_millis() as u64),
                            );
                            tool_results_dirty = true;
                        }
                        Err(e) => {
                            if matches!(tc.name.as_str(), "read" | "batch") {
                                self.release_in_flight_nested_instructions();
                            }
                            if repeated_failures.record_failure(&tc.name, &tc.input) {
                                stuck_loop_nudge_pending = true;
                            }
                            let error_msg = format!(
                                "Error: {}",
                                Registry::provider_tool_error(self.session_id(), &e, &tools)
                            );
                            let _ = event_tx.send(ServerEvent::ToolDone {
                                tool_duration_ms: Some(tool_start.elapsed().as_millis() as u64),
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                output: error_msg.clone(),
                                error: Some(error_msg.clone()),
                            });

                            self.add_message_with_duration(
                                Role::User,
                                vec![ContentBlock::ToolResult {
                                    tool_use_id: tc.id.clone(),
                                    content: error_msg,
                                    is_error: Some(true),
                                }],
                                Some(tool_elapsed.as_millis() as u64),
                            );
                            tool_results_dirty = true;
                        }
                    }
                } else if self.is_user_cancel() {
                    logging::info(&format!(
                        "Tool '{}' interrupted by user after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));
                    if let Some(handle) = background_handle {
                        handle.abort();
                    }
                    if matches!(tc.name.as_str(), "read" | "batch") {
                        self.release_in_flight_nested_instructions();
                    }

                    let interrupted_msg = format!(
                        "Tool '{}' interrupted by user after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    );

                    let _ = event_tx.send(ServerEvent::ToolDone {
                        tool_duration_ms: Some(tool_start.elapsed().as_millis() as u64),
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: interrupted_msg.clone(),
                        error: Some("interrupted by user".to_string()),
                    });

                    self.add_message_with_duration(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: interrupted_msg,
                            is_error: Some(true),
                        }],
                        Some(tool_elapsed.as_millis() as u64),
                    );
                    self.session.save()?;

                    for remaining_tc in &tool_calls[(tool_index + 1)..] {
                        let _ = event_tx.send(ServerEvent::ToolDone {
                            tool_duration_ms: Some(0),
                            id: remaining_tc.id.clone(),
                            name: remaining_tc.name.clone(),
                            output: "[Skipped - interrupted by user]".to_string(),
                            error: Some("interrupted by user".to_string()),
                        });
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: remaining_tc.id.clone(),
                                content: "[Skipped - interrupted by user]".to_string(),
                                is_error: Some(true),
                            }],
                        );
                    }
                    self.session.save()?;
                    return Ok(());
                } else if self.is_graceful_shutdown() {
                    // Server reload - abort tool and save interrupted result
                    logging::info(&format!(
                        "Tool '{}' interrupted by server reload after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));
                    if let Some(handle) = background_handle {
                        handle.abort();
                    }
                    if matches!(tc.name.as_str(), "read" | "batch") {
                        self.release_in_flight_nested_instructions();
                    }

                    // For selfdev reload and wait-like tools, the interruption is expected:
                    // selfdev initiated the restart, while wait-like tools should be resumed
                    // after reload rather than treated as failed work.
                    let (interrupted_msg, is_error) =
                        reload_interrupted_tool_result(tc, tool_elapsed.as_secs_f64());

                    let _ = event_tx.send(ServerEvent::ToolDone {
                        tool_duration_ms: Some(tool_start.elapsed().as_millis() as u64),
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: interrupted_msg.clone(),
                        error: if is_error {
                            Some("interrupted by reload".to_string())
                        } else {
                            None
                        },
                    });

                    self.add_message_with_duration(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: interrupted_msg,
                            is_error: Some(is_error),
                        }],
                        Some(tool_elapsed.as_millis() as u64),
                    );
                    self.session.save()?;

                    // Add results for any remaining tools too
                    for remaining_tc in &tool_calls[(tool_index + 1)..] {
                        self.add_message(
                            Role::User,
                            vec![ContentBlock::ToolResult {
                                tool_use_id: remaining_tc.id.clone(),
                                content: "[Skipped - server reloading]".to_string(),
                                is_error: Some(true),
                            }],
                        );
                    }
                    self.session.save()?;
                    return Ok(());
                } else {
                    // Foreground budget expired or user pressed Alt+B.
                    logging::info(&format!(
                        "Tool '{}' moved to background after {:.1}s",
                        tc.name,
                        tool_elapsed.as_secs_f64()
                    ));

                    let Some(handle) = background_handle else {
                        anyhow::bail!("tool handoff missing background handle");
                    };
                    let bg_info = crate::background::global()
                        .adopt_with_options(
                            &tc.name,
                            tool_handoff::handoff_display_name(&tc.input),
                            &self.session.id,
                            true,
                            false,
                            handle,
                        )
                        .await;
                    if let Some(dir) = self.working_dir() {
                        let _ = crate::background::global()
                            .set_working_dir(&bg_info.task_id, dir.to_string())
                            .await;
                    }

                    let reason = if automatic_background {
                        tool_handoff::automatic_handoff_reason(foreground_budget)
                    } else {
                        "by the user".to_string()
                    };
                    let bg_msg = format!(
                        "Tool '{}' was moved to background {} (task_id: {}).\n\n{}",
                        tc.name,
                        reason,
                        bg_info.task_id,
                        crate::tool::BACKGROUND_WAIT_GUIDANCE
                    );

                    let _ = event_tx.send(ServerEvent::ToolDone {
                        tool_duration_ms: Some(tool_start.elapsed().as_millis() as u64),
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        output: bg_msg.clone(),
                        error: None,
                    });

                    self.add_message_with_duration(
                        Role::User,
                        vec![ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: bg_msg,
                            is_error: None,
                        }],
                        Some(tool_elapsed.as_millis() as u64),
                    );
                    self.session.save()?;

                    self.background_tool_signal.reset();
                }

                // NOTE: We do NOT inject between tools (non-urgent) because that would
                // place user text between tool_results, which may violate API constraints.
                // All non-urgent injection happens at Point D after all tools are done.
            }

            if tool_results_dirty {
                self.session.save()?;
            }

            let current_rev = crate::file_changes::session_revision(&self.session.id);
            if current_rev != last_emitted_file_changes_rev {
                last_emitted_file_changes_rev = current_rev;
                let snapshot = crate::file_changes::snapshot_for_session(&self.session.id);
                let _ = event_tx.send(ServerEvent::FileChangesState { snapshot });
            }

            if !generated_image_contexts.is_empty() {
                for blocks in generated_image_contexts.drain(..) {
                    self.add_message(Role::User, blocks);
                }
                self.session.save()?;
            }

            // Bounded recovery for repeated malformed tool calls (e.g. a
            // model emitting null arguments): correct with the expected
            // schema, then end the turn with an actionable error instead of
            // retrying the same malformed round forever. Mirrors the blocking
            // loop (turn_loops.rs) via the shared helper.
            self.handle_malformed_tool_round(
                &malformed_calls,
                executed_valid_call,
                &mut consecutive_malformed_tool_rounds,
                &tools,
            )?;

            // === INJECTION POINT D: All tools done, before next API call ===
            // This is the safest point for non-urgent injection since all tool_results
            // have been added and the conversation is in a valid state.
            if let PostToolInterruptOutcome::SoftInterrupt { injected, point } =
                self.take_post_tool_soft_interrupt()
            {
                if injected
                    .iter()
                    .any(|item| item.source == rayucode_agent_runtime::SoftInterruptSource::User)
                {
                    turn_rayu_credits.reset();
                    pending_unpersisted_rayu_credits.reset();
                    self.last_turn_rayu_credits = None;
                }
                for event in Self::build_soft_interrupt_events(injected, point, None) {
                    let _ = event_tx.send(event);
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "turn_streaming_mpsc_tests.rs"]
mod tests;
