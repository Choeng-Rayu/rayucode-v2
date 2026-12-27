//! Names, times and sentences.

use super::super::crew::{doing, progress_of, some_names, state_of, tally};
use super::super::words::{
    ago, first_line, first_sentence, long_time, reason, short_time, tool_words,
};
use super::*;
use crate::protocol::{AgentAttention, AgentAttentionKind};
use rayucode_tui_render::swarm_board::AgentState;

fn crew(members: &[SwarmMemberStatus]) -> Crew {
    Crew::new(members, MAIN)
}

fn names(crew: &Crew) -> Vec<&str> {
    crew.members.iter().map(|m| m.name.as_str()).collect()
}

/// State, words and time of an agent.
fn says(agent: &SwarmMemberStatus) -> (AgentState, String, String) {
    doing(agent, &Waits::default(), false, Some("/home/me/shop"))
}

fn working(phase: &str, tool: Option<&str>, target: Option<&str>) -> SwarmMemberStatus {
    let mut agent = agent(1, "Login page", "running");
    agent.runtime.live_status = Some(SwarmLiveStatus {
        phase: phase.into(),
        tool_name: tool.map(str::to_string),
        tool_target: target.map(str::to_string),
        elapsed_ms: 60_000,
        step_ms: Some(11_400),
        ..Default::default()
    });
    agent
}

#[test]
fn times_are_short_and_plain() {
    let short: Vec<String> = [0, 59, 60, 100, 3599, 3600, 7500].map(short_time).into();
    assert_eq!(
        short,
        [
            "0s", "59s", "1m 00s", "1m 40s", "59m 59s", "1h 00m", "2h 05m"
        ]
    );
    let long: Vec<String> = [5, 59, 60, 119, 3600, 3900, 7200].map(long_time).into();
    assert_eq!(
        long,
        ["5 s", "59 s", "1 min", "2 min", "1 h", "1 h 5 min", "2 h"]
    );
    assert_eq!(ago(100_000, 104_000), "just now");
    assert_eq!(ago(100_000, 220_000), "2 min ago");
    assert_eq!(ago(100_000, 1_000), "just now", "the clocks may differ");
}

#[test]
fn a_name_is_the_first_sentence_of_the_task() {
    for (task, name) in [
        (
            "Build the login page. Work only on this part.",
            "Build the login page",
        ),
        ("Login page", "Login page"),
        ("Update v1.2 to 2.0", "Update v1.2 to 2.0"),
        ("Is the price right? Check it.", "Is the price right"),
        ("Fix.\n It", "Fix. It"),
        ("សរសេរទំព័រជំនួយ។ ធ្វើតែផ្នែកនេះ", "សរសេរទំព័រជំនួយ"),
        ("  \n ", ""),
    ] {
        assert_eq!(first_sentence(task), name);
    }
}

#[test]
fn tools_are_verbs() {
    let project = Some("/home/me/shop/");
    let words = |tool, intent, target| tool_words(tool, intent, target, project);
    for (tool, intent, target, expected) in [
        (
            "read",
            Some("Read it"),
            Some("/home/me/shop/src/cart.ts"),
            "reading src/cart.ts",
        ),
        ("write", None, Some("README.md"), "writing README.md"),
        ("multiedit", None, None, "changing files"),
        (
            "bash",
            Some("Run the tests"),
            Some("npm test"),
            "running: run the tests",
        ),
        (
            "bash",
            Some("OAuth check"),
            Some("npm test"),
            "running: OAuth check",
        ),
        ("bash", None, Some("npm test"), "running npm test"),
        ("agentgrep", None, Some("fn main"), "searching for fn main"),
        ("todo", Some("x"), None, "updating its tasks"),
        (
            "swarm",
            Some("Ask about the API"),
            None,
            "ask about the API",
        ),
        ("mcp__figma__get_file", None, None, "using figma get file"),
        (
            "own_tool",
            Some("Look around"),
            None,
            "working: look around",
        ),
    ] {
        assert_eq!(words(tool, intent, target), expected, "{tool}");
    }
    let long = format!("/other/{}/deep/file.rs", "folder/".repeat(12));
    assert_eq!(words("read", None, Some(&long)), "reading …/deep/file.rs");
}

#[test]
fn the_first_line_is_without_markdown() {
    for (markdown, line) in [
        (
            "**Done.** See [the page](https://example.com/a_b).",
            "Done. See the page.",
        ),
        (
            "\n\n### The user on every page\n\nUse it.",
            "The user on every page",
        ),
        ("---\n- [ ] `user.id` is a *number*", "user.id is a number"),
        ("```ts\nconst a = b * c\n```", "const a = b * c"),
        ("2 * 3 = 6, see [1]", "2 * 3 = 6, see [1]"),
        ("some_long_name and __init__", "some_long_name and init"),
        ("🙂", "🙂"),
        ("", ""),
    ] {
        assert_eq!(first_line(markdown), line);
    }
    assert_eq!(
        reason("Forbidden (HTTP 403): busy request_id: rv2_1"),
        "Forbidden (HTTP 403): busy"
    );
    assert_eq!(reason("request_id: 5"), "request_id: 5");
}

#[test]
fn agents_are_called_after_their_task_in_the_order_they_started() {
    let mut members = team();
    members.reverse();
    let all = crew(&members);
    assert_eq!(
        names(&all),
        ["Main agent", "Login page", "Cart", "Tests", "Help page"]
    );
    assert_eq!(all.members[1].animal, "fox");

    // The same task twice, none at all, and a very long one.
    members[0].task_label = Some("Cart".into());
    members[1].task_label = None;
    members[3].task_label = Some("Write about ".repeat(20));
    let all = crew(&members);
    let names = names(&all);
    assert_eq!(names[2], "Cart (tiger)");
    assert_eq!(names[3], "whale");
    assert_eq!(names[4], "Cart (cow)");
    assert!(names[1].chars().count() <= 40 && names[1].ends_with('…'));
}

#[test]
fn agents_of_agents_stand_behind_them_and_strangers_are_left_out() {
    let mut members = team();
    members[3].report_back_to_session_id = Some(id(1));
    let mut stranger = agent(5, "Other work", "running");
    stranger.report_back_to_session_id = None;
    members.push(stranger);
    let all = crew(&members);
    assert_eq!(
        names(&all),
        ["Main agent", "Login page", "Tests", "Cart", "Help page"]
    );
    assert_eq!(all.members[2].depth, 2);
    assert_eq!(all.members[2].parent, Some(1));
    // The same team around the chat of one of the agents.
    assert_eq!(Crew::new(&members, &id(3)).members.len(), 5);
    assert_eq!(Crew::new(&members, "unknown").members.len(), 0);

    // A loop in the data ends.
    members[0].report_back_to_session_id = Some(id(1));
    assert!(crew(&members).members.len() <= 5);
}

#[test]
fn says_what_an_agent_does_right_now() {
    let read = working(
        "running_tool",
        Some("read"),
        Some("/home/me/shop/README.md"),
    );
    assert_eq!(
        says(&read),
        (
            AgentState::Working,
            "reading README.md".into(),
            "11s".into()
        )
    );
    assert_eq!(says(&working("thinking", None, None)).1, "thinking");
    assert_eq!(says(&working("streaming", None, None)).1, "writing");
    assert_eq!(
        says(&working("sending", None, None)).1,
        "waiting for the model"
    );

    let mut done = agent(1, "Login page", "ready");
    done.runtime.elapsed_secs = Some(121);
    assert_eq!(
        says(&done),
        (AgentState::Done, "done in 2 min".into(), "".into())
    );
    done.todo_progress = Some((1, 3));
    assert_eq!(says(&done).1, "ended after 2 min");

    let mut failed = agent(1, "Login page", "failed");
    failed.detail = Some("The model is busy request_id: 5".into());
    assert_eq!(
        says(&failed),
        (
            AgentState::Failed,
            "failed: The model is busy".into(),
            "".into()
        )
    );

    let mut silent = working("thinking", None, None);
    silent.runtime.stalled_secs = Some(300);
    assert_eq!(
        says(&silent),
        (
            AgentState::Stuck,
            "no sign of life for 5 min".into(),
            "".into()
        )
    );
    let main = doing(&done, &Waits::default(), true, None);
    assert_eq!(main.1, "waits for your next message");
    let new = SwarmMemberStatus {
        status: "queued".into(),
        ..agent(1, "Login page", "")
    };
    assert_eq!(says(&new).1, "starts in a moment");
}

#[test]
fn only_an_agent_that_goes_on_has_running_tasks() {
    let mut member = agent(1, "Login page", "running");
    assert_eq!(progress_of(&member, AgentState::Working), None);
    member.todo_progress = Some((1, 3));
    member.runtime.todo_statuses = ["completed", "in_progress", "pending"]
        .map(str::to_string)
        .into();
    let running = |state| progress_of(&member, state).unwrap().running;
    assert_eq!(running(AgentState::Working), 1);
    assert_eq!(running(AgentState::Waiting), 1);
    assert_eq!(running(AgentState::Done), 0);
    assert_eq!(running(AgentState::Failed), 0);
}

#[test]
fn says_for_whom_an_agent_waits() {
    let (login, here) = (agent(1, "Login page", "ready"), id(1));
    let mut waits = Waits::default();
    waits.others.insert(&here, vec!["Cart".into()]);
    let (state, text, _) = doing(&login, &waits, false, None);
    assert_eq!(
        (state, text.as_str()),
        (AgentState::Waiting, "waits for Cart")
    );
    let names = |count: usize| vec!["Cart".to_string(); count];
    assert_eq!(some_names(&names(2)), "Cart and Cart");
    assert_eq!(some_names(&names(5)), "5 agents");

    waits.asking.insert(&here, 8);
    let (state, text, time) = doing(&login, &waits, false, None);
    assert_eq!(state, AgentState::NeedsYou);
    assert_eq!((text.as_str(), time.as_str()), ("waits for you", "8s"));
}

#[test]
fn every_agent_counts_once() {
    let mut members = team();
    members[1].runtime.stalled_secs = Some(400);
    members[2].status = "failed".into();
    let mut waits = Waits::default();
    let third = id(3);
    waits.asking.insert(&third, 1);
    let tally = tally(&members, MAIN, &waits).unwrap();
    assert_eq!(tally.agents(), 4, "the main agent is not counted");
    assert_eq!(
        (tally.stuck, tally.failed, tally.needs_you, tally.done),
        (1, 1, 1, 1)
    );
    assert_eq!(super::super::crew::tally(&members[..1], MAIN, &waits), None);
}

#[test]
fn a_question_of_an_agent_does_not_block_the_main_agent() {
    // The server keeps the questions of agents with the main agent.
    let asks = |kind| {
        let mut member = team().remove(0);
        member.status = "running".into();
        member.runtime.pending_attention = Some(AgentAttention {
            kind,
            summary: "bash".into(),
            request_id: None,
            since_epoch_ms: None,
        });
        member
    };
    let state = |kind, main| state_of(&asks(kind), &Waits::default(), main);
    use AgentAttentionKind::{Permission, Question};
    assert_eq!(state(Permission, true), AgentState::Working);
    assert_eq!(state(Permission, false), AgentState::NeedsYou);
    assert_eq!(state(Question, true), AgentState::NeedsYou);
}
