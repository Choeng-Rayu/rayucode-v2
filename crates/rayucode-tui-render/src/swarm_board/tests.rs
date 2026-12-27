use super::*;

fn rows(buf: &Buffer) -> Vec<String> {
    let area = buf.area;
    (area.y..area.bottom())
        .map(|y| {
            let row: String = (area.x..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect();
            row.trim_end().to_string()
        })
        .collect()
}

/// Everything a view borrows.
struct Scene {
    tab: ActivityTab,
    needs: Vec<Need>,
    marked: usize,
    cursor: BoardCursor,
    posts: Vec<PostLine>,
    posts_total: usize,
    body: Vec<String>,
    enlarged: bool,
    agents: Vec<AgentLine>,
    nodes: Vec<GraphNode>,
    live: Vec<String>,
    scroll: usize,
    prompt: Option<DashboardInlinePrompt>,
    notice: Option<&'static str>,
}

impl Scene {
    fn new(tab: ActivityTab, agents: usize) -> Self {
        let lines: Vec<AgentLine> = (0..=agents).map(agent).collect();
        let cursor = match tab {
            ActivityTab::Board => BoardCursor::Post(2),
            _ => BoardCursor::Agent(1.min(agents)),
        };
        Self {
            tab,
            needs: Vec::new(),
            marked: 0,
            cursor,
            posts: (1..=3).map(post).collect(),
            posts_total: 3,
            body: vec!["The form is ready.".into()],
            enlarged: false,
            nodes: lines.iter().enumerate().map(node).collect(),
            agents: lines,
            live: vec!["I read the project.".into(), "⚙ read".into()],
            scroll: 0,
            prompt: None,
            notice: None,
        }
    }

    fn draw(&self, width: u16, height: u16) -> (Vec<String>, SwarmBoardLayout) {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        let layout = self.draw_into(&mut buf, Rect::new(0, 0, width, height));
        (rows(&buf), layout)
    }

    fn draw_into(&self, buf: &mut Buffer, area: Rect) -> SwarmBoardLayout {
        let body = |_: u16| -> Arc<Vec<Line<'static>>> {
            Arc::new(
                self.body
                    .iter()
                    .map(|line| Line::from(line.clone()))
                    .collect(),
            )
        };
        let nobody = self.agents.is_empty();
        let view = SwarmBoardView {
            title: "shop (main)",
            tally: (!nobody).then(|| SwarmTally {
                working: self.agents.len() - 1,
                ..Default::default()
            }),
            tab: self.tab,
            tab_counts: [0; 5],
            filter: "",
            needs: &self.needs,
            marked_need: self.marked,
            cursor: self.cursor,
            posts: &self.posts,
            posts_total: self.posts_total,
            follow: true,
            reading: (!self.posts.is_empty() || !self.needs.is_empty()).then(|| Reading {
                number: "#3".into(),
                title: "Login page → Main agent".into(),
                note: "19:47:12 · 2 min ago".into(),
                body: &body,
            }),
            enlarged: self.enlarged,
            agents: &self.agents,
            same_model: Some("GPT-6.3 Astra"),
            nodes: &self.nodes,
            first: 0,
            live: (!nobody).then(|| LiveView {
                name: "Login page".into(),
                animal: "t-rex".into(),
                facts: "reading README.md 11s".into(),
                tasks: vec![(AgentState::Working, "Write the form".into())],
                lines: &self.live,
                follow: true,
            }),
            scroll: self.scroll,
            prompt: self.prompt.as_ref(),
            notice: self.notice,
            keys: &[("↑↓", "choose"), ("/", "filter"), ("Esc", "close")],
        };
        render_swarm_board(buf, area, &view)
    }
}

fn agent(index: usize) -> AgentLine {
    let names = ["Main agent", "Login page", "Cart", "Tests"];
    AgentLine {
        depth: index.min(1),
        name: match names.get(index) {
            Some(name) => name.to_string(),
            None => format!("Part {index}"),
        },
        animal: "t-rex".into(),
        state: AgentState::Working,
        activity: "reading README.md".into(),
        step_time: "11s".into(),
        progress: Some(Progress {
            done: 1,
            running: 1,
            total: 3,
        }),
        total_time: "1m 58s".into(),
        ..Default::default()
    }
}

fn node((index, agent): (usize, &AgentLine)) -> GraphNode {
    GraphNode {
        name: agent.name.clone(),
        animal: agent.animal.clone(),
        state: agent.state,
        activity: agent.activity.clone(),
        step_time: agent.step_time.clone(),
        progress: agent.progress,
        total_time: agent.total_time.clone(),
        parent: (index > 0).then_some(0),
        ..Default::default()
    }
}

fn post(number: u64) -> PostLine {
    PostLine {
        number,
        time: "19:47".into(),
        from: "Main agent".into(),
        from_main: true,
        to: "Login page".into(),
        state: None,
        text: format!("Text {number}"),
    }
}

fn need(who: &str, state: AgentState) -> Need {
    Need {
        state,
        who: who.into(),
        what: "wants to run a command".into(),
        detail: vec!["npm test".into()],
        warning: None,
        age: "8s".into(),
        keys: vec![("y", "allow once"), ("n", "deny")],
    }
}

fn find(rows: &[String], text: &str) -> usize {
    let found = rows.iter().position(|row| row.contains(text));
    found.unwrap_or_else(|| panic!("{text:?} is not in\n{}", rows.join("\n")))
}

const PARTS: [ActivityTab; 3] = [ActivityTab::Board, ActivityTab::Agents, ActivityTab::Graph];

#[test]
fn every_size_with_one_and_with_many_agents() {
    for tab in PARTS {
        for agents in [1, 4, 32] {
            for enlarged in [false, true] {
                let mut scene = Scene::new(tab, agents);
                scene.enlarged = enlarged;
                scene.needs = vec![
                    need("Cart", AgentState::NeedsYou),
                    need("Tests", AgentState::Failed),
                ];
                for width in [1, 2, 5, 12, 30, 60, 80, 100, 120, 149, 150, 200] {
                    for height in [1, 2, 3, 4, 5, 6, 8, 12, 24, 40, 60] {
                        scene.draw(width, height);
                    }
                }
            }
        }
    }
}

#[test]
fn stays_inside_of_its_area() {
    let whole = Rect::new(0, 0, 90, 30);
    let area = Rect::new(4, 3, 80, 24);
    for tab in PARTS {
        let mut buf = Buffer::filled(whole, ratatui::buffer::Cell::new("▒"));
        let mut scene = Scene::new(tab, 4);
        scene.needs = vec![need("Cart", AgentState::NeedsYou)];
        let layout = scene.draw_into(&mut buf, area);
        for y in 0..whole.height {
            for x in 0..whole.width {
                let inside = area.contains((x, y).into());
                assert_eq!(buf[(x, y)].symbol() == "▒", !inside, "{tab:?} {x} {y}");
            }
        }
        let areas = layout.tabs.iter().map(|(area, _)| *area);
        let areas = areas.chain(layout.needs.iter().map(|(area, _)| *area));
        let areas = areas.chain(layout.nodes.iter().map(|(area, _)| *area));
        let areas = areas.chain([layout.list, layout.pane]);
        for part in areas.filter(|part| !part.is_empty()) {
            assert_eq!(part.intersection(area), part, "{tab:?}");
        }
    }
}

#[test]
fn nothing_is_said_about_waiting_when_nothing_waits() {
    for tab in PARTS {
        let (rows, layout) = Scene::new(tab, 4).draw(120, 40);
        assert!(!rows.iter().any(|row| row.contains("Needs you")), "{tab:?}");
        assert!(layout.needs.is_empty());
    }
}

#[test]
fn what_waits_comes_first_with_its_keys() {
    let mut scene = Scene::new(ActivityTab::Board, 4);
    scene.needs = vec![
        need("Cart", AgentState::NeedsYou),
        need("Tests", AgentState::Failed),
        need("Help page", AgentState::Stuck),
    ];
    scene.marked = 1;
    let (rows, layout) = scene.draw(80, 24);
    assert!(rows[2].starts_with("─ Needs you · 3 ─"), "{}", rows[2]);
    assert!(
        rows[3].starts_with("   ◆ Cart wants to run a command  npm test"),
        "{}",
        rows[3]
    );
    assert!(
        rows[4].starts_with(" ▸ ✗ Tests wants to run a command"),
        "{}",
        rows[4]
    );
    assert!(rows[4].ends_with("8s"), "{}", rows[4]);
    assert_eq!(rows[5].trim(), "npm test");
    assert_eq!(rows[6].trim(), "y allow once   n deny");
    assert!(rows[7].starts_with("   ▲ Help page"), "{}", rows[7]);
    assert!(rows[8].starts_with("─ Posts · 3 ─"), "{}", rows[8]);
    let clicked: Vec<usize> = layout.needs.iter().map(|(_, need)| *need).collect();
    assert_eq!(clicked, [0, 1, 1, 1, 2]);
}

#[test]
fn many_questions_leave_room_for_the_posts() {
    let mut scene = Scene::new(ActivityTab::Board, 32);
    scene.needs = (0..32)
        .map(|index| need(&format!("Part {index}"), AgentState::NeedsYou))
        .collect();
    for marked in [0, 7, 31] {
        scene.marked = marked;
        let (rows, layout) = scene.draw(80, 24);
        let posts = find(&rows, "─ Posts");
        assert!(posts <= 12, "{posts}");
        find(&rows, &format!(" ▸ ◆ Part {marked} "));
        find(&rows, "y allow once");
        // Every question is either there or counted.
        let mut shown: Vec<usize> = layout.needs.iter().map(|(_, need)| *need).collect();
        shown.dedup();
        assert!(shown.contains(&marked));
        find(&rows, &format!("   {} more", 32 - (shown.len() - 1)));
    }
}

#[test]
fn a_long_command_is_cut_between_words() {
    let mut scene = Scene::new(ActivityTab::Board, 1);
    let mut long = need("Cart", AgentState::NeedsYou);
    long.detail = vec!["cargo test --package ".repeat(20)];
    long.warning = Some("can destroy your files".into());
    scene.needs = vec![long];
    let (rows, _) = scene.draw(80, 24);
    assert!(rows[3].contains("can destroy your files"), "{}", rows[3]);
    assert!(rows[4].ends_with(" --package cargo test"), "{}", rows[4]);
    assert!(rows[5].starts_with("     --package cargo"), "{}", rows[5]);
    assert!(rows[6].ends_with(" …"), "{}", rows[6]);
    assert!(rows[7].contains("y allow once"), "{}", rows[7]);
}

#[test]
fn posts_say_when_who_to_whom_and_what() {
    let mut scene = Scene::new(ActivityTab::Board, 4);
    scene.posts[1].from = "Cart".into();
    scene.posts[1].from_main = false;
    scene.posts[1].to = "everyone".into();
    scene.posts[2].state = Some(AgentState::Done);
    let (rows, layout) = scene.draw(80, 24);
    let first = find(&rows, "#1  19:47  Main agent → Login page  Text 1");
    assert_eq!(first, usize::from(layout.list.y));
    find(&rows, "#2  19:47  Cart → everyone          Text 2");
    let last = find(&rows, " ▸ #3  19:47  Main agent → Login page  ✓ Text 3");
    assert_eq!(last, first + 2, "the newest is at the bottom");
    assert!(rows[first - 1].ends_with(" following ─"));
    let pane = find(
        &rows,
        "─ #3 Login page → Main agent  19:47:12 · 2 min ago ─",
    );
    assert_eq!(rows[pane + 1], "  The form is ready.");
    assert_eq!(usize::from(layout.pane.y), pane + 1);
}

#[test]
fn the_newest_posts_are_in_view_and_a_long_text_scrolls() {
    let mut scene = Scene::new(ActivityTab::Board, 4);
    scene.posts = (1..=300).map(post).collect();
    scene.posts_total = 300;
    scene.cursor = BoardCursor::Post(299);
    scene.body = (1..=100).map(|line| format!("Line {line}")).collect();
    let (rows, layout) = scene.draw(80, 24);
    find(&rows, "#300");
    assert_eq!(layout.first + usize::from(layout.list.height), 300);
    assert_eq!(layout.pane_lines, 100);
    find(&rows, &format!("1–{} of 100", layout.pane_rows));

    scene.scroll = usize::MAX;
    let (rows, _) = scene.draw(80, 24);
    find(&rows, "Line 100");

    // The first one is chosen: the list goes there and no further.
    scene.cursor = BoardCursor::Post(0);
    assert_eq!(scene.draw(80, 24).1.first, 0);

    scene.enlarged = true;
    let (rows, layout) = scene.draw(80, 24);
    assert!(!rows.iter().any(|row| row.contains("─ Posts")));
    assert!(layout.pane_rows >= 18, "{}", layout.pane_rows);
}

#[test]
fn a_wide_screen_shows_the_text_beside_the_posts() {
    let scene = Scene::new(ActivityTab::Board, 4);
    let (rows, layout) = scene.draw(200, 60);
    assert!(layout.pane.x > layout.list.right());
    let row = find(&rows, "─ Posts · 3");
    assert!(rows[row].contains("│─ #3 Login page"), "{}", rows[row]);
    let (_, narrow) = scene.draw(149, 60);
    assert!(narrow.pane.y > narrow.list.bottom());
}

#[test]
fn agents_have_one_row_each_with_what_they_do() {
    let mut scene = Scene::new(ActivityTab::Agents, 4);
    scene.agents[2].state = AgentState::NeedsYou;
    scene.agents[2].activity = "waits for you".into();
    scene.agents[2].step_time = "8s".into();
    scene.agents[3].here = true;
    let (rows, layout) = scene.draw(80, 24);
    let main = find(&rows, "● Main agent  t-rex");
    assert_eq!(main, usize::from(layout.list.y), "the main agent is first");
    assert!(rows[main - 1].starts_with("─ Agents · 5 ─"));
    assert!(rows[main - 1].contains("all use GPT-6.3 Astra"));
    let login = &rows[main + 1];
    assert!(
        login.starts_with(" ▸ ● Login page  t-rex  reading README.md  11s"),
        "{login}"
    );
    assert!(login.contains("━━━─ 1/3"), "{login}");
    assert!(login.ends_with("1m 58s"), "{login}");
    assert!(rows[main + 2].contains("◆ Cart        t-rex  waits for you  8s"));
    assert!(rows[main + 3].contains("this chat"), "{}", rows[main + 3]);
    let live = find(&rows, "─ Live · Login page  t-rex ─");
    assert_eq!(rows[live + 1], "  reading README.md 11s");
    assert_eq!(rows[live + 2], "  ● Write the form");
    find(&rows, "  I read the project.");
}

#[test]
fn a_narrow_screen_keeps_names_and_what_is_done() {
    let (rows, _) = Scene::new(ActivityTab::Agents, 4).draw(50, 20);
    let login = &rows[find(&rows, "● Login page")];
    assert!(login.contains("reading README.md"), "{login}");
    assert!(login.contains("1/3"), "{login}");
    assert!(!login.contains("t-rex"), "{login}");
}

#[test]
fn the_live_view_breaks_lines_between_words() {
    let mut scene = Scene::new(ActivityTab::Agents, 1);
    scene.live = vec![
        "Now I write my part. ".repeat(12),
        String::new(),
        "x".repeat(100),
    ];
    let (rows, layout) = scene.draw(60, 30);
    let broken = rows.iter().filter(|row| row.contains("write"));
    for row in broken {
        let word = row.split_whitespace().last().unwrap();
        assert!(
            ["Now", "I", "write", "my", "part."].contains(&word),
            "{row}"
        );
    }
    assert_eq!(layout.pane_lines, 5 + 1 + 2);
}

#[test]
fn words_are_broken_only_if_they_must() {
    assert_eq!(wrap_words("", 10), [""]);
    assert_eq!(wrap_words("one two three", 7), ["one two", "three"]);
    assert_eq!(wrap_words("one  two", 20), ["one  two"]);
    assert_eq!(wrap_words("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
    assert_eq!(wrap_words("  indented text", 11), ["  indented", "text"]);
    assert_eq!(wrap_words("日本語", 4), ["日本", "語"]);
    assert_eq!(wrap_words("ab", 0), ["a", "b"]);
}

#[test]
fn boxes_have_lines_to_those_that_were_started() {
    let scene = Scene::new(ActivityTab::Graph, 4);
    let (rows, layout) = scene.draw(120, 40);
    assert_eq!(layout.nodes.len(), 5);
    let main = find(&rows, "● Main agent");
    let below = find(&rows, "● Login page");
    assert!(below > main);
    let row = &rows[below];
    assert!(
        row.contains("Cart") && row.contains("Tests") && row.contains("Part 4"),
        "{row}"
    );
    let bus = &rows[below - 2];
    assert!(
        bus.trim_start().starts_with('╭') && bus.ends_with('╮'),
        "{bus}"
    );
    assert_eq!(bus.matches(['┬', '┴', '┼']).count(), 3, "{bus}");
    assert_eq!(
        rows[below - 1].matches('┴').count(),
        4,
        "{}",
        rows[below - 1]
    );
    // Boxes do not lie on each other.
    for (index, (area, _)) in layout.nodes.iter().enumerate() {
        for (other, _) in &layout.nodes[index + 1..] {
            assert!(area.intersection(*other).is_empty());
        }
    }
    assert!(
        !rows.iter().any(|row| row.contains("waits for")),
        "nobody waits"
    );
}

#[test]
fn the_chosen_agent_is_at_work_below_the_graph() {
    let mut scene = Scene::new(ActivityTab::Graph, 4);
    for (width, height) in [(120, 40), (80, 24), (200, 60)] {
        let (rows, layout) = scene.draw(width, height);
        let live = find(&rows, "─ Live · Login page  t-rex ─");
        let lowest = layout.nodes.iter().map(|(area, _)| area.bottom()).max();
        assert!(usize::from(lowest.unwrap()) <= live, "{width}");
        find(&rows, "  I read the project.");
        assert!(layout.pane_rows >= 4, "{width}: {}", layout.pane_rows);
    }
    // The graph comes first when there is no room for both.
    let (rows, layout) = scene.draw(80, 14);
    assert!(!rows.iter().any(|row| row.contains("─ Live")));
    assert_eq!((layout.nodes.len(), layout.pane), (5, Rect::default()));
    let (_, whole) = scene.draw(120, 23);
    assert_eq!(whole.nodes.len(), 5);
    assert!(whole.nodes.iter().all(|(area, _)| area.height == 5));
    scene.enlarged = true;
    let (rows, layout) = scene.draw(80, 14);
    find(&rows, "─ Live · Login page");
    assert!(layout.nodes.is_empty());
}

#[test]
fn a_dotted_line_leads_to_the_one_waited_for() {
    let mut scene = Scene::new(ActivityTab::Graph, 4);
    scene.nodes[3].waits_for = vec![1];
    // Waiting for its own agents is what the solid lines say already.
    scene.nodes[0].waits_for = vec![1, 2, 3, 4];
    let (rows, layout) = scene.draw(120, 40);
    assert!(rows[2].ends_with("┄┄ waits for ─"), "{}", rows[2]);
    let line = find(&rows, "╰┄┄┄");
    assert!(rows[line].contains(" waits for "), "{}", rows[line]);
    assert_eq!(rows[line].matches('╯').count(), 1);
    let login = layout.nodes[1].0;
    let arrow = rows[line - 1].chars().position(|ch| ch == '▲').unwrap() as u16;
    assert!(login.left() < arrow && arrow < login.right());

    // The same as a tree.
    let (rows, _) = scene.draw(80, 24);
    let login = find(&rows, "├─ ● Login page");
    let tests = find(&rows, "├─ ● Tests");
    assert!(rows[login].ends_with(" ◀╮"), "{}", rows[login]);
    assert!(rows[login + 1].ends_with("  ┊"), "{}", rows[login + 1]);
    assert!(rows[tests].ends_with(" ┄╯"), "{}", rows[tests]);
}

#[test]
fn many_agents_and_narrow_screens_get_a_tree() {
    let (rows, layout) = Scene::new(ActivityTab::Graph, 4).draw(80, 24);
    find(&rows, "   ● Main agent");
    find(&rows, " ▸ ├─ ● Login page");
    find(&rows, "   └─ ● Part 4");
    assert_eq!(layout.nodes.len(), 5);
    assert!(layout.nodes.iter().all(|(area, _)| area.height == 1));

    let mut scene = Scene::new(ActivityTab::Graph, 32);
    let (rows, layout) = scene.draw(200, 60);
    find(&rows, "└─ ● Part 32");
    assert_eq!(layout.nodes.len(), 33);
    scene.cursor = BoardCursor::Agent(32);
    let (rows, _) = scene.draw(80, 24);
    find(&rows, " ▸ └─ ● Part 32");
}

#[test]
fn agents_of_agents_stand_below_their_own() {
    let mut scene = Scene::new(ActivityTab::Graph, 4);
    scene.nodes[2].parent = Some(1);
    scene.nodes[3].parent = Some(2);
    let (rows, _) = scene.draw(80, 24);
    find(&rows, "├─ ● Login page");
    find(&rows, "│  └─ ● Cart");
    find(&rows, "│     └─ ● Tests");
    let (rows, layout) = scene.draw(120, 40);
    let tops: Vec<u16> = layout.nodes.iter().map(|(area, _)| area.y).collect();
    assert!(tops[0] < tops[1] && tops[1] < tops[2] && tops[2] < tops[3]);
    assert_eq!(tops[1], tops[4]);
    find(&rows, "● Tests");
}

#[test]
fn a_loop_in_the_data_does_not_hang() {
    let mut scene = Scene::new(ActivityTab::Graph, 3);
    scene.nodes[1].parent = Some(1);
    scene.nodes[2].parent = Some(3);
    scene.nodes[2].waits_for = vec![2, 3, 99];
    scene.nodes[3].waits_for = vec![2, 2];
    for (width, height) in [(80, 24), (120, 40), (200, 60)] {
        let (rows, _) = scene.draw(width, height);
        find(&rows, "Tests");
    }
}

#[test]
fn planned_tasks_have_dotted_boxes() {
    let mut scene = Scene::new(ActivityTab::Graph, 2);
    scene.nodes.push(GraphNode {
        name: "Checkout".into(),
        state: AgentState::Planned,
        activity: "starts after Cart".into(),
        parent: Some(0),
        waits_for: vec![2],
        ..Default::default()
    });
    let (rows, _) = scene.draw(120, 40);
    let name = find(&rows, "◌ Checkout");
    assert!(rows[name - 1].contains("╭┄┄┄"), "{}", rows[name - 1]);
    find(&rows, "starts after Cart");
}

#[test]
fn without_agents_it_says_how_to_get_some() {
    for tab in PARTS {
        let mut scene = Scene::new(tab, 1);
        scene.agents.clear();
        scene.nodes.clear();
        scene.posts.clear();
        scene.posts_total = 0;
        scene.cursor = BoardCursor::Nothing;
        let (rows, _) = scene.draw(80, 24);
        find(&rows, "No agents yet. Ask for a swarm in the chat");
        scene.draw(20, 6);
    }
    let mut scene = Scene::new(ActivityTab::Board, 4);
    scene.posts.clear();
    find(&scene.draw(80, 24).0, "Esc clears the filter");
    scene.posts_total = 0;
    find(&scene.draw(80, 24).0, "appears here");
}

#[test]
fn the_last_two_rows_have_news_and_keys() {
    let mut scene = Scene::new(ActivityTab::Board, 4);
    scene.notice = Some("Allowed once: Cart");
    let (rows, _) = scene.draw(80, 24);
    assert!(
        rows[22].starts_with("─ Allowed once: Cart ─"),
        "{}",
        rows[22]
    );
    assert_eq!(rows[23], " ↑↓ choose  / filter  Esc close");
    // The way out stays when there is no room for all keys.
    assert_eq!(scene.draw(24, 24).0[23], " ↑↓ choose  Esc close");
    assert_eq!(scene.draw(14, 24).0[23], " Esc close");
    scene.prompt = Some(DashboardInlinePrompt::Filter {
        query: "login".into(),
    });
    let (rows, _) = scene.draw(80, 24);
    assert!(rows[23].starts_with(" Show only login█"), "{}", rows[23]);
}

#[test]
fn the_list_does_not_move_with_the_cursor() {
    for tab in [ActivityTab::Board, ActivityTab::Agents] {
        let mut scene = Scene::new(tab, 12);
        scene.posts = (1..=12).map(post).collect();
        scene.posts_total = 12;
        let mut places = Vec::new();
        for index in 0..12 {
            scene.cursor = match tab {
                ActivityTab::Board => BoardCursor::Post(index),
                _ => BoardCursor::Agent(index),
            };
            scene.body = vec!["line".into(); index * 5 + 1];
            let layout = scene.draw(120, 40).1;
            places.push((layout.list, layout.pane.y));
        }
        places.dedup();
        assert_eq!(places.len(), 1, "{tab:?} {places:?}");
    }
}

#[test]
fn a_bar_is_only_full_when_everything_is_done() {
    let parts = |done, running, total| {
        let progress = Progress {
            done,
            running,
            total,
        };
        progress.parts(4)
    };
    assert_eq!(parts(5, 0, 5), (4, 0));
    assert_eq!(parts(4, 0, 5), (3, 0), "one task is left");
    assert_eq!(parts(4, 1, 5), (3, 1));
    assert_eq!(parts(1, 1, 3), (1, 2));
    assert_eq!(parts(1, 0, 20), (1, 0), "the first task is visible");
    assert_eq!(parts(0, 1, 20), (0, 1));
    assert_eq!(parts(0, 0, 3), (0, 0));
    assert_eq!(parts(0, 0, 0), (0, 0));
}

#[test]
fn progress_is_never_wider_or_shorter_than_its_cells() {
    for total in 0..12 {
        for done in 0..=total + 1 {
            for running in 0..=total {
                let progress = Progress {
                    done,
                    running,
                    total,
                };
                for cells in [0, 4, 8] {
                    let width: usize = progress
                        .spans(cells)
                        .iter()
                        .map(|s| s.content.width())
                        .sum();
                    assert_eq!(width, progress.width(cells), "{progress:?}");
                }
            }
        }
    }
}
