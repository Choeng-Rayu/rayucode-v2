use super::tools::*;
use serde_json::{Value, json};
use std::sync::Arc;

fn delta(text: &str) -> Value {
    json!({"ev": "text_delta", "session_id": "c1", "message_id": "m", "text": text})
}

fn text_of(frames: &[Value]) -> String {
    let deltas = frames.iter().filter(|it| it["ev"] == "text_delta");
    deltas.map(|it| it["text"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn what_a_phone_may_not_do_never_reaches_the_engine() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("full_manage").await;
    phone.attach("look", "view").await;
    let engine = lab.engine(0).unwrap();
    assert_eq!(engine.role, "view");
    let only = "only be done on the computer";
    phone
        .is_refused("look", 2, "send_message", json!({"content": "x"}), only)
        .await;
    phone
        .is_refused("look", 3, "set_api_key", json!({"api_key": "x"}), only)
        .await;
    let command = json!({"command": "phone", "args": ["may", "x", "full_manage"]});
    phone
        .is_refused("look", 4, "runtime_command", command.clone(), only)
        .await;
    phone
        .is_refused("look", 5, "global_runtime_command", command, only)
        .await;
    phone.ask("look", 6, "get_history", json!({"limit": 5}));
    assert_eq!(phone.answer(6).await["ev"], "ok");
    assert_eq!(engine.reqs(), ["attach_session", "get_history"]);
    let answer = phone.answer(2).await;
    assert_eq!(
        (&answer["code"], &answer["detail_code"]),
        (&json!("unsupported"), &json!("not_allowed_from_phone"))
    );

    phone.open("take", "drive", None);
    let folder = json!({"working_dir": "/tmp"});
    phone
        .is_refused("take", 21, "create_session", folder, "once on the computer")
        .await;
    let shop = lab.home.path().join("shop");
    phone.say(json!({"t": "watch", "on": true}));
    phone.hears("the list", |it| it["t"] == "chats").await;
    phone.ask(
        "take",
        22,
        "create_session",
        json!({"working_dir": shop, "system_prompt": "evil"}),
    );
    assert_eq!(phone.answer(22).await["ev"], "attached");
    let created = lab.engine(1).unwrap().asked().remove(0);
    assert_eq!(
        created,
        json!({"id": 22, "req": "create_session", "working_dir": shop})
    );
}

#[tokio::test]
async fn the_computer_can_allow_more_or_less_at_any_time() {
    let lab = lab().await;
    let (phone, me, _) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let full = json!({"mode": "full_manage"});
    phone
        .is_refused(
            "x",
            2,
            "set_permission_mode",
            full.clone(),
            "Allow it on the computer",
        )
        .await;
    let status = lab
        .command(&["may", &me.public_text(), "full_manage"])
        .await
        .unwrap();
    assert_eq!(status["phones"][0]["may"], "full_manage");
    phone
        .hears("more", |it| {
            it["may"] == "full_manage" && it["always"] == true
        })
        .await;
    phone.ask("x", 3, "set_permission_mode", full.clone());
    assert_eq!(phone.answer(3).await["ev"], "ok");
    lab.command(&["may", &me.public_text(), "default"])
        .await
        .unwrap();
    phone
        .is_refused(
            "x",
            4,
            "set_permission_mode",
            full,
            "Allow it on the computer",
        )
        .await;
    // What it writes from now on is asked about again.
    phone.ask("x", 5, "send_message", json!({"content": "go"}));
    let engine = lab.engine(0).unwrap();
    until("the message", || {
        engine.reqs().contains(&"send_message".into()).then_some(())
    })
    .await;
    let asked = engine.asked();
    let [.., mode, message] = &asked[..] else {
        unreachable!()
    };
    assert_eq!(
        (&mode["req"], &mode["mode"]),
        (&json!("set_permission_mode"), &json!("default"))
    );
    assert_eq!(message["content"], "go");
    assert!(
        mode["id"].as_u64() > Some(1 << 51),
        "the phone cannot answer this one"
    );
}

/// What the engine says about the mode comes on a way of its own. It can be
/// late.
#[tokio::test]
async fn a_mode_that_the_phone_has_not_heard_of_counts_too() {
    let lab = lab_with(Play {
        chosen: Some("full_manage"),
        times: hurry(),
        ..Play::default()
    })
    .await;
    let (phone, ..) = lab.pair("default").await;
    phone.open("x", "drive", None);
    phone.ask("x", 1, "attach_session", json!({}));
    phone.ask("x", 2, "send_message", json!({"content": "go"}));
    let engine = until("the line", || lab.engine(0)).await;
    until("the message", || {
        engine.reqs().contains(&"send_message".into()).then_some(())
    })
    .await;
    assert_eq!(
        engine.reqs(),
        ["attach_session", "set_permission_mode", "send_message"]
    );
    engine.say(delta("x"));
    phone.frame("the text", |it| it["ev"] == "text_delta").await;
    let more = json!({"content": "more"});
    phone
        .is_refused("x", 3, "soft_interrupt", more, "working without asking")
        .await;
}

#[tokio::test]
async fn what_was_allowed_for_ever_ends_with_the_right_to_do_so() {
    let lab = lab().await;
    let (phone, me, _) = lab.pair("full_manage").await;
    for line in ["x", "y"] {
        phone.attach(line, "drive").await;
    }
    let (always, once) = (lab.engine(0).unwrap(), lab.engine(1).unwrap());
    for (line, engine, decision) in [("x", &always, "allow_always"), ("y", &once, "allow")] {
        let question = json!({"ev": "permission_request", "session_id": "c1", "request_id": line});
        engine.say(question);
        phone
            .frame("the question", |it| it["request_id"] == line)
            .await;
        let answer = json!({"request_id": line, "decision": decision});
        phone.ask(line, 2, "permission_response", answer);
    }
    until("both answers", || {
        let is_answered = |it: &Engine| it.reqs().contains(&"permission_response".into());
        (is_answered(&always) && is_answered(&once)).then_some(())
    })
    .await;
    lab.command(&["may", &me.public_text(), "full_manage"])
        .await
        .unwrap();
    assert!(!always.is_closed(), "it may still do so");
    lab.command(&["may", &me.public_text(), "accept_edits"])
        .await
        .unwrap();
    let closed = phone
        .hears("the end of the line", |it| it["t"] == "closed")
        .await;
    assert_eq!(closed["line"], "x");
    until("its connection too", || always.is_closed().then_some(())).await;
    wait(30).await;
    assert!(!once.is_closed(), "the other one goes on");
}

#[tokio::test]
async fn work_of_somebody_else_without_questions_is_not_added_to() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    engine.say(json!({"ev": "permission_mode_changed", "session_id": "c1", "mode": "full_manage"}));
    engine.say(delta("x"));
    phone.frame("the text", |it| it["ev"] == "text_delta").await;
    let more = json!({"content": "more"});
    phone
        .is_refused("x", 2, "soft_interrupt", more, "working without asking")
        .await;
    assert_eq!(phone.answer(2).await["detail_code"], "busy_elsewhere");
    // Stopping it is always allowed.
    phone.ask("x", 3, "cancel", json!({}));
    assert_eq!(phone.answer(3).await["ev"], "ok");
    assert_eq!(engine.reqs(), ["attach_session", "cancel"]);
}

#[tokio::test]
async fn nobody_gets_around_the_limits_by_sending_everything_at_once() {
    let slowly: Act = Arc::new(|engine, frame| {
        if frame["req"] != "attach_session" {
            return false;
        }
        let (engine, frame) = (engine.clone(), frame.clone());
        tokio::spawn(async move {
            wait(40).await;
            engine.say(
                json!({"ev": "permission_mode_changed", "session_id": "c1", "mode": "full_manage"}),
            );
            let session = json!({"session_id": "c1", "status": "idle", "working_dir": "/x"});
            engine.answer(&frame, json!({"ev": "attached", "session": session}));
        });
        true
    });
    let lab = lab_with(Play {
        act: Some(slowly),
        times: hurry(),
        ..Play::default()
    })
    .await;
    let (phone, ..) = lab.pair("default").await;
    for line in ["x", "y", "z"] {
        phone.open(line, "drive", None);
        phone.ask(line, 1, "attach_session", json!({}));
        phone.ask(line, 2, "send_message", json!({"content": "go"}));
        phone.ask(line, 3, "attach_session", json!({"session_id": "c2"}));
        phone.ask(
            line,
            4,
            "send_message",
            json!({"session_id": "c2", "content": "go"}),
        );
    }
    // A line that has no chat, and one that asks before it has one.
    phone.open("w", "drive", None);
    phone.ask("w", 5, "send_message", json!({"content": "go"}));
    phone.ask("w", 6, "read_file", json!({"path": ".env"}));
    for at in 0..3 {
        let engine = until("the lines", || lab.engine(at)).await;
        until("the message", || {
            engine.reqs().contains(&"send_message".into()).then_some(())
        })
        .await;
        let asked = engine.asked();
        let asked: Vec<_> = asked
            .iter()
            .map(|it| (it["req"].as_str().unwrap(), &it["mode"]))
            .collect();
        let nothing = Value::Null;
        assert_eq!(
            asked,
            [
                ("attach_session", &nothing),
                ("set_permission_mode", &json!("default")),
                ("send_message", &nothing),
            ]
        );
    }
    let said = |id: u64| async move { phone_says(&phone, id).await };
    let both = said(6).await;
    assert_eq!(both["message"], "Open the chat first.");
}

async fn phone_says(phone: &Phone, id: u64) -> Value {
    phone.answer(id).await
}

#[tokio::test]
async fn a_wrong_answer_does_not_close_a_question_and_a_second_one_does_not_count() {
    let choosy: Act = Arc::new(|engine, frame| {
        if frame["req"] != "question_response" {
            return false;
        }
        let selected = &frame["response"]["answers"]["Go?"]["selected"];
        let answer = if *selected == json!([1]) {
            json!({"ev": "ok"})
        } else {
            json!({"ev": "error", "code": "internal", "message": "Invalid option for \"Go?\""})
        };
        engine.answer(frame, answer);
        true
    });
    let lab = lab_with(Play {
        act: Some(choosy),
        times: hurry(),
        ..Play::default()
    })
    .await;
    let (phone, ..) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let options = json!([{"label": "Approve & Full Manage"}, {"label": "Approve & Ask"}]);
    let questions = json!([{"question": "Go?", "options": options}]);
    let engine = lab.engine(0).unwrap();
    engine.say(json!({"ev": "question_request", "session_id": "c1", "request_id": "q", "questions": questions}));
    phone
        .frame("the plan", |it| it["ev"] == "question_request")
        .await;
    let answer = |choice: u64| {
        let answers = json!({"Go?": {"selected": [choice]}});
        json!({"request_id": "q", "response": {"kind": "answered", "answers": answers}})
    };
    phone
        .is_refused("x", 2, "question_response", answer(0), "may not approve")
        .await;
    phone
        .is_refused("x", 3, "question_response", answer(99), "Invalid")
        .await;
    // The question is open again, and still guarded.
    phone
        .is_refused("x", 4, "question_response", answer(0), "may not approve")
        .await;
    // The engine would understand this one as well.
    let list = json!({"request_id": "q", "response": ["answered", {"Go?": [[0]]}]});
    phone
        .is_refused("x", 40, "question_response", list, "may not approve")
        .await;
    // Both at once: only the first one gets to the engine.
    phone.ask("x", 50, "question_response", answer(1));
    phone.ask("x", 60, "question_response", answer(1));
    assert_eq!(phone.answer(50).await["ev"], "ok");
    assert_eq!(
        phone.answer(60).await["message"],
        "This question is not open any more."
    );
    assert_eq!(engine.reqs().len(), 3);
}

#[tokio::test]
async fn nothing_is_lost_and_nothing_comes_twice_when_the_connection_breaks() {
    let lab = lab().await;
    let (mut phone, me, invitation) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    let (mut seen, mut text, mut written) = (0, String::new(), String::new());
    let mut take = |phone: &Phone| {
        for message in phone.got().iter().filter(|it| it["t"] == "events") {
            let first = message["n"].as_u64().unwrap();
            assert_eq!(first, seen + 1, "in order, without a gap");
            let frames = message["frames"].as_array().unwrap();
            seen += frames.len() as u64;
            text += &text_of(frames);
        }
        phone.forget();
        (seen, text.clone())
    };
    for i in 0..300 {
        let word = format!("word{i} ");
        written += &word;
        engine.say(delta(&word));
        if i % 70 == 69 {
            wait(20).await;
            phone.leave();
            let (seen, _) = take(&phone);
            engine.say(delta("while it is away "));
            written += "while it is away ";
            phone = lab.back(&me, &invitation).await;
            engine.say(delta("too early "));
            written += "too early ";
            wait(20).await;
            assert!(
                phone.frames().is_empty(),
                "it has not opened its line again"
            );
            phone.open("x", "drive", Some(seen));
            let opened = phone.hears("the line", |it| it["t"] == "opened").await;
            assert_eq!(
                opened,
                json!({"t": "opened", "line": "x", "resumed": true, "got": 1})
            );
        }
    }
    let all = until("all the text", || {
        let (seen, text) = take(&phone);
        (text.len() == written.len()).then_some((seen, text))
    });
    let (seen, text) = all.await;
    assert_eq!(text, written);
    assert!(seen < 200, "the pieces are put together: {seen}");
    // A request that was on its way arrives once.
    phone.ask("x", 2, "rename_session", json!({"title": "a"}));
    phone.answer(2).await;
    phone.ask("x", 2, "rename_session", json!({"title": "a"}));
    phone.ask("x", 1, "rename_session", json!({"title": "b"}));
    phone.ask("x", 3, "ping", json!({}));
    phone.answer(3).await;
    assert_eq!(engine.reqs(), ["attach_session", "rename_session", "ping"]);
}

#[tokio::test]
async fn the_app_was_closed_while_the_ai_has_a_question() {
    let lab = lab().await;
    let (phone, me, invitation) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    engine.say(json!({"ev": "message_accepted", "session_id": "c1"}));
    engine.say(json!({"ev": "model_info", "session_id": "c1", "model": "a", "reply_to": null}));
    engine.say(json!({"ev": "permission_request", "session_id": "c1", "request_id": "p1", "tool_name": "bash"}));
    phone
        .frame("the question", |it| it["ev"] == "permission_request")
        .await;
    phone.leave();
    let phone = lab.back(&me, &invitation).await;
    phone.say(json!({"t": "watch", "on": true}));
    let waits = |it: &Value| it["t"] == "chats" && it["chats"][0]["waiting"] == "permission";
    let list = phone.hears("the list says so", waits).await;
    assert_eq!(list["chats"][0]["working"], json!(1_798_357_280_000_u64));

    // A new line, because the app has forgotten the old one.
    phone.open("y", "drive", None);
    phone.ask("y", 1_000, "attach_session", json!({}));
    let attached = phone.answer(1_000).await;
    assert_eq!(attached["session"]["status"], "processing");
    phone
        .frame("the model", |it| it["ev"] == "model_info")
        .await;
    phone
        .frame("the question again", |it| it["request_id"] == "p1")
        .await;
    phone.forget();
    phone.ask(
        "y",
        1_001,
        "permission_response",
        json!({"request_id": "p1", "decision": "allow"}),
    );
    phone.answer(1_001).await;
    let done = |it: &Value| {
        let mut chats = it["chats"].as_array().into_iter().flatten();
        chats.any(|chat| chat["session_id"] == "c1" && chat.get("waiting").is_none())
    };
    phone.hears("nothing is open any more", done).await;
    assert_eq!(engine.reqs(), ["attach_session", "permission_response"]);
    assert!(lab.engine(1).is_none(), "the same connection to the engine");
}

#[tokio::test]
async fn after_a_long_time_away_the_work_goes_on_and_the_question_is_still_there() {
    let lab = lab().await;
    let (phone, me, invitation) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    phone.leave();
    until("away", || phone.is_closed().then_some(())).await;
    wait(20).await;
    for i in 0..30 {
        engine.say(json!({"ev": "tool_start", "session_id": "c1", "call_id": i, "name": "x".repeat(200_000)}));
    }
    engine.say(
        json!({"ev": "question_request", "session_id": "c1", "request_id": "q9", "questions": []}),
    );
    wait(300).await;
    let phone = lab.back(&me, &invitation).await;
    phone.open("x", "drive", Some(1));
    let opened = phone.hears("the line", |it| it["t"] == "opened").await;
    assert_eq!(
        opened,
        json!({"t": "opened", "line": "x", "resumed": false, "got": 0})
    );
    phone.ask("x", 2, "attach_session", json!({}));
    assert_eq!(phone.answer(2).await["session"]["status"], "processing");
    phone
        .frame("the question", |it| it["request_id"] == "q9")
        .await;
    let first = phone.hears("the events", |it| it["t"] == "events").await;
    assert_eq!(first["n"], 1, "it counts from the beginning");
    assert!(!engine.is_closed());
    assert_eq!(engine.reqs(), ["attach_session"]);
}

#[tokio::test]
async fn leaving_a_chat_does_not_stop_the_work() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    engine.say(json!({"ev": "message_accepted", "session_id": "c1"}));
    phone
        .frame("the start", |it| it["ev"] == "message_accepted")
        .await;
    phone.say(json!({"t": "close", "line": "x"}));
    wait(60).await;
    assert!(!engine.is_closed());
    engine.say(json!({"ev": "turn_done", "session_id": "c1"}));
    until("closed when it is done", || {
        engine.is_closed().then_some(())
    })
    .await;
    // Without work it is closed at once.
    phone.attach("y", "view").await;
    phone.say(json!({"t": "close", "line": "y"}));
    let idle = lab.engine(1).unwrap();
    until("closed", || idle.is_closed().then_some(())).await;
    assert!(phone.got().iter().all(|it| it["t"] != "closed"));
}

#[tokio::test]
async fn idle_lines_end_when_the_phone_is_away_and_others_do_not() {
    let lab = lab_with(Play {
        times: crate::Times {
            idle_drive: std::time::Duration::from_millis(100),
            ..hurry()
        },
        ..Play::default()
    })
    .await;
    let (phone, me, invitation) = lab.pair("default").await;
    for (line, role) in [("idle", "drive"), ("look", "view"), ("work", "drive")] {
        phone.open(line, role, None);
        let chat = json!({"session_id": line});
        phone.ask(line, 1, "attach_session", chat);
        phone
            .hears(line, |it| it["t"] == "events" && it["line"] == line)
            .await;
    }
    let engine = |chat: &str| {
        let all = (0..3).filter_map(|at| lab.engine(at));
        all.into_iter()
            .find(|it| it.asked()[0]["session_id"] == chat)
            .unwrap()
    };
    let (idle, look, work) = (engine("idle"), engine("look"), engine("work"));
    work.say(json!({"ev": "message_accepted", "session_id": "work"}));
    wait(200).await;
    assert!(!idle.is_closed(), "the phone is there");
    phone.leave();
    until("the idle one is closed", || idle.is_closed().then_some(())).await;
    wait(100).await;
    assert!(!look.is_closed() && !work.is_closed());
    let phone = lab.back(&me, &invitation).await;
    phone.open("idle", "drive", Some(1));
    phone.open("work", "drive", Some(1));
    for (line, resumed) in [("idle", false), ("work", true)] {
        let opened = phone
            .hears(line, |it| it["t"] == "opened" && it["line"] == line)
            .await;
        assert_eq!(opened["resumed"], resumed, "{line}");
    }
}

#[tokio::test]
async fn a_second_line_for_the_same_chat_does_not_take_away_the_first_one() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    phone.attach("first", "view").await;
    phone.attach("second", "view").await;
    let first = lab.engine(0).unwrap();
    let second = until("its own connection", || lab.engine(1)).await;
    phone.say(json!({"t": "close", "line": "second"}));
    until("closed", || second.is_closed().then_some(())).await;
    first.say(delta("still here"));
    phone
        .hears("the text", |it| {
            it["line"] == "first" && it["frames"][0]["text"] == "still here"
        })
        .await;
}

#[tokio::test]
async fn the_engine_ends_a_connection_and_the_phone_is_told() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    phone.attach("x", "drive").await;
    lab.engine(0).unwrap().end();
    let closed = phone.hears("closed", |it| it["t"] == "closed").await;
    assert_eq!(
        closed,
        json!({"t": "closed", "line": "x", "why": "The engine was restarted."})
    );
    phone.forget();
    phone.ask("x", 2, "ping", json!({}));
    let closed = phone.hears("closed", |it| it["t"] == "closed").await;
    assert_eq!(closed["why"], "This chat was closed.");
    // It opens the line again, and gets a new connection.
    phone.attach("x", "drive").await;
    assert_eq!(lab.engine(1).unwrap().reqs(), ["attach_session"]);

    // The same for the list, which comes back by itself.
    phone.forget();
    let all = lab.engines.lock().unwrap().clone();
    let list = all
        .iter()
        .find(|it| it.role == "view" && it.reqs().is_empty());
    list.unwrap().end();
    phone
        .hears("down", |it| it["t"] == "engine" && it["ready"] == false)
        .await;
    phone
        .hears("up again", |it| it["t"] == "engine" && it["ready"] == true)
        .await;
}

#[tokio::test]
async fn the_list_of_chats_says_only_what_is_new() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    phone.say(json!({"t": "watch", "on": true}));
    let list = phone.hears("the list", |it| it["t"] == "chats").await;
    let shop = lab.home.path().join("shop");
    let expected = json!({"t": "chats", "all": true, "chats": [
        {"session_id": "c1", "title": "Shop", "working_dir": shop, "working": 1_798_357_280_000_u64},
        {"session_id": "c2", "title": "Home", "working_dir": lab.home.path(),
         "active_products": ["cli"], "terminal": true},
    ]});
    assert_eq!(list, expected);
    phone.forget();
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    engine.say(
        json!({"ev": "question_request", "session_id": "c1", "request_id": "q", "questions": []}),
    );
    let news = phone.hears("the news", |it| it["t"] == "chats").await;
    assert_eq!(news["all"], false);
    assert_eq!(news["chats"].as_array().unwrap().len(), 1);
    assert_eq!(news["chats"][0]["waiting"], "question");
    phone.say(json!({"t": "watch", "on": false}));
    phone.say(json!({"t": "ping"}));
    phone.hears("the pong", |it| it["t"] == "pong").await;
    phone.forget();
    engine.say(json!({"ev": "turn_done", "session_id": "c1"}));
    phone.frame("the end", |it| it["ev"] == "turn_done").await;
    assert!(phone.got().iter().all(|it| it["t"] != "chats"));
}

/// People look at another app for a moment.
#[tokio::test]
async fn the_list_is_there_at_once_when_the_app_comes_back() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    for _ in 0..3 {
        phone.forget();
        phone.say(json!({"t": "watch", "on": true}));
        let begun = std::time::Instant::now();
        let list = phone.hears("the list", |it| it["t"] == "chats").await;
        assert_eq!(
            (&list["all"], list["chats"].as_array().unwrap().len()),
            (&json!(true), 2)
        );
        assert!(begun.elapsed().as_millis() < 2_000, "{:?}", begun.elapsed());
        phone.say(json!({"t": "watch", "on": false}));
        wait(50).await;
    }
    // Asking for it all the time does not keep the engine busy with it.
    phone.forget();
    for _ in 0..200 {
        phone.say(json!({"t": "watch", "on": false}));
        phone.say(json!({"t": "watch", "on": true}));
        wait(2).await;
    }
    let lists = lab.engines.lock().unwrap().clone();
    let lists = lists
        .iter()
        .flat_map(Engine::reqs)
        .filter(|req| req == "list_sessions");
    let lists = lists.count();
    assert!((4..30).contains(&lists), "{lists}");
}

#[tokio::test]
async fn files_of_a_chat_and_nothing_else() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    let read = |id: u64, chat: &str, path: Value| {
        phone.say(json!({"t": "read", "id": id, "chat": chat, "path": path}));
    };
    let answer = |id: u64| phone.hears("the file", move |it| it["t"] == "read" && it["id"] == id);
    read(1, "c1", json!("src/price.ts"));
    assert_eq!(
        answer(1).await["error"],
        "This chat has no folder.",
        "it has seen no list yet"
    );
    phone.say(json!({"t": "watch", "on": true}));
    phone.hears("the list", |it| it["t"] == "chats").await;
    for (id, path) in ["src/price.ts", ".env", "../../x", "src"]
        .iter()
        .enumerate()
    {
        read(10 + id as u64, "c1", json!(path));
    }
    read(20, "c1", json!({"toString": 1}));
    read(21, "nobody", json!("a"));
    let price = json!({"t": "read", "id": 10, "name": "price.ts", "data": "MTk5OQo="});
    assert_eq!(answer(10).await, price);
    for (id, why) in [
        (11, "This file stays on the computer."),
        (13, "This is not a file."),
        (20, "This file does not exist any more."),
        (21, "This chat has no folder."),
    ] {
        assert_eq!(answer(id).await["error"], why);
    }
    assert!(answer(12).await.get("error").is_some());

    // The engine reads the others, after the same question.
    phone.attach("x", "view").await;
    let env = json!({"path": lab.home.path().join("shop/.env")});
    phone
        .is_refused("x", 2, "get_file_change_diff", env, "stays on the computer")
        .await;
    phone.ask("x", 3, "read_file", json!({"path": "src/price.ts"}));
    assert_eq!(phone.answer(3).await["ev"], "ok");
}
