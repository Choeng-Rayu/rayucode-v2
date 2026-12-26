#![cfg_attr(test, allow(clippy::await_holding_lock))]

use super::runtime::ServerRuntime;
use super::socket::wait_for_existing_server;
use super::{Client, Server, is_server_ready};
use crate::message::{Message, ToolDefinition};
use crate::provider::{EventStream, Provider};
use crate::transport::Listener;
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

struct TestProvider;

#[async_trait]
impl Provider for TestProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        Err(anyhow::anyhow!(
            "test provider complete should not be called in startup tests"
        ))
    }

    fn name(&self) -> &str {
        "test"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(TestProvider)
    }
}

#[tokio::test]
async fn server_run_refuses_to_replace_live_socket() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_runtime = std::env::var_os("RAYU_RUNTIME_DIR");
    crate::env::set_var("RAYU_RUNTIME_DIR", temp.path());
    let socket_path = temp.path().join("rayu.sock");
    let debug_socket_path = temp.path().join("rayu-debug.sock");
    let _listener = Listener::bind(&socket_path).expect("bind existing live socket");
    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let server = Server::new_with_paths(provider, socket_path, debug_socket_path);

    let error = server
        .run()
        .await
        .expect_err("should refuse live socket takeover");
    assert!(
        error
            .to_string()
            .contains("Refusing to replace active server socket"),
        "unexpected error: {error:#}"
    );

    if let Some(prev_runtime) = prev_runtime {
        crate::env::set_var("RAYU_RUNTIME_DIR", prev_runtime);
    } else {
        crate::env::remove_var("RAYU_RUNTIME_DIR");
    }
}

/// An app may need seconds to come back after an upgrade. Another window can be
/// faster, and must find the limits the app has set.
#[tokio::test]
async fn limits_from_before_an_upgrade_apply_from_the_first_connection() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let saved = ["RAYU_RUNTIME_DIR", "RAYU_HOME"].map(|key| (key, std::env::var_os(key)));
    for (key, _) in &saved {
        crate::env::set_var(key, temp.path());
    }
    let session = "startup-limits-from-before";
    let settings = temp.path().join("settings.json");
    let limits = serde_json::json!({ session: { "disabled": ["bash"] } });
    std::fs::write(&settings, limits.to_string()).expect("settings of the version before");
    crate::env::set_var("RAYU_UPGRADE_TOOL_SETTINGS", &settings);

    let socket_path = temp.path().join("rayu.sock");
    let debug_socket_path = temp.path().join("rayu-debug.sock");
    let server = Server::new_with_paths(
        Arc::new(TestProvider),
        socket_path.clone(),
        debug_socket_path,
    );
    let running = tokio::spawn(async move { server.run().await });
    let connected = async {
        while crate::server::connect_socket(&socket_path).await.is_err() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        crate::tool::sdk::config(session)
    };
    let found = tokio::time::timeout(Duration::from_secs(20), connected).await;
    running.abort();
    let limits = found
        .expect("the engine starts")
        .expect("limits are in force");
    assert_eq!(limits.disabled, ["bash"]);

    crate::tool::sdk::remove_session(session);
    for (key, value) in saved {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
}

#[tokio::test]
async fn is_server_ready_returns_false_immediately_for_missing_socket() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("missing.sock");

    let ready = tokio::time::timeout(Duration::from_millis(50), is_server_ready(&socket_path))
        .await
        .expect("missing socket probe should return quickly");

    assert!(!ready, "missing socket should not report ready");
}

#[tokio::test]
async fn wait_for_existing_server_tolerates_delayed_listener() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("rayu.sock");
    let bind_path = socket_path.clone();

    let bind_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let listener = Listener::bind(&bind_path).expect("bind delayed listener");
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(listener);
    });

    let ready = wait_for_existing_server(&socket_path, Duration::from_secs(1)).await;
    assert!(ready, "delayed live listener should be detected");

    bind_task.await.expect("bind task should complete");
}

#[test]
fn server_initializes_schedule_runner_even_when_ambient_disabled() {
    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let server = Server::new(provider);

    assert!(
        server.ambient_runner.is_some(),
        "schedule/session tasks need the runner even when ambient is disabled"
    );
}

#[tokio::test]
async fn readiness_probes_do_not_contend_with_group_transfer_admission() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("rayu.sock");
    let debug_socket_path = temp.path().join("rayu-debug.sock");
    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let server = Server::new_with_paths(provider, socket_path.clone(), debug_socket_path.clone());
    let runtime = ServerRuntime::from_server(&server);
    let main_handle = runtime.spawn_main_accept_loop(Listener::bind(&socket_path).unwrap());
    let debug_handle = runtime.spawn_debug_accept_loop(
        Listener::bind(&debug_socket_path).unwrap(),
        std::time::Instant::now(),
    );

    // Deterministically overlap the exact read-only health RPC with exclusive
    // admission, rather than relying on CI to hit the Pong/write-drop race.
    let idle = crate::runtime_activity::global()
        .try_idle()
        .expect("idle runtime");
    for path in [socket_path, debug_socket_path] {
        let mut client = Client::connect_with_path(path).await.unwrap();
        assert!(client.ping().await.expect("read-only Ping during transfer"));
    }
    assert!(server.sessions.read().await.is_empty());
    assert_eq!(*server.client_count.read().await, 0);
    drop(idle);
    assert!(crate::runtime_activity::global().try_idle().is_some());

    runtime.shutdown().await;
    main_handle.await.unwrap();
    debug_handle.await.unwrap();
}

#[tokio::test]
async fn debug_accept_loop_responds_to_ping_without_affecting_client_count() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("rayu.sock");
    let debug_socket_path = temp.path().join("rayu-debug.sock");
    let provider: Arc<dyn Provider> = Arc::new(TestProvider);
    let server = Server::new_with_paths(provider, socket_path, debug_socket_path.clone());
    let runtime = ServerRuntime::from_server(&server);
    let debug_listener = Listener::bind(&debug_socket_path).expect("bind debug socket");
    let debug_handle = runtime.spawn_debug_accept_loop(debug_listener, std::time::Instant::now());

    let mut client = tokio::time::timeout(
        Duration::from_secs(1),
        Client::connect_debug_with_path(debug_socket_path),
    )
    .await
    .expect("debug connect should complete")
    .expect("debug client should connect");

    assert!(client.ping().await.expect("debug ping should succeed"));
    assert_eq!(*server.client_count.read().await, 0);

    tokio::time::timeout(Duration::from_secs(1), runtime.shutdown())
        .await
        .expect("runtime shutdown should join debug connection tasks");
    tokio::time::timeout(Duration::from_secs(1), debug_handle)
        .await
        .expect("debug accept loop should observe runtime cancellation")
        .expect("debug accept loop should exit cleanly");
}
