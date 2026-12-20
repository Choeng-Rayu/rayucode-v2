use super::*;
use crate::skill::SkillActivation;
use std::path::PathBuf;

fn skill(name: &str, description: &str) -> Skill {
    skill_with(name, description, SkillActivation::default())
}

fn skill_with(name: &str, description: &str, activation: SkillActivation) -> Skill {
    Skill {
        name: name.to_string(),
        description: description.to_string(),
        allowed_tools: None,
        content: String::new(),
        path: PathBuf::from(format!("/tmp/{name}/SKILL.md")),
        is_project_local: false,
        activation,
        search_text: std::sync::OnceLock::new(),
    }
}

/// Real descriptions from installed skills (superpowers, mattpocock, misc).
fn corpus() -> Vec<Skill> {
    vec![
        skill(
            "brainstorming",
            "You MUST use this before any creative work - creating features, building components, adding functionality, modifying behavior, or planning anything new, in software or out of it (a talk, a business, a renovation).",
        ),
        skill(
            "systematic-debugging",
            "Use when encountering any bug, test failure, or unexpected behavior, before proposing fixes",
        ),
        skill(
            "test-driven-development",
            "Use when implementing any feature or bugfix, before writing implementation code",
        ),
        skill(
            "writing-plans",
            "Use when you have a spec or requirements for a multi-step task, before touching code",
        ),
        skill(
            "verification-before-completion",
            "Use when about to claim work is complete, fixed, or passing, before committing or creating PRs - requires running verification commands and confirming output before making any success claims; evidence before assertions always",
        ),
        skill(
            "requesting-code-review",
            "Use when completing tasks, implementing major features, or before merging to verify work meets requirements",
        ),
        skill(
            "receiving-code-review",
            "Use when receiving code review feedback, before implementing suggestions, especially if feedback seems unclear or technically questionable",
        ),
        skill(
            "using-git-worktrees",
            "Use when starting feature work that needs isolation from current workspace or before executing implementation plans - ensures an isolated workspace exists via native tools or git worktree fallback",
        ),
        skill_with(
            "grill-me",
            "A relentless interview to sharpen a plan or design.",
            SkillActivation {
                disable_model_invocation: true,
                ..SkillActivation::default()
            },
        ),
        skill(
            "grilling",
            "Grill the user relentlessly about a plan, decision, or idea. Use when the user wants to stress-test their thinking, or uses any 'grill' trigger phrases.",
        ),
        skill(
            "free-port",
            "Find, release and restart whatever holds a TCP port (\"address already in use\", EADDRINUSE, \"port already in use\"). Kills the listener plus any supervisor that would respawn it.",
        ),
        skill(
            "defuddle",
            "Extract clean Markdown from HTML pages with Defuddle CLI.",
        ),
    ]
}

fn pick(message: &str) -> Option<String> {
    select_skill(message, &corpus(), AutoActivateThresholds::default()).map(|m| m.name)
}

#[test]
fn picks_debugging_for_a_failing_test() {
    assert_eq!(
        pick("this test keeps failing with an unexpected panic, can you find the bug").as_deref(),
        Some("systematic-debugging")
    );
}

#[test]
fn picks_free_port_for_address_in_use() {
    assert_eq!(
        pick("server won't start: address already in use on port 3000").as_deref(),
        Some("free-port")
    );
}

#[test]
fn picks_code_review_when_receiving_feedback() {
    assert_eq!(
        pick("I got code review feedback on my PR, help me go through the review comments")
            .as_deref(),
        Some("receiving-code-review")
    );
}

#[test]
fn picks_defuddle_for_html_to_markdown() {
    assert_eq!(
        pick("extract this HTML page as clean markdown").as_deref(),
        Some("defuddle")
    );
}

#[test]
fn ignores_small_talk_and_short_messages() {
    assert_eq!(pick("hi"), None);
    assert_eq!(pick("thanks!"), None);
    assert_eq!(pick("ok continue"), None);
}

#[test]
fn ignores_slash_commands_and_pure_pastes() {
    assert_eq!(pick("/systematic-debugging the test fails"), None);
    assert_eq!(pick("```\nerror: test failure unexpected bug\n```"), None);
}

#[test]
fn never_picks_disable_model_invocation_skills() {
    // "grill me on my plan" names grill-me exactly, but it is user-only.
    let picked = pick("grill me relentlessly on this plan and design");
    assert_ne!(picked.as_deref(), Some("grill-me"));
    let ranked = rank_skills("grill me relentlessly on this plan and design", &corpus());
    assert!(ranked.iter().all(|(name, _)| name != "grill-me"));
}

#[test]
fn auto_activate_false_opts_out() {
    let skills = vec![skill_with(
        "free-port",
        "Find and release whatever holds a TCP port (address already in use)",
        SkillActivation {
            auto_activate: Some(false),
            ..SkillActivation::default()
        },
    )];
    assert!(rank_skills("address already in use on port 3000", &skills).is_empty());
}

#[test]
fn ambiguous_messages_select_nothing() {
    // Two equally matching skills: the margin rule must refuse to guess.
    let skills = vec![
        skill(
            "alpha-deploy",
            "Deploy the kubernetes cluster to production",
        ),
        skill("beta-deploy", "Deploy the kubernetes cluster to staging"),
    ];
    assert_eq!(
        select_skill(
            "deploy the kubernetes cluster",
            &skills,
            AutoActivateThresholds::default()
        ),
        None
    );
}

#[test]
fn trigger_phrases_boost_their_skill() {
    let skills = vec![
        skill_with(
            "release-notes",
            "Draft a changelog entry",
            SkillActivation {
                triggers: vec!["cut a release".to_string(), "changelog".to_string()],
                ..SkillActivation::default()
            },
        ),
        skill("free-port", "Release whatever holds a TCP port"),
    ];
    let picked = select_skill(
        "let's cut a release for v3.1",
        &skills,
        AutoActivateThresholds::default(),
    );
    assert_eq!(picked.map(|m| m.name).as_deref(), Some("release-notes"));
}

#[test]
fn selection_reports_runner_up_for_logging() {
    let picked = select_skill(
        "this test keeps failing with an unexpected panic, can you find the bug",
        &corpus(),
        AutoActivateThresholds::default(),
    )
    .expect("debugging should be selected");
    assert!(picked.score >= AutoActivateThresholds::default().min_score);
    if let Some((_, second)) = picked.runner_up {
        assert!(picked.score >= second * AutoActivateThresholds::default().margin);
    }
}

#[test]
fn small_skill_sets_still_clear_the_floor() {
    // A user with only a couple of skills must still get matches: IDF is
    // smoothed so the absolute floor does not depend on install count.
    let skills = vec![
        skill(
            "free-port",
            "Find and release whatever holds a TCP port (address already in use)",
        ),
        skill("defuddle", "Extract clean Markdown from HTML pages"),
    ];
    let picked = select_skill(
        "server fails: address already in use on port 3000",
        &skills,
        AutoActivateThresholds::default(),
    );
    assert_eq!(picked.map(|m| m.name).as_deref(), Some("free-port"));
}

#[test]
fn stem_and_prefix_matching_join_word_forms() {
    assert_eq!(stem("failing"), "fail");
    assert_eq!(stem("failures"), "fail");
    assert!(token_matches("debug", "debugg"));
    assert!(!token_matches("cat", "catalog"));
}

#[test]
fn scope_gating_suppresses_workflow_skills_on_micro_edits_without_blocking_real_debugging() {
    let skills = corpus();
    assert!(
        select_skill(
            "Fix typo in README.md:12",
            &skills,
            AutoActivateThresholds::default(),
        )
        .is_none(),
        "trivial typo micro-edit should not auto-activate a heavy workflow skill"
    );
    assert!(
        select_skill(
            "Fix off-by-one bug in src/window.rs:42",
            &skills,
            AutoActivateThresholds::default(),
        )
        .is_none(),
        "localized file:line fix should go straight to targeted read/edit"
    );
    assert!(
        select_skill(
            "Fix typo/off-by-one bug in src/window.rs:210 using read and edit and verify with rustc --test src/window.rs -o /tmp/bench_sk && /tmp/bench_sk.",
            &skills,
            AutoActivateThresholds::default(),
        )
        .is_none(),
        "localized file:line fix with inline verification command must still be scope-gated"
    );
    let debug_pick = select_skill(
        "Investigate intermittent test failures and unexpected crashes in auth",
        &skills,
        AutoActivateThresholds::default(),
    );
    assert_eq!(
        debug_pick.map(|m| m.name).as_deref(),
        Some("systematic-debugging")
    );
}
