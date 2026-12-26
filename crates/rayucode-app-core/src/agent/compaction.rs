use super::*;
use crate::compaction::CompactionFailure;
use rayucode_provider_core::model_names::pretty_model_display_name;

/// A finished background summary: applied and saved, or not used and why.
pub type CompactionOutcome = std::result::Result<CompactionEvent, CompactionFailure>;

/// How long a message waits for the summary of a bigger model. After that the
/// older messages are dropped, so that the chat can go on.
const EARLIER_MODEL_WAIT: std::time::Duration = std::time::Duration::from_secs(3 * 60);

impl Agent {
    /// What the user's instruction files say about every summary.
    pub(super) fn standing_compact_focus(&self) -> Option<String> {
        crate::compaction::standing_focus(self.agents_md_snapshot.0.as_deref()?)
    }

    /// Flush an idle session before optional process replacement. Never abandon
    /// a pending compaction or lose a completed summary that has not been polled.
    pub(crate) fn checkpoint_idle_runtime_upgrade(&mut self) -> Result<()> {
        self.poll_compaction_outcome();
        let compaction = self.registry.compaction();
        let manager = compaction
            .try_read()
            .map_err(|_| anyhow::anyhow!("compaction state is busy"))?;
        anyhow::ensure!(!manager.is_compacting(), "compaction is still running");
        self.session.compaction = manager.persisted_state();
        // Prepared blank sessions also have externally visible IDs. Ordinary
        // save intentionally skips these until the first user message.
        self.session.save_prepared()?;
        let pending = self
            .soft_interrupt_queue
            .try_lock()
            .map_err(|_| anyhow::anyhow!("queued input is busy or poisoned"))?;
        crate::soft_interrupt_store::overwrite(self.session_id(), &pending)?;
        Ok(())
    }

    pub(super) fn note_compaction_applied(&mut self) {
        self.cache_tracker.reset();
        self.kv_cache_monitor.reset();
        self.locked_tools = None;
        self.provider_session_id = None;
        self.session.provider_session_id = None;
        self.compaction_reinject_cache = None;
        let covers_up_to = self
            .session
            .compaction
            .as_ref()
            .map_or(0, crate::compaction::incomplete_before);
        crate::tool::exposure_store::advance_compaction(
            &self.session.id,
            covers_up_to,
            self.compaction_generation(),
        );
    }

    /// How the running summary ended, once: applied and saved, or not used.
    /// `None` while it is still being written.
    pub fn poll_compaction_outcome(&mut self) -> Option<CompactionOutcome> {
        let compaction = self.registry.compaction();
        // Checked first: the poll itself copies the whole conversation.
        if !compaction
            .try_read()
            .is_ok_and(|manager| manager.summary_is_ready())
        {
            return None;
        }
        let provider_messages = self.session.messages_for_provider();
        let (event, failure) = match compaction.try_write() {
            Ok(mut manager) => {
                let event = manager.poll_compaction_event_with(&provider_messages);
                crate::server::live_status::set_compacting(
                    &self.session.id,
                    manager.is_compacting(),
                );
                if event.is_some() {
                    self.sync_session_compaction_state_from_manager(&manager);
                }
                (event, manager.take_compaction_failure())
            }
            Err(_) => return None,
        };

        if let Some(event) = event {
            self.note_compaction_applied();
            self.persist_session_best_effort("compaction completion");
            return Some(Ok(event));
        }
        failure.map(Err)
    }

    /// Why the last summary was not used, unless that was already reported.
    pub(super) fn take_compaction_failure(&self) -> Option<CompactionFailure> {
        let compaction = self.registry.compaction();
        match compaction.try_write() {
            Ok(mut manager) => manager.take_compaction_failure(),
            Err(_) => None,
        }
    }

    /// The chat has just moved from `earlier` to another model.
    pub(super) fn remember_earlier_model(&self, earlier: Arc<dyn crate::provider::Provider>) {
        match self.registry.compaction().try_write() {
            Ok(mut manager) => manager.remember_earlier_model(earlier),
            Err(_) => logging::warn("Could not remember the earlier model: compaction is busy"),
        }
    }

    /// If this chat is too big for its current model, wait for the summary that
    /// the bigger model it came from writes. The user is told what they wait for.
    pub(super) async fn summarize_with_earlier_model(
        &mut self,
        tell: impl Fn(crate::protocol::ServerEvent),
    ) {
        if !self.provider.uses_rayu_compaction() {
            return;
        }
        let compaction = self.registry.compaction();
        let writer = compaction
            .write()
            .await
            .start_summary_by_earlier_model(self.session.provider_messages());
        let Some(writer) = writer else { return };
        let message = format!(
            "📦 This chat is too big for {}. {} writes a summary first.",
            pretty_model_display_name(&self.provider.model()),
            pretty_model_display_name(&writer),
        );
        // Nobody has asked for it, so it has no request ID.
        tell(crate::protocol::ServerEvent::CompactResult {
            id: 0,
            message,
            success: true,
            outcome_follows: true,
        });
        crate::server::live_status::set_compacting(&self.session.id, true);
        let started = std::time::Instant::now();
        while !compaction.read().await.summary_is_ready() && started.elapsed() < EARLIER_MODEL_WAIT
        {
            // `notified` misses a stop that came before it, so look again.
            tokio::select! {
                _ = self.graceful_shutdown.notified() => {}
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
            }
            if self.is_graceful_shutdown() {
                compaction.write().await.stop_summary_by_earlier_model();
                crate::server::live_status::set_compacting(&self.session.id, false);
                tell(crate::protocol::ServerEvent::CompactionFailed {
                    trigger: "model_switch".to_string(),
                    message: "it was stopped".to_string(),
                });
                return;
            }
        }
        // The result is applied when the request is built.
        compaction.write().await.forget_earlier_model();
    }

    /// `/compact`, with what the user wants the summary to keep, if anything.
    pub fn request_manual_compaction(&mut self, focus: Option<String>) -> (String, bool) {
        if !self.provider.supports_compaction() {
            return (
                "Manual compaction is not available for this provider.".to_string(),
                false,
            );
        }

        let provider = self.provider.fork();
        let messages = self.session.messages_for_provider();
        let compaction = self.registry.compaction();

        match compaction.try_write() {
            Ok(mut manager) => {
                let stats = manager.stats_with(&messages);
                let asked = match focus.as_deref().map(str::trim) {
                    None | Some("") => String::new(),
                    Some(focus) => format!(
                        " The summary will follow this: {}.",
                        focus.trim_end_matches('.')
                    ),
                };
                let started = manager.compact_with_focus(&messages, provider, focus);
                crate::server::live_status::set_compacting(
                    &self.session.id,
                    manager.is_compacting(),
                );
                let status_msg = format!(
                    "**Context Status:**\n\
                    • Messages: {} (active), {} (total history)\n\
                    • Token usage: ~{}k (estimate ~{}k) / {}k ({:.1}%)\n\
                    • Has summary: {}\n\
                    • Compacting: {}",
                    stats.active_messages,
                    stats.total_turns,
                    stats.effective_tokens / 1000,
                    stats.token_estimate / 1000,
                    manager.token_budget() / 1000,
                    stats.context_usage * 100.0,
                    if stats.has_summary { "yes" } else { "no" },
                    if manager.is_compacting() {
                        "in progress..."
                    } else {
                        "no"
                    }
                );
                // Clients shorten notices to one line, so the news comes first.
                match started {
                    Ok(()) => (
                        format!(
                            "📦 **Compacting context** (manual).{asked} You can keep working, switch chats or close this window.\n\
                            The AI summarizes older messages in the background, which can take a minute, and then works from that summary. It is saved to this chat as soon as it is ready. Your messages stay visible.\n\n\
                            {status_msg}"
                        ),
                        true,
                    ),
                    Err(reason) => (
                        format!("⚠ **Cannot compact:** {reason}\n\n{status_msg}"),
                        false,
                    ),
                }
            }
            Err(_) => (
                "⚠ Cannot access compaction manager (lock held)".to_string(),
                false,
            ),
        }
    }

    fn is_context_limit_error(error: &str) -> bool {
        let lower = error.to_lowercase();
        lower.contains("context length")
            || lower.contains("context window")
            || lower.contains("maximum context")
            || lower.contains("max context")
            || lower.contains("token limit")
            || lower.contains("too many tokens")
            || lower.contains("prompt is too long")
            || lower.contains("input is too long")
            || lower.contains("request too large")
            || lower.contains("length limit")
            || lower.contains("maximum tokens")
            || (lower.contains("exceeded") && lower.contains("tokens"))
    }

    /// Best-effort emergency recovery after a context-limit error.
    ///
    /// Performs a synchronous hard compaction and resets provider session state,
    /// allowing the caller to retry the same turn immediately.
    pub(super) fn try_auto_compact_after_context_limit(&mut self, error: &str) -> bool {
        if crate::provider::openai_request::is_openai_encrypted_content_too_large_error(error)
            && self.try_recover_oversized_openai_native_compaction()
        {
            return true;
        }
        // A provider HTTP 413 ("request too large") is a *byte-size* failure
        // driven by inline base64 images, not a token-context overflow. Token
        // accounting deliberately undercounts images, so ordinary compaction
        // would not shrink the payload and the retry would 413 again. Strip
        // oversized images first.
        if self.try_recover_after_payload_too_large(error) {
            return true;
        }
        if self.try_recover_after_image_rejection(error) {
            return true;
        }
        if !Self::is_context_limit_error(error) {
            return false;
        }
        if !self.provider.supports_compaction() {
            return false;
        }

        let context_limit = self.provider.context_window() as u64;
        let compaction = self.registry.compaction();

        let (dropped, truncated, usage_pct) = match compaction.try_write() {
            Ok(mut manager) => {
                let (dropped, pre_tokens, usage_pct, still_over, compacted_count) = {
                    let all_messages = self.session.provider_messages();
                    manager.update_observed_input_tokens(context_limit);
                    let usage_pct = manager.context_usage_with(all_messages) * 100.0;
                    // The provider rejected the request, so the context was at
                    // least the limit even if the local estimate is lower.
                    let pre_tokens = manager.effective_token_count_with(all_messages) as u64;
                    let dropped = match manager.hard_compact_with(all_messages) {
                        Ok(dropped) => Some(dropped),
                        Err(reason) => {
                            logging::warn(&format!(
                                "Context-limit auto-recovery: hard compact skipped/failed ({})",
                                reason
                            ));
                            None
                        }
                    };
                    let still_over =
                        dropped.is_none() || manager.context_usage_with(all_messages) > 1.0;
                    (
                        dropped.unwrap_or(0),
                        pre_tokens,
                        usage_pct,
                        still_over,
                        manager.compacted_count(),
                    )
                };
                // Escalate to truncating oversized active tool outputs/images
                // when dropping older turns alone did not bring context under
                // budget (mirrors CompactionManager::recover_within_budget).
                let truncated = if still_over {
                    self.session.emergency_truncate_active_payloads(
                        compacted_count,
                        crate::compaction::EMERGENCY_TOOL_RESULT_MAX_CHARS,
                        crate::compaction::EMERGENCY_IMAGE_MAX_CHARS,
                    )
                } else {
                    0
                };
                if dropped == 0 && truncated == 0 {
                    logging::warn(
                        "Context-limit auto-recovery failed: neither hard compact nor emergency truncation reclaimed space",
                    );
                    return false;
                }
                let post_tokens = {
                    let all_messages = self.session.provider_messages();
                    if truncated > 0 {
                        manager.refresh_after_active_payload_truncation(all_messages);
                    }
                    manager.token_estimate_with(all_messages) as u64
                };
                self.last_recovery_compaction = Some((pre_tokens, post_tokens, dropped));
                crate::server::live_status::set_compacting(
                    &self.session.id,
                    manager.is_compacting(),
                );
                self.sync_session_compaction_state_from_manager(&manager);
                (dropped, truncated, usage_pct)
            }
            Err(_) => {
                logging::warn("Context-limit auto-recovery skipped: compaction manager lock busy");
                return false;
            }
        };

        self.note_compaction_applied();
        if truncated > 0 {
            self.persist_session_best_effort("emergency payload truncation");
        }

        logging::warn(&format!(
            "Context limit exceeded; auto-compacted and retrying (dropped {} messages, truncated {} oversized payloads, usage was {:.1}%)",
            dropped, truncated, usage_pct
        ));
        crate::runtime_memory_log::emit_event(
            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                "auto_compaction_applied",
                "context_limit_auto_compaction",
            )
            .with_session_id(self.session.id.clone())
            .with_detail(format!(
                "dropped_messages={dropped},usage_pct={usage_pct:.1}"
            ))
            .force_attribution(),
        );

        true
    }

    /// Client notice for the context-limit auto-recovery that just ran,
    /// carrying its measured before/after token counts.
    pub(super) fn take_recovery_compaction_event(&mut self) -> crate::protocol::ServerEvent {
        let stats = self.last_recovery_compaction.take();
        crate::protocol::ServerEvent::Compaction {
            trigger: "auto_recovery".to_string(),
            pre_tokens: stats.map(|(pre, _, _)| pre),
            post_tokens: stats.map(|(_, post, _)| post),
            tokens_saved: stats.map(|(pre, post, _)| pre.saturating_sub(post)),
            duration_ms: None,
            messages_dropped: stats.map(|(_, _, dropped)| dropped),
            messages_compacted: None,
            summary_chars: None,
            active_messages: None,
        }
    }

    /// Best-effort recovery after a provider HTTP 413 "request too large" error.
    ///
    /// This failure is caused by the serialized request body (dominated by inline
    /// base64 images) exceeding the provider's size cap, which is independent of
    /// the token context window. We strip oversized images from the persisted
    /// transcript, oldest-first, down to a conservative byte budget and reset the
    /// provider session/cache so the caller can retry the same turn immediately.
    fn try_recover_after_payload_too_large(&mut self, error: &str) -> bool {
        if !crate::compaction::is_request_payload_too_large_error(error) {
            return false;
        }

        let stripped = self
            .session
            .strip_oversized_images_adaptively(crate::compaction::PAYLOAD_IMAGE_CHAR_BUDGET);
        if stripped == 0 {
            logging::warn("Request-too-large recovery skipped: no inline images to strip");
            return false;
        }
        self.reset_after_transcript_image_rewrite();
        if let Err(err) = self.session.save() {
            logging::warn(&format!(
                "Request-too-large recovery: failed to persist stripped transcript: {err}"
            ));
        }

        logging::warn(&format!(
            "Request body exceeded provider size limit; stripped {} oversized inline image(s) and retrying",
            stripped
        ));
        crate::runtime_memory_log::emit_event(
            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                "payload_too_large_recovered",
                "request_payload_too_large",
            )
            .with_session_id(self.session.id.clone())
            .with_detail(format!("images_stripped={stripped}"))
            .force_attribution(),
        );

        true
    }

    /// A provider rejected an inline image with a deterministic 400 (bad
    /// media type, undecodable data, a limit rayu does not model). Every
    /// retry would replay the same image, so replace stored images with text
    /// notes and retry once (#1712). The outbound clamp normally prevents
    /// this; this catches provider rules it does not know about.
    fn try_recover_after_image_rejection(&mut self, error: &str) -> bool {
        if !crate::compaction::is_image_rejection_error(error) {
            return false;
        }
        let stripped = self.session.strip_all_images();
        if stripped == 0 {
            return false;
        }
        self.reset_after_transcript_image_rewrite();
        if let Err(err) = self.session.save() {
            logging::warn(&format!(
                "Image-rejection recovery: failed to persist stripped transcript: {err}"
            ));
        }
        logging::warn(&format!(
            "Provider rejected an inline image; replaced {stripped} image(s) with text notes and retrying"
        ));
        crate::runtime_memory_log::emit_event(
            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                "image_rejection_recovered",
                "provider_image_rejected",
            )
            .with_session_id(self.session.id.clone())
            .with_detail(format!("images_stripped={stripped}"))
            .force_attribution(),
        );
        true
    }

    /// The transcript's images changed; reseed compaction bookkeeping and
    /// reset provider session/cache state so the retry sends the new payload.
    fn reset_after_transcript_image_rewrite(&mut self) {
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            let provider_messages = self.session.messages_for_provider();
            manager.abandon_pending();
            manager.reset();
            manager.set_context_cap_override(self.session.context_cap);
            manager.set_model(&self.provider.model(), self.provider.context_window());
            if let Some(state) = self.session.compaction.as_ref() {
                manager.restore_persisted_state_with(state, &provider_messages);
            } else {
                manager.seed_restored_messages_with(&provider_messages);
            }
            self.sync_session_compaction_state_from_manager(&manager);
        }

        self.cache_tracker.reset();
        self.kv_cache_monitor.reset();
        self.compaction_reinject_cache = None;
        self.locked_tools = None;
        self.provider_session_id = None;
        self.session.provider_session_id = None;
    }

    fn try_recover_oversized_openai_native_compaction(&mut self) -> bool {
        let compaction = self.registry.compaction();
        let recovered = match compaction.try_write() {
            Ok(mut manager) => {
                if !manager.discard_oversized_openai_native_compaction() {
                    return false;
                }
                self.sync_session_compaction_state_from_manager(&manager);
                true
            }
            Err(_) => {
                logging::warn(
                    "OpenAI native compaction recovery skipped: compaction manager lock busy",
                );
                false
            }
        };

        if !recovered {
            return false;
        }

        self.cache_tracker.reset();
        self.kv_cache_monitor.reset();
        self.compaction_reinject_cache = None;
        self.locked_tools = None;
        self.provider_session_id = None;
        self.session.provider_session_id = None;

        logging::warn(
            "OpenAI native compaction payload exceeded provider size limit; discarded native state and retrying with text fallback",
        );
        crate::runtime_memory_log::emit_event(
            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                "native_compaction_payload_recovered",
                "openai_encrypted_content_too_large",
            )
            .with_session_id(self.session.id.clone())
            .force_attribution(),
        );

        true
    }

    pub(super) fn effective_context_tokens_from_usage(
        &self,
        input_tokens: u64,
        cache_read_input_tokens: Option<u64>,
        cache_creation_input_tokens: Option<u64>,
    ) -> u64 {
        // Shared heuristic (rayucode-compaction-core): keeps the compaction
        // manager's observed-token feed consistent with the client-side
        // context display.
        crate::compaction::effective_context_tokens_from_usage(
            self.provider.name(),
            input_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        )
    }

    pub(super) fn update_compaction_usage_from_stream(
        &mut self,
        input_tokens: u64,
        cache_read_input_tokens: Option<u64>,
        cache_creation_input_tokens: Option<u64>,
    ) {
        if !self.provider.uses_rayu_compaction() || input_tokens == 0 {
            return;
        }
        let observed = self.effective_context_tokens_from_usage(
            input_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        );
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            manager.update_observed_input_tokens(observed);
            manager.push_token_snapshot(observed);
            manager.forget_earlier_model();
        };
    }

    /// Push an embedding snapshot for the semantic compaction mode.
    /// Called after each assistant turn with a short text snippet.
    /// No-op if the embedding model is unavailable or mode is not semantic.
    pub(super) fn push_embedding_snapshot_if_semantic(&mut self, text: &str) {
        use crate::config::CompactionMode;
        let is_semantic = {
            let compaction = self.registry.compaction();
            compaction
                .try_read()
                .map(|m| m.mode() == CompactionMode::Semantic)
                .unwrap_or(false)
        };
        if !is_semantic {
            return;
        }
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            manager.push_embedding_snapshot(text);
        };
    }
}
