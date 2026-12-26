use super::*;

#[test]
fn the_commands_are_read_the_way_people_type_them() {
    let size = |words: &[&str]| {
        Some(Command::AutoCompact(
            words.iter().map(|word| word.to_string()).collect(),
        ))
    };
    let keep = |text: &str| Some(Command::Compact(Some(text.into())));
    for (input, command) in [
        ("/context", Some(Command::Context { all: false })),
        ("  /context  all ", Some(Command::Context { all: true })),
        ("/context summary", Some(Command::Summary)),
        ("/context debug", Some(Command::Debug)),
        ("/context everything", Some(Command::Help("context"))),
        ("/autocompact", size(&[])),
        ("/autocompact 300k", size(&["300k"])),
        ("/autocompact help", Some(Command::Help("autocompact"))),
        ("/compact", Some(Command::Compact(None))),
        ("/compact keep the API schema", keep("keep the API schema")),
        ("/compact រក្សា API", keep("រក្សា API")),
        ("/compact model names", keep("model names")),
        ("/compact help", Some(Command::Help("compact"))),
        // Other commands.
        ("/compact mode", None),
        ("/compact mode reactive", None),
        ("/compact-notifications on", None),
        ("/contexts", None),
        ("compact this", None),
    ] {
        assert_eq!(parse(input), command, "{input}");
    }
}

#[test]
fn an_answer_of_the_engine_becomes_a_card() {
    let mut state = RemoteCompaction {
        show_all_of_context: true,
        ..Default::default()
    };
    let usage = ContextUsage {
        window: 200_000,
        used: 50_000,
        ..Default::default()
    };
    let answer = serde_json::json!({"context_usage": usage});
    let card = |state: &mut RemoteCompaction, command, data| {
        let mut card: serde_json::Value =
            serde_json::from_str(&card_for(state, command, data, "text")?.content).ok()?;
        let usage = serde_json::from_value(card["usage"].take()).ok()?;
        Some((usage, card["all"].as_bool()?))
    };
    assert_eq!(
        card(&mut state, "context", &answer),
        Some((usage.clone(), true))
    );
    assert_eq!(card(&mut state, "context", &answer), Some((usage, false)));
    let in_words = card_for(&mut state, "autocompact", &answer, "at 400k").unwrap();
    assert_eq!(
        (in_words.role.as_str(), in_words.content.as_str()),
        ("system", "at 400k")
    );
    assert!(card_for(&mut state, "info", &answer, "text").is_none());
    let summary = serde_json::json!({"summary": "so far", "summarized_messages": 30});
    let shown = card_for(&mut state, "context", &summary, "Instead of 30:\n\nso far").unwrap();
    assert_eq!(shown.role, "system");
    assert!(shown.content.ends_with("so far"));
    // An engine that does not know these sizes yet.
    let older = serde_json::json!({"token_breakdown": {"total_used": 1}});
    assert_eq!(card(&mut state, "context", &older), None);
}

#[test]
fn an_older_engine_is_explained_instead_of_its_error() {
    let mut app = crate::tui::app::tests::create_test_app();
    let old = "This command accepts only status, show, or stats";
    assert!(!explain_older_engine(&mut app, old), "nobody has asked");
    app.remote_compaction.asked_for_context = true;
    assert!(!explain_older_engine(&mut app, "Session is busy"));
    app.remote_compaction.asked_for_context = true;
    assert!(explain_older_engine(&mut app, old));
    let shown: Vec<_> = app.display_messages().iter().map(|m| &m.content).collect();
    assert!(shown[0].contains("rayu update"), "{shown:?}");
    assert_eq!(shown.len(), 2, "and what the window itself knows");
}
