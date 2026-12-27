//! Posts, agents and graph on the screen, and moving around in them.

use super::*;
use rayucode_tui_render::swarm_board::{AgentState, BoardCursor};

fn talk(app: &mut App) {
    posts(
        app,
        true,
        vec![
            post(1, 0, &[1], "Build the login page"),
            post(
                2,
                1,
                &[2],
                "The user is in **session.user**.\n\nIt can be empty.",
            ),
            post(3, 0, &[1, 2, 3, 4], "Prices are whole cents"),
        ],
    );
}

fn cursor(app: &App) -> Option<Item> {
    app.activity_dashboard.board.cursor.clone()
}

#[test]
fn alt_n_opens_the_board_only_with_agents() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.toggle_swarm_board();
    assert_eq!(app.activity_dashboard.active_tab, ActivityTab::All);
    app.toggle_swarm_board();
    assert!(!app.activity_dashboard.open);

    // Other chats of the same project are no agents.
    app.remote_session_id = Some(MAIN.into());
    let mut others = team()[..2].to_vec();
    others[1].report_back_to_session_id = None;
    set_team(&mut app, others);
    app.toggle_swarm_board();
    assert_eq!(app.activity_dashboard.active_tab, ActivityTab::All);

    let mut app = team_app();
    app.toggle_swarm_board();
    assert!(board_open(&app));
    app.toggle_swarm_board();
    // The agents are gone, but there is still something to read.
    set_team(&mut app, team()[..1].to_vec());
    app.toggle_swarm_board();
    assert!(board_open(&app));
    app.close_activity_dashboard();

    assert!(handle_activity_dashboard_command(&mut app, "/board"));
    assert!(board_open(&app));
    assert!(handle_activity_dashboard_command(&mut app, "/board now"));
    let last = app.display_messages().last().unwrap();
    assert_eq!(last.content, "Usage: /board");
    assert!(!handle_activity_dashboard_command(&mut app, "/boards"));
}

#[test]
fn the_line_under_the_chat_says_it_in_words() {
    let mut app = team_app();
    let line = |app: &App, width| -> String {
        use rayucode_tui_render::agent_activity::render_activity_footer_badge_tiers_with_focus;
        let summary = app.footer_summary();
        let tiers = render_activity_footer_badge_tiers_with_focus(&summary, false, false, width);
        let widest = tiers.first().into_iter().flatten();
        widest.map(|span| span.content.as_ref()).collect()
    };
    assert_eq!(line(&app, 120), "4 agents: 3 working, 1 done · Alt+N board");
    // Counting the plan needs no open dashboard, only its last news.
    snapshot(&mut app, |s| s.plan_proposals = vec![plan(3, &["x"])]);
    assert_eq!(
        line(&app, 120),
        "4 agents: 2 working, 1 needs you, 1 done · Alt+N board"
    );
    assert_eq!(line(&app, 30), "4 agents, 1 needs you · Alt+N");
    set_team(&mut app, team()[..1].to_vec());
    app.activity_dashboard.snapshot = None;
    assert!(!line(&app, 120).contains("agents:"));
}

#[test]
fn posts_have_names_and_the_chosen_one_is_read() {
    let mut app = team_app();
    app.toggle_swarm_board();
    talk(&mut app);
    let shown = words_on_screen(&app);
    assert!(
        shown.contains("Main agent → Login page Build the login page"),
        "{shown}"
    );
    assert!(
        shown.contains("Login page → Cart The user is in session.user."),
        "{shown}"
    );
    assert!(shown.contains("▸ #3"), "the newest one is chosen: {shown}");
    assert!(
        shown.contains("─ #3 Main agent → Login page, Cart +2"),
        "{shown}"
    );
    assert_eq!(cursor(&app), None);

    press(&mut app, KeyCode::Up);
    assert_eq!(cursor(&app), Some(Item::Post(2)));
    let shown = screen(&app);
    assert!(shown.contains("─ #2 Login page → Cart"), "{shown}");
    assert!(shown.contains("  The user is in session.user."), "{shown}");
    assert!(shown.contains("  It can be empty."), "{shown}");
    assert!(shown.contains(" paused ─"), "{shown}");

    // News do not move what is read.
    posts(&mut app, false, vec![post(4, 2, &[0], "The cart is done")]);
    assert_eq!(cursor(&app), Some(Item::Post(2)));
    assert!(screen(&app).contains("#4"));
    keys(&mut app, "f");
    assert_eq!(cursor(&app), None);
    assert!(screen(&app).contains("─ #4 Cart → Main agent"));
    keys(&mut app, "g");
    assert_eq!(cursor(&app), Some(Item::Post(1)));
    keys(&mut app, "G");
    assert_eq!(cursor(&app), None, "at the end it goes along again");
}

#[test]
fn new_posts_are_added_and_changed_ones_replaced() {
    let mut app = team_app();
    talk(&mut app);
    let numbers = |app: &App| -> Vec<u64> {
        let posts = app.activity_dashboard.board.posts.items().iter();
        posts.map(|post| post.number).collect()
    };
    posts(
        &mut app,
        false,
        vec![post(5, 1, &[0], "five"), post(2, 1, &[2, 3], "two")],
    );
    assert_eq!(numbers(&app), [1, 2, 3, 5]);
    assert_eq!(
        app.activity_dashboard.board.posts.get(2).unwrap().to.len(),
        2
    );
    posts(&mut app, true, vec![post(9, 1, &[0], "nine")]);
    assert_eq!(numbers(&app), [9], "a complete list replaces the old one");
    let many = (1..=1200)
        .map(|number| post(number, 1, &[0], "x"))
        .collect();
    posts(&mut app, true, many);
    assert_eq!(numbers(&app).len(), 1000);
    assert_eq!(numbers(&app)[999], 1200);
}

#[test]
fn a_filter_finds_text_and_agents() {
    let mut app = team_app();
    app.toggle_swarm_board();
    talk(&mut app);
    keys(&mut app, "/");
    let typed = |app: &mut App, text: &str| {
        for ch in text.chars() {
            press(app, KeyCode::Char(ch));
        }
        press(app, KeyCode::Enter);
    };
    typed(&mut app, "CENTS");
    assert_eq!(app.board().posts, [3]);
    assert!(screen(&app).contains("Posts · 1 of 3"));
    press(&mut app, KeyCode::Esc);
    assert!(app.activity_dashboard.open, "Esc clears the filter first");
    assert_eq!(app.board().posts, [1, 2, 3]);
    for (filter, found) in [("cart", vec![2, 3]), ("#1", vec![1]), ("nobody", vec![])] {
        app.activity_dashboard.filter_query = filter.into();
        assert_eq!(app.board().posts, found, "{filter}");
        screen(&app);
    }
    // The other parts filter agents, by task or by animal.
    app.open_dashboard_tab(ActivityTab::Agents);
    for (filter, found) in [("TESTS", id(3)), ("tiger", id(2))] {
        app.activity_dashboard.filter_query = filter.into();
        let board = app.board();
        assert_eq!(app.agent_ids(&board), [found]);
    }
}

#[test]
fn what_the_user_writes_is_theirs_on_the_board() {
    let mut app = team_app();
    app.toggle_swarm_board();
    talk(&mut app);
    // The newest post is from this chat to everyone. The other end is meant.
    press(&mut app, KeyCode::Up);
    keys(&mut app, "m");
    assert!(screen(&app).contains(" To Login page: █"));
    keys(&mut app, "Use red");
    press(&mut app, KeyCode::Enter);
    let message = sent(&mut app).remove(0);
    let DashboardRemoteAction::CommMessage {
        to_session,
        message,
        ..
    } = message
    else {
        panic!("{message:?}");
    };
    assert_eq!((to_session, message.as_str()), (id(1), "Use red"));
    posts(&mut app, false, vec![post(4, 0, &[1], "Use red")]);
    keys(&mut app, "f");
    let shown = screen(&app);
    assert!(shown.contains("You → Login page"), "{shown}");
}

#[test]
fn each_agent_has_a_row_with_its_live_view() {
    let mut app = team_app();
    let mut members = team();
    for member in &mut members {
        member.runtime.model = Some("gpt-6.3-astra".into());
    }
    members[1].todo_progress = Some((1, 3));
    members[1].runtime.live_status = Some(SwarmLiveStatus {
        phase: "running_tool".into(),
        tool_name: Some("read".into()),
        tool_target: Some("README.md".into()),
        step_ms: Some(11_000),
        ..Default::default()
    });
    members[1].output_tail = Some("I look at the project.".into());
    members[3].runtime.model = Some("another-model".into());
    set_team(&mut app, members.clone());
    app.toggle_swarm_board();
    app.activity_dashboard.pending_actions.clear();
    keys(&mut app, "2");
    let peeked = app.activity_dashboard.pending_actions.clone();
    let target = PeekTarget::Session { session_id: id(1) };
    assert!(
        peeked.contains(&DashboardRemoteAction::Peek(Some(target))),
        "{peeked:?}"
    );
    let shown = screen(&app);
    assert!(shown.contains("○ Main agent"), "{shown}");
    assert!(shown.contains("waits for 3 agents"), "{shown}");
    assert!(shown.contains("▸ ● Login page"), "{shown}");
    assert!(shown.contains("reading README.md  11s"), "{shown}");
    assert!(shown.contains("1/3"), "{shown}");
    assert!(shown.contains("  I look at the project."), "{shown}");
    assert!(
        !shown.contains("all use"),
        "they use different models: {shown}"
    );
    members[3].runtime.model = members[1].runtime.model.clone();
    members[1].runtime.effort = Some("low".into());
    set_team(&mut app, members);
    assert!(
        screen(&app).contains("all use GPT-6.3 Astra ─"),
        "{}",
        screen(&app)
    );

    press(&mut app, KeyCode::Enter);
    let shown = screen(&app);
    assert!(
        !shown.contains("● Cart") && shown.contains("─ Live · Login page"),
        "{shown}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app).contains("● Cart"));
    press(&mut app, KeyCode::Down);
    assert!(screen(&app).contains("─ Live · Cart"));
    keys(&mut app, "x");
    assert_eq!(
        app.activity_dashboard.inline_action,
        Some(DashboardInlineAction::ConfirmStop {
            target: DashboardStopTarget::SwarmWorker { session_id: id(2) },
            label: "Cart".into(),
        })
    );
    keys(&mut app, "ng");
    keys(&mut app, "x");
    assert_eq!(
        notice(&app),
        "The main agent can only be stopped in its chat"
    );
}

#[test]
fn the_graph_knows_who_waits_for_whom() {
    let mut app = team_app();
    let mut tasks = plan(1, &["Login", "Cart", "Checkout. It comes last."]).items;
    tasks[0].assigned_to = Some(id(1));
    tasks[1].assigned_to = Some(id(2));
    tasks[1].blocked_by = vec!["t0".into()];
    tasks[2].blocked_by = vec!["t0".into(), "t1".into()];
    app.swarm_plan_items = tasks;
    app.toggle_swarm_board();
    keys(&mut app, "3");
    snapshot(&mut app, |snapshot| {
        snapshot.background_tasks = vec![BackgroundTaskActivityItem {
            task_id: "w".into(),
            tool_name: "swarm".into(),
            session_id: id(4),
            status: "running".into(),
            is_watcher: true,
            waiting_for: vec![id(3)],
            display_name: None,
            owner_label: None,
            elapsed_secs: 3,
            progress_percent: None,
            progress_label: None,
            stalled: false,
            exit_code: None,
        }];
    });
    let graph = app.board_graph(&app.board());
    let waits: Vec<&[usize]> = graph.nodes.iter().map(|n| n.waits_for.as_slice()).collect();
    assert_eq!(waits, [&[][..], &[], &[1], &[], &[3], &[1, 2]]);
    let planned = &graph.nodes[5];
    assert_eq!(
        (planned.name.as_str(), planned.state),
        ("Checkout", AgentState::Planned)
    );
    assert_eq!(planned.activity, "starts after Login page and Cart");
    assert_eq!(graph.nodes[4].activity, "waits for Tests");
    assert_eq!(graph.nodes[4].step_time, "3s");
    assert_eq!(graph.nodes[4].state, AgentState::Waiting);
    assert_eq!(graph.nodes[0].activity, "waits for 3 agents");
    let shown = screen(&app);
    assert!(shown.contains("┄┄ waits for ─"), "{shown}");
    // A planned task has no chat yet.
    keys(&mut app, "Go");
    assert_eq!(
        notice(&app),
        "Choose an agent under Agents to open its chat"
    );
    // When the first one is done, nobody waits for it.
    app.swarm_plan_items[0].status = "completed".into();
    let graph = app.board_graph(&app.board());
    assert!(graph.nodes[2].waits_for.is_empty());
}

#[test]
fn clicks_and_the_wheel_work() {
    let mut app = team_app();
    app.toggle_swarm_board();
    talk(&mut app);
    ask(&mut app, 1, "q1");
    ask(&mut app, 2, "q2");
    screen(&app);
    let layout = || {
        view::lock(&app.activity_dashboard.board.frame)
            .layout
            .clone()
    };
    let layout = layout();
    let second = layout.needs.iter().find(|(_, need)| *need == 1).unwrap().0;
    click(&mut app, second);
    assert_eq!(cursor(&app), Some(Item::Need(asks("q2"))));
    assert_eq!(app.board().marked, 1);
    assert!(screen(&app).contains("─ Cart wants to run a command"));

    click(
        &mut app,
        Rect {
            height: 1,
            ..layout.list
        },
    );
    assert_eq!(cursor(&app), Some(Item::Post(1)));
    assert_eq!(
        app.board().marked,
        1,
        "the answer keys stay where they were"
    );
    let wheel = |app: &mut App, kind, area: Rect| {
        app.handle_activity_dashboard_mouse(MouseEvent {
            kind,
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        });
    };
    wheel(&mut app, MouseEventKind::ScrollDown, layout.list);
    assert_eq!(cursor(&app), Some(Item::Post(2)));

    let graph = layout
        .tabs
        .iter()
        .find(|(_, tab)| *tab == ActivityTab::Graph);
    click(&mut app, graph.unwrap().0);
    assert_eq!(app.activity_dashboard.active_tab, ActivityTab::Graph);
    screen(&app);
    let nodes = view::lock(&app.activity_dashboard.board.frame)
        .layout
        .nodes
        .clone();
    click(&mut app, nodes[3].0);
    assert_eq!(app.activity_dashboard.board.agent, Some(id(3)));

    // From the lists a click leads back.
    let all = layout.tabs.iter().find(|(_, tab)| *tab == ActivityTab::All);
    click(&mut app, all.unwrap().0);
    app.permission_dialog = None;
    assert_eq!(app.activity_dashboard.active_tab, ActivityTab::All);
    let shown = screen(&app);
    let row = shown
        .lines()
        .position(|line| line.contains("1 Board"))
        .unwrap();
    click(&mut app, Rect::new(0, row as u16, 9, 1));
    assert!(board_open(&app));
}

#[test]
fn keys_work_with_a_khmer_keyboard_and_text_stays_khmer() {
    let mut app = team_app();
    app.toggle_swarm_board();
    talk(&mut app);
    keys(&mut app, "២");
    assert_eq!(app.activity_dashboard.active_tab, ActivityTab::Agents);
    keys(&mut app, "១ងម");
    assert_eq!(cursor(&app), Some(Item::Post(1)));
    keys(&mut app, "យក្");
    let Some(DashboardInlineAction::DmInput { buffer, .. }) = &app.activity_dashboard.inline_action
    else {
        panic!("m writes to an agent");
    };
    assert_eq!(buffer, "យក្");
    press(&mut app, KeyCode::Esc);
    // Nothing of the lists behind the board happens with other keys.
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        for key in ['a', 'y', 'x', 'm', 'r', '4'] {
            app.handle_activity_dashboard_key(KeyCode::Char(key), modifiers);
        }
    }
    assert!(app.activity_dashboard.inline_action.is_none() && board_open(&app));
    assert_eq!(sent(&mut app), []);
}

#[test]
fn news_go_away_again() {
    let mut app = team_app();
    app.toggle_swarm_board();
    keys(&mut app, "y");
    assert!(screen(&app).contains("─ Nothing waits for an answer ─"));
    let later = |app: &App| {
        let frame = &app.activity_dashboard.board.frame;
        if let Some((_, since)) = &mut view::lock(frame).notice {
            *since = Instant::now() - Duration::from_secs(20);
        }
    };
    later(&app);
    assert!(!screen(&app).contains("Nothing waits"));
    keys(&mut app, "y");
    assert!(
        screen(&app).contains("─ Nothing waits for an answer ─"),
        "said again"
    );
}

#[test]
fn a_filter_keeps_the_live_view() {
    let mut app = team_app();
    app.toggle_swarm_board();
    keys(&mut app, "2");
    keys(&mut app, "/cart");
    let pending = app.activity_dashboard.peek_pending_target.clone();
    assert_eq!(pending, Some(PeekTarget::Session { session_id: id(2) }));
}

#[test]
fn a_long_text_scrolls_and_can_fill_the_board() {
    let mut app = team_app();
    app.toggle_swarm_board();
    let text: Vec<String> = (1..=80).map(|line| format!("- line {line}")).collect();
    posts(&mut app, true, vec![post(1, 1, &[0], &text.join("\n"))]);
    assert!(screen(&app).contains("line 1\n"));
    press(&mut app, KeyCode::PageDown);
    let shown = screen(&app);
    assert!(
        !shown.contains("• line 1\n") && shown.contains("of 80"),
        "{shown}"
    );
    keys(&mut app, &" ".repeat(20));
    assert!(screen(&app).contains("• line 80"));
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app);
    assert!(
        shown.contains("• line 1\n") && !shown.contains("─ Posts"),
        "{shown}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app).contains("─ Posts") && app.activity_dashboard.open);
    press(&mut app, KeyCode::Esc);
    assert!(!app.activity_dashboard.open);
}

#[test]
fn another_chat_starts_with_an_empty_board() {
    let mut app = team_app();
    app.toggle_swarm_board();
    talk(&mut app);
    keys(&mut app, "g");
    press(&mut app, KeyCode::Esc);
    app.activity_dashboard.pending_actions.clear();
    app.remote_swarm_members.clear();
    app.reset_activity_dashboard_for_session_change();
    let board = &app.activity_dashboard.board;
    assert!(board.posts.items().is_empty() && board.cursor.is_none());

    // It may be the chat of an agent: the line under it asks once.
    let ask = DashboardRemoteAction::GetSnapshot {
        session_id: Some(MAIN.into()),
    };
    assert_eq!(app.activity_dashboard.pending_actions, [ask]);
    assert_eq!(app.footer_summary().swarm, None);
    let members = team();
    snapshot(&mut app, |snapshot| snapshot.my_swarm_members = members);
    assert_eq!(app.footer_summary().swarm.unwrap().agents(), 4);
    // Back again before anything else was heard.
    app.activity_dashboard.pending_actions.clear();
    app.reset_activity_dashboard_for_session_change();
    assert_eq!(app.activity_dashboard.pending_actions.len(), 1);
    // Later news count more, also when all agents are gone.
    let members = team();
    snapshot(&mut app, |snapshot| snapshot.my_swarm_members = members);
    set_team(&mut app, team()[..1].to_vec());
    assert_eq!(app.footer_summary().swarm, None);
    app.reset_activity_dashboard_for_session_change();
    app.activity_dashboard.pending_actions.clear();
    app.reset_activity_dashboard_for_session_change();
    assert!(
        app.activity_dashboard.pending_actions.is_empty(),
        "nobody to ask for"
    );

    talk(&mut app);
    app.reset_activity_dashboard_on_disconnect();
    assert!(app.activity_dashboard.board.posts.items().is_empty());
    assert!(!app.activity_dashboard.open);
}

#[test]
fn khmer_names_and_texts_stay_in_their_columns() {
    let mut app = team_app();
    let mut members = team();
    members[1].task_label = Some("ទំព័រជំនួយ".into());
    set_team(&mut app, members);
    app.toggle_swarm_board();
    let text = "ខ្ញុំសរសេរទំព័រជំនួយជាភាសាខ្មែរ និងភាសាអង់គ្លេស។ ".repeat(6);
    posts(
        &mut app,
        true,
        vec![post(1, 1, &[0], &text), post(2, 0, &[2], "Good")],
    );
    for tab in ["1", "2", "3"] {
        keys(&mut app, tab);
        for (width, height) in [(80, 24), (120, 40), (200, 60)] {
            for row in screen_of(&app, width, height) {
                assert!(row.chars().count() <= usize::from(width) * 2, "{row}");
            }
        }
    }
    let frame = app.board_frame();
    assert!(format!("{frame:?}").contains("Graph"));
}

#[test]
fn a_big_team_is_drawn_at_every_size() {
    let mut members = team();
    for number in 5..=32 {
        members.push(agent(number, &format!("Part {number}"), "running"));
    }
    let mut app = team_app();
    set_team(&mut app, members);
    for number in 5..15 {
        ask(&mut app, number, &format!("q{number}"));
    }
    app.toggle_swarm_board();
    let many = (1..=300).map(|n| post(n, n as usize % 30, &[1, 2], "**Text** to read"));
    posts(&mut app, true, many.collect());
    for tab in ["1", "2", "3"] {
        keys(&mut app, tab);
        for (width, height) in [(20, 5), (40, 12), (80, 24), (120, 40), (200, 60)] {
            screen_of(&app, width, height);
        }
        keys(&mut app, "jjkG");
        screen(&app);
    }
    let board = app.board();
    assert_eq!(app.agent_ids(&board).len(), 33);
    assert_eq!(board.needs.len(), 10);
}

#[test]
fn the_cursor_starts_at_the_first_agent_and_not_at_this_chat() {
    let mut app = team_app();
    let ids = app.agent_ids(&app.board());
    assert_eq!(app.chosen_agent(&ids), Some(1));
    assert_eq!(app.chosen_agent(&ids[..1]), Some(0));
    assert_eq!(app.chosen_agent(&[]), None);
    app.activity_dashboard.board.agent = Some(id(4));
    assert_eq!(app.chosen_agent(&ids), Some(4));
    app.activity_dashboard.board.agent = Some("gone".into());
    assert_eq!(app.chosen_agent(&ids), Some(1));
    assert_ne!(BoardCursor::Agent(1), BoardCursor::Nothing);
}
