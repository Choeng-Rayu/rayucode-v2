use super::tools::*;
use crate::channel::{Keys, phone::PhoneGreeting};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

fn keys() -> Keys {
    Keys::new().unwrap()
}

#[tokio::test]
async fn nothing_happens_before_somebody_wants_it() {
    let lab = lab().await;
    lab.phones.start().await;
    let status = lab.status().await;
    assert_eq!(status["on"], false);
    assert_eq!(status["phones"], json!([]));
    assert!(status.get("code").is_none() && status.get("problem").is_none());
    assert_ne!(status["name"], "", "a page can show it before");
    assert!(!lab.home.path().join(".rayu").exists(), "not even a file");
    assert!(!lab.phones.keeps_alive() && !lab.phones.is_busy());
    for args in [
        vec!["nonsense"],
        vec!["status", "x"],
        vec!["confirm"],
        vec!["confirm", "1234"],
        vec!["may", "x"],
        vec!["Pair"],
    ] {
        assert!(
            lab.command(&args)
                .await
                .unwrap_err()
                .starts_with("Usage: phone")
        );
    }
    // Saying no to nobody is fine, and so is switching off what is off.
    lab.command(&["decline"]).await.unwrap();
    lab.command(&["stop_pairing"]).await.unwrap();
    assert_eq!(lab.command(&["off"]).await.unwrap()["on"], false);
    assert!(!lab.home.path().join(".rayu").exists());
}

#[tokio::test]
async fn a_new_phone_gets_in_only_after_a_yes_on_the_computer() {
    let lab = lab().await;
    let invitation = lab.invite().await;
    let (me, code) = (keys(), Some(invitation.code.as_str()));
    let phone = Phone::connect(&invitation, &me, code).await.unwrap();
    phone.say(json!({"t": "ping"}));
    let shown = phone
        .hears("the number", |it| it["state"] == "waiting")
        .await;
    let status = lab.status().await;
    assert_eq!(
        status["asking"]["number"], shown["number"],
        "the same on both"
    );
    assert_eq!(status["asking"]["name"], "My [31mphone");
    assert!(status["asking"]["expires_at_ms"].as_u64().unwrap() > 1_798_000_000_000);
    assert!(status.get("code").is_none(), "the code has done its work");
    assert_eq!(status["phones"], json!([]));

    // Until somebody has said yes it hears nothing but its own ping.
    phone.say(json!({"t": "watch", "on": true}));
    phone.open("x", "drive", None);
    phone.ask("x", 1, "attach_session", json!({}));
    phone.say(json!({"t": "ping"}));
    phone.hears("the pong", |it| it["t"] == "pong").await;
    assert_eq!(phone.got().len(), 2, "{:?}", phone.got());

    // A number that is not on the phone lets nobody in.
    let number = shown["number"].as_str().unwrap();
    let wrong = if number == "1000" { "1001" } else { "1000" };
    let error = lab
        .command(&["confirm", wrong, "default"])
        .await
        .unwrap_err();
    assert!(error.contains("another number"));
    let error = lab
        .command(&["confirm", number, "everything"])
        .await
        .unwrap_err();
    assert!(error.contains("full_manage"));
    assert_eq!(lab.status().await["phones"], json!([]));

    let status = lab.command(&["confirm", number, "default"]).await.unwrap();
    let rights = json!({"t": "phone", "state": "paired", "may": "default", "always": false});
    phone.hears("the rights", |it| *it == rights).await;
    let about = phone
        .hears("the computer", |it| it["t"] == "computer")
        .await;
    assert_eq!(about["name"], status["name"]);
    let engine = phone.hears("the engine", |it| it["t"] == "engine").await;
    let home = lab.home.path().to_str().unwrap();
    let expected = json!({"t": "engine", "ready": true, "version": "3.0.136",
        "capabilities": ["context_usage_v1"], "home": home});
    assert_eq!(engine, expected);
    let known = &status["phones"][0];
    assert_eq!(known["key"], me.public_text());
    assert_eq!(
        (&known["name"], &known["may"]),
        (&json!("My [31mphone"), &json!("default"))
    );
    assert_eq!(known["online"], true);
    assert!(status.get("asking").is_none());
    assert!(lab.phones.keeps_alive() && lab.phones.is_busy());

    // The code is used up, and the phone comes back without it.
    assert_eq!(
        Phone::connect(&invitation, &keys(), code)
            .await
            .err()
            .unwrap(),
        "code_expired"
    );
    phone.leave();
    lab.back(&me, &invitation).await;
    assert!(
        lab.command(&["confirm", number, "default"]).await.is_err(),
        "nobody asks"
    );
}

#[tokio::test]
async fn a_phone_may_look_at_another_app_while_somebody_checks_the_number() {
    let lab = lab().await;
    let invitation = lab.invite().await;
    let (me, code) = (keys(), Some(invitation.code.as_str()));
    let mut shown = Vec::new();
    for _ in 0..2 {
        let phone = Phone::connect(&invitation, &me, code).await.unwrap();
        phone.say(json!({"t": "ping"}));
        shown.push(
            phone
                .hears("the number", |it| it["state"] == "waiting")
                .await,
        );
        phone.leave();
        until("away", || phone.is_closed().then_some(())).await;
        // Somebody else with the same code does not take its place.
        let other = Phone::connect(&invitation, &keys(), code).await;
        assert_eq!(other.err().unwrap(), "code_expired");
    }
    assert_eq!(shown[0], shown[1]);
    let number = shown[0]["number"].as_str().unwrap();
    lab.command(&["confirm", number, "plan"]).await.unwrap();
    while lab.status().await["phones"][0]["online"] == true {
        wait(5).await;
    }
    // It does not know yet that it was let in, so it still has the code.
    let phone = Phone::connect(&invitation, &me, code).await.unwrap();
    phone.say(json!({"t": "ping"}));
    phone.is_in().await;
}

#[tokio::test]
async fn no_means_no_and_so_does_no_answer() {
    for says_no in [true, false] {
        let confirm = Duration::from_millis(if says_no { 60_000 } else { 50 });
        let times = crate::Times { confirm, ..hurry() };
        let lab = lab_with(Play {
            times,
            ..Play::default()
        })
        .await;
        let invitation = lab.invite().await;
        let code = Some(invitation.code.as_str());
        let phone = Phone::connect(&invitation, &keys(), code).await.unwrap();
        phone.say(json!({"t": "ping"}));
        let shown = phone
            .hears("the number", |it| it["state"] == "waiting")
            .await;
        if says_no {
            lab.command(&["decline"]).await.unwrap();
        }
        phone
            .hears("no", |it| *it == json!({"t": "bye", "why": "declined"}))
            .await;
        until("out", || phone.is_closed().then_some(())).await;
        let number = shown["number"].as_str().unwrap();
        assert!(lab.command(&["confirm", number, "default"]).await.is_err());
        assert_eq!(lab.status().await["phones"], json!([]));
    }
}

#[tokio::test]
async fn guessing_ends_the_code_and_so_does_time() {
    let lab = lab().await;
    let invitation = lab.invite().await;
    let me = keys();
    assert_eq!(
        Phone::connect(&invitation, &me, None).await.err().unwrap(),
        "not_paired"
    );
    for _ in 0..5 {
        assert!(lab.status().await.get("code").is_some());
        let guess = Phone::connect(&invitation, &me, Some("wrong")).await;
        assert_eq!(guess.err().unwrap(), "code_expired");
    }
    assert!(lab.status().await.get("code").is_none());
    let late = Phone::connect(&invitation, &me, Some(&invitation.code)).await;
    assert_eq!(late.err().unwrap(), "code_expired");

    let (old, new) = (lab.invite().await, lab.invite().await);
    assert_ne!(old.code, new.code);
    assert_eq!(old.key, new.key);
    assert!(Phone::connect(&new, &me, Some(&old.code)).await.is_err());
    let status = lab.command(&["stop_pairing"]).await.unwrap();
    assert_eq!(status["on"], true, "phones that are paired still come");
    assert!(Phone::connect(&new, &me, Some(&new.code)).await.is_err());

    let lab = lab_with(Play {
        times: crate::Times {
            code: Duration::from_millis(20),
            ..hurry()
        },
        ..Play::default()
    })
    .await;
    lab.command(&["pair"]).await.unwrap();
    wait(40).await;
    let status = lab.status().await;
    assert!(status["on"] == true && status.get("code").is_none());
}

#[tokio::test]
async fn a_newer_question_takes_the_place_of_the_one_before() {
    let lab = lab().await;
    let mut phones = Vec::new();
    for _ in 0..2 {
        let invitation = lab.invite().await;
        let code = Some(invitation.code.as_str());
        let phone = Phone::connect(&invitation, &keys(), code).await.unwrap();
        phone.say(json!({"t": "ping"}));
        let shown = phone
            .hears("the number", |it| it["state"] == "waiting")
            .await;
        phones.push((phone, shown["number"].as_str().unwrap().to_string()));
    }
    let [(first, _), (second, number)] = &phones[..] else {
        unreachable!()
    };
    first.hears("no", |it| it["why"] == "declined").await;
    lab.command(&["confirm", number, "default"]).await.unwrap();
    second.is_in().await;
    assert_eq!(lab.status().await["phones"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_greeting_that_is_recorded_and_sent_again_changes_nothing() {
    let lab = lab().await;
    let (phone, me, invitation) = lab.pair("default").await;
    let greeting = PhoneGreeting::new(&me, &invitation.key, "x", None).message;
    let mut copy = dial(invitation.port).await;
    copy.send(Message::Text(greeting)).await.unwrap();
    assert!(matches!(copy.next().await, Some(Ok(Message::Text(_)))));
    copy.send(Message::Text("bm90IHRoZSBwaG9uZQ".into()))
        .await
        .unwrap();
    until_closed(&mut copy).await;
    phone.forget();
    phone.say(json!({"t": "ping"}));
    phone.hears("still there", |it| it["t"] == "pong").await;
    assert!(!phone.is_closed());
    assert_eq!(lab.status().await["phones"][0]["name"], "My [31mphone");
}

async fn until_closed(socket: &mut Socket) {
    let end = async { while let Some(Ok(_)) = socket.next().await {} };
    let end = tokio::time::timeout(Duration::from_secs(5), end).await;
    end.expect("the connection ends");
}

#[tokio::test]
async fn a_code_brings_in_one_phone_and_a_removed_one_does_not_get_in() {
    let lab = lab().await;
    let invitation = lab.invite().await;
    let code = Some(invitation.code.as_str());
    let (me, other) = (keys(), keys());
    // Both have greeted before one of them goes on.
    let mine = Phone::connect(&invitation, &me, code).await.unwrap();
    let theirs = Phone::connect(&invitation, &other, code).await.unwrap();
    mine.say(json!({"t": "ping"}));
    let number = lab.number().await;
    lab.command(&["confirm", &number, "default"]).await.unwrap();
    mine.is_in().await;
    theirs.say(json!({"t": "ping"}));
    until("the second one is out", || theirs.is_closed().then_some(())).await;
    assert!(theirs.got().is_empty());

    let late = Phone::connect(&invitation, &me, None).await.unwrap();
    lab.command(&["remove", &me.public_text()]).await.unwrap();
    late.say(json!({"t": "ping"}));
    until("the removed one is out", || late.is_closed().then_some(())).await;
    assert!(late.got().is_empty());
    mine.hears("removed", |it| *it == json!({"t": "bye", "why": "removed"}))
        .await;
}

#[tokio::test]
async fn a_removed_phone_is_out_at_once_and_does_not_come_back() {
    let mut lab = lab().await;
    let (phone, me, invitation) = lab.pair("full_manage").await;
    phone.attach("x", "drive").await;
    let engine = lab.engine(0).unwrap();
    engine.say(json!({"ev": "message_accepted", "session_id": "c1"}));
    phone
        .frame("the work", |it| it["ev"] == "message_accepted")
        .await;

    let status = lab.command(&["remove", &me.public_text()]).await.unwrap();
    assert_eq!(status["phones"], json!([]));
    phone.ask("x", 2, "send_message", json!({"content": "one more"}));
    phone
        .hears("removed", |it| *it == json!({"t": "bye", "why": "removed"}))
        .await;
    until("its chats are closed", || engine.is_closed().then_some(())).await;
    until("out", || phone.is_closed().then_some(())).await;
    assert_eq!(engine.reqs(), ["attach_session"]);
    assert!(!lab.phones.keeps_alive() && !lab.phones.is_busy());
    let back = Phone::connect(&invitation, &me, None).await;
    assert_eq!(back.err().unwrap(), "not_paired");
    let error = lab
        .command(&["remove", &me.public_text()])
        .await
        .unwrap_err();
    assert_eq!(error, "This phone is not paired.");
    assert!(
        lab.command(&["may", &me.public_text(), "plan"])
            .await
            .is_err()
    );
    lab.restart().await;
    let invitation = lab.invite().await;
    let back = Phone::connect(&invitation, &me, None).await;
    assert_eq!(back.err().unwrap(), "not_paired");
}

#[tokio::test]
async fn phones_stay_paired_over_a_restart_and_it_stays_on() {
    let mut lab = lab().await;
    let (phone, me, invitation) = lab.pair("accept_edits").await;
    let port = invitation.port;
    // As the engine does it: the program ends, and a new one starts.
    let again = lab.listening_on(port);
    drop(phone);
    lab.command(&["off"]).await.unwrap();
    let text = std::fs::read_to_string(lab.file()).unwrap();
    std::fs::write(
        lab.file(),
        text.replace("\"phones\"", "\"on\": true,\n  \"phones\""),
    )
    .unwrap();
    again.start().await;
    lab.phones = again;
    assert!(lab.phones.keeps_alive());
    let phone = lab.back(&me, &invitation).await;
    let rights = phone.hears("the rights", |it| it["t"] == "phone").await;
    assert_eq!(rights["may"], "accept_edits");

    // Switching off closes everything, and the phones stay paired.
    let status = lab.command(&["off"]).await.unwrap();
    assert_eq!(
        (&status["on"], &status["phones"][0]["online"]),
        (&json!(false), &json!(false))
    );
    phone
        .hears("off", |it| *it == json!({"t": "bye", "why": "off"}))
        .await;
    until("closed", || phone.is_closed().then_some(())).await;
    let address = format!("127.0.0.1:{port}");
    assert!(
        tokio::net::TcpStream::connect(&address).await.is_err(),
        "no open port"
    );
    assert!(!lab.phones.keeps_alive());
    let later = lab.listening_on(port);
    later.start().await;
    assert!(
        tokio::net::TcpStream::connect(&address).await.is_err(),
        "off stays off"
    );
    let status = lab.command(&["on"]).await.unwrap();
    assert!(status.get("code").is_none());
    lab.back(&me, &invitation).await;
}

#[tokio::test]
async fn a_port_that_is_taken_is_said_and_tried_again() {
    let mut lab = lab().await;
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = taken.local_addr().unwrap().port();
    lab.phones = lab.listening_on(port);
    let status = lab.command(&["pair"]).await.unwrap();
    let problem = format!("Port {port} is used by another program.");
    assert_eq!(
        (&status["on"], &status["problem"]),
        (&json!(true), &json!(problem))
    );
    assert!(status.get("code").is_none(), "nobody could use it");
    // The other program knows a phone that we do not, and forgets the switch.
    let text = std::fs::read_to_string(lab.file()).unwrap();
    let mut file: Value = serde_json::from_str(&text).unwrap();
    let me = keys();
    file.as_object_mut().unwrap().remove("on");
    file["phones"] =
        json!([{"key": me.public_text(), "name": "A", "added": 1, "seen": 1, "may": "plan"}]);
    std::fs::write(lab.file(), file.to_string()).unwrap();
    drop(taken);
    for _ in 0..200 {
        if lab.status().await.get("problem").is_none() {
            break;
        }
        wait(10).await;
    }
    let status = lab.status().await;
    assert!(status.get("problem").is_none(), "{status}");
    assert_eq!(
        (&status["on"], &status["phones"][0]["name"]),
        (&json!(true), &json!("A"))
    );
    let invitation = lab.invite().await;
    assert_eq!(invitation.port, port);
    lab.back(&me, &invitation).await;
}

#[tokio::test]
async fn a_file_that_is_damaged_is_not_replaced() {
    let lab = lab().await;
    std::fs::create_dir_all(lab.file().parent().unwrap()).unwrap();
    std::fs::write(lab.file(), "{\"secret\": \"abc\", ").unwrap();
    lab.phones.start().await;
    let status = lab.status().await;
    assert_eq!(status["on"], false);
    assert!(
        status["problem"]
            .as_str()
            .unwrap()
            .contains("computer.json cannot be read.")
    );
    for args in [&["pair"][..], &["on"]] {
        assert!(
            lab.command(args)
                .await
                .unwrap_err()
                .contains("cannot be read")
        );
    }
    lab.command(&["off"]).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(lab.file()).unwrap(),
        "{\"secret\": \"abc\", "
    );
}

/// What is there can be read, but nothing can be written.
fn fill_the_disk(lab: &Lab) {
    std::fs::write(lab.file().with_extension("full"), "").unwrap();
}

fn make_room(lab: &Lab) {
    std::fs::remove_file(lab.file().with_extension("full")).unwrap();
}

#[tokio::test]
async fn a_phone_that_was_removed_stays_out_when_the_port_is_free_again() {
    let mut lab = lab().await;
    let (phone, me, invitation) = lab.pair("default").await;
    drop(phone);
    lab.command(&["off"]).await.unwrap();
    let address = format!("127.0.0.1:{}", invitation.port);
    let taken = tokio::net::TcpListener::bind(&address).await.unwrap();
    lab.phones = lab.listening_on(invitation.port);
    let status = lab.command(&["on"]).await.unwrap();
    assert!(status.get("problem").is_some() && status["phones"][0]["online"] == false);
    fill_the_disk(&lab);
    let error = lab
        .command(&["remove", &me.public_text()])
        .await
        .unwrap_err();
    assert!(error.contains("could not be saved"), "{error}");
    // The file still knows it. But the engine knows better.
    wait(200).await;
    drop(taken);
    until("it listens", || std::net::TcpStream::connect(&address).ok()).await;
    let back = Phone::connect(&invitation, &me, None).await;
    assert_eq!(back.err().unwrap(), "not_paired");
    assert_eq!(lab.status().await["phones"], json!([]));
    make_room(&lab);
    let is_saved = || {
        let text = std::fs::read_to_string(lab.file()).unwrap();
        (!text.contains(&me.public_text())).then_some(())
    };
    until("it is saved", is_saved).await;
}

#[tokio::test]
async fn a_full_disk_keeps_new_phones_out_and_known_ones_in() {
    let lab = lab().await;
    let (phone, me, invitation) = lab.pair("full_manage").await;
    let code = lab.invite().await.code;
    fill_the_disk(&lab);
    phone.leave();
    let phone = lab.back(&me, &invitation).await;

    let new = Phone::connect(&invitation, &keys(), Some(&code))
        .await
        .unwrap();
    new.say(json!({"t": "ping"}));
    let number = lab.number().await;
    let error = lab
        .command(&["confirm", &number, "default"])
        .await
        .unwrap_err();
    assert!(error.contains("could not be saved"), "{error}");
    new.hears("no", |it| it["why"] == "declined").await;
    assert_eq!(lab.status().await["phones"].as_array().unwrap().len(), 1);

    // Less rights count at once, and so does removing.
    let key = me.public_text();
    assert!(lab.command(&["may", &key, "plan"]).await.is_err());
    phone.hears("fewer rights", |it| it["may"] == "plan").await;
    assert!(lab.command(&["remove", &key]).await.is_err());
    phone.hears("removed", |it| it["why"] == "removed").await;
    assert_eq!(lab.status().await["phones"], json!([]));
    make_room(&lab);
    assert!(std::fs::read_to_string(lab.file()).unwrap().contains(&key));
    // It is saved as soon as there is room again.
    for _ in 0..600 {
        if !std::fs::read_to_string(lab.file()).unwrap().contains(&key) {
            return;
        }
        wait(10).await;
    }
    panic!("the removed phone is still in the file");
}
