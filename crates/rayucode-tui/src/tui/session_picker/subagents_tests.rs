use super::super::tests::make_session_for_presence;
use super::*;
use crate::session::SessionStatus;
use chrono::{Duration, Utc};
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};

/// A chat last used `age` minutes ago.
fn chat(id: &str, title: &str, age: i64) -> SessionInfo {
    let mut chat = make_session_for_presence(id);
    let at = Utc::now() - Duration::minutes(age);
    chat.title = title.into();
    chat.short_name = id.into();
    chat.icon = "●".into();
    chat.search_index = format!("{title} {id}").to_lowercase();
    chat.created_at = at;
    chat.last_message_time = at;
    chat.last_active_at = Some(at);
    chat
}

fn agent(id: &str, title: &str, age: i64, parent: &str) -> SessionInfo {
    let mut agent = chat(id, title, age);
    agent.is_debug = true;
    agent.parent_id = Some(parent.into());
    agent
}

/// The rows from top to bottom. Listed agents are indented.
fn rows(picker: &SessionPicker) -> Vec<String> {
    picker
        .visible_session_iter()
        .map(|chat| format!("{}{}", "  ".repeat(picker.subagent_depth(chat)), chat.title))
        .collect()
}

fn press(picker: &mut SessionPicker, key: KeyCode) {
    picker
        .handle_overlay_key(key, KeyModifiers::empty())
        .unwrap();
}

fn select(picker: &mut SessionPicker, id: &str) {
    let row = picker.find_item_index_for_session_id(id).unwrap();
    picker.list_state.select(Some(row));
}

fn search(picker: &mut SessionPicker, text: &str) {
    press(picker, KeyCode::Char('/'));
    for key in text.chars() {
        press(picker, KeyCode::Char(key));
    }
    let start = std::time::Instant::now();
    loop {
        picker.poll_transcript_search();
        if !picker.transcript_search.pending() && !picker.search_selection.holding() {
            return;
        }
        assert!(start.elapsed().as_secs() < 10, "the search did not finish");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn screen(picker: &mut SessionPicker, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    terminal
        .draw(|frame| picker.render_session_list(frame, frame.area()))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..24)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One chat with three agents, one of which has an agent of its own.
fn picker() -> SessionPicker {
    let mut crashed = agent("jaguar", "Write the docs", 6, "main");
    crashed.status = SessionStatus::Crashed { message: None };
    SessionPicker::new(vec![
        agent("snail", "Write the docs", 7, "main"),
        chat("main", "Build the shop", 3),
        crashed,
        agent("tiger", "Test the payment", 5, "main"),
        agent("kitten", "Check the totals", 4, "tiger"),
        chat("other", "Fix the login", 1),
    ])
}

#[test]
fn agents_are_listed_under_the_chat_that_started_them() {
    let mut picker = picker();
    assert_eq!(rows(&picker), ["Fix the login", "Build the shop"]);
    assert_eq!(picker.hidden_test_count, 0, "agents are not hidden");

    select(&mut picker, "main");
    assert_eq!(picker.subagent_hint(), Some("→ subagents"));
    press(&mut picker, KeyCode::Right);
    // In the order they were started.
    assert_eq!(
        rows(&picker),
        [
            "Fix the login",
            "Build the shop",
            "  Write the docs",
            "  Write the docs",
            "  Test the payment",
        ]
    );
    assert_eq!(picker.own_row_count(), 2, "the title counts chats only");
    assert_eq!(picker.subagent_hint(), Some("← hide"));

    // An agent can have agents too.
    select(&mut picker, "tiger");
    press(&mut picker, KeyCode::Right);
    assert_eq!(rows(&picker).last().unwrap(), "    Check the totals");

    // On an agent without agents the key closes the list it is in.
    select(&mut picker, "snail");
    press(&mut picker, KeyCode::Left);
    assert_eq!(rows(&picker), ["Fix the login", "Build the shop"]);
    assert_eq!(picker.selected_session().unwrap().id, "main");

    select(&mut picker, "other");
    assert_eq!(picker.subagent_hint(), None);
    press(&mut picker, KeyCode::Right);
    assert_eq!(rows(&picker), ["Fix the login", "Build the shop"]);
}

/// `/resume` opens with the cursor in the search box.
#[test]
fn the_arrows_work_while_the_empty_search_box_is_active() {
    let mut picker = picker();
    press(&mut picker, KeyCode::Char('/'));
    select(&mut picker, "main");
    assert!(screen(&mut picker, 90).contains("→ subagents"));
    press(&mut picker, KeyCode::Right);
    assert_eq!(rows(&picker).len(), 5);
    assert!(screen(&mut picker, 90).contains("← hide"));
    press(&mut picker, KeyCode::Left);
    assert_eq!(rows(&picker).len(), 2);
}

/// Without agents the arrows still switch between the list and the preview.
#[test]
fn the_arrows_keep_their_old_meaning_elsewhere() {
    let mut picker = picker();
    select(&mut picker, "other");
    press(&mut picker, KeyCode::Left);
    assert_eq!(picker.focus, PaneFocus::Preview);
    // → first comes back to the list, even on a chat with agents.
    select(&mut picker, "main");
    press(&mut picker, KeyCode::Right);
    assert_eq!(picker.focus, PaneFocus::Sessions);
    assert_eq!(rows(&picker).len(), 2);
    press(&mut picker, KeyCode::Right);
    assert_eq!(rows(&picker).len(), 5);
}

#[test]
fn a_listed_agent_can_be_opened() {
    let mut picker = picker();
    select(&mut picker, "main");
    press(&mut picker, KeyCode::Right);
    select(&mut picker, "tiger");
    let action = picker
        .handle_overlay_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();
    assert!(format!("{action:?}").contains("tiger"), "{action:?}");
}

#[test]
fn rows_tell_agents_with_the_same_task_apart() {
    let mut picker = picker();
    let closed = screen(&mut picker, 90);
    assert!(closed.contains("3 subagents ▸"), "{closed}");
    assert!(closed.contains("2 chats"), "{closed}");

    select(&mut picker, "main");
    press(&mut picker, KeyCode::Right);
    let open = screen(&mut picker, 90);
    assert!(open.contains("3 subagents ▾"), "{open}");
    assert!(open.contains("└ "), "{open}");
    assert!(open.contains("snail · closed"), "{open}");
    assert!(open.contains("jaguar · crashed"), "{open}");
    assert!(open.contains("1 subagent ▸"), "{open}");
    assert!(open.contains("← hide"), "{open}");
    // In a narrow panel the folder is cut off, not the number of agents.
    let narrow = screen(&mut picker, 32);
    assert!(narrow.contains("3 subagents ▾"), "{narrow}");
    press(&mut picker, KeyCode::Char('/'));
    let narrow = screen(&mut picker, 32);
    assert!(narrow.contains("Enter open · ← hide"), "{narrow}");
    assert!(!open.contains('🧪'), "{open}");
}

#[test]
fn a_search_finds_agents_after_the_chats() {
    let mut picker = picker();
    search(&mut picker, "the docs");
    assert_eq!(rows(&picker), ["Write the docs", "Write the docs"]);
    let found = screen(&mut picker, 90);
    assert!(found.contains("started by Build the shop"), "{found}");

    let mut picker = SessionPicker::new(vec![
        agent("snail", "payment payment payment", 1, "main"),
        chat("main", "Build the payment page", 60),
    ]);
    search(&mut picker, "payment");
    assert_eq!(picker.visible_session_iter().next().unwrap().id, "main");
}

/// Only agents with a known starter have a place in the list. The rest stays
/// reachable with the key for debug chats, and in a search.
#[test]
fn agents_of_a_deleted_chat_stay_reachable() {
    let mut fork = chat("fork", "A fork", 2);
    fork.parent_id = Some("main".into());
    let mut debug = chat("debug", "A test", 3);
    debug.is_debug = true;
    let mut picker = SessionPicker::new(vec![
        fork,
        debug,
        agent("lost", "Lost task", 4, "deleted"),
        agent("own", "Own parent", 5, "own"),
    ]);
    assert_eq!(rows(&picker), ["A fork"]);
    assert_eq!(picker.hidden_test_count, 3);
    press(&mut picker, KeyCode::Char('d'));
    assert_eq!(
        rows(&picker),
        ["A fork", "A test", "Lost task", "Own parent"]
    );
    press(&mut picker, KeyCode::Char('d'));
    search(&mut picker, "lost");
    assert_eq!(rows(&picker), ["Lost task"]);
}

#[test]
fn a_refresh_keeps_the_list_open_and_the_selection() {
    let mut picker = picker();
    select(&mut picker, "main");
    press(&mut picker, KeyCode::Right);
    select(&mut picker, "tiger");
    let mut fresh = picker.all_sessions.clone();
    fresh.push(chat("new", "New chat", 0));
    picker.reseed_grouped(Vec::new(), fresh);
    assert_eq!(rows(&picker)[0], "New chat");
    assert_eq!(rows(&picker).len(), 6);
    assert_eq!(picker.selected_session().unwrap().id, "tiger");
}

/// Two broken records that name each other must not hang the list.
#[test]
fn agents_that_started_each_other_do_not_loop() {
    let mut picker = SessionPicker::new(vec![
        agent("a", "A", 1, "b"),
        agent("b", "B", 2, "a"),
        chat("main", "Main", 3),
    ]);
    assert_eq!(rows(&picker), ["Main"]);
    search(&mut picker, "a");
    assert!(!rows(&picker).is_empty());
}

#[test]
fn agents_do_not_take_the_title_of_their_shared_todo_lane() {
    let title = |is_agent, custom: Option<&str>| {
        saved_title(
            "no-todo-list",
            is_agent,
            custom.map(Into::into),
            Some("Task".into()),
        )
    };
    assert_eq!(title(true, None).as_deref(), Some("Task"));
    assert_eq!(title(true, Some("Renamed")).as_deref(), Some("Renamed"));
    assert_eq!(title(false, None).as_deref(), Some("Task"));
}
