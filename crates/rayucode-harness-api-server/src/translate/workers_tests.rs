use super::*;
use rayucode_base::message::{ContentBlock, Role};
use rayucode_base::session::Session;
use rayucode_harness_api::ApiEvent;
use serde_json::json;
use std::ffi::OsString;
use std::time::{Duration, SystemTime};

/// Real records, written by the engine's own code.
struct Home {
    dir: tempfile::TempDir,
    previous: [(&'static str, Option<OsString>); 2],
    _lock: MutexGuard<'static, ()>,
}

impl Home {
    fn new() -> Self {
        let lock = crate::translate::rayu_home_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let previous = ["RAYU_HOME", "RAYU_RUNTIME_DIR"].map(|name| {
            let value = std::env::var_os(name);
            // SAFETY: tests that change these variables share the lock.
            unsafe { std::env::set_var(name, dir.path()) };
            (name, value)
        });
        Self {
            dir,
            previous,
            _lock: lock,
        }
    }

    /// Save a chat that was used `age` minutes ago.
    fn chat(&self, name: &str, title: &str, age: u64, edit: impl FnOnce(&mut Session)) -> String {
        let id = format!("session_{name}_1798200000000_00000000000000aa");
        let mut session = Session::create_with_id(id.clone(), None, Some(title.into()));
        session.set_debug(false);
        session.record_env_snapshot(
            serde_json::from_value(json!({
                "captured_at": session.created_at, "reason": "create", "session_id": id,
                "working_dir": null, "provider": "p", "model": "m", "os": "o", "arch": "a",
                "pid": 1, "is_selfdev": false, "is_debug": false, "is_canary": false,
                "testing_build": null, "working_git": null,
            }))
            .unwrap(),
        );
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "Do it. \"is_debug\":true,\"saved\":false".into(),
                cache_control: None,
            }],
        );
        edit(&mut session);
        session.mark_closed();
        let used = session.created_at - Duration::from_secs(age * 60);
        session.updated_at = used;
        session.last_active_at = Some(used);
        session.save().unwrap();
        let record = self.dir.path().join(format!("sessions/{id}.json"));
        std::fs::File::open(record)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age * 60))
            .unwrap();
        id
    }

    fn agent(&self, name: &str, task: &str, age: u64, parent: &str) -> String {
        self.chat(name, task, age, |session| {
            session.parent_id = Some(parent.into());
            session.set_debug(true);
        })
    }

    fn list(&self, limit: Option<usize>) -> Vec<SessionInfo> {
        let mut request = json!({"id": 1, "req": "list_sessions"});
        if let Some(limit) = limit {
            request["limit"] = json!(limit);
        }
        let out = BridgeState::default().api_request_to_legacy(&request);
        match &out[0] {
            super::super::Outbound::Reply(frame) => match &frame.event {
                ApiEvent::Sessions { sessions } => sessions.clone(),
                other => panic!("unexpected: {other:?}"),
            },
            _ => panic!("expected a reply"),
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for (name, value) in &self.previous {
            // SAFETY: the lock is still held.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

fn find<'a>(sessions: &'a [SessionInfo], id: &str) -> &'a SessionInfo {
    sessions
        .iter()
        .find(|session| session.session_id == id)
        .unwrap_or_else(|| panic!("{id} is not listed"))
}

/// No swarm state is left on disk here, as after a finished swarm.
#[test]
fn agents_keep_their_parent_task_and_status_after_the_swarm() {
    let home = Home::new();
    let main = home.chat("main", "Build the shop", 5, |_| {});
    let docs = home.agent("snail", "Write the docs", 4, &main);
    let more_docs = home.agent("jaguar", "Write the docs", 3, &main);
    let tests = home.chat("tiger", "Test the payment", 2, |session| {
        session.parent_id = Some(main.clone());
        session.set_debug(true);
        session.rename_title(Some("Payment tests".into()));
    });
    let nested = home.agent("kitten", "Check the totals", 1, &tests);
    let fork = home.chat("fox", "Try another way", 6, |session| {
        session.parent_id = Some(main.clone());
    });
    let debug = home.chat("owl", "A test chat", 7, |session| session.set_debug(true));

    let sessions = home.list(Some(200));
    assert_eq!(sessions.len(), 7);
    for (id, parent, label) in [
        (&docs, &main, "Write the docs · snail"),
        (&more_docs, &main, "Write the docs · jaguar"),
        (&tests, &main, "Payment tests"),
        (&nested, &tests, "Check the totals"),
    ] {
        let agent = find(&sessions, id);
        assert_eq!(agent.parent_session_id.as_ref(), Some(parent));
        assert_eq!(agent.agent_label.as_deref(), Some(label));
        assert_eq!(agent.swarm_status.as_deref(), Some("closed"));
    }
    assert_eq!(
        find(&sessions, &docs).title.as_deref(),
        Some("Write the docs")
    );
    for id in [&main, &fork, &debug] {
        let chat = find(&sessions, id);
        assert_eq!(chat.parent_session_id, None, "{id}");
        assert_eq!(chat.agent_label, None, "{id}");
        assert_eq!(chat.swarm_status, None, "{id}");
    }
    // The same without a limit, where the list comes from the folder.
    assert_eq!(
        find(&home.list(None), &nested).parent_session_id.as_ref(),
        Some(&tests)
    );
}

/// 250 agents were enough to push every chat out of the 200 newest ones.
#[test]
fn a_burst_of_agents_does_not_push_chats_out_of_the_list() {
    let home = Home::new();
    let main = home.chat("main", "Build the shop", 900, |_| {});
    let older = home.chat("older", "Fix the login", 901, |_| {});
    for index in 0..25 {
        home.agent(&format!("agent{index}"), "Task", index, &main);
    }
    let sessions = home.list(Some(10));
    find(&sessions, &main);
    find(&sessions, &older);
    let agents: Vec<_> = sessions
        .iter()
        .filter(|session| session.parent_session_id.is_some())
        .collect();
    assert_eq!(agents.len(), 10, "as many agents as chats, the newest ones");
    assert!(agents.iter().any(|a| a.session_id.contains("agent0_")));
    assert!(!agents.iter().any(|a| a.session_id.contains("agent24_")));

    // A large swarm leaves room for the older agents of another chat.
    let first = home.agent("first", "Task", 902, &older);
    let second = home.agent("second", "Task", 903, &older);
    home.chat("oldest", "Old chat", 904, |_| {});
    let sessions = home.list(Some(10));
    find(&sessions, &first);
    find(&sessions, &second);

    // Chats are still limited.
    for index in 0..12 {
        home.chat(&format!("chat{index}"), "Chat", index, |_| {});
    }
    let chats = home
        .list(Some(10))
        .into_iter()
        .filter(|session| session.parent_session_id.is_none())
        .count();
    assert_eq!(chats, 10);
}

#[test]
fn the_end_of_a_record_is_read_without_mixing_up_similar_fields() {
    let read = |text: &str| Trailer::parse(text.as_bytes());
    let agent = read(
        r#""messages":[{"text":"\"is_debug\":false"}],"status":{"Crashed":{"message":"lost"}},"last_pid":1,"is_debug":true,"saved":false,"env_snapshots":[{"is_debug":false}]}"#,
    )
    .unwrap();
    assert!(agent.is_debug);
    assert_eq!(agent.status.display(), "crashed");
    let chat = read(r#""status":"Closed","is_debug":false,"saved":true}"#).unwrap();
    assert!(!chat.is_debug);
    assert_eq!(chat.status.display(), "closed");
    assert!(read(r#"{"id":"half-written"#).is_none());
}
