use super::*;
use crate::protocol::{SwarmMemberRuntime, SwarmMemberStatus};
use std::time::Instant;
use tokio::sync::mpsc;

fn who(id: &str) -> SwarmPostAgent {
    SwarmPostAgent {
        session_id: id.into(),
        ..Default::default()
    }
}

fn say<'a>(from: &str, to: &[&str], text: &'a str) -> Draft<'a> {
    Draft {
        kind: "message",
        from: who(from),
        to: to.iter().map(|id| who(id)).collect(),
        channel: None,
        status: None,
        text,
    }
}

fn numbers(posts: &Option<SwarmPosts>) -> Vec<u64> {
    let posts = posts.as_ref().map(|posts| posts.items.as_slice());
    posts.into_iter().flatten().map(|p| p.number).collect()
}

fn member(id: &str, task: Option<&str>, swarm_id: &str) -> SwarmMember {
    let (event_tx, _) = mpsc::unbounded_channel();
    SwarmMember {
        session_id: id.into(),
        event_tx,
        event_txs: HashMap::new(),
        working_dir: None,
        swarm_id: Some(swarm_id.into()),
        swarm_enabled: true,
        status: "running".into(),
        detail: None,
        task_label: task.map(str::to_string),
        friendly_name: Some(format!("{id}-name")),
        report_back_to_session_id: None,
        latest_completion_report: None,
        role: "agent".into(),
        joined_at: Instant::now(),
        last_status_change: Instant::now(),
        is_headless: true,
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: SwarmMemberRuntime::default(),
    }
}

fn members(swarm_id: &str) -> Arc<RwLock<HashMap<String, SwarmMember>>> {
    Arc::new(RwLock::new(HashMap::from([
        ("main".into(), member("main", None, swarm_id)),
        ("w1".into(), member("w1", Some("Login page"), swarm_id)),
        ("w2".into(), member("w2", Some("Cart"), swarm_id)),
    ])))
}

/// The board of the real daemon functions, which share one process.
fn board_of(swarm_id: &str) -> Vec<SwarmPost> {
    let (posts, _) = boards().new_posts(swarm_id, &mut None);
    posts.map(|posts| posts.items).unwrap_or_default()
}

#[test]
fn the_same_text_to_several_agents_is_one_post() {
    let mut boards = Boards::default();
    boards.post("s", say("main", &["w1"], "Use whole cents."), 1_000);
    boards.post("s", say("main", &["w2"], "Use whole cents."), 1_050);
    boards.post("s", say("w1", &["w2"], "Use whole cents."), 1_060);
    let (posts, _) = boards.new_posts("s", &mut None);
    let posts = posts.unwrap().items;
    assert_eq!(posts.len(), 2, "another agent said it too: {posts:?}");
    assert_eq!(posts[0].to, vec![who("w1"), who("w2")]);

    // Said to the same agent again, or much later, it is a new post.
    boards.post("s", say("main", &["w1"], "Use whole cents."), 1_100);
    boards.post(
        "s",
        say("main", &["w3"], "Use whole cents."),
        1_100 + SAME_POST_MS + 1,
    );
    let (posts, _) = boards.new_posts("s", &mut None);
    assert_eq!(numbers(&posts), vec![1, 2, 3, 4]);
}

#[test]
fn a_client_gets_everything_once_and_then_only_news() {
    let mut boards = Boards::default();
    let mut sent = None;
    let (posts, more) = boards.new_posts("s", &mut sent);
    let posts = posts.expect("an empty list tells the client to forget old posts");
    assert!(posts.complete && posts.items.is_empty() && !more);
    assert_eq!(boards.new_posts("s", &mut sent), (None, false));

    boards.post("s", say("main", &["w1"], "One"), 1);
    boards.post("s", say("main", &["w1"], "Two"), 2);
    let (posts, _) = boards.new_posts("s", &mut sent);
    assert_eq!(numbers(&posts), vec![1, 2]);
    assert!(!posts.unwrap().complete);

    // The first one went to one more agent, so it is sent again.
    boards.post("s", say("main", &["w2"], "One"), 3);
    boards.post("s", say("w1", &["main"], "Three"), 4);
    let (posts, _) = boards.new_posts("s", &mut sent);
    assert_eq!(numbers(&posts), vec![1, 3]);
    assert_eq!(boards.new_posts("s", &mut sent), (None, false));

    let (other, _) = boards.new_posts("other", &mut sent);
    assert!(other.unwrap().complete, "another swarm starts over");
}

#[test]
fn long_texts_and_many_posts_stay_within_limits() {
    let mut boards = Boards::default();
    let khmer = "ខ្ញុំ".repeat(MAX_SWARM_POST_BYTES);
    boards.post("s", say("w1", &["main"], &khmer), 1);
    let (posts, _) = boards.new_posts("s", &mut None);
    let long = &posts.unwrap().items[0];
    assert!(long.cut && long.text.len() <= MAX_SWARM_POST_BYTES);
    assert!(khmer.starts_with(&long.text));
    assert!(!boards.post("s", say("w1", &["main"], " \n "), 1), "empty");

    let mut sent = None;
    boards.new_posts("s", &mut sent);
    let line = "x".repeat(4_000);
    for n in 0..MAX_SWARM_POSTS as u64 + 50 {
        let text = format!("{n} {line}");
        boards.post("s", say("w1", &["main"], &text), n);
    }
    // In several events for a client that was there from the start.
    let (mut seen, mut bytes) = (Vec::new(), 0);
    for round in 0.. {
        let (posts, more) = boards.new_posts("s", &mut sent);
        let size: usize = posts
            .iter()
            .flat_map(|p| &p.items)
            .map(|p| p.text.len())
            .sum();
        assert!(size <= MAX_SWARM_POSTS_EVENT_BYTES, "{size}");
        bytes += size;
        seen.extend(numbers(&posts));
        if !more {
            assert!(round > 1);
            break;
        }
    }
    let last = MAX_SWARM_POSTS as u64 + 51;
    let newest = |count: usize| (last - count as u64 + 1..=last).collect::<Vec<_>>();
    assert_eq!(seen, newest(seen.len()));
    assert!((MAX_BOARD_BYTES - 5_000..=MAX_BOARD_BYTES).contains(&bytes));
    // Only the newest for one that comes now, in reading order.
    let (posts, more) = boards.new_posts("s", &mut None);
    let now = numbers(&posts);
    assert_eq!(now.last(), Some(&last));
    assert!(!more && now.is_sorted() && now.len() < seen.len());

    for n in 0..last {
        boards.post("short", say("w1", &["main"], &n.to_string()), n);
    }
    let (posts, _) = boards.new_posts("short", &mut None);
    assert_eq!(numbers(&posts), newest(MAX_SWARM_POSTS));
}

#[test]
fn the_quietest_swarm_makes_room() {
    let mut boards = Boards::default();
    for n in 0..MAX_BOARDS {
        boards.post(&format!("s{n}"), say("a", &["b"], "hi"), 1);
    }
    boards.post("s0", say("a", &["b"], "again"), 2);
    boards.post("new", say("a", &["b"], "hi"), 3);
    assert_eq!(boards.by_swarm.len(), MAX_BOARDS);
    assert!(boards.by_swarm.contains_key("s0") && !boards.by_swarm.contains_key("s1"));
}

#[tokio::test]
async fn tasks_messages_and_reports_carry_the_names_of_agents() {
    let swarm = "swarm-board-names";
    let members = members(swarm);
    record_task(swarm, "main", "w1", Some("Build the login page"), &members).await;
    record_task(swarm, "main", "w2", None, &members).await;
    let everyone = ["w1".to_string(), "w2".to_string()];
    record_message(
        swarm,
        "broadcast",
        "main",
        &everyone,
        None,
        "Stop.",
        &members,
    )
    .await;

    // The answer of the turn wins over the tail of all it wrote.
    live_status::observe(
        "w1",
        &crate::protocol::ServerEvent::TextDelta {
            text: "I look.".into(),
        },
    );
    let exec = crate::protocol::ServerEvent::ToolExec {
        id: "1".into(),
        name: "read".into(),
    };
    live_status::observe("w1", &exec);
    for text in ["**Done.**\n", "\n- one\n"] {
        live_status::observe(
            "w1",
            &crate::protocol::ServerEvent::TextDelta { text: text.into() },
        );
    }
    record_report(
        swarm,
        "w1",
        "main",
        "ready",
        Some("I look.\n\nDone."),
        &members,
    )
    .await;
    let tail = Some("I look.\n\n[Tool: read]");
    record_report(swarm, "w2", "main", "failed", tail, &members).await;
    members.write().await.get_mut("w2").unwrap().detail = Some("The model is busy".into());
    record_report(swarm, "w2", "main", "failed", tail, &members).await;
    record_report(swarm, "w2", "main", "stopped", None, &members).await;
    live_status::forget("w1");

    let posts = board_of(swarm);
    let first = &posts[0];
    assert_eq!(
        (first.kind.as_str(), first.text.as_str()),
        ("task", "Build the login page")
    );
    assert_eq!(first.from.name.as_deref(), Some("main-name"));
    assert_eq!(first.to[0].task.as_deref(), Some("Login page"));
    assert_eq!(posts[2].to.len(), 2);
    assert_eq!(posts[3].text, "**Done.**\n\n- one");
    assert_eq!(posts[3].status.as_deref(), Some("ready"));
    let last: Vec<&str> = posts[4..].iter().map(|post| post.text.as_str()).collect();
    assert_eq!(
        last,
        [
            "It ended with an error.",
            "The model is busy",
            "It was stopped."
        ],
        "why it failed says more than what it did before"
    );
}

#[tokio::test]
async fn a_plan_waits_until_it_is_answered() {
    let swarm = "swarm-board-plan";
    let members = members(swarm);
    let items = [PlanItem {
        content: "Add the table".into(),
        status: "queued".into(),
        priority: "high".into(),
        id: "table".into(),
        subsystem: None,
        file_scope: Vec::new(),
        blocked_by: Vec::new(),
        assigned_to: None,
    }];
    open_proposal(swarm, "w2", "main", &items, &members).await;
    let open = open_proposals(Some(swarm));
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].proposer.task.as_deref(), Some("Cart"));
    assert_eq!(open[0].items, items);
    assert!(open_proposals(None).is_empty());

    close_proposal(swarm, "main", "w2", "The plan is accepted.", &members).await;
    close_proposal(swarm, "main", "w2", "The plan is accepted.", &members).await;
    assert!(open_proposals(Some(swarm)).is_empty());
    let texts: Vec<String> = board_of(swarm).into_iter().map(|post| post.text).collect();
    assert_eq!(
        texts,
        [
            "A plan with 1 task\n\n- Add the table",
            "The plan is accepted."
        ]
    );
}

#[tokio::test]
async fn a_snapshot_gets_the_posts_of_the_swarm_it_is_for() {
    let swarm = "swarm-board-snapshot";
    let members = members(swarm);
    record_task(swarm, "main", "w1", Some("Build it"), &members).await;
    let mut snapshot = ProjectActivitySnapshot {
        my_swarm_members: vec![SwarmMemberStatus {
            session_id: "main".into(),
            runtime: SwarmMemberRuntime {
                swarm_id: Some(swarm.into()),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut sent = None;
    assert!(!add_new_posts(&mut snapshot, "stranger", &mut sent));
    assert_eq!(snapshot.posts, None);
    assert!(!add_new_posts(&mut snapshot, "main", &mut sent));
    assert_eq!(numbers(&snapshot.posts), vec![1]);
    add_new_posts(&mut snapshot, "main", &mut sent);
    assert_eq!(snapshot.posts, None, "nothing new");
}
