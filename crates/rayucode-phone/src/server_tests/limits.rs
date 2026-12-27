//! Nothing that comes from the network may end or block the engine, or use
//! memory without a limit.

use super::tools::*;
use crate::channel::Keys;
use crate::guest::Wanted;
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

async fn is_there(phone: &Phone) {
    phone.forget();
    phone.say(json!({"t": "ping"}));
    phone.hears("the pong", |it| it["t"] == "pong").await;
}

#[tokio::test]
async fn nothing_that_a_phone_says_ends_the_engine() {
    let lab = lab().await;
    let (_, me, invitation) = lab.pair("full_manage").await;
    let odd = [
        json!(null),
        json!(7),
        json!([]),
        json!({}),
        json!({"t": 5}),
        json!({"t": "later"}),
        json!({"t": "open"}),
        json!({"t": "open", "line": {"toString": 1}}),
        json!({"t": "open", "line": "x".repeat(61), "role": "drive"}),
        json!({"t": "open", "line": "x", "role": 9, "after": 0.5}),
        json!({"t": "open", "line": "x", "role": "drive", "after": -1}),
        json!({"t": "open", "line": "x", "role": "drive", "after": u64::MAX}),
        json!({"t": "ask", "line": "x"}),
        json!({"t": "ask", "line": "x", "frame": 7}),
        json!({"t": "ask", "line": "nobody", "frame": {}}),
        json!({"t": "ask", "line": "x", "frame": {"id": -1, "req": "ping"}}),
        json!({"t": "ask", "line": "x", "frame": {"id": u64::MAX, "req": "ping"}}),
        json!({"t": "ask", "line": "x", "frame": {"id": 1, "req": {"toString": 1}}}),
        json!({"t": "ask", "line": "x", "frame": {"id": 2, "req": "attach_session", "session_id": 5}}),
        json!({"t": "ask", "line": "x", "frame": {"id": 3, "req": "question_response",
            "session_id": "c1", "request_id": "q", "response": {"answers": 5}}}),
        json!({"t": "close", "line": 5}),
        json!({"t": "watch", "on": "yes"}),
        json!({"t": "read"}),
        json!({"t": "read", "id": {"a": [1]}, "chat": 5, "path": 7}),
    ];
    for message in odd {
        let phone = lab.back(&me, &invitation).await;
        phone.open("x", "drive", None);
        phone.say(message.clone());
        phone.say(json!({"t": "ping"}));
        let is_object = message.is_object();
        until("an answer or the end", || {
            let has_answer = phone.got().iter().any(|it| it["t"] == "pong");
            (has_answer || phone.is_closed()).then_some(())
        })
        .await;
        assert_eq!(phone.is_closed(), !is_object, "{message}");
    }
    // What is not encrypted, or not from this phone, ends its connection.
    for raw in [
        Message::Text("hello".into()),
        Message::Text(String::new()),
        Message::Binary(vec![0; 100]),
        Message::Text("A".repeat(100_000)),
    ] {
        let phone = lab.back(&me, &invitation).await;
        phone.say_raw(raw);
        until("out", || phone.is_closed().then_some(())).await;
    }
    let phone = lab.back(&me, &invitation).await;
    is_there(&phone).await;
    assert_eq!(lab.status().await["phones"][0]["online"], true);
}

#[tokio::test]
async fn strangers_get_little_and_not_for_long() {
    let lab = lab_with(Play {
        times: crate::Times {
            greeting: Duration::from_secs(2),
            penalty: Duration::from_millis(100),
            ..hurry()
        },
        ..Play::default()
    })
    .await;
    let (phone, me, invitation) = lab.pair("default").await;
    let address = format!("127.0.0.1:{}", invitation.port);

    // One computer that knocks and says nothing, more often than it may.
    let mut silent = Vec::new();
    for _ in 0..30 {
        let mut stream = TcpStream::connect(&address).await.unwrap();
        silent.push(tokio::spawn(async move {
            let mut nothing = [0; 8];
            assert!(matches!(stream.read(&mut nothing).await, Ok(0) | Err(_)));
        }));
    }
    let ended = || silent.iter().filter(|it| it.is_finished()).count();
    let ended = until("only a few may wait", || {
        Some(ended()).filter(|it| *it >= 22)
    })
    .await;
    assert!(
        ended < 30,
        "they were sent away, and not only after a while"
    );
    is_there(&phone).await;
    for one in silent {
        let over = tokio::time::timeout(Duration::from_secs(10), one).await;
        over.expect("nobody waits for ever").unwrap();
    }
    // Their places are free again after the penalty.
    wait(300).await;

    // A long message before the greeting is not even read to its end.
    let mut socket = dial(invitation.port).await;
    let long = Message::Text("x".repeat(20 << 20));
    let sending = futures::SinkExt::send(&mut socket, long);
    let sent = tokio::time::timeout(Duration::from_secs(5), sending).await;
    assert!(sent.expect("it is thrown out").is_err());

    // Greetings that are none, and one that stops after the welcome.
    for text in [
        "",
        "{}",
        "GET /",
        "{\"t\":\"hello\",\"v\":1,\"phone\":\"AAAA\"}",
    ] {
        let mut socket = dial(invitation.port).await;
        futures::SinkExt::send(&mut socket, Message::Text(text.into()))
            .await
            .unwrap();
        let next = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
        assert!(
            !matches!(next, Ok(Some(Ok(Message::Text(_)))) | Err(_)),
            "{text}"
        );
        wait(110).await;
    }
    let (mut half, ..) = greet(&invitation, &me, None).await.unwrap();
    let end = tokio::time::timeout(Duration::from_secs(5), half.next()).await;
    assert!(!matches!(end, Ok(Some(Ok(Message::Text(_)))) | Err(_)));
    is_there(&phone).await;
    wait(120).await;

    // A browser gets a sentence.
    let mut browser = TcpStream::connect(&address).await.unwrap();
    browser
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut page = String::new();
    browser.read_to_string(&mut page).await.unwrap();
    assert!(page.contains("RayuCode is running on this computer."));
}

#[tokio::test]
async fn a_phone_that_does_not_read_gets_the_rest_later_and_the_others_do_not_wait() {
    let long: Act = Arc::new(|engine, frame| {
        if frame["req"] != "get_history" {
            return false;
        }
        let messages = json!([{"role": "assistant", "content": "y".repeat(6_000_000)}]);
        engine.answer(frame, json!({"ev": "history", "messages": messages}));
        true
    });
    let lab = lab_with(Play {
        act: Some(long),
        times: hurry(),
        ..Play::default()
    })
    .await;
    let (_, me, invitation) = lab.pair("default").await;
    // It asks and asks, and never reads an answer.
    let (mut deaf, mut sealer, _) = greet(&invitation, &me, None).await.unwrap();
    let mut say = async |message: Value| {
        let text = sealer.seal(&message.to_string()).unwrap();
        futures::SinkExt::send(&mut deaf, Message::Text(text))
            .await
            .unwrap();
    };
    say(json!({"t": "ping"})).await;
    say(json!({"t": "open", "line": "x", "role": "view"})).await;
    let ask = |id: u64, req: &str| {
        let frame = json!({"id": id, "req": req, "session_id": "c1"});
        json!({"t": "ask", "line": "x", "frame": frame})
    };
    say(ask(1, "attach_session")).await;
    for id in 2..30 {
        say(ask(id, "get_history")).await;
    }
    let engine = until("the engine", || lab.engine(0)).await;
    until("all of it was asked", || {
        (engine.reqs().len() == 29).then_some(())
    })
    .await;
    wait(300).await;
    let kept = lab.phones.kept_bytes();
    assert!(
        kept < 60 << 20,
        "174 MB were asked for, and {kept} bytes are kept"
    );
    // Another phone notices nothing of it.
    let (other, ..) = lab.pair("default").await;
    let start = Instant::now();
    is_there(&other).await;
    assert!(start.elapsed() < Duration::from_secs(3));
}

/// It never says that a chat is open.
fn silent(attach: u64) -> Play {
    Play {
        act: Some(Arc::new(|_, frame| frame["req"] == "attach_session")),
        times: crate::Times {
            attach: Duration::from_millis(attach),
            ..hurry()
        },
        ..Play::default()
    }
}

#[tokio::test]
async fn requests_that_wait_are_limited_too() {
    let lab = lab_with(silent(60_000)).await;
    let (phone, ..) = lab.pair("default").await;
    phone.open("x", "drive", None);
    phone.ask("x", 1, "attach_session", json!({}));
    for id in 2..700 {
        phone.ask("x", id, "ping", json!({}));
    }
    assert_eq!(phone.answer(699).await["code"], "busy");
    // Large ones as well, on all lines together.
    for line in ["a", "b", "c", "d", "e", "f"] {
        phone.open(line, "drive", None);
        phone.ask(line, 10_000, "attach_session", json!({}));
        phone.ask(
            line,
            10_001,
            "send_message",
            json!({"content": "x".repeat(12_000_000)}),
        );
    }
    let answer = phone.answer(10_001).await;
    assert_eq!(
        (&answer["code"], &answer["ev"]),
        (&json!("busy"), &json!("error"))
    );
    is_there(&phone).await;
}

/// A few letters can take up a lot of memory.
#[tokio::test]
async fn requests_count_for_what_they_take_up() {
    let lab = lab_with(silent(60_000)).await;
    let (phone, ..) = lab.pair("default").await;
    phone.open("x", "drive", None);
    phone.ask("x", 1, "attach_session", json!({}));
    let many = vec![json!({"a": 1}); 4_900];
    for id in 2..20 {
        phone.ask("x", id, "ping", json!({"many": many}));
    }
    assert_eq!(phone.answer(19).await["code"], "busy");
    // Nor can what waits for a file.
    let long = "x".repeat(5_000);
    let file = json!({"id": many, "chat": long, "path": long});
    let wanted = Wanted::new(file.as_object().unwrap());
    assert_eq!(
        (wanted.id, wanted.chat, wanted.path),
        (Value::Null, None, None)
    );
    let file = json!({"id": 7, "chat": "c1", "path": "a".repeat(4_000)});
    let wanted = Wanted::new(file.as_object().unwrap());
    assert!(wanted.id == 7 && wanted.chat.is_some() && wanted.path.is_some());
}

#[tokio::test]
async fn lines_that_come_and_go_do_not_pile_up_in_the_engine() {
    let lab = lab_with(Play {
        linger: 300,
        times: hurry(),
        ..Play::default()
    })
    .await;
    let (phone, me, invitation) = lab.pair("default").await;
    let begun = Instant::now();
    for i in 0..60 {
        let role = if i % 2 == 0 { "drive" } else { "view" };
        phone.open("x", role, None);
        phone.ask("x", 1, "attach_session", json!({}));
        until(&format!("it was opened: {i}"), || lab.engine(i)).await;
    }
    // At most 24 at a time, and each of them takes a while to end.
    assert!(
        begun.elapsed() > Duration::from_millis(550),
        "{:?}",
        begun.elapsed()
    );
    // Coming back does not help.
    for i in 60..84 {
        let phone = lab.back(&me, &invitation).await;
        let chat = format!("chat{i}");
        phone.open(&chat, "view", None);
        phone.ask(&chat, 1, "attach_session", json!({"session_id": chat}));
        until(&chat, || lab.engine(i)).await;
    }
    assert!(
        begun.elapsed() > Duration::from_millis(850),
        "{:?}",
        begun.elapsed()
    );
}

#[tokio::test]
async fn a_removed_phone_that_does_not_read_has_to_go_too() {
    let long: Act = Arc::new(|engine, frame| {
        if frame["req"] != "get_history" {
            return false;
        }
        let messages = json!([{"role": "assistant", "content": "y".repeat(9_000_000)}]);
        engine.answer(frame, json!({"ev": "history", "messages": messages}));
        true
    });
    let lab = lab_with(Play {
        act: Some(long),
        times: crate::Times {
            leave: Duration::from_millis(200),
            ..hurry()
        },
        ..Play::default()
    })
    .await;
    let (_, me, invitation) = lab.pair("default").await;
    let (mut deaf, mut sealer, _) = greet(&invitation, &me, None).await.unwrap();
    for message in [
        json!({"t": "ping"}),
        json!({"t": "open", "line": "x", "role": "view"}),
        json!({"t": "ask", "line": "x", "frame": {"id": 1, "req": "attach_session", "session_id": "c1"}}),
        json!({"t": "ask", "line": "x", "frame": {"id": 2, "req": "get_history", "session_id": "c1"}}),
    ] {
        let text = sealer.seal(&message.to_string()).unwrap();
        futures::SinkExt::send(&mut deaf, Message::Text(text))
            .await
            .unwrap();
    }
    until("a lot waits for it", || {
        (lab.phones.kept_bytes() > 9_000_000).then_some(())
    })
    .await;
    lab.command(&["remove", &me.public_text()]).await.unwrap();
    // It goes on sending, so somebody is there. But it is not kept.
    let stream = deaf.get_mut();
    for _ in 0..500 {
        // A ping, as a WebSocket sends it.
        if stream.write_all(&[0x89, 0x80, 0, 0, 0, 0]).await.is_err() {
            return;
        }
        wait(10).await;
    }
    panic!("it is still connected");
}

#[tokio::test]
async fn a_chat_that_the_engine_never_opens_is_given_up() {
    let lab = lab_with(silent(100)).await;
    let (phone, ..) = lab.pair("default").await;
    phone.open("x", "drive", None);
    phone.ask("x", 1, "attach_session", json!({}));
    let closed = phone
        .hears("the end of the line", |it| it["t"] == "closed")
        .await;
    assert_eq!(closed["why"], "The engine did not answer.");
    let engine = lab.engine(0).unwrap();
    until("its connection too", || engine.is_closed().then_some(())).await;
}

#[tokio::test]
async fn too_many_chats_make_room_for_each_other() {
    let lab = lab().await;
    let (phone, ..) = lab.pair("default").await;
    let line = |at: usize| format!("line{at}");
    for at in 0..12 {
        phone.attach(&line(at), "view").await;
        phone.forget();
    }
    phone.open("one more", "view", None);
    let closed = phone
        .hears("the oldest one ends", |it| it["t"] == "closed")
        .await;
    assert_eq!(
        closed,
        json!({"t": "closed", "line": "line0", "why": "Too many chats are open."})
    );
    until("its connection too", || {
        lab.engine(0).unwrap().is_closed().then_some(())
    })
    .await;
    // Lines without a chat stay, but not more than twice as many.
    for at in 0..30 {
        phone.open(&format!("empty{at}"), "drive", None);
    }
    phone
        .hears("no more", |it| {
            it["t"] == "closed" && it["line"] == "empty29"
        })
        .await;
    is_there(&phone).await;
}

#[tokio::test]
async fn a_phone_that_is_gone_without_a_word_is_noticed_and_a_slow_one_is_not_gone() {
    let lab = lab_with(Play {
        times: crate::Times {
            ping: Duration::from_millis(500),
            ..hurry()
        },
        ..Play::default()
    })
    .await;
    let (phone, me, invitation) = lab.pair("default").await;
    wait(1300).await;
    assert!(!phone.is_closed(), "it answers the pings");

    // This one answers nothing, but a long message is on its way from it.
    let (mut socket, mut sealer, _) = greet(&invitation, &me, None).await.unwrap();
    let stream = socket.get_mut();
    let mut frame = |text: String| {
        let sealed = sealer.seal(&text).unwrap();
        let mut bytes = vec![0x81, 0xff];
        bytes.extend((sealed.len() as u64).to_be_bytes());
        bytes.extend([0; 4]);
        bytes.extend(sealed.as_bytes());
        bytes
    };
    stream
        .write_all(&frame(json!({"t": "ping"}).to_string()))
        .await
        .unwrap();
    let long = frame(json!({"t": "later", "x": "x".repeat(20_000)}).to_string());
    for piece in long.chunks(long.len() / 12 + 1) {
        stream.write_all(piece).await.unwrap();
        wait(150).await;
        assert_eq!(lab.status().await["phones"][0]["online"], true);
    }
    // Then nothing comes any more.
    for _ in 0..200 {
        if lab.status().await["phones"][0]["online"] == false {
            return;
        }
        wait(10).await;
    }
    panic!("nobody has noticed");
}

#[tokio::test]
async fn a_very_long_history_arrives_or_the_phone_can_ask_for_less() {
    let long: Act = Arc::new(|engine, frame| {
        if frame["req"] != "get_history" {
            return false;
        }
        let size = frame["limit"].as_u64().unwrap() as usize;
        let message = json!({"role": "assistant", "content": "y".repeat(1_000_000)});
        engine.answer(
            frame,
            json!({"ev": "history", "messages": vec![message; size]}),
        );
        true
    });
    let lab = lab_with(Play {
        act: Some(long),
        times: hurry(),
        ..Play::default()
    })
    .await;
    let (phone, ..) = lab.pair("default").await;
    phone.attach("x", "view").await;
    phone.ask("x", 2, "get_history", json!({"limit": 60}));
    assert_eq!(phone.answer(2).await["code"], "too_large");
    phone.ask("x", 3, "get_history", json!({"limit": 7}));
    let hint = phone.hears("a hint", |it| it["t"] == "large").await;
    assert!(hint["size"].as_u64() > Some(7_000_000));
    let answer = phone.answer(3).await;
    assert_eq!(answer["messages"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn a_stranger_without_a_key_learns_nothing() {
    let lab = lab().await;
    let (_, _, invitation) = lab.pair("default").await;
    // Not even whether a code is open.
    let me = Keys::new().unwrap();
    let before = Phone::connect(&invitation, &me, None).await.err().unwrap();
    lab.invite().await;
    let after = Phone::connect(&invitation, &me, None).await.err().unwrap();
    assert_eq!(
        (before.as_str(), after.as_str()),
        ("not_paired", "not_paired")
    );
}
