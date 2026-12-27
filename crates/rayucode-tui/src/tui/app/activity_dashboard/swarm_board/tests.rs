use super::super::{
    DashboardInlineAction, DashboardRemoteAction, DashboardStopTarget,
    handle_activity_dashboard_command,
};
use super::*;
use crate::plan::PlanItem;
use crate::protocol::{
    BackgroundTaskActivityItem, PeekTarget, PermissionDecision, ServerEvent, SwarmLiveStatus,
    SwarmPost, SwarmPostAgent,
};
use crate::tui::app::remote::handle_server_event;
use crate::tui::app::tests::create_test_app;
use crate::tui::backend::RemoteConnection;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::{Terminal, backend::TestBackend};

mod answers;
mod parts;
mod text;

const MAIN: &str = "session_swan_1798371202579_main";

/// Session ids carry the time of their start.
fn id(number: usize) -> String {
    format!("session_a{number}_17983712026{number:02}_x")
}

fn agent(number: usize, task: &str, status: &str) -> SwarmMemberStatus {
    let mut agent = SwarmMemberStatus {
        session_id: id(number),
        friendly_name: Some(["fox", "tiger", "whale", "cow", "owl"][(number - 1) % 5].into()),
        status: status.into(),
        task_label: Some(task.into()),
        report_back_to_session_id: Some(MAIN.into()),
        ..Default::default()
    };
    agent.runtime.elapsed_secs = Some(12);
    agent
}

fn team() -> Vec<SwarmMemberStatus> {
    vec![
        SwarmMemberStatus {
            session_id: MAIN.into(),
            friendly_name: Some("swan".into()),
            status: "ready".into(),
            role: Some("coordinator".into()),
            ..Default::default()
        },
        agent(1, "Login page", "running"),
        agent(2, "Cart", "running"),
        agent(3, "Tests", "running"),
        agent(4, "Help page", "ready"),
    ]
}

/// A chat with four agents.
fn team_app() -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some(MAIN.into());
    app.swarm_enabled = true;
    set_team(&mut app, team());
    app
}

fn set_team(app: &mut App, members: Vec<SwarmMemberStatus>) {
    app.remote_swarm_members = members;
    app.remote_swarm_members_received_at = Some(Instant::now());
    app.drop_prompts_of_agents_that_ended();
}

fn who(number: usize) -> SwarmPostAgent {
    SwarmPostAgent {
        session_id: if number == 0 { MAIN.into() } else { id(number) },
        ..Default::default()
    }
}

fn post(number: u64, from: usize, to: &[usize], text: &str) -> SwarmPost {
    SwarmPost {
        number,
        at_ms: now_ms(),
        kind: "message".into(),
        from: who(from),
        to: to.iter().map(|to| who(*to)).collect(),
        text: text.into(),
        ..Default::default()
    }
}

fn posts(app: &mut App, complete: bool, items: Vec<SwarmPost>) {
    snapshot(app, |snapshot| {
        snapshot.posts = Some(SwarmPosts {
            swarm_id: "swarm".into(),
            complete,
            items,
        });
    });
}

/// What the server sends while the board is open.
fn snapshot(app: &mut App, fill: impl FnOnce(&mut ProjectActivitySnapshot)) {
    let mut snapshot = ProjectActivitySnapshot {
        my_swarm_members: app.remote_swarm_members.clone(),
        ..Default::default()
    };
    fill(&mut snapshot);
    app.activity_dashboard.apply_snapshot(snapshot);
    app.sync_activity_dashboard_after_snapshot();
}

fn plan(number: usize, tasks: &[&str]) -> SwarmPlanProposal {
    let item = |(index, task): (usize, &&str)| PlanItem {
        id: format!("t{index}"),
        content: task.to_string(),
        status: "queued".into(),
        priority: "high".into(),
        subsystem: None,
        file_scope: Vec::new(),
        blocked_by: Vec::new(),
        assigned_to: None,
    };
    SwarmPlanProposal {
        proposer: who(number),
        at_ms: 7,
        items: tasks.iter().enumerate().map(item).collect(),
    }
}

fn event(app: &mut App, event: ServerEvent) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    handle_server_event(app, event, &mut RemoteConnection::dummy());
}

/// The agent asks whether it may run a command.
fn ask(app: &mut App, number: usize, request: &str) {
    event(
        app,
        ServerEvent::PermissionRequest {
            session_id: MAIN.into(),
            request_id: request.into(),
            tool_name: "bash".into(),
            description: match number {
                0 => "Run `npm test`".into(),
                _ => "Worker fox: Run `npm test`".into(),
            },
            risk_tier: None,
            input: serde_json::json!({"command": "npm test"}),
            origin_session_id: (number > 0).then(|| id(number)),
        },
    );
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_activity_dashboard_key(code, KeyModifiers::NONE);
}

fn keys(app: &mut App, keys: &str) {
    for key in keys.chars() {
        press(app, KeyCode::Char(key));
    }
}

fn click(app: &mut App, area: Rect) {
    app.handle_activity_dashboard_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 2,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    });
}

/// The whole screen, as the user sees it.
fn screen_of(app: &App, width: u16, height: u16) -> Vec<String> {
    // Tests that draw share one state, so they draw one after the other.
    let _lock = crate::tui::ui::render_state_test_lock();
    crate::tui::ui::clear_test_render_state_for_tests();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row = |y| {
        let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
        row.trim_end().to_string()
    };
    (0..height).map(row).collect()
}

fn screen(app: &App) -> String {
    screen_of(app, 120, 40).join("\n")
}

/// The same with one space between columns.
fn words_on_screen(app: &App) -> String {
    let rows = screen_of(app, 120, 40);
    let words = |row: &String| row.split_whitespace().collect::<Vec<_>>().join(" ");
    rows.iter().map(words).collect::<Vec<_>>().join("\n")
}

/// The user has read what is on the board, and their finger is off the keys.
fn read(app: &mut App) {
    screen(app);
    let state = &mut app.activity_dashboard.board;
    state.answer_key_at = None;
    if let Some((_, since)) = &mut view::lock(&state.frame).marked {
        *since = Instant::now() - Duration::from_secs(1);
    }
}

fn board_open(app: &App) -> bool {
    app.activity_dashboard.open && app.activity_dashboard.active_tab == ActivityTab::Board
}

/// What waits, in the order of the board.
fn waiting(app: &App) -> Vec<NeedKind> {
    app.board()
        .needs
        .into_iter()
        .map(|need| need.kind)
        .collect()
}

fn asks(request: &str) -> NeedKind {
    NeedKind::Permission(request.into())
}

fn sent(app: &mut App) -> Vec<DashboardRemoteAction> {
    let boring = |action: &DashboardRemoteAction| {
        matches!(
            action,
            DashboardRemoteAction::Subscribe(_)
                | DashboardRemoteAction::GetSnapshot { .. }
                | DashboardRemoteAction::Peek(_)
        )
    };
    let actions = app.activity_dashboard.pending_actions.drain(..);
    actions.filter(|action| !boring(action)).collect()
}

fn notice(app: &App) -> &str {
    app.activity_dashboard
        .status_banner
        .as_deref()
        .unwrap_or("")
}
