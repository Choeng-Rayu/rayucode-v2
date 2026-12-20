use super::*;

#[test]
fn session_picker_callback_data_respects_telegram_64_byte_limit() {
    let normal = "session_hamster_1796203484821_2d5852c8925e051e";
    assert_eq!(
        session_picker_callback_data(0, normal),
        format!("session:{normal}")
    );
    assert!(session_picker_callback_data(0, normal).len() <= 64);

    let long_id = "s".repeat(128);
    let fallback = session_picker_callback_data(3, &long_id);
    assert_eq!(fallback, "session_idx:3");
    assert!(fallback.len() <= 64);
}

#[test]
fn parse_pairing_command_handles_bot_mentions_and_whitespace() {
    assert_eq!(parse_pairing_command("/start abc123"), Some("abc123"));
    assert_eq!(
        parse_pairing_command("  /start@my_bot   abc123  "),
        Some("abc123")
    );
    assert_eq!(
        parse_pairing_command("/link@my_bot\tcode_xyz"),
        Some("code_xyz")
    );
    assert_eq!(parse_pairing_command("/start"), None);
    assert_eq!(parse_pairing_command("/other abc"), None);
}

#[test]
fn recent_rows_skips_cross_product_subagents_and_debug_sessions() {
    use rayucode_core::product::RAYU_PRODUCT_ENV;
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", temp.path());

    let me = std::process::id();

    // Register three live sessions owned by Desktop while current product is CLI.
    crate::env::set_var(RAYU_PRODUCT_ENV, "desktop");
    let mut child_session = crate::session::Session::create_with_id(
        "session_child_worker".into(),
        Some("session_parent".into()),
        Some("Worker".into()),
    );
    child_session.save().unwrap();
    crate::storage::register_active_pid("session_child_worker", me);

    let mut debug_session = crate::session::Session::create_with_id(
        "session_debug_only".into(),
        None,
        Some("Debug".into()),
    );
    debug_session.is_debug = true;
    debug_session.save().unwrap();
    crate::storage::register_active_pid("session_debug_only", me);

    // Brand-new unsaved Desktop session (not on disk yet) MUST appear.
    crate::storage::register_active_pid("session_desktop_unsaved", me);

    // Switch current product to CLI and inspect recent_rows.
    crate::env::set_var(RAYU_PRODUCT_ENV, "cli");
    let rows = recent_rows(Vec::new()).unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert!(
        ids.contains(&"session_desktop_unsaved"),
        "unsaved live Desktop user session must be listed: {ids:?}"
    );
    assert!(
        !ids.contains(&"session_child_worker"),
        "subagent session with parent_id must not leak into Telegram picker: {ids:?}"
    );
    assert!(
        !ids.contains(&"session_debug_only"),
        "debug session must not leak into Telegram picker: {ids:?}"
    );

    crate::storage::unregister_active_pid("session_child_worker");
    crate::storage::unregister_active_pid("session_debug_only");
    crate::storage::unregister_active_pid("session_desktop_unsaved");
    crate::env::remove_var(RAYU_PRODUCT_ENV);
    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn is_polling_active_or_spawned_stays_true_right_after_link_written() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", temp.path());

    let prev_spawned = BRIDGE_TASK_SPAWNED.swap(true, Ordering::Relaxed);
    let prev_active = BRIDGE_POLLING_ACTIVE.swap(false, Ordering::Relaxed);

    let link = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 42,
            auth_product: Some("cli".into()),
        },
    );
    assert!(telegram_remote::replace(None, Some(&link)).unwrap());

    // Right after link_hosted writes telegram-remote.json and before the
    // background task wakes to claim poll.lock, bridge_running must stay true.
    assert!(is_polling_active_or_spawned());

    BRIDGE_TASK_SPAWNED.store(false, Ordering::Relaxed);
    assert!(!is_polling_active_or_spawned());

    BRIDGE_TASK_SPAWNED.store(prev_spawned, Ordering::Relaxed);
    BRIDGE_POLLING_ACTIVE.store(prev_active, Ordering::Relaxed);
    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn stable_device_id_reuses_host_across_generations_and_isolates_accounts() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_HOME", temp.path());

    let first = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 101,
            auth_product: Some("cli".into()),
        },
    );
    let second = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 101,
            auth_product: Some("desktop".into()),
        },
    );
    let other_account = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 202,
            auth_product: Some("cli".into()),
        },
    );

    let id1 = stable_device_id(&first);
    let id2 = stable_device_id(&second);
    let id_other = stable_device_id(&other_account);

    assert_eq!(id1, id2, "re-pairing same account must reuse deviceId");
    assert_ne!(
        id1, id_other,
        "different accounts on same host must not collide on deviceId"
    );
    for id in [&id1, &id_other] {
        assert!((8..=64).contains(&id.len()), "length out of bounds: {id}");
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "invalid deviceId characters: {id}"
        );
    }

    crate::env::remove_var("RAYU_HOME");
}

#[test]
fn resolve_device_hostname_works_when_hostname_env_unset() {
    let _guard = crate::storage::lock_test_env();
    let prev = std::env::var_os("HOSTNAME");
    crate::env::remove_var("HOSTNAME");
    let name = resolve_device_hostname();
    assert!(!name.trim().is_empty());
    if let Some(val) = prev {
        crate::env::set_var("HOSTNAME", val);
    }
}

#[test]
fn last_error_roundtrips_and_clears() {
    set_last_error(Some("Telegram connection failed: dns error".into()));
    assert_eq!(
        last_error().as_deref(),
        Some("Telegram connection failed: dns error")
    );
    set_last_error(None);
    assert_eq!(last_error(), None);
}

#[tokio::test]
async fn notify_bridge_wake_sequence_is_never_lost_between_checks() {
    let mut rx_a = subscribe_bridge_wake();
    let mut rx_b = subscribe_bridge_wake();
    let seq_a = *rx_a.borrow_and_update();
    let seq_b = *rx_b.borrow_and_update();

    notify_bridge();

    assert_ne!(*rx_a.borrow(), seq_a);
    assert_ne!(*rx_b.borrow(), seq_b);
    tokio::time::timeout(Duration::from_millis(100), rx_a.changed())
        .await
        .expect("subscriber A should wake immediately")
        .expect("watch channel stays open");
    tokio::time::timeout(Duration::from_millis(100), rx_b.changed())
        .await
        .expect("subscriber B should wake immediately")
        .expect("watch channel stays open");
}
