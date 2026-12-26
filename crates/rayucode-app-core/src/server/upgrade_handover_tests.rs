#![allow(clippy::await_holding_lock)]
use super::*;
use crate::protocol::{ServerEvent, SessionToolConfig, SessionToolDefinition};
use crate::tool::sdk;
use serde_json::json;
use std::ffi::OsString;
use std::process::Command;
use tokio::sync::mpsc;

/// A private runtime folder, so no test sees the files of another one.
struct Runtime {
    dir: tempfile::TempDir,
    before: Option<OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Runtime {
    fn new() -> Self {
        let lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let before = std::env::var_os("RAYU_RUNTIME_DIR");
        crate::env::set_var("RAYU_RUNTIME_DIR", dir.path());
        Self {
            dir,
            before,
            _lock: lock,
        }
    }

    fn files(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("upgrade-tool-settings"))
            .map(|files| files.count())
            .unwrap_or(0)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        crate::env::remove_var(FILE_ENV);
        match self.before.take() {
            Some(before) => crate::env::set_var("RAYU_RUNTIME_DIR", before),
            None => crate::env::remove_var("RAYU_RUNTIME_DIR"),
        }
    }
}

fn tool(name: &str) -> SessionToolDefinition {
    SessionToolDefinition {
        name: name.into(),
        description: "An app's tool".into(),
        parameters: json!({"type": "object"}),
    }
}

/// What Desktop registers, plus a limit another kind of client might set.
fn limited() -> SessionToolConfig {
    SessionToolConfig {
        enabled: Some(vec!["read".into()]),
        disabled: vec!["bash".into()],
        custom: vec![tool("open_page")],
    }
}

fn register(session: &str, config: SessionToolConfig) -> mpsc::UnboundedReceiver<ServerEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    sdk::configure(session, "app", config, tx).unwrap();
    rx
}

fn announced(handover: &Handover) -> Option<OsString> {
    let mut command = Command::new("rayu");
    handover.announce_to(&mut command);
    let value = command.get_envs().find(|(key, _)| *key == FILE_ENV);
    value.and_then(|(_, path)| path.map(Into::into))
}

/// The new version starts with nothing in memory and one variable.
fn start_next_version(file: OsString, sessions: &[&str]) {
    for session in sessions {
        sdk::remove_session(session);
        assert!(sdk::config(session).is_none());
    }
    crate::env::set_var(FILE_ENV, file);
    take_over();
}

#[tokio::test]
async fn limits_and_app_tools_of_open_chats_continue_in_the_next_version() {
    let runtime = Runtime::new();
    let [open, closed, cloud] = ["handover-open", "handover-closed", "handover-cloud"];
    let _apps = [open, closed].map(|session| register(session, limited()));
    let bridge = SessionToolConfig {
        custom: vec![tool("cloud_environment")],
        ..Default::default()
    };
    let _cloud_app = register(cloud, bridge);

    let handover = Handover::write("upgrade-1", |id| id == open || id == cloud).unwrap();
    let file = announced(&handover).expect("the new version is told about the file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "only this user may read it");
    }
    // A successful exec replaces the process without running destructors.
    std::mem::forget(handover);
    start_next_version(file, &[open, closed, cloud]);

    let kept = sdk::config(open).expect("the open chat keeps its limits");
    assert_eq!(kept.enabled, Some(vec!["read".into()]));
    assert_eq!(kept.disabled, ["bash"]);
    assert_eq!(kept.custom[0].name, "open_page");
    assert!(sdk::config(closed).is_none(), "it ended with its window");
    assert!(sdk::config(cloud).is_none(), "its owner grants it again");
    assert_eq!(runtime.files(), 0, "the file is read once");
    assert!(std::env::var_os(FILE_ENV).is_none());

    // Until the app is back its tool fails, and nobody can lift the limits.
    let error = sdk::execute(open, "open_page", json!({}))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("disconnected"), "{error}");
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(sdk::configure(open, "stranger", SessionToolConfig::default(), tx).is_err());

    let mut app = register(open, limited());
    let call = tokio::spawn(sdk::execute(open, "open_page", json!({})));
    let ServerEvent::ToolCall { call_id, .. } = app.recv().await.unwrap() else {
        panic!("the app answers its own tool again");
    };
    sdk::complete("app", open, &call_id, "opened".into(), None).unwrap();
    assert_eq!(call.await.unwrap().unwrap().output, "opened");
    sdk::remove_session(open);
}

#[test]
fn an_upgrade_that_does_not_start_leaves_nothing_behind() {
    let runtime = Runtime::new();
    let _app = register("handover-failed", limited());
    let handover = Handover::write("upgrade-2", |id| id == "handover-failed").unwrap();
    assert_eq!(runtime.files(), 1);
    drop(handover);
    assert_eq!(runtime.files(), 0);
    assert!(sdk::config("handover-failed").is_some(), "still in force");
    sdk::remove_session("handover-failed");
}

#[test]
fn an_upgrade_without_app_tools_hands_over_nothing() {
    let runtime = Runtime::new();
    let handover = Handover::write("upgrade-3", |_| false).unwrap();
    assert_eq!(announced(&handover), None);
    assert_eq!(runtime.files(), 0);
}

#[test]
fn limits_that_cannot_be_kept_refuse_the_upgrade() {
    let runtime = Runtime::new();
    std::fs::write(runtime.dir.path().join("upgrade-tool-settings"), "a file").unwrap();
    let _app = register("handover-unwritable", limited());
    let refused = Handover::write("upgrade-4", |id| id == "handover-unwritable");
    let error = refused.err().expect("continuing would lift the limits");
    assert!(
        error
            .to_string()
            .contains("could not keep the tool settings")
    );
    sdk::remove_session("handover-unwritable");
}

#[test]
fn a_damaged_file_does_not_stop_the_engine_from_starting() {
    let runtime = Runtime::new();
    let file = runtime.dir.path().join("damaged.json");
    std::fs::write(&file, "{").unwrap();
    crate::env::set_var(FILE_ENV, &file);
    take_over();
    assert!(!file.exists());
    assert!(std::env::var_os(FILE_ENV).is_none());
}
