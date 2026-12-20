use super::*;

impl MemoryManager {
    /// Automatic recall is globally disabled. Explicit recall remains available.
    pub async fn get_relevant_parallel(
        &self,
        session_id: &str,
        _messages: &[crate::message::Message],
        _event_tx: Option<MemoryEventSink>,
    ) -> Result<MemoryRelevanceResult> {
        // Automatic recall is disabled for everyone, including existing configs.
        // Explicit memory-tool recall still uses memory_jev::recall directly.
        clear_pending_memory(session_id);
        Ok(MemoryRelevanceResult::default())
    }

    /// Retained Jev relevance pipeline for potential future opt-in recall.
    #[allow(dead_code)]
    pub(crate) async fn get_relevant_parallel_enabled(
        &self,
        session_id: &str,
        messages: &[crate::message::Message],
        event_tx: Option<MemoryEventSink>,
    ) -> Result<MemoryRelevanceResult> {
        let query = format_focused_query_for_relevance(messages);
        let query = crate::util::truncate_str(&query, crate::memory_jev::MAX_QUERY_BYTES);
        if query.trim().is_empty() {
            return Ok(MemoryRelevanceResult::default());
        }
        pipeline_start();
        let entries = match crate::memory_jev::collect_scoped(self, MemoryScope::All) {
            Ok(entries) => entries,
            Err(error) => {
                clear_pending_memory(session_id);
                pipeline_update(|p| {
                    p.search = StepStatus::Error;
                    p.verify = StepStatus::Skipped;
                    p.inject = StepStatus::Skipped;
                });
                set_state(MemoryState::Idle);
                emit_memory_activity(event_tx.as_ref());
                return Err(error);
            }
        };
        let entries: Vec<_> = entries
            .into_iter()
            .filter(|entry| entry.active && !is_memory_injected(session_id, &entry.id))
            .collect();
        let entries = prefilter_for_jev(entries, query);
        pipeline_update(|p| {
            p.search = StepStatus::Done;
            p.search_result = Some(StepResult {
                summary: format!("{} local memories", entries.len()),
                latency_ms: 0,
            });
            p.verify = StepStatus::Running;
            p.maintain = StepStatus::Skipped;
        });
        set_state(MemoryState::SidecarChecking {
            count: entries.len(),
        });
        emit_memory_activity(event_tx.as_ref());
        let started = Instant::now();
        let result = async {
            if entries.is_empty() {
                return Ok(Vec::new());
            }
            let client = crate::jev::JevClient::new()?;
            crate::memory_jev::select(&client, query, entries, 5).await
        }
        .await;
        let relevant: Vec<MemoryEntry> = match result {
            Ok(results) => results.into_iter().map(|(entry, _)| entry).collect(),
            Err(error) => {
                clear_pending_memory(session_id);
                pipeline_update(|p| {
                    p.verify = StepStatus::Error;
                    p.inject = StepStatus::Skipped;
                });
                set_state(MemoryState::Idle);
                emit_memory_activity(event_tx.as_ref());
                return Err(error);
            }
        };
        let count = relevant.len();
        pipeline_update(|p| {
            p.verify = StepStatus::Done;
            p.verify_result = Some(StepResult {
                summary: format!("Jev: {count} relevant"),
                latency_ms: started.elapsed().as_millis() as u64,
            });
            p.inject = if count == 0 {
                StepStatus::Skipped
            } else {
                StepStatus::Pending
            };
        });
        let prompt = format_relevant_prompt(&relevant, 5);
        let display = format_relevant_display_prompt(&relevant, 5);
        set_state(if count == 0 {
            MemoryState::Idle
        } else {
            MemoryState::FoundRelevant { count }
        });
        emit_memory_activity(event_tx.as_ref());
        Ok(MemoryRelevanceResult {
            prompt,
            display_prompt: display,
            selected_entries: relevant,
        })
    }

    /// Zero-copy read-only load of the project `MemoryGraph` for local BM25
    /// recall. Populates the process-wide `Arc<MemoryGraph>` cache without
    /// writing back to disk on the hot path.
    pub fn load_project_graph_arc_readonly(&self) -> Result<Arc<MemoryGraph>> {
        let Some(path) = self.project_memory_path()? else {
            return Ok(Arc::new(MemoryGraph::new()));
        };

        if !self.test_mode
            && let Some(arc) = cached_graph_arc(&path)
        {
            return Ok(arc);
        }

        if !path.exists() {
            let empty = Arc::new(MemoryGraph::new());
            if !self.test_mode {
                cache_graph_arc(path, Arc::clone(&empty));
            }
            return Ok(empty);
        }

        let mut graph = if let Ok(graph) = storage::read_json::<MemoryGraph>(&path)
            && graph.graph_version == GRAPH_VERSION
        {
            graph
        } else if let Ok(store) = storage::read_json::<MemoryStore>(&path) {
            MemoryGraph::from_legacy_store(store)
        } else {
            return Ok(Arc::new(MemoryGraph::new()));
        };

        Self::normalize_graph_search_text(&mut graph);
        let arc = Arc::new(graph);
        if !self.test_mode {
            cache_graph_arc(path, Arc::clone(&arc));
        }
        Ok(arc)
    }

    fn log_local_recall_miss(
        session_id: &str,
        started_at: Instant,
        cache_state: &'static str,
        reason: &'static str,
    ) {
        let elapsed = started_at.elapsed();
        crate::logging::info(&format!(
            "Local project BM25 recall miss (0 entries, reason={}) in {}ms ({}us, cache={}) for session={}",
            reason,
            elapsed.as_millis(),
            elapsed.as_micros(),
            cache_state,
            session_id
        ));
    }

    /// Rank active project-only memories from an already-loaded `MemoryGraph`
    /// using adaptive local BM25 thresholds, enforcing both `deadline` and the
    /// **final formatted** `<system-reminder>` token limit (`local_auto_recall_max_tokens`).
    /// Returns `None` (`0` tokens injected) when nothing clears the gate or
    /// when `deadline` expires.
    pub(super) fn recall_project_local_from_graph(
        &self,
        session_id: &str,
        query: &str,
        graph: &MemoryGraph,
        started_at: Instant,
        deadline: Option<Instant>,
        cache_state: &'static str,
    ) -> Option<PendingMemory> {
        const RECALL_PROMPT_HEADER: &str = "Recalled project memory (historical guidance, verify against current workspace before acting):\n\n";
        /// Overhead for `<system-reminder>\n...\n</system-reminder>` wrapper
        /// added when the prompt is injected at the transcript tail.
        const SYSTEM_REMINDER_ENVELOPE_CHARS: usize = 40;

        if deadline.is_some_and(|d| Instant::now() >= d) {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "deadline_expired");
            return None;
        }
        let cfg = &crate::config::config().agents;
        let max_entries = cfg.local_auto_recall_max_entries.clamp(1, 10);
        let max_tokens = cfg.local_auto_recall_max_tokens.clamp(100, 2_000);
        let max_final_chars = max_tokens
            .saturating_mul(4)
            .saturating_sub(SYSTEM_REMINDER_ENVELOPE_CHARS);

        let candidates: Vec<&MemoryEntry> = graph
            .all_memories()
            .filter(|e| {
                e.active
                    && e.superseded_by.is_none()
                    && !e.content.trim().is_empty()
                    && !is_memory_injected(session_id, &e.id)
            })
            .collect();
        if candidates.is_empty() {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "no_candidates");
            return None;
        }

        let ranked = rank_project_local_adaptive(&candidates, query, max_entries, deadline);
        if deadline.is_some_and(|d| Instant::now() >= d) {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "deadline_expired");
            return None;
        }
        if ranked.is_empty() {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "no_match");
            return None;
        }

        let render_final = |entries: &[MemoryEntry]| -> Option<String> {
            let raw = format_relevant_prompt(entries, entries.len())?;
            Some(format!("{RECALL_PROMPT_HEADER}{raw}"))
        };

        let mut selected: Vec<MemoryEntry> = Vec::new();
        let mut final_prompt: Option<String> = None;

        for (idx, _score) in ranked {
            if selected.len() >= max_entries || deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
            let entry = candidates[idx].clone();
            selected.push(entry);
            let Some(rendered) = render_final(&selected) else {
                selected.pop();
                continue;
            };
            if rendered.len() <= max_final_chars {
                final_prompt = Some(rendered);
                continue;
            }

            if selected.len() > 1 {
                // Keep the largest prefix whose actual formatted prompt fits.
                selected.pop();
                break;
            }

            // Even the single highest-ranked memory exceeds `max_final_chars`:
            // truncate its content cleanly so the FINAL formatted output obeys
            // `local_auto_recall_max_tokens` strictly.
            let mut single = selected.pop()?;
            let overhead = rendered.len().saturating_sub(single.content.trim().len());
            let allowed_content = max_final_chars.saturating_sub(overhead + 3);
            if allowed_content < 24 {
                Self::log_local_recall_miss(
                    session_id,
                    started_at,
                    cache_state,
                    "budget_too_small",
                );
                return None;
            }
            let trimmed_src = single.content.trim();
            let clipped = crate::util::truncate_str(trimmed_src, allowed_content);
            let clean_cut = clipped
                .rfind(char::is_whitespace)
                .filter(|&pos| pos >= allowed_content / 2)
                .map_or(clipped, |pos| &clipped[..pos]);
            single.content = format!("{}...", clean_cut.trim_end());
            selected.push(single);
            if let Some(bounded) = render_final(&selected)
                && bounded.len() <= max_final_chars
            {
                final_prompt = Some(bounded);
            }
            break;
        }

        if deadline.is_some_and(|d| Instant::now() >= d) {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "deadline_expired");
            return None;
        }
        let Some(prompt) = final_prompt else {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "format_empty");
            return None;
        };
        debug_assert!(prompt.len() <= max_final_chars);
        let display_prompt = format_relevant_display_prompt(&selected, selected.len());
        let memory_ids: Vec<String> = selected.iter().map(|e| e.id.clone()).collect();
        let count = selected.len();

        let elapsed = started_at.elapsed();
        crate::logging::info(&format!(
            "Local project BM25 recall matched {} entries ({} chars / ~{} tokens) in {}ms ({}us, cache={}) for session={}",
            count,
            prompt.len(),
            (prompt.len() + SYSTEM_REMINDER_ENVELOPE_CHARS).div_ceil(4),
            elapsed.as_millis(),
            elapsed.as_micros(),
            cache_state,
            session_id
        ));

        Some(PendingMemory {
            prompt,
            display_prompt,
            computed_at: Instant::now(),
            count,
            memory_ids,
        })
    }

    /// Non-blocking warm-cache-only local project BM25 recall for synchronous
    /// callers. Enforces the strict warm latency deadline; on a cold cache miss,
    /// triggers background warming and returns `None` immediately so UI/sync
    /// paths never block.
    pub fn recall_project_local_cached_only(
        &self,
        session_id: &str,
        query: &str,
    ) -> Option<PendingMemory> {
        if !local_auto_recall_enabled() || query.trim().is_empty() {
            return None;
        }
        let project_dir = self.project_dir.as_ref()?;
        let Ok(Some(path)) = self.project_memory_path() else {
            return None;
        };
        let started_at = Instant::now();
        let cfg = &crate::config::config().agents;
        let cold_budget_ms = cfg.local_auto_recall_budget_ms.clamp(5, 250);
        let warm_budget_ms = cfg
            .local_auto_recall_warm_budget_ms
            .clamp(1, 100)
            .min(cold_budget_ms);
        let warm_deadline = started_at + std::time::Duration::from_millis(warm_budget_ms);

        let recalled = if self.test_mode {
            let Ok(graph) = self.load_project_graph_arc_readonly() else {
                return None;
            };
            self.recall_project_local_from_graph(
                session_id,
                query,
                &graph,
                started_at,
                Some(warm_deadline),
                "warm",
            )
        } else if let Some(graph) = cached_graph_arc(&path) {
            self.recall_project_local_from_graph(
                session_id,
                query,
                &graph,
                started_at,
                Some(warm_deadline),
                "warm",
            )
        } else {
            warm_project_graph_async(project_dir.clone());
            None
        };
        if let Some(ref pending) = recalled {
            mark_memories_injected(session_id, &pending.memory_ids);
        }
        recalled
    }

    /// Bounded non-blocking project-only local BM25 recall for turn 1 and
    /// subsequent fresh user turns, enforcing distinct strict warm and cold
    /// deadlines (`local_auto_recall_warm_budget_ms` and
    /// `local_auto_recall_budget_ms`).
    ///
    /// - Warm cache hit: zero-copy `Arc<MemoryGraph>` lookup + BM25 strictly
    ///   bounded by `warm_budget_ms` (default 10 ms; large warm graphs offload
    ///   to `spawn_blocking` under `tokio::time::timeout`).
    /// - Cold miss: deduplicated single disk parse shared across concurrent
    ///   sessions, strictly bounded by `cold_budget_ms` (default 20 ms) across
    ///   both load and ranking. Absolute deadlines flow through every stage so
    ///   concurrent waiters never double-subtract elapsed wait time and never
    ///   miss completion notifications. If exceeded, returns `None` immediately
    ///   without marking IDs injected while the background load finishes
    ///   warming `GRAPH_CACHE` for the next turn.
    pub async fn recall_project_local_bounded(
        &self,
        session_id: &str,
        query: &str,
    ) -> Option<PendingMemory> {
        let cfg = &crate::config::config().agents;
        let cold_budget_ms = cfg.local_auto_recall_budget_ms.clamp(5, 250);
        let warm_budget_ms = cfg
            .local_auto_recall_warm_budget_ms
            .clamp(1, 100)
            .min(cold_budget_ms);
        self.recall_project_local_bounded_with_budgets(
            session_id,
            query,
            std::time::Duration::from_millis(warm_budget_ms),
            std::time::Duration::from_millis(cold_budget_ms),
        )
        .await
    }

    pub(super) async fn recall_project_local_bounded_with_budgets(
        &self,
        session_id: &str,
        query: &str,
        warm_budget: std::time::Duration,
        cold_budget: std::time::Duration,
    ) -> Option<PendingMemory> {
        if !local_auto_recall_enabled() || query.trim().is_empty() {
            return None;
        }
        let _project_dir = self.project_dir.as_ref()?;
        let Ok(Some(path)) = self.project_memory_path() else {
            return None;
        };
        if !path.exists() {
            return None;
        }
        let started_at = Instant::now();
        let warm_budget = warm_budget.min(cold_budget);
        let warm_deadline = started_at + warm_budget;
        let cold_deadline = started_at + cold_budget;

        // Warm path (strict `warm_budget` absolute deadline).
        if !self.test_mode
            && let Some(graph) = cached_graph_arc(&path)
        {
            return self
                .recall_warm_graph_with_deadline(
                    session_id,
                    query,
                    graph,
                    started_at,
                    warm_deadline,
                    "warm",
                )
                .await;
        }

        // Cold path (deduplicated disk load + strict `cold_budget` absolute deadline).
        let mut warm_guard: Option<WarmGuard> = None;
        if !self.test_mode {
            match claim_warm_or_subscribe(&path) {
                WarmClaim::AlreadyWarm(graph) => {
                    return self
                        .recall_warm_graph_with_deadline(
                            session_id,
                            query,
                            graph,
                            started_at,
                            warm_deadline,
                            "warm",
                        )
                        .await;
                }
                WarmClaim::InFlight(mut rx) => {
                    let remaining = cold_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        Self::log_local_recall_miss(
                            session_id,
                            started_at,
                            "cold_wait",
                            "deadline_expired",
                        );
                        return None;
                    }
                    match tokio::time::timeout(remaining, rx.wait_for(|&done| done)).await {
                        Ok(Ok(_)) | Ok(Err(_)) => {}
                        Err(_) => {
                            Self::log_local_recall_miss(
                                session_id,
                                started_at,
                                "cold_wait",
                                "timeout",
                            );
                            return None;
                        }
                    }
                    let Some(graph) = cached_graph_arc(&path) else {
                        Self::log_local_recall_miss(
                            session_id,
                            started_at,
                            "cold_wait",
                            "load_unavailable",
                        );
                        return None;
                    };
                    // Pass the absolute `cold_deadline` directly (never `started_at + remaining`).
                    return self
                        .recall_warm_graph_with_deadline(
                            session_id,
                            query,
                            graph,
                            started_at,
                            cold_deadline,
                            "cold_wait",
                        )
                        .await;
                }
                WarmClaim::Claimed(guard) => {
                    warm_guard = Some(guard);
                }
            }
        }

        let manager = self.clone();
        let sid = session_id.to_string();
        let q = query.to_string();

        let join = tokio::task::spawn_blocking(move || {
            let loaded = manager.load_project_graph_arc_readonly();
            if let Some(guard) = warm_guard {
                guard.finish();
            }
            let graph = match loaded {
                Ok(graph) => graph,
                Err(_) => {
                    Self::log_local_recall_miss(&sid, started_at, "cold", "load_error");
                    return None;
                }
            };
            manager.recall_project_local_from_graph(
                &sid,
                &q,
                &graph,
                started_at,
                Some(cold_deadline),
                "cold",
            )
        });

        let remaining = cold_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Self::log_local_recall_miss(session_id, started_at, "cold", "deadline_expired");
            return None;
        }
        match tokio::time::timeout(remaining, join).await {
            Ok(Ok(Some(pending))) => {
                mark_memories_injected(session_id, &pending.memory_ids);
                Some(pending)
            }
            Ok(Ok(None)) => None,
            Ok(Err(_)) => {
                Self::log_local_recall_miss(session_id, started_at, "cold", "task_error");
                None
            }
            Err(_) => {
                Self::log_local_recall_miss(session_id, started_at, "cold", "timeout");
                None
            }
        }
    }

    async fn recall_warm_graph_with_deadline(
        &self,
        session_id: &str,
        query: &str,
        graph: Arc<MemoryGraph>,
        started_at: Instant,
        deadline: Instant,
        cache_state: &'static str,
    ) -> Option<PendingMemory> {
        if Instant::now() >= deadline {
            Self::log_local_recall_miss(session_id, started_at, cache_state, "deadline_expired");
            return None;
        }
        let recalled = if graph.node_count() <= 128 {
            self.recall_project_local_from_graph(
                session_id,
                query,
                &graph,
                started_at,
                Some(deadline),
                cache_state,
            )
        } else {
            let manager = self.clone();
            let sid = session_id.to_string();
            let q = query.to_string();
            let join = tokio::task::spawn_blocking(move || {
                manager.recall_project_local_from_graph(
                    &sid,
                    &q,
                    &graph,
                    started_at,
                    Some(deadline),
                    cache_state,
                )
            });
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                Self::log_local_recall_miss(
                    session_id,
                    started_at,
                    cache_state,
                    "deadline_expired",
                );
                return None;
            }
            match tokio::time::timeout(remaining, join).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => {
                    Self::log_local_recall_miss(session_id, started_at, cache_state, "task_error");
                    None
                }
                Err(_) => {
                    Self::log_local_recall_miss(session_id, started_at, cache_state, "timeout");
                    None
                }
            }
        };
        if let Some(ref pending) = recalled {
            mark_memories_injected(session_id, &pending.memory_ids);
        }
        recalled
    }
}
