//! A summary belongs to its chat: whatever the window that asked for it does
//! in the meantime, the result is saved and every window of the chat is told.

#![allow(clippy::await_holding_lock)]

use super::*;
use crate::message::{ContentBlock, Message, Role, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use crate::session::Session;
use crate::transport::{ReadHalf, WriteHalf};
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Semaphore;

/// Writes a summary only when the test says so.
#[derive(Clone)]
struct SummaryAi {
    asked: Arc<Semaphore>,
    answers: Arc<Semaphore>,
    answer: Result<&'static str, &'static str>,
}

#[async_trait]
impl Provider for SummaryAi {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        self.asked.add_permits(1);
        self.answers.acquire().await?.forget();
        match self.answer {
            Ok(text) => Ok(Box::pin(futures::stream::iter([Ok(
                StreamEvent::TextDelta(text.into()),
            )]))),
            Err(reason) => anyhow::bail!(reason),
        }
    }

    fn name(&self) -> &str {
        "summary-ai"
    }

    fn context_window(&self) -> usize {
        8_000
    }

    fn supports_compaction(&self) -> bool {
        true
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

pub(super) struct Home {
    dir: tempfile::TempDir,
    previous: [(&'static str, Option<std::ffi::OsString>); 2],
}

impl Home {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let previous = ["RAYU_HOME", "RAYU_RUNTIME_DIR"].map(|name| (name, std::env::var_os(name)));
        for (name, _) in &previous {
            crate::env::set_var(name, dir.path());
        }
        Self { dir, previous }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for (name, value) in &self.previous {
            match value {
                Some(value) => crate::env::set_var(name, value),
                None => crate::env::remove_var(name),
            }
        }
    }
}

pub(super) struct Server {
    ai: SummaryAi,
    pub(super) sessions: SessionAgents,
    pub(super) members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    connections: Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    shutdown_signals: Arc<RwLock<HashMap<String, InterruptSignal>>>,
    soft_interrupts: SessionInterruptQueues,
    work_dir: std::path::PathBuf,
}

impl Server {
    pub(super) fn new(home: &Home, answer: Result<&'static str, &'static str>) -> Self {
        let work_dir = home.dir.path().join("project");
        std::fs::create_dir_all(&work_dir).unwrap();
        Self {
            ai: SummaryAi {
                asked: Arc::new(Semaphore::new(0)),
                answers: Arc::new(Semaphore::new(0)),
                answer,
            },
            sessions: Arc::new(crate::server::SessionManager::from_agents(HashMap::new())),
            members: Default::default(),
            connections: Default::default(),
            shutdown_signals: Default::default(),
            soft_interrupts: Default::default(),
            work_dir,
        }
    }

    pub(super) fn provider(&self) -> Arc<dyn Provider> {
        Arc::new(self.ai.clone())
    }

    /// A chat on disk with `turns` messages.
    pub(super) fn chat(&self, name: &str, turns: usize) -> String {
        // Unseen results are kept per process, so ids must differ per test.
        let id = format!("{name}-{}", uuid::Uuid::new_v4());
        let mut session = Session::create_with_id(id.clone(), None, Some(format!("Chat {name}")));
        session.working_dir = Some(self.work_dir.display().to_string());
        for turn in 0..turns {
            session.add_message(
                if turn % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                },
                vec![ContentBlock::Text {
                    text: format!("turn {turn}: {}", "x".repeat(400)),
                    cache_control: None,
                }],
            );
        }
        session.save().unwrap();
        id
    }

    /// A window that shows `chat`.
    pub(super) async fn window(&self, chat: &str) -> Window {
        let (server_stream, client_stream) = crate::transport::Stream::pair().unwrap();
        let task = tokio::spawn(handle_client(
            server_stream,
            Arc::clone(&self.sessions),
            broadcast::channel(8).0,
            self.provider(),
            Arc::new(RwLock::new(false)),
            Arc::new(RwLock::new(String::new())),
            Arc::new(RwLock::new(0usize)),
            Arc::clone(&self.connections),
            Arc::clone(&self.members),
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            FileTouchService::new(),
            Default::default(),
            Default::default(),
            Default::default(),
            broadcast::channel(8).0,
            Default::default(),
            Default::default(),
            broadcast::channel(8).0,
            "rayu-test".to_string(),
            "T".to_string(),
            Arc::new(crate::mcp::SharedMcpPool::from_default_config()),
            Arc::clone(&self.shutdown_signals),
            Arc::clone(&self.soft_interrupts),
            AwaitMembersRuntime::default(),
            SwarmMutationRuntime::default(),
        ));
        let (reader, writer) = client_stream.into_split();
        let mut window = Window {
            reader: BufReader::new(reader),
            writer,
            task,
            next_id: 0,
            reports: Vec::new(),
        };
        window
            .request(json!({"type": "subscribe", "working_dir": self.work_dir}))
            .await;
        window.show(chat).await;
        window
    }

    /// Let the AI finish the summary it was asked for.
    async fn finish_summary(&self) {
        within(self.ai.asked.acquire()).await.unwrap().forget();
        self.ai.answers.add_permits(1);
    }

    pub(super) async fn is_open(&self, chat: &str) -> bool {
        self.sessions.read().await.contains_key(chat)
            || self.members.read().await.contains_key(chat)
    }

    pub(super) async fn closes(&self, chat: &str) {
        within(async {
            while self.is_open(chat).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }
}

pub(super) struct Window {
    reader: BufReader<ReadHalf>,
    writer: WriteHalf,
    task: tokio::task::JoinHandle<Result<()>>,
    next_id: u64,
    /// Reports that arrived while the test waited for something else.
    reports: Vec<ServerEvent>,
}

impl Window {
    async fn send(&mut self, mut request: serde_json::Value) -> u64 {
        self.next_id += 1;
        request["id"] = json!(self.next_id);
        self.writer
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        self.next_id
    }

    async fn request(&mut self, request: serde_json::Value) {
        let id = self.send(request).await;
        self.until(|event| matches!(event, ServerEvent::Done { id: done } if *done == id))
            .await;
    }

    pub(super) async fn show(&mut self, chat: &str) {
        self.request(json!({"type": "resume_session", "session_id": chat}))
            .await;
    }

    /// The way Desktop and VS Code open another chat on the same connection.
    pub(super) async fn attach(&mut self, chat: &str) {
        self.request(json!({"type": "subscribe", "target_session_id": chat}))
            .await;
    }

    /// Ask for a compaction and return its immediate answer.
    async fn compact(&mut self) -> (String, bool, bool) {
        self.send(json!({"type": "compact"})).await;
        match self
            .until(|event| matches!(event, ServerEvent::CompactResult { .. }))
            .await
        {
            ServerEvent::CompactResult {
                message,
                success,
                outcome_follows,
                ..
            } => (message, success, outcome_follows),
            _ => unreachable!(),
        }
    }

    async fn next(&mut self) -> ServerEvent {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).await.unwrap();
        assert!(read > 0, "the server closed the connection");
        serde_json::from_str(&line).unwrap()
    }

    async fn until(&mut self, wanted: impl Fn(&ServerEvent) -> bool) -> ServerEvent {
        within(async {
            loop {
                let event = self.next().await;
                if wanted(&event) {
                    return event;
                }
                if is_end_of_compaction(&event) {
                    self.reports.push(event);
                }
            }
        })
        .await
    }

    /// The next report about the end of a compaction.
    async fn end_of_compaction(&mut self) -> ServerEvent {
        if self.reports.is_empty() {
            return self.until(is_end_of_compaction).await;
        }
        self.reports.remove(0)
    }

    /// Whether another report has arrived by now.
    async fn heard_about_a_compaction(&mut self) -> bool {
        let id = self.send(json!({"type": "ping"})).await;
        self.until(|event| matches!(event, ServerEvent::Pong { id: pong, .. } if *pong == id))
            .await;
        !std::mem::take(&mut self.reports).is_empty()
    }

    /// Close the window and wait until the server has noticed.
    async fn close(self, server: &Server) -> tokio::task::JoinHandle<Result<()>> {
        let task = self.task;
        drop((self.reader, self.writer));
        within(async {
            while !server.connections.read().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        task
    }
}

fn is_end_of_compaction(event: &ServerEvent) -> bool {
    matches!(
        event,
        ServerEvent::Compaction { .. } | ServerEvent::CompactionFailed { .. }
    )
}

#[track_caller]
fn within<T>(work: impl std::future::Future<Output = T>) -> impl std::future::Future<Output = T> {
    let step = std::panic::Location::caller();
    async move {
        tokio::time::timeout(Duration::from_secs(10), work)
            .await
            .unwrap_or_else(|_| panic!("timed out at {step}"))
    }
}

fn saved_summary(chat: &str) -> Option<String> {
    let state = Session::load(chat).unwrap().compaction?;
    assert_eq!(state.covers_up_to_turn, state.compacted_count);
    assert!(state.compacted_count > 0);
    Some(state.summary_text)
}

pub(super) fn short_grace() -> super::super::client_disconnect_cleanup::DetachedRetireGraceGuard {
    super::super::client_disconnect_cleanup::DetachedRetireGraceGuard::set(Duration::from_millis(
        50,
    ))
}

#[tokio::test]
async fn switching_chats_keeps_the_summary_and_tells_only_the_right_window() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("what happened so far"));
    let (long, other) = (server.chat("long", 40), server.chat("other", 2));

    let mut window = server.window(&long).await;
    let (message, started, outcome_follows) = window.compact().await;
    assert!(started && outcome_follows);
    assert!(message.contains("Compacting: in progress"), "{message}");
    assert!(!message.contains("Compacting: no"), "{message}");

    window.show(&other).await;
    assert!(server.is_open(&long).await, "closed before the summary");
    assert_eq!(saved_summary(&long), None);

    server.finish_summary().await;
    server.closes(&long).await;
    assert_eq!(
        saved_summary(&long).as_deref(),
        Some("what happened so far")
    );
    assert!(!window.heard_about_a_compaction().await);
    assert!(server.is_open(&other).await);

    // The chat opens again, with its summary, and tells what happened. Once.
    window.show(&long).await;
    assert!(matches!(
        window.end_of_compaction().await,
        ServerEvent::Compaction { .. }
    ));
    window.show(&other).await;
    window.show(&long).await;
    assert!(!window.heard_about_a_compaction().await, "reported twice");
    let agent = server.sessions.read().await.get(&long).cloned().unwrap();
    assert!(
        agent
            .lock()
            .await
            .registry()
            .compaction()
            .read()
            .await
            .stats()
            .has_summary
    );
}

#[tokio::test]
async fn attaching_to_another_chat_keeps_the_summary_too() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    let (long, other) = (server.chat("long", 40), server.chat("other", 2));
    // Both when the other chat is loaded from disk and when it is already open.
    let _elsewhere = server.window(&other).await;

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    window.attach(&other).await;
    assert!(server.is_open(&long).await, "closed before the summary");
    server.finish_summary().await;
    server.closes(&long).await;
    assert_eq!(saved_summary(&long).as_deref(), Some("summary"));
    assert!(!window.heard_about_a_compaction().await);

    let (longer, third) = (server.chat("longer", 40), server.chat("third", 2));
    window.attach(&longer).await;
    assert!(window.compact().await.1);
    window.attach(&third).await;
    server.finish_summary().await;
    server.closes(&longer).await;
    assert_eq!(saved_summary(&longer).as_deref(), Some("summary"));
    assert!(!window.heard_about_a_compaction().await);
}

/// Without a running summary a chat closes at once, as before.
#[tokio::test]
async fn leaving_an_idle_chat_closes_it_right_away() {
    let _lock = crate::storage::lock_test_env();
    let home = Home::new();
    let server = Server::new(&home, Ok("unused"));
    let (long, other) = (server.chat("long", 40), server.chat("other", 2));

    let mut window = server.window(&long).await;
    window.show(&other).await;
    assert!(!server.sessions.read().await.contains_key(&long));
    window.attach(&long).await;
    assert!(!server.sessions.read().await.contains_key(&other));
    window.request(json!({"type": "clear"})).await;
    assert!(!server.is_open(&long).await);
}

#[tokio::test]
async fn coming_back_in_time_shows_the_end_there() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    let (long, other) = (server.chat("long", 40), server.chat("other", 2));

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    window.show(&other).await;
    window.show(&long).await;
    server.finish_summary().await;
    match window.end_of_compaction().await {
        ServerEvent::Compaction {
            trigger,
            pre_tokens,
            post_tokens,
            ..
        } => {
            assert_eq!(trigger, "manual");
            assert!(pre_tokens > post_tokens);
        }
        event => panic!("unexpected: {event:?}"),
    }
    assert!(!window.heard_about_a_compaction().await, "reported twice");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(server.is_open(&long).await, "closed under its window");
}

#[tokio::test]
async fn closing_the_window_still_saves_the_summary() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    let long = server.chat("long", 40);

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    let connection = window.close(&server).await;
    assert!(server.is_open(&long).await, "closed before the summary");

    server.finish_summary().await;
    within(connection).await.unwrap().unwrap();
    assert!(!server.is_open(&long).await);
    assert_eq!(saved_summary(&long).as_deref(), Some("summary"));
}

#[tokio::test]
async fn a_chat_opened_right_after_a_compaction_shows_its_new_size() {
    let _lock = crate::storage::lock_test_env();
    let home = Home::new();
    let server = Server::new(&home, Ok("summary"));
    let long = server.chat("long", 40);

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    server.finish_summary().await;
    let ServerEvent::Compaction { post_tokens, .. } = window.end_of_compaction().await else {
        panic!("the summary was not used");
    };
    window
        .send(json!({"type": "resume_session", "session_id": long}))
        .await;
    let ServerEvent::History {
        token_usage_totals, ..
    } = window
        .until(|event| matches!(event, ServerEvent::History { .. }))
        .await
    else {
        unreachable!();
    };
    let shown = token_usage_totals.and_then(|totals| totals.context_tokens);
    assert!(shown.is_some_and(|tokens| tokens < 4_000), "{shown:?}");
    assert_eq!(shown, post_tokens);
}

#[tokio::test]
async fn a_window_opened_while_the_first_one_closes_takes_the_chat_over() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    let long = server.chat("long", 40);

    let mut first = server.window(&long).await;
    assert!(first.compact().await.1);
    let connection = first.close(&server).await;
    let mut second = server.window(&long).await;
    server.finish_summary().await;
    assert!(matches!(
        second.end_of_compaction().await,
        ServerEvent::Compaction { .. }
    ));
    within(connection).await.unwrap().unwrap();
    assert!(server.is_open(&long).await, "closed under its window");
    assert_eq!(saved_summary(&long).as_deref(), Some("summary"));
}

#[tokio::test]
async fn starting_a_new_chat_keeps_the_summary_of_the_old_one() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    let long = server.chat("long", 40);

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    window.request(json!({"type": "clear"})).await;
    assert!(server.is_open(&long).await, "closed before the summary");

    server.finish_summary().await;
    server.closes(&long).await;
    assert_eq!(saved_summary(&long).as_deref(), Some("summary"));
    assert!(!window.heard_about_a_compaction().await);
}

#[tokio::test]
async fn every_window_of_the_chat_is_told() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    let long = server.chat("long", 40);

    let mut asking = server.window(&long).await;
    let mut watching = server.window(&long).await;
    assert!(asking.compact().await.1);
    server.finish_summary().await;
    for window in [&mut asking, &mut watching] {
        assert!(matches!(
            window.end_of_compaction().await,
            ServerEvent::Compaction { .. }
        ));
        assert!(!window.heard_about_a_compaction().await, "reported twice");
    }
}

#[tokio::test]
async fn a_failure_is_reported_and_changes_nothing() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Err("402 no credits left"));
    let long = server.chat("long", 40);

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    server.finish_summary().await;
    match window.end_of_compaction().await {
        ServerEvent::CompactionFailed { trigger, message } => {
            assert_eq!(trigger, "manual");
            assert!(message.contains("402 no credits left"), "{message}");
        }
        event => panic!("unexpected: {event:?}"),
    }
    assert_eq!(saved_summary(&long), None);
    assert_eq!(Session::load(&long).unwrap().messages.len(), 40);
    // The next attempt is not blocked by the failed one.
    assert!(window.compact().await.1);
}

#[tokio::test]
async fn a_failure_nobody_saw_is_told_when_the_chat_is_opened_again() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Err("offline"));
    let (long, other) = (server.chat("long", 40), server.chat("other", 2));

    let mut window = server.window(&long).await;
    assert!(window.compact().await.1);
    let connection = window.close(&server).await;
    server.finish_summary().await;
    within(connection).await.unwrap().unwrap();
    assert_eq!(saved_summary(&long), None);

    let mut later = server.window(&other).await;
    assert!(!later.heard_about_a_compaction().await);
    later.attach(&long).await;
    assert!(matches!(
        later.end_of_compaction().await,
        ServerEvent::CompactionFailed { .. }
    ));
}

#[tokio::test]
async fn a_short_chat_is_refused_at_once() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("unused"));
    let short = server.chat("short", 4);

    let mut window = server.window(&short).await;
    let (message, started, outcome_follows) = window.compact().await;
    assert!(!started && !outcome_follows);
    assert!(message.contains("Not enough messages"), "{message}");
    assert!(message.contains("Compacting: no"), "{message}");
    assert_eq!(server.ai.asked.available_permits(), 0, "the AI was asked");
    assert!(!window.heard_about_a_compaction().await);
}

/// A turn can take many minutes. The answer must not wait for its end.
#[tokio::test]
async fn a_request_during_a_turn_is_answered_at_once() {
    let _lock = crate::storage::lock_test_env();
    let (home, _grace) = (Home::new(), short_grace());
    let server = Server::new(&home, Ok("summary"));
    for (chat, enough) in [
        (server.chat("long", 40), true),
        (server.chat("short", 4), false),
    ] {
        let mut window = server.window(&chat).await;
        let agent = server.sessions.read().await.get(&chat).cloned().unwrap();
        let running =
            crate::turn_cancel_registry::register_active_turn(&chat, InterruptSignal::new());
        let turn = agent.lock().await;
        let (message, started, outcome_follows) = window.compact().await;
        assert!(started && outcome_follows);
        assert!(
            message.contains("as soon as the AI has finished"),
            "{message}"
        );
        // The window can still ask for other things.
        assert!(!window.heard_about_a_compaction().await);

        drop((turn, running));
        drop(agent);
        if enough {
            window
                .until(|event| matches!(event, ServerEvent::CompactResult { id: 0, .. }))
                .await;
            server.finish_summary().await;
        }
        match window.end_of_compaction().await {
            ServerEvent::Compaction { .. } => assert!(enough),
            ServerEvent::CompactionFailed { message, .. } => {
                assert!(
                    !enough && message.starts_with("Not enough messages"),
                    "{message}"
                );
            }
            event => panic!("unexpected: {event:?}"),
        }
    }
}
