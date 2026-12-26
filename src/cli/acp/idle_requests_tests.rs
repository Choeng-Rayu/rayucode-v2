#![allow(clippy::await_holding_lock)]
use super::*;
use crate::protocol::SessionToolDefinition;
use std::ffi::OsString;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

const CHAT: &str = "session_editor_chat";

/// The engine that took over, at the address the editor's process connects to.
struct NewEngine {
    requests: mpsc::UnboundedReceiver<Request>,
    task: tokio::task::JoinHandle<()>,
    before: Vec<(&'static str, Option<OsString>)>,
    _dir: tempfile::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl NewEngine {
    fn start() -> Self {
        let lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("rayu.sock");
        let settings = [
            ("RAYU_SOCKET", socket.clone().into_os_string()),
            ("RAYU_HOME", dir.path().into()),
            ("RAYU_API_KEY", "test-key".into()),
        ];
        let mut before = Vec::new();
        for (key, value) in settings {
            before.push((key, std::env::var_os(key)));
            crate::env::set_var(key, value);
        }
        let listener = UnixListener::bind(socket).unwrap();
        let (seen, requests) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, seen.clone()));
            }
        });
        Self {
            requests,
            task,
            before,
            _dir: dir,
            _lock: lock,
        }
    }

    fn seen(&mut self) -> Vec<&'static str> {
        let mut kinds = Vec::new();
        while let Ok(request) = self.requests.try_recv() {
            kinds.push(match request {
                Request::Subscribe {
                    target_session_id, ..
                } => {
                    assert_eq!(target_session_id.as_deref(), Some(CHAT));
                    "open the chat"
                }
                Request::ConfigureTools { tools, .. } => {
                    assert_eq!(tools.custom[0].name, "mcp__editor__open");
                    "the editor's tools"
                }
                Request::Message { content, .. } => {
                    assert_eq!(content, "hello");
                    "the prompt"
                }
                Request::SetPermissionMode { .. } => "a mode",
                other => panic!("unexpected request {}", other.id()),
            });
        }
        kinds
    }
}

impl Drop for NewEngine {
    fn drop(&mut self) {
        self.task.abort();
        for (key, value) in self.before.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

async fn answer(stream: UnixStream, seen: mpsc::UnboundedSender<Request>) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let request: Request = serde_json::from_str(&line).unwrap();
        let id = request.id();
        let events = match &request {
            Request::Subscribe { .. } => vec![
                json!({"type": "history", "id": id, "session_id": CHAT, "messages": []}),
                json!({"type": "done", "id": id}),
            ],
            Request::Message { .. } => vec![
                json!({"type": "ack", "id": id}),
                json!({"type": "text_delta", "text": "from the new engine"}),
                json!({"type": "done", "id": id}),
            ],
            _ => vec![json!({"type": "ack", "id": id})],
        };
        seen.send(request).unwrap();
        for event in events {
            let line = format!("{event}\n");
            writer.write_all(line.as_bytes()).await.unwrap();
        }
    }
}

/// An open chat with the editor's own tool, and the old engine's end of it.
async fn open_chat() -> (Arc<DaemonSession>, UnixStream) {
    let (editor, old_engine) = UnixStream::pair().unwrap();
    let (reader, writer) = editor.into_split();
    let session = DaemonSession::new(CHAT.into(), reader, writer, 2)
        .with_working_dir(PathBuf::from("/project"));
    let tool = SessionToolDefinition {
        name: "mcp__editor__open".into(),
        description: "The editor's tool".into(),
        parameters: json!({"type": "object"}),
    };
    let bridge = mcp_bridge::SessionMcpBridge::with_tools(vec![tool]);
    *session.mcp_bridge.lock().await = Some(Arc::new(bridge));
    (Arc::new(session), old_engine)
}

/// Everything the editor is told about one prompt, or the error.
async fn prompt(session: Arc<DaemonSession>) -> Result<String> {
    let (mut told, output) = tokio::io::duplex(64 * 1024);
    let runtime = AcpRuntime::with_writer(
        output,
        AcpProfile::Standard,
        ProviderChoice::Claude,
        None,
        None,
    );
    runtime
        .run_prompt(json!(1), session, "hello".into(), Vec::new(), None)
        .await?;
    drop(runtime);
    let mut text = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut told, &mut text).await?;
    Ok(text)
}

#[tokio::test]
async fn a_prompt_after_an_upgrade_continues_the_chat() {
    let mut engine = NewEngine::start();
    let (session, old_engine) = open_chat().await;
    drop(old_engine);

    let told = prompt(session.clone()).await.unwrap();
    assert!(told.contains("from the new engine"), "{told}");
    assert!(told.contains("end_turn"), "{told}");
    let opened = ["open the chat", "the editor's tools", "the prompt"];
    assert_eq!(engine.seen(), opened);

    // The new connection stays.
    prompt(session).await.unwrap();
    assert_eq!(engine.seen(), ["the prompt"]);
}

#[tokio::test]
async fn a_prompt_the_old_engine_did_not_take_is_sent_again() {
    let mut engine = NewEngine::start();
    let (session, old_engine) = open_chat().await;
    let upgrade = tokio::spawn(async move {
        let mut line = String::new();
        let mut old_engine = BufReader::new(old_engine);
        old_engine.read_line(&mut line).await.unwrap();
        assert!(line.contains("hello"), "{line}");
    });

    let told = prompt(session).await.unwrap();
    upgrade.await.unwrap();
    assert!(told.contains("from the new engine"), "{told}");
    let opened = ["open the chat", "the editor's tools", "the prompt"];
    assert_eq!(engine.seen(), opened);
}

#[tokio::test]
async fn a_prompt_in_the_moment_of_the_upgrade_waits_for_the_new_engine() {
    let mut engine = NewEngine::start();
    let (session, old_engine) = open_chat().await;
    let upgrade = tokio::spawn(async move {
        let mut line = String::new();
        let mut old_engine = BufReader::new(old_engine);
        old_engine.read_line(&mut line).await.unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        let message = crate::runtime_activity::UPGRADING;
        let refused = json!({"type": "error", "id": request.id(), "message": message});
        let line = format!("{refused}\n");
        old_engine.write_all(line.as_bytes()).await.unwrap();
    });

    let told = prompt(session).await.unwrap();
    upgrade.await.unwrap();
    assert!(told.contains("from the new engine"), "{told}");
    assert_eq!(engine.seen().last(), Some(&"the prompt"));
}

#[tokio::test]
async fn a_prompt_the_old_engine_has_taken_is_not_sent_twice() {
    let mut engine = NewEngine::start();
    let (session, old_engine) = open_chat().await;
    let crash = tokio::spawn(async move {
        let mut line = String::new();
        let mut old_engine = BufReader::new(old_engine);
        old_engine.read_line(&mut line).await.unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        let ack = format!("{}\n", json!({"type": "ack", "id": request.id()}));
        old_engine.write_all(ack.as_bytes()).await.unwrap();
    });

    let error = prompt(session).await.unwrap_err();
    crash.await.unwrap();
    assert!(error.to_string().contains("disconnected"), "{error}");
    assert!(engine.seen().is_empty());
}

#[tokio::test]
async fn a_setting_after_an_upgrade_reaches_the_new_engine() {
    let mut engine = NewEngine::start();
    let (session, old_engine) = open_chat().await;
    drop(old_engine);
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime
        .apply_permission_mode_idle(&session, PermissionMode::Plan)
        .await
        .unwrap();
    let opened = ["open the chat", "the editor's tools", "a mode"];
    assert_eq!(engine.seen(), opened);
}
