use super::*;

fn frame(value: Value) -> Frame {
    let Value::Object(frame) = value else {
        panic!("not an object");
    };
    frame
}

fn incoming(value: Value) -> Incoming {
    Incoming::new(frame(value)).unwrap()
}

fn delta(text: &str, of: &str) -> Event {
    let delta = json!({"v": 1, "ev": "text_delta", "seq": 7, "text": text, "message_id": of});
    incoming(delta).event
}

fn read(taken: &Taken) -> Vec<Value> {
    let frames = taken.frames.iter();
    frames
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

/// What is kept has to be counted right, or the limits mean nothing.
fn assert_counted(events: &Events) {
    let sizes: usize = events.kept.iter().map(|event| event.size).sum();
    assert_eq!(events.bytes, sizes);
}

#[test]
fn what_waits_is_put_together() {
    let mut events = Events::new();
    assert!(events.take().is_none());
    events.add(delta("Hel", "a"), true);
    events.add(delta("lo \"សួស្តី\"\n", "a"), true);
    events.add(delta("Bye", "b"), true);
    let mut thought = json!({"ev": "reasoning_delta", "session_id": "s", "text": "hm"});
    events.add(incoming(thought.clone()).event, true);
    events.add(incoming(thought.clone()).event, true);
    for used in 1..4 {
        let usage = json!({"ev": "token_usage", "input": used});
        events.add(incoming(usage).event, true);
    }
    // An answer is never replaced by what comes later.
    for id in 1..3 {
        let answer = json!({"ev": "runtime_info", "model": "a", "reply_to": id});
        events.add(incoming(answer).event, true);
    }
    assert_counted(&events);
    let taken = events.take().unwrap();
    thought["text"] = json!("hmhm");
    assert_eq!(taken.first, 1);
    let expected = json!([
        {"v": 1, "ev": "text_delta", "seq": 7, "text": "Hello \"សួស្តី\"\n", "message_id": "a"},
        {"v": 1, "ev": "text_delta", "seq": 7, "text": "Bye", "message_id": "b"},
        thought,
        {"ev": "token_usage", "input": 3},
        {"ev": "runtime_info", "model": "a", "reply_to": 1},
        {"ev": "runtime_info", "model": "a", "reply_to": 2},
    ]);
    assert_eq!(Value::Array(read(&taken)), expected);
    assert_counted(&events);
    // What was sent stays as it was. The next piece is a new event.
    events.add(delta("more", "b"), true);
    assert!(
        events
            .take()
            .is_some_and(|it| it.first == 7 && it.frames.len() == 1)
    );
    assert!(events.take().is_none());
}

#[test]
fn a_phone_that_comes_back_gets_what_it_has_missed() {
    let mut events = Events::new();
    let text = |n: u64| incoming(json!({"ev": "tool_start", "n": n})).event;
    for n in 1..=5 {
        events.add(text(n), true);
    }
    assert_eq!(events.take().unwrap().frames.len(), 5);
    events.add(text(6), false);
    // It has got three of them before the connection broke.
    assert!(events.resume(3));
    let taken = events.take().unwrap();
    assert_eq!(taken.first, 4);
    let numbers: Vec<_> = read(&taken).iter().map(|it| it["n"].clone()).collect();
    assert_eq!(numbers, [4, 5, 6]);
    assert_counted(&events);
    for (after, is_fine) in [
        (7, false),
        (u64::MAX - 1, false),
        (2, false),
        (6, true),
        (6, true),
    ] {
        assert_eq!(events.resume(after), is_fine, "{after}");
    }
    assert_eq!(events.bytes, 0);
    events.add(text(7), true);
    assert_eq!(events.take().unwrap().first, 7);
    assert!(!Events::new().resume(1) && Events::new().resume(0));
}

#[test]
fn only_what_nobody_waits_for_is_dropped() {
    let large =
        |n: u64| incoming(json!({"ev": "tool_start", "n": n, "x": "x".repeat(200_000)})).event;
    // The phone is there, but slow.
    let mut events = Events::new();
    for n in 1..=40 {
        events.add(large(n), true);
    }
    assert!(events.bytes > 2 * KEEP_BYTES);
    let mut sent = 0;
    while let Some(taken) = events.take() {
        assert_eq!(taken.first, sent + 1);
        assert!(taken.size < AT_ONCE + 250_000);
        sent += taken.frames.len() as u64;
    }
    assert_eq!(sent, 40);
    // What it has got is dropped with the next event.
    events.add(large(41), true);
    assert!(events.bytes <= KEEP_BYTES);
    // It is away: only the newest is kept, and the gap can be seen.
    for n in 42..=100 {
        events.add(large(n), false);
    }
    assert!(events.bytes <= KEEP_BYTES);
    assert!(!events.resume(40));
    let taken = events.take().unwrap();
    assert!(taken.first > 42);
    assert_counted(&events);
    // One event that is larger than all of that is kept anyway.
    let mut events = Events::new();
    let huge = json!({"ev": "tool_start", "x": "x".repeat(KEEP_BYTES)});
    events.add(incoming(huge).event, false);
    assert_eq!(events.take().unwrap().frames.len(), 1);
    // Many small ones have a limit too.
    let mut events = Events::new();
    for n in 0..KEEP_EVENTS as u64 + 50 {
        events.add(incoming(json!({"ev": "tool_start", "n": n})).event, false);
    }
    assert_eq!(events.kept.len(), KEEP_EVENTS);
}

#[test]
fn what_the_phone_does_not_show_is_left_out() {
    for ev in SKIPPED {
        assert!(Incoming::new(frame(json!({"ev": ev}))).is_none(), "{ev}");
        assert!(
            Incoming::new(frame(json!({"ev": ev, "reply_to": 1}))).is_some(),
            "{ev}"
        );
    }
    assert!(Incoming::new(frame(json!({"text": "x"}))).is_none());
    // A part without a text is passed on as it is.
    let odd = json!({"ev": "text_delta", "text": null, "message_id": "a"});
    let mut events = Events::new();
    events.add(incoming(odd.clone()).event, true);
    assert_eq!(read(&events.take().unwrap()), [odd]);
}

#[test]
fn the_list_of_models_is_compared_without_its_counters() {
    let info = |count: u64, effort: &str| {
        let routes = json!([{"model": "a", "usage": {"count": count}}]);
        incoming(
            json!({"ev": "runtime_info", "model": "a", "reasoning_effort": effort, "routes": routes}),
        )
    };
    assert_eq!(info(1, "low").models, info(2, "low").models);
    assert_ne!(info(1, "low").models, info(1, "high").models);
    let mut events = Events::new();
    events.add(info(1, "low").event, true);
    let told = read(&events.take().unwrap());
    assert_eq!(told[0]["routes"], json!([{"model": "a"}]));
}

#[test]
fn long_outputs_are_cut_and_large_pictures_stay_on_the_computer() {
    let long = "ក".repeat(90_000);
    let is_short = |text: &Value| {
        let text = text.as_str().unwrap();
        assert!(
            text.contains("… 78000 more characters are on the computer …"),
            "{}",
            text.len()
        );
        assert_eq!(text.chars().filter(|c| *c == 'ក').count(), LONG_OUTPUT);
    };
    let take = |value: Value| {
        let mut events = Events::new();
        events.add(incoming(value).event, true);
        read(&events.take().unwrap()).remove(0)
    };
    is_short(&take(json!({"ev": "tool_done", "output": long}))["output"]);
    assert_eq!(
        take(json!({"ev": "tool_done", "output": null}))["output"],
        Value::Null
    );
    let exact = "x".repeat(LONG_OUTPUT);
    assert_eq!(
        take(json!({"ev": "tool_done", "output": exact}))["output"],
        exact
    );

    let input = json!({"content": long, "edits": [{"new": long}, 5]});
    let picture = |size: usize| json!({"data": "A".repeat(size)});
    let history = take(json!({
        "ev": "history",
        "reply_to": 1,
        "messages": [
            {"role": "tool", "content": long, "tool": {"name": "write", "input": input}},
            {"role": "assistant", "content": long},
            {"role": "tool"},
            7,
        ],
        "images": [picture(390_000), picture(390_001), picture(400_001), picture(390_000),
            picture(390_000), picture(390_000), picture(390_000), picture(390_000),
            picture(390_000), 7, {}],
    }));
    let messages = &history["messages"];
    is_short(&messages[0]["content"]);
    is_short(&messages[0]["tool"]["input"]["content"]);
    is_short(&messages[0]["tool"]["input"]["edits"][0]["new"]);
    assert_eq!(
        messages[1]["content"], long,
        "what the AI says is never cut"
    );
    assert_eq!(messages[2], json!({"role": "tool"}));
    let images = history["images"].as_array().unwrap();
    let sizes: Vec<_> = images
        .iter()
        .map(|it| it["data"].as_str().map(str::len))
        .collect();
    let big = Some(390_000);
    // The newest ones, as long as there is room.
    let expected = [
        Some(0),
        Some(0),
        Some(0),
        big,
        big,
        big,
        big,
        big,
        big,
        None,
        None,
    ];
    let _: &[_] = &expected;
    assert_eq!(sizes[2..], expected[2..]);
    let kept: usize = sizes.iter().flatten().sum();
    assert!(kept <= PICTURES_OF_A_PAGE && kept > PICTURES_OF_A_PAGE - LARGE_PICTURE);
}

#[test]
fn a_page_that_the_app_could_not_open_is_answered_with_an_error() {
    let huge = "x".repeat(25 << 20);
    let messages = json!([{"role": "assistant", "content": huge}]);
    let answer = json!({"ev": "history", "reply_to": 5, "messages": messages});
    let mut events = Events::new();
    events.add(incoming(answer).event, true);
    let told = read(&events.take().unwrap()).remove(0);
    assert_eq!(
        (&told["reply_to"], &told["code"]),
        (&json!(5), &json!("too_large"))
    );
    // Nobody has asked for this one.
    assert!(Incoming::new(frame(json!({"ev": "session_note", "text": huge}))).is_none());
}
