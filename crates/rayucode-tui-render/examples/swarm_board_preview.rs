//! The swarm board with made-up agents, printed with colors.
//!
//! Run with: `cargo run -p rayucode-tui-render --example swarm_board_preview -- board 120 40`
//! Parts: `board`, `agents`, `graph`. A fourth argument sets the number of
//! agents, and `light` as the fifth one the light theme.

use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::*;
use rayucode_tui_render::activity_dashboard::ActivityTab;
use rayucode_tui_render::swarm_board::{
    AgentLine, AgentState, BoardCursor, GraphNode, LiveView, Need, PostLine, Progress, Reading,
    SwarmBoardView, render_swarm_board,
};
use rayucode_tui_render::swarm_tally::SwarmTally;

fn agents(count: usize) -> Vec<AgentLine> {
    let named = [
        (
            "Login page",
            "t-rex",
            AgentState::Working,
            "reading README.md",
            "11s",
            (1, 1, 3),
        ),
        (
            "Cart",
            "tiger",
            AgentState::NeedsYou,
            "waits for you",
            "8s",
            (0, 1, 2),
        ),
        (
            "Tests",
            "turkey",
            AgentState::Waiting,
            "waits for Login page",
            "1m 40s",
            (0, 0, 4),
        ),
        (
            "Help page",
            "whale",
            AgentState::Done,
            "done in 2 min",
            "",
            (3, 0, 3),
        ),
    ];
    let mut out = vec![AgentLine {
        name: "Main agent".into(),
        animal: "swan".into(),
        here: true,
        state: AgentState::Waiting,
        activity: format!("waits for {count} agents"),
        progress: Some(Progress {
            done: 1,
            running: 2,
            total: 4,
        }),
        total_time: "2m 10s".into(),
        ..Default::default()
    }];
    for index in 0..count {
        let (name, animal, state, activity, step, (done, running, total)) = named[index % 4];
        out.push(AgentLine {
            depth: 1,
            name: if index < 4 {
                name.into()
            } else {
                format!("{name} {}", index / 4 + 1)
            },
            animal: animal.into(),
            state,
            activity: activity.into(),
            step_time: step.into(),
            progress: Some(Progress {
                done,
                running,
                total,
            }),
            total_time: "1m 58s".into(),
            ..Default::default()
        });
    }
    out
}

fn ansi(color: Color, layer: u8) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("\x1b[{layer};2;{r};{g};{b}m"),
        Color::Indexed(n) => format!("\x1b[{layer};5;{n}m"),
        _ => format!("\x1b[{}m", layer + 1),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |index: usize, default: u16| {
        args.get(index)
            .map_or(default, |arg| arg.parse().unwrap_or(default))
    };
    let tab = match args.first().map(String::as_str) {
        Some("agents") => ActivityTab::Agents,
        Some("graph") => ActivityTab::Graph,
        _ => ActivityTab::Board,
    };
    let area = Rect::new(0, 0, number(1, 120), number(2, 40));
    let agents = agents(usize::from(number(3, 4)));
    let nodes: Vec<GraphNode> = agents
        .iter()
        .enumerate()
        .map(|(index, agent)| GraphNode {
            name: agent.name.clone(),
            animal: agent.animal.clone(),
            state: agent.state,
            activity: agent.activity.clone(),
            step_time: agent.step_time.clone(),
            progress: agent.progress,
            total_time: agent.total_time.clone(),
            parent: (index > 0).then_some(0),
            waits_for: if index % 4 == 3 {
                vec![index - 2]
            } else {
                Vec::new()
            },
            faded: false,
        })
        .collect();
    let command = "npm install --save-dev vitest && npx vitest run src/cart --coverage";
    let needs = [
        Need {
            state: AgentState::NeedsYou,
            who: "Cart".into(),
            what: "wants to run a command".into(),
            detail: vec![command.into()],
            warning: None,
            age: "8s".into(),
            keys: vec![
                ("y", "allow once"),
                ("a", "allow for this session"),
                ("n", "deny"),
            ],
        },
        Need {
            state: AgentState::Failed,
            who: "Search".into(),
            what: "failed".into(),
            detail: vec!["This model is not in your plan.".into()],
            warning: None,
            age: "2m".into(),
            keys: vec![("r", "try again"), ("x", "stop")],
        },
    ];
    let post = |number, from: &str, to: &str, state, text: &str| PostLine {
        number,
        time: "19:47".into(),
        from: from.into(),
        from_main: from == "Main agent",
        to: to.into(),
        state,
        text: text.into(),
    };
    let mut posts = vec![
        post(
            1,
            "Main agent",
            "Login page",
            None,
            "Build the login page. Work only on this part.",
        ),
        post(
            2,
            "Main agent",
            "Cart",
            None,
            "Build the cart. Work only on this part.",
        ),
        post(
            3,
            "Main agent",
            "Tests",
            None,
            "Write the tests. Work only on this part.",
        ),
        post(
            4,
            "Main agent",
            "Help page",
            None,
            "Write the help page. Work only on this part.",
        ),
        post(
            5,
            "Main agent",
            "everyone",
            None,
            "Prices are whole cents, for example 1999 for $19.99.",
        ),
        post(
            6,
            "Cart",
            "Login page",
            None,
            "Which field has the id of the user? I need it for the cart.",
        ),
        post(
            7,
            "Login page",
            "Cart",
            None,
            "session.user.id, see src/session.ts",
        ),
        post(
            8,
            "Help page",
            "Main agent",
            Some(AgentState::Done),
            "The help page is ready",
        ),
    ];
    for number in 9..number(3, 4).into() {
        posts.push(post(
            number,
            "Tests",
            "Main agent",
            None,
            "One more message",
        ));
    }
    let body = |_: u16| {
        let text = |text: &str| Line::from(text.to_string());
        let mut lines = vec![
            Line::from("The help page is ready".bold()),
            text(""),
            text("• help/index.md: how to order, pay and send back"),
            text("• help/prices.md: prices are whole cents"),
            text(""),
            text("Nothing else was changed."),
        ];
        lines.extend((1..20).map(|n| text(&format!("{n}. one more line"))));
        Arc::new(lines)
    };
    let cursor = match tab {
        ActivityTab::Board => BoardCursor::Post(posts.len() - 1),
        _ => BoardCursor::Agent(1),
    };
    let lines = [
        "I read the files first.",
        "⚙ read · README.md",
        "Now I write my part.",
    ];
    let lines = lines.map(String::from);
    let view = SwarmBoardView {
        title: "shop (main)",
        tally: Some(SwarmTally {
            working: 1,
            needs_you: 1,
            waiting: 1,
            done: 1,
            ..Default::default()
        }),
        tab,
        tab_counts: [6, 5, 0, 1, 0],
        filter: "",
        needs: &needs,
        marked_need: 0,
        cursor,
        posts: &posts,
        posts_total: posts.len(),
        follow: true,
        reading: Some(Reading {
            number: "#8".into(),
            title: "Help page → Main agent".into(),
            note: "19:47:12 · 2 min ago".into(),
            body: &body,
        }),
        enlarged: false,
        agents: &agents,
        same_model: Some("GPT-6.3 Astra · medium"),
        nodes: &nodes,
        first: 0,
        live: Some(LiveView {
            name: "Login page".into(),
            animal: "t-rex".into(),
            facts: "reading README.md 11s · GPT-6.3 Astra · 58k of 1.0M tokens".into(),
            tasks: vec![
                (AgentState::Done, "Read the files".into()),
                (AgentState::Working, "Write the form".into()),
                (AgentState::Idle, "Check it".into()),
            ],
            lines: &lines,
            follow: true,
        }),
        scroll: 0,
        prompt: None,
        notice: None,
        keys: &[
            ("↑↓", "choose"),
            ("↵", "read"),
            ("/", "filter"),
            ("f", "follow"),
            ("m", "write"),
            ("o", "chat"),
            ("Tab", "next"),
            ("Esc", "close"),
        ],
    };
    let mut buf = Buffer::empty(area);
    render_swarm_board(&mut buf, area, &view);
    if args.get(4).is_some_and(|theme| theme == "light") {
        rayucode_tui_style::set_theme_mode(rayucode_tui_style::ThemeMode::Light);
        rayucode_tui_style::adapt_buffer_for_display(&mut buf);
    }
    for y in 0..area.height {
        let mut line = String::new();
        for x in 0..area.width {
            let cell = &buf[(x, y)];
            let bold = if cell.modifier.contains(Modifier::BOLD) {
                "\x1b[1m"
            } else {
                ""
            };
            line.push_str(&format!(
                "\x1b[0m{bold}{}{}{}",
                ansi(cell.fg, 38),
                ansi(cell.bg, 48),
                cell.symbol()
            ));
        }
        println!("{line}\x1b[0m");
    }
}
