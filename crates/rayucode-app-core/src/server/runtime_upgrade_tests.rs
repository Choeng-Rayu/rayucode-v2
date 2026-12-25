use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

struct TestHome(Option<std::ffi::OsString>, tempfile::TempDir);
impl TestHome {
    fn new() -> Self {
        let old = std::env::var_os("RAYU_HOME");
        let dir = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", dir.path());
        Self(old, dir)
    }
}
impl Drop for TestHome {
    fn drop(&mut self) {
        match self.0.take() {
            Some(old) => crate::env::set_var("RAYU_HOME", old),
            None => crate::env::remove_var("RAYU_HOME"),
        }
    }
}

struct IdleProvider;
#[async_trait::async_trait]
impl crate::provider::Provider for IdleProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        bail!("checkpoint must never invoke a provider")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}

fn idle_agent() -> crate::agent::Agent {
    crate::agent::Agent::new(Arc::new(IdleProvider), crate::tool::Registry::empty())
}

#[test]
fn checkpoint_preserves_blank_session_ids_overrides_and_queued_input() {
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let mut blank = idle_agent();
    let blank_id = blank.session_id().to_string();
    blank.checkpoint_idle_runtime_upgrade().unwrap();
    assert_eq!(
        crate::session::Session::load(&blank_id).unwrap().id,
        blank_id
    );

    let mut configured = idle_agent();
    configured.set_system_prompt("Keep this custom prompt after runtime reconnect");
    configured
        .set_subagent_model(Some("test-model".into()))
        .unwrap();
    let queue = configured.soft_interrupt_queue();
    queue
        .lock()
        .unwrap()
        .push(rayucode_agent_runtime::SoftInterruptMessage {
            content: "accepted follow-up".into(),
            images: Vec::new(),
            urgent: false,
            source: rayucode_agent_runtime::SoftInterruptSource::User,
            client_id: Some("follow-up-7".into()),
            system_reminder: None,
        });
    configured.checkpoint_idle_runtime_upgrade().unwrap();
    let restored = crate::session::Session::load(configured.session_id()).unwrap();
    assert_eq!(
        restored.system_prompt.as_deref(),
        Some("Keep this custom prompt after runtime reconnect")
    );
    assert_eq!(restored.subagent_model.as_deref(), Some("test-model"));
    let pending = crate::soft_interrupt_store::load(configured.session_id()).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].client_id.as_deref(), Some("follow-up-7"));
}

#[test]
fn checkpoint_refuses_queue_write_failure_instead_of_losing_accepted_input() {
    let _env = crate::storage::lock_test_env();
    let home = TestHome::new();
    let mut agent = idle_agent();
    agent.soft_interrupt_queue().lock().unwrap().push(
        rayucode_agent_runtime::SoftInterruptMessage {
            content: "never lose this input".into(),
            images: Vec::new(),
            urgent: false,
            source: rayucode_agent_runtime::SoftInterruptSource::User,
            client_id: None,
            system_reminder: None,
        },
    );
    std::fs::write(
        home.1.path().join("pending-soft-interrupts"),
        "not a directory",
    )
    .unwrap();
    assert!(agent.checkpoint_idle_runtime_upgrade().is_err());
    assert_eq!(agent.soft_interrupt_queue().lock().unwrap().len(), 1);
}

#[test]
fn busy_agent_checkpoint_never_waits_and_idle_index_stays_reserved() {
    let _env = crate::storage::lock_test_env();
    // Serialize process-wide environment outside the asynchronous runtime.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(async {
            let _home = TestHome::new();
            let agent = Arc::new(Mutex::new(idle_agent()));
            let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
                std::collections::HashMap::from([("idle".into(), agent.clone())]),
            ));
            let busy = agent.lock().await;
            assert!(checkpoint_sessions(&sessions).is_err());
            drop(busy);
            let checkpoint = checkpoint_sessions(&sessions).unwrap();
            assert!(agent.try_lock().is_err());
            {
                let write = sessions.write_for_test();
                tokio::pin!(write);
                assert!(futures::poll!(&mut write).is_pending());
            }
            drop(checkpoint);
            assert!(agent.try_lock().is_ok());
        });
}

#[test]
fn registered_app_tools_allow_the_upgrade_but_a_running_app_tool_does_not() {
    use crate::protocol::{SessionToolConfig, SessionToolDefinition};
    use crate::tool::sdk;
    let _env = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(async {
            let _home = TestHome::new();
            let session = "upgrade-with-app-tools";
            let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
                std::collections::HashMap::from([(
                    session.into(),
                    Arc::new(Mutex::new(idle_agent())),
                )]),
            ));
            let (tx, mut app) = tokio::sync::mpsc::unbounded_channel();
            let tools = SessionToolConfig {
                custom: vec![SessionToolDefinition {
                    name: "open_page".into(),
                    description: "An app's tool".into(),
                    parameters: serde_json::json!({"type": "object"}),
                }],
                ..Default::default()
            };
            sdk::configure(session, "app", tools, tx).unwrap();
            checkpoint_sessions(&sessions).expect("an open app is no reason to wait");

            let call = tokio::spawn(sdk::execute(session, "open_page", serde_json::Value::Null));
            app.recv().await.expect("the app is asked");
            let error = checkpoint_sessions(&sessions)
                .err()
                .expect("its answer is due");
            assert!(error.to_string().contains("still answering"), "{error}");
            call.abort();
            sdk::remove_session(session);
        });
}

fn candidate_in_home(version: &str) -> (TestHome, PathBuf, VerifiedUpgradeCandidate) {
    let home = TestHome::new();
    let builds = home.1.path().join("builds");
    let versions_dir = builds.join("versions");
    let ver_dir = versions_dir.join(version);
    std::fs::create_dir_all(&ver_dir).unwrap();
    let path = ver_dir.join("rayu");
    std::fs::write(&path, b"\x7fELFfixture").unwrap();
    std::fs::set_permissions(&builds, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&versions_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&ver_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    rayucode_build_support::write_version_sha256_manifest(&ver_dir, &path).unwrap();
    let verified = validate_path(&path).unwrap();
    (home, path, verified)
}

#[test]
fn idle_upgrade_reserves_explicit_candidate_and_blocks_racing_turn() {
    let _env = crate::storage::lock_test_env();
    let (_home, path, verified) = candidate_in_home("1.2.4");
    let gate = ActivityGate::default();
    let UpgradeDecision::Ready(prepared) =
        reserve_upgrade(verified, "1.2.4", "1.2.3", &gate).unwrap()
    else {
        panic!("expected idle upgrade")
    };
    assert_eq!(prepared.path(), path.canonicalize().unwrap());
    assert!(gate.try_enter().is_err());
    assert!(gate.try_idle().is_none());
    drop(prepared); // An exec failure releases the reservation, not the daemon.
    assert!(gate.try_enter().is_ok());
}

#[test]
fn changed_candidate_after_progress_refuses_exec_and_releases_idle_gate() {
    let _env = crate::storage::lock_test_env();
    let (_home, path, verified) = candidate_in_home("1.2.4");
    let gate = ActivityGate::default();
    let UpgradeDecision::Ready(prepared) =
        reserve_upgrade(verified, "1.2.4", "1.2.3", &gate).unwrap()
    else {
        panic!("expected idle upgrade")
    };
    std::fs::write(&path, b"\x7fELFchanged-after-progress").unwrap();
    let mut command = std::process::Command::new("/must-not-exec");
    let error = replace_after_delivery_checkpoint(&mut command, 0, &prepared).unwrap_err();
    assert!(error.to_string().contains("candidate changed"));
    drop(prepared);
    assert!(gate.try_enter().is_ok());
}

#[test]
fn failed_exec_releases_publication_fence_without_reentrant_logging() {
    let _env = crate::storage::lock_test_env();
    let (_home, _path, verified) = candidate_in_home("1.2.4");
    let gate = ActivityGate::default();
    let UpgradeDecision::Ready(prepared) =
        reserve_upgrade(verified, "1.2.4", "1.2.3", &gate).unwrap()
    else {
        panic!("expected idle upgrade")
    };
    let bus = crate::bus::Bus::global();
    let checkpoint = bus.runtime_delivery_checkpoint().unwrap();
    // Never execute a fixture or a real runtime from this unit test. A missing
    // command deterministically exercises exec's error return in this process.
    let mut command = std::process::Command::new("/rayu-test-missing-runtime/no-exec");
    let error = replace_after_delivery_checkpoint(&mut command, checkpoint, &prepared).unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(bus.try_runtime_delivery_idle(checkpoint).is_some());
    drop(prepared);
    assert!(gate.try_enter().is_ok());
}

#[test]
fn active_turn_or_tool_refuses_upgrade_without_firing_cancel() {
    let _env = crate::storage::lock_test_env();
    let (_home, _path, verified) = candidate_in_home("2.0.0");
    let gate = ActivityGate::default();
    let signal = rayucode_agent_runtime::InterruptSignal::new();
    let turn = gate.try_enter().unwrap();
    let tool = gate.try_enter().unwrap();
    assert!(matches!(
        reserve_upgrade(verified.clone(), "2.0.0", "1.0.0", &gate).unwrap(),
        UpgradeDecision::Busy
    ));
    assert!(!signal.is_set());
    assert!(matches!(
        reserve_upgrade(verified.clone(), "2.0.0", "2.0.0", &gate).unwrap(),
        UpgradeDecision::Busy
    ));
    drop(turn);
    assert!(matches!(
        reserve_upgrade(verified, "2.0.0", "1.0.0", &gate).unwrap(),
        UpgradeDecision::Busy
    ));
    assert!(!signal.is_set());
    drop(tool);
    assert!(gate.try_idle().is_some());
}

#[test]
fn no_downgrade_or_same_version_reload_even_when_candidate_has_new_mtime() {
    let _env = crate::storage::lock_test_env();
    let (_home, _path, verified) = candidate_in_home("1.2.3");
    let gate = ActivityGate::default();
    for version in ["0.99.99", "1.2.3"] {
        assert!(matches!(
            reserve_upgrade(verified.clone(), version, "1.2.3", &gate).unwrap(),
            UpgradeDecision::Unchanged
        ));
        assert!(gate.try_enter().is_ok());
    }
    for version in ["garbage", "1.2", "1.2.3.4", "1.2.3-dev"] {
        assert!(reserve_upgrade(verified.clone(), version, "1.2.3", &gate).is_err());
    }
}

#[test]
fn rejects_invalid_candidate_paths_scripts_permissions_and_changes() {
    let _env = crate::storage::lock_test_env();
    let (home, path, verified) = candidate_in_home("2.0.0");
    assert!(validate_path(Path::new("rayu")).is_err());
    assert!(validate_path(home.1.path()).is_err());
    assert!(validate_path(&home.1.path().join("missing")).is_err());
    std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    assert!(validate_path(&path).is_err());
    assert!(reserve_upgrade(verified, "2.0.0", "1.0.0", &ActivityGate::default()).is_err());
    std::fs::write(&path, b"\x7fELFfixture").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(validate_path(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(validate_path(&path).is_err());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn sec1_rejects_arbitrary_path_and_sha_mismatch_without_executing_candidate() {
    let _env = crate::storage::lock_test_env();
    let (_home, path, _verified) = candidate_in_home("9.9.9");
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("executed.sentinel");
    let evil_script = outside.path().join("rayu");
    std::fs::write(
        &evil_script,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", sentinel.display()),
    )
    .unwrap();
    std::fs::set_permissions(&evil_script, std::fs::Permissions::from_mode(0o700)).unwrap();

    // Even if passed directly to prepare_upgrade, outside path is rejected BEFORE probe_version.
    assert!(prepare_upgrade(&evil_script).await.is_err());
    assert!(
        !sentinel.exists(),
        "SEC-1: arbitrary candidate outside managed store must NEVER be executed"
    );

    // SHA-256 mismatch inside managed store is also rejected before probe_version.
    let manifest = path
        .parent()
        .unwrap()
        .join(rayucode_build_support::MANAGED_SHA256_FILENAME);
    std::fs::write(&manifest, format!("{}  rayu\n", "f".repeat(64))).unwrap();
    assert!(prepare_upgrade(&path).await.is_err());
}

#[tokio::test]
async fn version_probe_rejects_non_rayu_executable() {
    assert!(probe_version(Path::new("/bin/true")).await.is_err());
}

#[tokio::test]
async fn invalid_native_upgrade_returns_status_without_exec_or_agent() {
    use tokio::io::AsyncBufReadExt;
    let (client, server) = crate::transport::stream_pair().unwrap();
    let (_, write) = server.into_split();
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        std::collections::HashMap::new(),
    ));
    handle(7, "relative-rayu", &Arc::new(Mutex::new(write)), &sessions)
        .await
        .unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(client)
        .read_line(&mut line)
        .await
        .unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["type"], "reload_progress");
    assert_eq!(reply["step"], "invalid");
    assert_eq!(reply["success"], false);
}

#[test]
fn upgrade_wire_request_is_lightweight_and_never_legacy_reload() {
    let request = crate::protocol::decode_request(
        r#"{"type":"upgrade_runtime","id":9,"candidate":"/bundle/rayu"}"#,
    )
    .unwrap();
    assert!(request.is_lightweight_control_request());
    assert_eq!(request.id(), 9);
    assert!(matches!(
        request,
        crate::protocol::Request::UpgradeRuntime { .. }
    ));
}

#[test]
fn upgrade_serve_command_sets_deferred_auth_and_clears_runtime_identity() {
    let _env = crate::storage::lock_test_env();
    let (_home, _path, verified) = candidate_in_home("9.9.8");
    let sock = Path::new("/tmp/rayu-upgrade-test.sock");
    let cmd = build_upgrade_serve_command(&verified, sock, "packaged_upgrade_test");

    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        vec![
            "--no-update",
            "serve",
            "--socket",
            "/tmp/rayu-upgrade-test.sock"
        ]
    );
    let envs: std::collections::HashMap<_, _> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(|val| val.to_os_string())))
        .collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("RAYU_DEFERRED_AUTH_BOOTSTRAP")),
        Some(&Some(std::ffi::OsString::from("1")))
    );
    assert_eq!(
        envs.get(std::ffi::OsStr::new("RAYU_RUNTIME_RELEASE_SEMVER")),
        Some(&None)
    );
    assert_eq!(envs.get(std::ffi::OsStr::new("RAYU_READY_FD")), Some(&None));
}
