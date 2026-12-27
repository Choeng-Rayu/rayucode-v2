//! Connected user sessions, not daemon-owned agents or persisted lifecycle state.
use super::{ClientConnectionInfo, SwarmMember};
use crate::protocol::ServerEvent;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::RwLock;

fn connected_user_ids(
    connected: impl IntoIterator<Item = String>,
    members: &HashMap<String, SwarmMember>,
) -> Vec<String> {
    connected
        .into_iter()
        .filter(|id| !id.is_empty() && members.get(id).is_none_or(|member| !member.is_headless))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(super) fn session_active_products_map(
    connections: &HashMap<String, ClientConnectionInfo>,
    members: &HashMap<String, SwarmMember>,
) -> HashMap<String, Vec<String>> {
    let mut grouped: HashMap<String, BTreeSet<&'static str>> = HashMap::new();
    for info in connections.values() {
        if info.session_id.is_empty()
            || info.is_transient_observer
            || info.client_id.starts_with("detached_turn:")
        {
            continue;
        }
        if members
            .get(&info.session_id)
            .is_some_and(|member| member.is_headless)
        {
            continue;
        }
        grouped
            .entry(info.session_id.clone())
            .or_default()
            .insert(info.product.as_str());
    }
    grouped
        .into_iter()
        .map(|(session_id, products)| {
            (
                session_id,
                products.into_iter().map(str::to_string).collect(),
            )
        })
        .collect()
}

/// Canonical interactive products currently attached to `session_id` in this daemon.
pub(super) async fn active_products_for_session(
    session_id: &str,
    connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> Vec<rayucode_core::product::Product> {
    if session_id.is_empty() {
        return Vec::new();
    }
    let is_headless = members
        .read()
        .await
        .get(session_id)
        .is_some_and(|member| member.is_headless);
    if is_headless {
        return Vec::new();
    }
    let conns = connections.read().await;
    let mut products: Vec<rayucode_core::product::Product> = Vec::new();
    for info in conns.values() {
        if info.session_id == session_id
            && !info.is_transient_observer
            && !info.client_id.starts_with("detached_turn:")
            && !products.contains(&info.product)
        {
            products.push(info.product);
        }
    }
    products.sort_by_key(|p| p.as_str());
    products
}

/// Synchronize `~/.rayu/active_products/<session_id>` with the live interactive
/// products currently attached to `session_id` in this daemon (`SEC-8`).
pub(super) async fn sync_session_active_products_marker(
    session_id: &str,
    connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) {
    if session_id.is_empty() {
        return;
    }
    let products = active_products_for_session(session_id, connections, members).await;
    if !products.is_empty() {
        crate::storage::register_session_active_products(session_id, std::process::id(), &products);
    } else {
        // The last interactive client detached: drop our marker instead of
        // leaving it behind for every session ever attached.
        crate::storage::clear_session_active_products_owned_by(session_id, std::process::id());
    }
}

/// Snapshot connections without taking any agent lock, including during a turn.
/// Bare loaded agents and headless swarm workers do not imply an open user client.
pub(super) async fn connection_presence_pong(
    id: u64,
    connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> ServerEvent {
    // Resume and disconnect also use these registries. Never hold both locks.
    let conn_snapshot: Vec<ClientConnectionInfo> =
        { connections.read().await.values().cloned().collect() };
    let members_guard = members.read().await;
    let connected = conn_snapshot
        .iter()
        .filter(|info| !info.is_transient_observer && !info.client_id.starts_with("detached_turn:"))
        .map(|info| info.session_id.clone())
        .collect::<Vec<_>>();
    let user_connected_session_ids = connected_user_ids(connected, &members_guard);
    let conn_map: HashMap<String, ClientConnectionInfo> = conn_snapshot
        .into_iter()
        .map(|info| (info.client_id.clone(), info))
        .collect();
    let session_active_products = session_active_products_map(&conn_map, &members_guard);
    let mut capabilities: Vec<String> = vec![
        "session_tools".into(),
        rayucode_tool_types::questions::QUESTION_CAPABILITY.into(),
        "soft_interrupt_ids".into(),
        "runtime_commands".into(),
        "session_connections".into(),
        "permissions".into(),
        "permission_modes".into(),
        "global_runtime_commands".into(),
        "exact_session_fork".into(),
        rayucode_session_types::MODEL_ROUTE_PRESENTATION_CAPABILITY.into(),
        "persistent_control_stream".into(),
        "history_pagination".into(),
        "shared_daemon_v1".into(),
        "multi_product_sessions".into(),
        "subagent_default_v1".into(),
        rayucode_harness_api::PROJECT_INIT_CAPABILITY.into(),
        rayucode_harness_api::COMPACTION_OUTCOME_CAPABILITY.into(),
        rayucode_harness_api::CONTEXT_USAGE_CAPABILITY.into(),
    ];
    if super::telegram_bridge::is_polling_active_or_spawned() {
        capabilities.push(crate::telegram_remote::DAEMON_CAPABILITY.into());
    }
    if super::phone::is_available() {
        capabilities.push(rayucode_harness_api::PHONE_CAPABILITY.into());
    }
    ServerEvent::Pong {
        id,
        native_ssh_protocol: Some(1),
        capabilities,
        user_connected_session_ids: Some(user_connected_session_ids),
        session_active_products: Some(session_active_products),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, headless: bool) -> SwarmMember {
        let now = std::time::Instant::now();
        SwarmMember {
            session_id: id.into(),
            event_tx: tokio::sync::mpsc::unbounded_channel().0,
            event_txs: HashMap::new(),
            working_dir: None,
            swarm_id: None,
            swarm_enabled: false,
            status: "ready".into(),
            detail: None,
            friendly_name: None,
            report_back_to_session_id: None,
            latest_completion_report: None,
            role: "agent".into(),
            joined_at: now,
            last_status_change: now,
            is_headless: headless,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: crate::protocol::SwarmMemberRuntime::default(),
            task_label: None,
        }
    }

    #[test]
    fn headless_and_loaded_agents_are_not_user_connections() {
        let members = HashMap::from([
            ("headless".into(), member("headless", true)),
            ("loaded-history".into(), member("loaded-history", false)),
            ("idle-user".into(), member("idle-user", false)),
        ]);
        assert_eq!(
            connected_user_ids(["headless", "idle-user"].map(str::to_string), &members),
            vec!["idle-user"]
        );
        assert!(connected_user_ids(Vec::new(), &members).is_empty());
    }

    #[test]
    fn connections_are_deduplicated_and_empty_connections_are_not_users() {
        assert_eq!(
            connected_user_ids(
                ["ram", "", "ram", "idle"].map(str::to_string),
                &HashMap::new()
            ),
            vec!["idle", "ram"]
        );
        assert!(connected_user_ids(Vec::new(), &HashMap::new()).is_empty());
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn connection_presence_pong_gates_telegram_remote_on_active_bridge() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let connections = Arc::new(RwLock::new(HashMap::new()));
        let members = Arc::new(RwLock::new(HashMap::new()));

        let ServerEvent::Pong { capabilities, .. } =
            connection_presence_pong(1, &connections, &members).await
        else {
            panic!("expected Pong event");
        };
        assert!(
            !capabilities
                .iter()
                .any(|cap| cap == crate::telegram_remote::DAEMON_CAPABILITY),
            "daemon without active telegram_bridge must not advertise telegram_remote: {capabilities:?}"
        );

        crate::env::remove_var("RAYU_HOME");
    }
}
