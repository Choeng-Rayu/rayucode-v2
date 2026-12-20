use super::*;

#[tokio::test]
async fn local_project_bm25_recall_is_project_only_adaptive_and_zero_on_miss() {
    let _guard = crate::storage::lock_test_env();
    let prev_rayu = std::env::var_os("RAYU_HOME");
    let prev_opt = std::env::var_os("RAYU_LOCAL_AUTO_RECALL");
    let fake_home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", fake_home.path());
    crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL");

    let manager = MemoryManager::new().with_project_dir(project_dir.path());
    // Seed a project memory AND an unrelated global memory that matches another query.
    manager
        .remember_project(MemoryEntry::new(
            MemoryCategory::Correction,
            "Always set X-Rayu-Alpha header in format_header inside src/headers.rs",
        ))
        .unwrap();
    manager
        .remember_project(MemoryEntry::new(
            MemoryCategory::Preference,
            "Prefer cargo test -p rayucode-base --lib over full workspace test runs",
        ))
        .unwrap();
    manager
        .remember_global(MemoryEntry::new(
            MemoryCategory::Fact,
            "Global secret note about zebra_quantum_reactor_protocol",
        ))
        .unwrap();

    let sid = format!("test-local-bm25-{}", uuid::Uuid::new_v4());

    // 1. Unrelated or generic prompt injects 0 tokens.
    assert!(
        manager
            .recall_project_local_bounded(&sid, "please fix the bug in this file")
            .await
            .is_none()
    );
    assert!(
        manager
            .recall_project_local_bounded(&sid, "update CSS margin spacing for sidebar button")
            .await
            .is_none()
    );

    // 2. Global memory must NEVER leak through project-only recall.
    assert!(
        manager
            .recall_project_local_bounded(&sid, "fix zebra_quantum_reactor_protocol failure")
            .await
            .is_none(),
        "project-only recall must not inject global memories"
    );

    // 2b. Single generic half of a compound identifier (`format` from `format_header`)
    // must NOT falsely trigger the identifier fast-path against an unrelated memory.
    manager
        .remember_project(MemoryEntry::new(
            MemoryCategory::Fact,
            "Always run rustfmt to format markdown tables cleanly",
        ))
        .unwrap();
    let generic_sid = format!("test-local-bm25-compound-{}", uuid::Uuid::new_v4());
    assert!(
        manager
            .recall_project_local_bounded(&generic_sid, "Check format_quota handling")
            .await
            .is_none(),
        "partial compound identifier ('format' without 'quota') must not trigger false positive recall"
    );
    clear_injected_memories(&generic_sid);

    // 3. Matching identifier/multi-term query recalls immediately on turn 1.
    let hit = manager
        .recall_project_local_bounded(&sid, "Fix format_header in src/headers.rs")
        .await
        .expect("should recall matching project memory on turn 1");
    assert_eq!(hit.count, 1);
    assert!(hit.prompt.contains("X-Rayu-Alpha"));
    assert!(hit.prompt.contains("historical guidance"));

    // 4. Dedup prevents immediate re-injection of the same memory in the same session.
    assert!(
        manager
            .recall_project_local_bounded(&sid, "Fix format_header in src/headers.rs")
            .await
            .is_none(),
        "already-injected memory must not be re-injected"
    );

    // 5. Env opt-out disables local recall cleanly.
    crate::env::set_var("RAYU_LOCAL_AUTO_RECALL", "0");
    let sid2 = format!("test-local-bm25-optout-{}", uuid::Uuid::new_v4());
    assert!(
        manager
            .recall_project_local_bounded(&sid2, "Fix format_header in src/headers.rs")
            .await
            .is_none()
    );

    clear_injected_memories(&sid);
    clear_injected_memories(&sid2);
    match prev_opt {
        Some(v) => crate::env::set_var("RAYU_LOCAL_AUTO_RECALL", v),
        None => crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL"),
    }
    match prev_rayu {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}

#[tokio::test]
async fn local_project_bm25_enforces_final_formatted_token_limit_and_strict_deadlines() {
    let _guard = crate::storage::lock_test_env();
    let prev_opt = std::env::var_os("RAYU_LOCAL_AUTO_RECALL");
    let prev_rayu = std::env::var_os("RAYU_HOME");
    let tmp_home = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", tmp_home.path());
    crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL");

    let dir = tempfile::tempdir().unwrap();
    let manager = MemoryManager::new_test().with_project_dir(dir.path());

    // 1. Single oversized 4,500-char memory must be truncated so the FINAL
    // rendered prompt (+ <system-reminder> wrapper) strictly obeys max_tokens.
    let huge_body = format!(
        "In billing_settlement_ledger keep exact cents precision: {}",
        "detailed historical notes about ledger rounding ".repeat(90)
    );
    assert!(huge_body.len() > 4_000);
    manager
        .remember_project(MemoryEntry::new(MemoryCategory::Correction, huge_body))
        .unwrap();

    let sid = format!("test-local-bm25-budget-{}", uuid::Uuid::new_v4());
    let max_tokens = crate::config::config()
        .agents
        .local_auto_recall_max_tokens
        .clamp(100, 2_000);
    let hit = manager
        .recall_project_local_bounded(&sid, "Fix billing_settlement_ledger rounding")
        .await
        .expect("oversized top memory should still be recalled cleanly within budget");
    let wrapped_len = format!("<system-reminder>\n{}\n</system-reminder>", hit.prompt).len();
    assert!(
        wrapped_len <= max_tokens * 4,
        "final wrapped memory prompt ({wrapped_len} chars) exceeded max_tokens*4 ({})",
        max_tokens * 4
    );
    assert!(
        hit.prompt.contains("..."),
        "oversized single entry should truncate cleanly"
    );
    clear_injected_memories(&sid);

    // 2. Multiple medium entries must pack strictly within final formatted budget.
    let dir2 = tempfile::tempdir().unwrap();
    let mgr2 = MemoryManager::new_test().with_project_dir(dir2.path());
    for i in 0..6 {
        mgr2.remember_project(MemoryEntry::new(
            MemoryCategory::Fact,
            format!(
                "Entry {i} for alpha_router_dispatch: {}",
                "extra context about dispatch invariants ".repeat(14)
            ),
        ))
        .unwrap();
    }
    let sid2 = format!("test-local-bm25-multi-{}", uuid::Uuid::new_v4());
    let multi_hit = mgr2
        .recall_project_local_bounded(&sid2, "Inspect alpha_router_dispatch invariants")
        .await
        .expect("should recall matching entries");
    let multi_wrapped = format!(
        "<system-reminder>\n{}\n</system-reminder>",
        multi_hit.prompt
    )
    .len();
    assert!(
        multi_wrapped <= max_tokens * 4,
        "multi-entry final wrapped prompt ({multi_wrapped} chars) exceeded max_tokens*4 ({})",
        max_tokens * 4
    );
    assert!(multi_hit.count >= 1 && multi_hit.count < 6);
    clear_injected_memories(&sid2);

    // 3. Strict warm deadline: an already-expired deadline returns None and
    // must NOT mark any memory as injected.
    let graph = mgr2.load_project_graph_arc_readonly().unwrap();
    let sid3 = format!("test-local-bm25-deadline-{}", uuid::Uuid::new_v4());
    let expired = Instant::now() - std::time::Duration::from_millis(1);
    let timed_out = mgr2.recall_project_local_from_graph(
        &sid3,
        "Inspect alpha_router_dispatch invariants",
        &graph,
        Instant::now(),
        Some(expired),
        "warm",
    );
    assert!(
        timed_out.is_none(),
        "expired warm deadline must return None without returning stale results"
    );
    assert!(
        mgr2.recall_project_local_bounded(&sid3, "Inspect alpha_router_dispatch invariants")
            .await
            .is_some(),
        "timed-out recall must not have marked entries as already injected"
    );
    clear_injected_memories(&sid3);

    match prev_opt {
        Some(v) => crate::env::set_var("RAYU_LOCAL_AUTO_RECALL", v),
        None => crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL"),
    }
    match prev_rayu {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}

#[tokio::test]
async fn concurrent_inflight_warm_recall_preserves_remaining_budget_without_double_subtraction() {
    let _guard = crate::storage::lock_test_env();
    let prev_opt = std::env::var_os("RAYU_LOCAL_AUTO_RECALL");
    let prev_rayu = std::env::var_os("RAYU_HOME");
    let tmp_home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", tmp_home.path());
    crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL");

    let manager = MemoryManager::new().with_project_dir(project_dir.path());
    manager
        .remember_project(MemoryEntry::new(
            MemoryCategory::Correction,
            "Always preserve exact_nonce_window in src/auth_replay.rs",
        ))
        .unwrap();
    let path = manager.project_memory_path().unwrap().unwrap();
    let preloaded = manager.load_project_graph_arc_readonly().unwrap();
    cache::invalidate_cached_graph_for_test(&path);

    // Hold an in-flight warm claim so the concurrent recall enters `WarmClaim::InFlight`.
    let claim = cache::claim_warm_or_subscribe(&path);
    let warm_guard = match claim {
        WarmClaim::Claimed(g) => g,
        _ => panic!("expected fresh cold claim after invalidating cache"),
    };

    let sid = format!("test-inflight-budget-{}", uuid::Uuid::new_v4());
    let waiter_mgr = manager.clone();
    let waiter_sid = sid.clone();
    let waiter = tokio::spawn(async move {
        // Cold budget = 160ms; loader will hold for 100ms (> 50% of budget).
        // With the old double-subtraction bug, `started_at + remaining` would
        // be `started_at + 60ms < now (started_at + 100ms)`, always returning None.
        waiter_mgr
            .recall_project_local_bounded_with_budgets(
                &waiter_sid,
                "Fix exact_nonce_window in src/auth_replay.rs",
                std::time::Duration::from_millis(10),
                std::time::Duration::from_millis(160),
            )
            .await
    });

    // Wait > 50% of the cold budget before populating cache and finishing warm-up.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    cache::cache_graph_arc(path.clone(), Arc::clone(&preloaded));
    warm_guard.finish();

    let recalled = waiter.await.expect("waiter task should not panic");
    let pending = recalled.expect(
        "in-flight waiter must succeed using remaining absolute cold deadline (>50% elapsed)",
    );
    assert_eq!(pending.count, 1);
    assert!(pending.prompt.contains("exact_nonce_window"));

    clear_injected_memories(&sid);
    cache::invalidate_cached_graph_for_test(&path);
    match prev_opt {
        Some(v) => crate::env::set_var("RAYU_LOCAL_AUTO_RECALL", v),
        None => crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL"),
    }
    match prev_rayu {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}

#[tokio::test]
async fn inflight_subscription_never_misses_completion_sent_before_await() {
    let _guard = crate::storage::lock_test_env();
    let prev_rayu = std::env::var_os("RAYU_HOME");
    let tmp_home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", tmp_home.path());

    let manager = MemoryManager::new().with_project_dir(project_dir.path());
    manager
        .remember_project(MemoryEntry::new(
            MemoryCategory::Fact,
            "Cache invalidation uses mtime and byte length.",
        ))
        .unwrap();
    let path = manager.project_memory_path().unwrap().unwrap();
    let preloaded = manager.load_project_graph_arc_readonly().unwrap();
    cache::invalidate_cached_graph_for_test(&path);

    let owner = match cache::claim_warm_or_subscribe(&path) {
        WarmClaim::Claimed(g) => g,
        _ => panic!("expected owner claim"),
    };
    let mut subscriber_rx = match cache::claim_warm_or_subscribe(&path) {
        WarmClaim::InFlight(rx) => rx,
        _ => panic!("expected in-flight subscription"),
    };

    // Complete warm-up BEFORE subscriber ever polls `wait_for`.
    cache::cache_graph_arc(path.clone(), Arc::clone(&preloaded));
    owner.finish();

    let res = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        subscriber_rx.wait_for(|&done| done),
    )
    .await;
    assert!(
        res.is_ok(),
        "subscriber must observe completion immediately even when finish() ran before .await"
    );

    // Also verify Drop-on-early-exit wakes waiters instead of wedging the slot.
    cache::invalidate_cached_graph_for_test(&path);
    let owner2 = match cache::claim_warm_or_subscribe(&path) {
        WarmClaim::Claimed(g) => g,
        _ => panic!("expected second owner claim"),
    };
    let mut subscriber_rx2 = match cache::claim_warm_or_subscribe(&path) {
        WarmClaim::InFlight(rx) => rx,
        _ => panic!("expected second in-flight subscription"),
    };
    drop(owner2);
    let res2 = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        subscriber_rx2.wait_for(|&done| done),
    )
    .await;
    assert!(
        res2.is_ok(),
        "dropping WarmGuard must immediately release in-flight subscribers"
    );

    cache::invalidate_cached_graph_for_test(&path);
    match prev_rayu {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}

#[tokio::test]
async fn concurrent_inflight_timeout_and_warm_cache_reuse() {
    let _guard = crate::storage::lock_test_env();
    let prev_opt = std::env::var_os("RAYU_LOCAL_AUTO_RECALL");
    let prev_rayu = std::env::var_os("RAYU_HOME");
    let tmp_home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", tmp_home.path());
    crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL");

    let default_agents = crate::config::AgentsConfig::default();
    assert_eq!(default_agents.local_auto_recall_warm_budget_ms, 10);
    assert_eq!(default_agents.local_auto_recall_budget_ms, 20);

    let manager = MemoryManager::new().with_project_dir(project_dir.path());
    manager
        .remember_project(MemoryEntry::new(
            MemoryCategory::Preference,
            "Prefer deterministic retry_backoff_jitter in src/transport_retry.rs",
        ))
        .unwrap();
    let path = manager.project_memory_path().unwrap().unwrap();
    cache::invalidate_cached_graph_for_test(&path);

    // 1. Timeout case: hold warm claim past the 20ms cold budget.
    let stalled_guard = match cache::claim_warm_or_subscribe(&path) {
        WarmClaim::Claimed(g) => g,
        _ => panic!("expected fresh cold claim"),
    };
    let sid_timeout = format!("test-inflight-timeout-{}", uuid::Uuid::new_v4());
    let t0 = Instant::now();
    let timed_out = manager
        .recall_project_local_bounded_with_budgets(
            &sid_timeout,
            "Fix retry_backoff_jitter in src/transport_retry.rs",
            std::time::Duration::from_millis(10),
            std::time::Duration::from_millis(20),
        )
        .await;
    let elapsed = t0.elapsed();
    assert!(timed_out.is_none(), "stalled in-flight load must time out");
    assert!(
        elapsed < std::time::Duration::from_millis(150),
        "timeout must return promptly near 20ms budget, took {:?}",
        elapsed
    );
    drop(stalled_guard);

    // 2. Concurrent cold load across 4 sessions: all succeed and share the cached Arc.
    let mut handles = Vec::new();
    let mut sids = Vec::new();
    for i in 0..4 {
        let sid = if i == 0 {
            // Re-use `sid_timeout` to prove the timed-out attempt did NOT mark IDs injected.
            sid_timeout.clone()
        } else {
            format!("test-concurrent-cold-{i}-{}", uuid::Uuid::new_v4())
        };
        sids.push(sid.clone());
        let mgr = manager.clone();
        handles.push(tokio::spawn(async move {
            mgr.recall_project_local_bounded_with_budgets(
                &sid,
                "Fix retry_backoff_jitter in src/transport_retry.rs",
                std::time::Duration::from_millis(10),
                std::time::Duration::from_millis(100),
            )
            .await
        }));
    }
    for handle in handles {
        let pending = handle
            .await
            .expect("concurrent task should not panic")
            .expect("concurrent cold recall should succeed");
        assert_eq!(pending.count, 1);
        assert!(pending.prompt.contains("retry_backoff_jitter"));
    }

    // 3. Warm cache reuse: subsequent recall hits exact same Arc without disk re-parse.
    let cached_after_cold =
        cache::cached_graph_arc(&path).expect("graph must remain warm in cache");
    let sid_warm = format!("test-warm-reuse-{}", uuid::Uuid::new_v4());
    let warm_hit = manager
        .recall_project_local_bounded_with_budgets(
            &sid_warm,
            "Fix retry_backoff_jitter in src/transport_retry.rs",
            std::time::Duration::from_millis(10),
            std::time::Duration::from_millis(20),
        )
        .await
        .expect("warm cache hit must succeed within 10ms budget");
    assert_eq!(warm_hit.count, 1);
    let cached_after_warm =
        cache::cached_graph_arc(&path).expect("graph must stay warm after warm hit");
    assert!(
        Arc::ptr_eq(&cached_after_cold, &cached_after_warm),
        "warm recall must reuse the cached Arc<MemoryGraph> without re-parsing disk"
    );

    for sid in sids {
        clear_injected_memories(&sid);
    }
    clear_injected_memories(&sid_warm);
    cache::invalidate_cached_graph_for_test(&path);
    match prev_opt {
        Some(v) => crate::env::set_var("RAYU_LOCAL_AUTO_RECALL", v),
        None => crate::env::remove_var("RAYU_LOCAL_AUTO_RECALL"),
    }
    match prev_rayu {
        Some(v) => crate::env::set_var("RAYU_HOME", v),
        None => crate::env::remove_var("RAYU_HOME"),
    }
}
