//! What waits for the user, and the keys that answer it.

use super::*;

fn answers(app: &mut App) -> Vec<(String, PermissionDecision)> {
    let answers = sent(app).into_iter().filter_map(|action| match action {
        DashboardRemoteAction::Board(BoardRequest::AnswerPermission { prompt, decision }) => {
            Some((prompt.request_id, decision))
        }
        _ => None,
    });
    answers.collect()
}

#[test]
fn one_key_answers_the_question_of_an_agent() {
    use PermissionDecision::{Allow, AllowAlways, Deny};
    for (key, decision, words) in [
        ('y', Allow, "Allowed once: Login page"),
        ('a', AllowAlways, "Allowed for this session: Login page"),
        ('n', Deny, "Denied: Login page"),
    ] {
        let mut app = team_app();
        ask(&mut app, 1, "q1");
        ask(&mut app, 2, "q2");
        app.toggle_swarm_board();
        read(&mut app);
        let before = screen(&app);
        assert!(
            before.contains("▸ ◆ Login page wants to run a command"),
            "{before}"
        );
        assert!(before.contains("y allow once   a allow for this session   n deny"));
        assert!(
            before.contains("4 agents: 1 working, 2 need you, 1 done"),
            "{before}"
        );

        keys(&mut app, &key.to_string());
        assert_eq!(answers(&mut app), [("q1".to_string(), decision)]);
        assert_eq!(waiting(&app), [asks("q2")]);
        let after = screen(&app);
        assert!(after.contains(words), "{after}");
        assert!(after.contains("▸ ◆ Cart wants to run a command"), "{after}");
    }
}

#[test]
fn questions_of_agents_outlive_the_turn_of_the_main_agent() {
    let mut app = team_app();
    app.is_processing = true;
    app.current_message_id = Some(5);
    ask(&mut app, 0, "own");
    ask(&mut app, 1, "q1");
    ask(&mut app, 2, "q2");
    event(&mut app, ServerEvent::Done { id: 5 });
    assert_eq!(waiting(&app), [asks("q1"), asks("q2")]);
    assert!(app.permission_dialog.is_some(), "the chat still shows them");

    // An agent that was stopped needs no answer any more. A question that just
    // came is newer than what is known about its agent.
    let mut members = team();
    members[1].status = "stopped".into();
    set_team(&mut app, members.clone());
    assert_eq!(waiting(&app), [asks("q1"), asks("q2")]);
    let dialog = app.permission_dialog.as_mut().unwrap();
    dialog.active.asked_at = Instant::now() - Duration::from_secs(5);
    set_team(&mut app, members);
    assert_eq!(waiting(&app), [asks("q2")]);
    // Helpers inside of an agent are in no list. Their questions stay.
    let dialog = app.permission_dialog.as_mut().unwrap();
    dialog.active.asked_at = Instant::now() - Duration::from_secs(5);
    dialog.active.agent = Some("session_helper".into());
    set_team(&mut app, team());
    assert_eq!(waiting(&app), [asks("q2")]);
    event(&mut app, ServerEvent::Interrupted);
    assert_eq!(waiting(&app), [asks("q2")]);
}

#[test]
fn a_key_never_answers_what_nobody_has_read() {
    let mut app = team_app();
    ask(&mut app, 1, "q1");
    ask(&mut app, 2, "q2");
    app.toggle_swarm_board();
    keys(&mut app, "y");
    assert_eq!(answers(&mut app), [], "it was not on the screen yet");

    read(&mut app);
    keys(&mut app, "yyyy");
    assert_eq!(answers(&mut app).len(), 1, "the key is held down");
    screen(&app);
    std::thread::sleep(Duration::from_millis(170));
    keys(&mut app, "y");
    assert_eq!(answers(&mut app), [], "the next question is new");

    // Who chooses it has seen it.
    ask(&mut app, 3, "q3");
    app.activity_dashboard.board.answer_key_at = None;
    press(&mut app, KeyCode::Right);
    keys(&mut app, "n");
    assert_eq!(
        answers(&mut app),
        [("q3".to_string(), PermissionDecision::Deny)]
    );
    assert_eq!(waiting(&app), [asks("q2")]);
}

#[test]
fn a_refused_answer_brings_the_question_back() {
    let mut app = team_app();
    ask(&mut app, 1, "q1");
    app.toggle_swarm_board();
    let answer = |app: &mut App, request: u64| {
        read(app);
        keys(app, "y");
        let sent = sent(app).remove(0);
        let DashboardRemoteAction::Board(BoardRequest::AnswerPermission { prompt, .. }) = sent
        else {
            panic!("{sent:?}");
        };
        let answers = &mut app.activity_dashboard.board.answers;
        answers.insert(request, *prompt);
        assert_eq!(waiting(app), []);
    };
    let refuse = |app: &mut App, id: u64, message: &str| {
        let error = ServerEvent::Error {
            id,
            message: message.into(),
            retry_after_secs: None,
        };
        event(app, error);
    };
    answer(&mut app, 70);
    refuse(&mut app, 70, "The connection was lost");
    assert_eq!(waiting(&app), [asks("q1")]);
    assert_eq!(notice(&app), "Not answered: The connection was lost");

    answer(&mut app, 71);
    refuse(&mut app, 71, "Unknown or closed permission request");
    assert_eq!(waiting(&app), []);
    assert_eq!(notice(&app), "That question was over already");

    ask(&mut app, 1, "q2");
    answer(&mut app, 72);
    event(&mut app, ServerEvent::Ack { id: 72 });
    assert!(app.activity_dashboard.board.answers.is_empty());
    assert_eq!(waiting(&app), []);
}

#[test]
fn what_an_agent_wants_is_shown_before_the_answer() {
    let mut app = team_app();
    app.toggle_swarm_board();
    let mut show = |tool: &str, risk: &str, input: serde_json::Value| {
        app.permission_dialog = None;
        let request = ServerEvent::PermissionRequest {
            session_id: MAIN.into(),
            request_id: "q".into(),
            tool_name: tool.into(),
            description: "Worker fox: Allow it".into(),
            risk_tier: Some(risk.into()),
            input,
            origin_session_id: Some(id(1)),
        };
        event(&mut app, request);
        press(&mut app, KeyCode::Up);
        words_on_screen(&app)
    };
    let command = serde_json::json!({"command": "rm -rf $DIR\necho done", "intent": "Clean up"});
    let shown = show("bash", "confirm", command.clone());
    assert!(
        shown.contains("▸ ◆ Login page wants to run a command look closely"),
        "{shown}"
    );
    assert!(
        shown.contains("─ Login page wants to run a command"),
        "{shown}"
    );
    assert!(
        shown.contains("Clean up") && shown.contains("echo done"),
        "{shown}"
    );
    assert!(show("bash", "catastrophic", command.clone()).contains("can destroy your files"));
    assert!(!show("bash", "safe", command).contains("look closely"));

    let edit = serde_json::json!({
        "file_path": "src/price.ts",
        "old_string": "const a = 1.5",
        "new_string": "const a = 150",
    });
    let shown = show("edit", "bounded", edit);
    assert!(
        shown.contains("Login page wants to change a file"),
        "{shown}"
    );
    assert!(
        shown.contains("-const a = 1.5") && shown.contains("+const a = 150"),
        "{shown}"
    );
    let shown = show(
        "mcp__figma__get_file",
        "confirm",
        serde_json::json!({"key": "abc"}),
    );
    assert!(shown.contains("wants to use figma get file"), "{shown}");
    assert!(
        shown.contains("\"key\": \"abc\"") && !shown.contains("look closely"),
        "{shown}"
    );
}

#[test]
fn older_servers_only_name_the_animal() {
    let mut app = team_app();
    let mut request = ServerEvent::PermissionRequest {
        session_id: MAIN.into(),
        request_id: "q1".into(),
        tool_name: "bash".into(),
        description: "Worker tiger: Run `npm test`".into(),
        risk_tier: None,
        input: serde_json::json!({"command": "npm test"}),
        origin_session_id: None,
    };
    event(&mut app, request.clone());
    let prompt = &app.permission_dialog.as_ref().unwrap().active;
    assert_eq!(prompt.agent.as_deref(), Some(id(2).as_str()));
    assert_eq!(prompt.description, "Cart: Run `npm test`");
    assert_eq!(app.board().needs[0].agent, id(2));

    // The main agent asks for itself.
    if let ServerEvent::PermissionRequest { description, .. } = &mut request {
        *description = "Run `npm test`".into();
    }
    app.permission_dialog = None;
    event(&mut app, request);
    assert_eq!(app.permission_dialog.as_ref().unwrap().active.agent, None);
    app.toggle_swarm_board();
    assert!(screen(&app).contains("◆ Main agent wants to run a command"));
}

#[test]
fn a_plan_is_accepted_or_rejected_once() {
    for (key, accepted) in [('y', true), ('n', false)] {
        let mut app = team_app();
        app.toggle_swarm_board();
        let proposal = plan(3, &["Test prices", "Test the checkout"]);
        let show = |app: &mut App| {
            snapshot(app, |s| s.plan_proposals = vec![proposal.clone()]);
        };
        show(&mut app);
        read(&mut app);
        let shown = screen(&app);
        assert!(
            shown.contains("▸ ◆ Tests proposes a plan with 2 tasks"),
            "{shown}"
        );
        assert!(shown.contains("Test prices · Test the checkout"), "{shown}");
        assert!(
            shown.contains("4 agents: 2 working, 1 needs you, 1 done"),
            "{shown}"
        );

        keys(&mut app, "a");
        assert_eq!(notice(&app), "y accepts this plan, n rejects it");
        read(&mut app);
        keys(&mut app, &key.to_string());
        let sent = sent(&mut app);
        let [DashboardRemoteAction::Board(BoardRequest::AnswerPlan { plan, accept, .. })] =
            sent.as_slice()
        else {
            panic!("{sent:?}");
        };
        assert_eq!((**plan == proposal, *accept), (true, accepted));
        // The next snapshot may still have it.
        show(&mut app);
        assert_eq!(waiting(&app), []);
        snapshot(&mut app, |_| {});
        assert!(app.activity_dashboard.board.answered_plans.is_empty());
    }
}

#[test]
fn a_refused_plan_answer_brings_the_plan_back() {
    let mut app = team_app();
    app.toggle_swarm_board();
    let proposal = plan(3, &["Test prices"]);
    let plans = vec![proposal.clone()];
    snapshot(&mut app, |s| s.plan_proposals = plans);
    read(&mut app);
    keys(&mut app, "y");
    assert_eq!(waiting(&app), []);
    let dashboard = &mut app.activity_dashboard;
    dashboard.board.plan_answers.insert(80, plan_key(&proposal));
    dashboard.pending_control_ids.insert(80);
    let error = ServerEvent::Error {
        id: 80,
        message: "The agent is gone".into(),
        retry_after_secs: None,
    };
    event(&mut app, error);
    assert_eq!(waiting(&app), [NeedKind::Plan(id(3))]);
    assert_eq!(notice(&app), "Not answered: The agent is gone");
    assert!(app.activity_dashboard.pending_control_ids.is_empty());
}

#[test]
fn an_agents_chat_acts_for_the_main_agent() {
    let mut app = team_app();
    assert_eq!(app.team_session_id(), MAIN);
    app.remote_session_id = Some(id(2));
    assert_eq!(app.team_session_id(), MAIN);
    app.toggle_swarm_board();
    keys(&mut app, "2xy");
    let stop = DashboardRemoteAction::CommStop {
        session_id: MAIN.into(),
        target_session_id: id(1),
        label: "Login page".into(),
    };
    assert_eq!(sent(&mut app), [stop]);
    assert!(words_on_screen(&app).contains("this chat"));
    app.remote_session_id = Some("alone".into());
    assert_eq!(app.team_session_id(), "alone");
}

#[test]
fn an_agent_in_trouble_can_try_again_or_end() {
    let mut app = team_app();
    let mut members = team();
    members[2].status = "failed".into();
    members[2].detail = Some("The model is busy".into());
    set_team(&mut app, members.clone());
    app.toggle_swarm_board();
    let shown = screen(&app);
    assert!(shown.contains("▸ ✗ Cart failed"), "{shown}");
    assert!(
        shown.contains("r try again   x end it   o open its chat"),
        "{shown}"
    );
    read(&mut app);
    keys(&mut app, "y");
    assert_eq!(notice(&app), "r lets it try again, x ends it");

    keys(&mut app, "r");
    let again = BoardRequest::TryAgain {
        agent: id(2),
        name: "Cart".into(),
    };
    assert_eq!(sent(&mut app), [DashboardRemoteAction::Board(again)]);

    // With a task in the plan it is the task that starts again.
    let mut task = plan(2, &["Build the cart"]).items.remove(0);
    task.status = "failed".into();
    task.assigned_to = Some(id(2));
    app.swarm_plan_items = vec![task];
    keys(&mut app, "r");
    let retry = DashboardRemoteAction::CommTaskControlRetry {
        session_id: MAIN.into(),
        task_id: "t0".into(),
    };
    assert_eq!(sent(&mut app), [retry]);

    keys(&mut app, "x");
    assert!(screen(&app).contains("End Cart? Its files stay."));
    keys(&mut app, "n");
    assert_eq!(sent(&mut app), []);
    keys(&mut app, "xy");
    let stop = DashboardRemoteAction::CommStop {
        session_id: MAIN.into(),
        target_session_id: id(2),
        label: "Cart".into(),
    };
    assert_eq!(sent(&mut app), [stop]);

    // Two are in trouble while a question is marked: which one is meant?
    members[1].runtime.stalled_secs = Some(600);
    set_team(&mut app, members);
    ask(&mut app, 3, "q3");
    keys(&mut app, "r");
    assert_eq!(notice(&app), "Choose the agent first, with ← and →");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(screen(&app).contains("▸ ▲ Login page is stuck: no sign of life for 10 min"));
    keys(&mut app, "r");
    assert_eq!(notice(&app), "Login page tries again");
}

#[test]
fn nothing_waits_nothing_is_answered() {
    let mut app = team_app();
    app.toggle_swarm_board();
    assert!(!screen(&app).contains("Needs you"));
    keys(&mut app, "y");
    assert_eq!(notice(&app), "Nothing waits for an answer");
    keys(&mut app, "r");
    assert_eq!(notice(&app), "Nobody is in trouble");
    assert_eq!(sent(&mut app), []);
}

#[test]
fn the_board_takes_the_place_of_the_dialog() {
    let mut app = team_app();
    ask(&mut app, 1, "q1");
    assert!(app.has_bottom_panel_dialog());
    let chat = screen(&app);
    assert!(chat.contains("Permission required"), "{chat}");
    assert!(chat.contains("Login page: Run `npm test`"), "{chat}");
    assert!(app.key_opens_board(KeyCode::Char('n'), KeyModifiers::ALT));

    app.toggle_swarm_board();
    assert!(board_open(&app) && !app.has_bottom_panel_dialog());
    // The lists cannot answer, so the dialog comes back.
    keys(&mut app, "4");
    assert!(app.has_bottom_panel_dialog());
    app.toggle_swarm_board();
    assert!(board_open(&app), "Alt+N leads from the dialog to the board");
    press(&mut app, KeyCode::Esc);
    assert!(app.has_bottom_panel_dialog() && !app.activity_dashboard.open);
}

#[test]
fn opening_another_chat_asks_first_while_questions_are_open() {
    let mut app = team_app();
    app.toggle_swarm_board();
    keys(&mut app, "2");
    let switch = DashboardRemoteAction::SwitchSession {
        target_session_id: id(1),
        allow_takeover: false,
    };
    keys(&mut app, "o");
    assert_eq!(sent(&mut app), std::slice::from_ref(&switch));
    assert!(!app.activity_dashboard.open && app.has_session_return_target());

    ask(&mut app, 2, "q2");
    app.toggle_swarm_board();
    keys(&mut app, "2");
    keys(&mut app, "o");
    assert!(screen(&app).contains("A question is still open. Leaving answers it with no."));
    keys(&mut app, "n");
    assert!(app.activity_dashboard.open);
    assert_eq!(sent(&mut app), []);
    keys(&mut app, "oy");
    assert_eq!(sent(&mut app), [switch]);
}

#[test]
fn only_this_chat_can_answer_in_a_local_session() {
    let mut app = team_app();
    app.is_remote = false;
    app.open_activity_dashboard(ActivityTab::Board);
    assert!(!app.board_has_the_answers());
}
