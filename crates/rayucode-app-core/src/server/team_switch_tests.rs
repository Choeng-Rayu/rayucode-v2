//! A window that shows the chat of an agent must not cost the main agent its team.

#![allow(clippy::await_holding_lock)]

use super::compaction_socket_tests::{Home, Server, short_grace};
use super::*;

/// Longer than a chat stays open that nobody needs.
const A_WHILE: Duration = Duration::from_millis(250);

/// Id, task, who started it, and whether it works without a window.
type Row = (String, Option<String>, Option<String>, bool);

async fn team(server: &Server) -> Vec<Row> {
    let members = server.members.read().await;
    let team = members
        .values()
        .filter(|m| m.swarm_id.as_deref() == Some("team"));
    let mut rows: Vec<Row> = team
        .map(|member| {
            (
                member.session_id.clone(),
                member.task_label.clone(),
                member.report_back_to_session_id.clone(),
                member.is_headless,
            )
        })
        .collect();
    rows.sort();
    rows
}

/// An agent of `main` that works without a window.
async fn start_agent(server: &Server, main: &str, name: &str, status: &str) -> String {
    let id = server.chat(name, 2);
    let session = crate::session::Session::load(&id).unwrap();
    let provider = server.provider();
    let registry = Registry::new(Arc::clone(&provider)).await;
    let agent = Agent::new_with_session(provider, registry, session, None);
    server
        .sessions
        .register_new(id.clone(), Arc::new(Mutex::new(agent)))
        .await
        .unwrap();
    let (event_tx, mut events) = mpsc::unbounded_channel();
    tokio::spawn(async move { while events.recv().await.is_some() {} });
    let now = Instant::now();
    let member = SwarmMember {
        session_id: id.clone(),
        event_tx,
        event_txs: HashMap::new(),
        working_dir: None,
        swarm_id: Some("team".into()),
        swarm_enabled: true,
        status: status.into(),
        detail: None,
        task_label: Some(name.into()),
        friendly_name: Some(name.into()),
        report_back_to_session_id: Some(main.into()),
        latest_completion_report: None,
        role: "agent".into(),
        joined_at: now,
        last_status_change: now,
        is_headless: true,
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: Default::default(),
    };
    server.members.write().await.insert(id.clone(), member);
    id
}

async fn set_status(server: &Server, agent: &str, status: &str) {
    let mut members = server.members.write().await;
    members.get_mut(agent).unwrap().status = status.into();
}

/// A window with a main agent that has two agents: one works, one is done.
async fn open_team(server: &Server) -> (super::compaction_socket_tests::Window, [String; 3]) {
    let main = server.chat("main", 2);
    let window = server.window(&main).await;
    let mut members = server.members.write().await;
    members.get_mut(&main).unwrap().swarm_id = Some("team".into());
    drop(members);
    let done = start_agent(server, &main, "Login page", "ready").await;
    let works = start_agent(server, &main, "Cart", "running").await;
    (window, [main, done, works])
}

#[tokio::test]
async fn a_team_survives_a_look_at_the_chat_of_an_agent() {
    let _lock = crate::storage::lock_test_env();
    let _grace = short_grace();
    let home = Home::new();
    let server = Server::new(&home, Ok("unused"));
    let (mut window, [main, done, works]) = open_team(&server).await;
    let before = team(&server).await;
    assert_eq!(before.len(), 3);

    for agent in [&done, &works] {
        window.show(agent).await;
        assert_eq!(
            team(&server).await,
            before,
            "while the window shows {agent}"
        );
        // The agents may all be done while the user still reads.
        set_status(&server, &works, "ready").await;
        tokio::time::sleep(A_WHILE).await;
        assert_eq!(team(&server).await, before);
        assert!(server.is_open(&main).await);

        window.show(&main).await;
        tokio::time::sleep(A_WHILE).await;
        assert_eq!(team(&server).await, before, "back from {agent}");
        assert!(server.sessions.read().await.contains_key(agent.as_str()));
        set_status(&server, &works, "running").await;
    }

    // From one agent to the next one, and the way Desktop and VS Code do it.
    window.show(&done).await;
    window.show(&works).await;
    window.attach(&done).await;
    window.attach(&main).await;
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(team(&server).await, before);
}

#[tokio::test]
async fn a_main_agent_closes_when_its_agents_are_done_and_nobody_looks() {
    let _lock = crate::storage::lock_test_env();
    let _grace = short_grace();
    let home = Home::new();
    let server = Server::new(&home, Ok("unused"));
    let (mut window, [main, _, works]) = open_team(&server).await;
    let other = server.chat("other", 2);

    window.show(&other).await;
    tokio::time::sleep(A_WHILE).await;
    assert!(server.is_open(&main).await, "an agent still reports to it");
    set_status(&server, &works, "ready").await;
    server.closes(&main).await;
    assert!(server.is_open(&other).await);

    // Without agents a chat closes at once, as before.
    let last = server.chat("last", 2);
    window.show(&last).await;
    assert!(!server.is_open(&other).await);
}
