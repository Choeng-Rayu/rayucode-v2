use super::phone::{PhoneGreeting, secret, welcome_like_the_app};
use super::*;

struct Meeting {
    read: Greeting,
    phone: (Sealer, Opener),
    computer: (Sealer, Opener),
    welcome: Value,
}

fn meet(me: &Keys, phone: &Keys, code: Option<&str>) -> Meeting {
    let greeting = PhoneGreeting::new(phone, &me.public_text(), "My phone", code);
    let read = read(&greeting.message, me);
    let (message, to_phone, from_phone) = welcome(me, &read, "My Mac", "3.0.136").unwrap();
    let (to_computer, from_computer, welcome) = greeting.answer(&message).ok().unwrap();
    Meeting {
        read,
        phone: (to_computer, from_computer),
        computer: (to_phone, from_phone),
        welcome,
    }
}

fn read(message: &str, me: &Keys) -> Greeting {
    read_hello(message.as_bytes(), me).unwrap().ok().unwrap()
}

fn text(vectors: &Value) -> &str {
    vectors.as_str().unwrap()
}

#[test]
fn everything_is_the_same_as_in_the_app() {
    let all: Value = serde_json::from_str(include_str!("../tests/vectors.json")).unwrap();
    let me = Keys::from_text(text(&all["computer"]["secret"])).unwrap();
    assert_eq!(me.public_text(), text(&all["computer"]["public"]));
    let phone = Keys::from_text(text(&all["phone"]["secret"])).unwrap();
    assert_eq!(phone.public_text(), text(&all["phone"]["public"]));

    // The hello of the app is understood.
    let hello: Value = serde_json::from_str(text(&all["hello"]["plain"])).unwrap();
    let greeting = read(text(&all["hello"]["message"]), &me);
    assert_eq!(greeting.phone, phone.public_text());
    assert_eq!(greeting.hello.name, text(&hello["name"]));
    assert_eq!(greeting.hello.code.as_deref(), hello["code"].as_str());

    // With the same keys and nonces our welcome is the one the app makes.
    let plain: Value = serde_json::from_str(text(&all["welcome"]["plain"])).unwrap();
    let theirs: Value = serde_json::from_str(text(&all["welcome"]["message"])).unwrap();
    let nonce = [0x77; NONCE];
    let key = shared(&public_key(&phone.public_text()).unwrap(), &me.0).unwrap();
    let sealed = seal(&key, &nonce, text(&all["welcome"]["plain"]).as_bytes()).unwrap();
    assert_eq!(to_text(&sealed), text(&theirs["box"]));
    let (ours, mut to_phone, mut from_phone) = welcome_like_the_app(
        &me,
        &greeting,
        text(&plain["name"]),
        text(&plain["engine"]),
        secret(0x66),
        nonce,
    );
    let ours: Value = serde_json::from_str(&ours).unwrap();
    assert_eq!(ours["nonce"], theirs["nonce"]);
    let mut sealed = to_bytes(text(&ours["box"])).unwrap();
    let opened = open(&key, &nonce, &mut sealed).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(opened).unwrap(), plain);

    // Every message, in both directions.
    for message in all["messages"].as_array().unwrap() {
        let (number, plain) = (message["number"].as_u64().unwrap(), text(&message["plain"]));
        if message["from"] == "phone" {
            from_phone.count.number = number;
            let opened = from_phone.open(text(&message["text"]).as_bytes()).unwrap();
            assert_eq!(std::str::from_utf8(&opened).unwrap(), plain);
        } else {
            to_phone.count.number = number;
            assert_eq!(to_phone.seal(plain).unwrap(), text(&message["text"]));
        }
    }

    for link in all["links"].as_array().unwrap() {
        let places: Vec<String> = serde_json::from_value(link["places"].clone()).unwrap();
        let ours = invitation_link(&me, text(&link["code"]), &places, text(&link["name"]));
        assert_eq!(ours, text(&link["link"]));
    }
}

#[test]
fn both_sides_understand_each_other_after_the_greeting() {
    let (me, phone) = (Keys::new().unwrap(), Keys::new().unwrap());
    let mut m = meet(&me, &phone, Some("k3jd"));
    assert_eq!(m.read.hello.code.as_deref(), Some("k3jd"));
    assert_eq!(m.read.phone, phone.public_text());
    assert_eq!(m.welcome["name"], "My Mac");
    for i in 0..300 {
        let text = format!("{i} ការងារ");
        let sent = m.phone.0.seal(&text).unwrap();
        assert_eq!(m.computer.1.open(sent.as_bytes()).unwrap(), text.as_bytes());
        let sent = m.computer.0.seal(&text).unwrap();
        assert_eq!(m.phone.1.open(sent.as_bytes()).unwrap(), text.as_bytes());
    }
}

#[test]
fn nobody_else_can_read_change_repeat_reorder_or_send_anything() {
    let (me, phone) = (Keys::new().unwrap(), Keys::new().unwrap());
    let mut m = meet(&me, &phone, None);
    let first = m.phone.0.seal("one").unwrap();
    let second = m.phone.0.seal("two").unwrap();
    let computer = &mut m.computer.1;
    assert!(computer.open(second.as_bytes()).is_err());
    let mut changed = first.clone().into_bytes();
    changed[5] = if changed[5] == b'A' { b'B' } else { b'A' };
    assert!(computer.open(&changed).is_err());
    assert_eq!(computer.open(first.as_bytes()).unwrap(), b"one");
    assert!(computer.open(first.as_bytes()).is_err());
    assert_eq!(computer.open(second.as_bytes()).unwrap(), b"two");
    // What the phone has sent cannot be sent back to it.
    let third = m.phone.0.seal("three").unwrap();
    assert!(m.phone.1.open(third.as_bytes()).is_err());
    // The next connection has other keys.
    let mut next = meet(&me, &phone, None);
    assert!(next.computer.1.open(first.as_bytes()).is_err());
    for odd in ["", "A", "AAAA", "not base64!", "é", "ab=="] {
        assert!(next.computer.1.open(odd.as_bytes()).is_err(), "{odd}");
    }
}

#[test]
fn neither_side_can_be_pretended() {
    let (me, phone) = (Keys::new().unwrap(), Keys::new().unwrap());
    let other = Keys::new().unwrap();
    let greeting = PhoneGreeting::new(&phone, &me.public_text(), "My phone", None);
    assert!(read_hello(greeting.message.as_bytes(), &other).is_err());
    let hello = read(&greeting.message, &me);
    let (fake, ..) = welcome(&other, &hello, "Fake", "1").unwrap();
    assert!(greeting.answer(&fake).is_err());
    // An answer to an earlier hello of the same phone does not count either.
    let earlier = PhoneGreeting::new(&phone, &me.public_text(), "My phone", None);
    let (old, ..) = welcome(&me, &read(&earlier.message, &me), "My Mac", "1").unwrap();
    assert!(greeting.answer(&old).is_err());
    // Somebody else's greeting with the name of this phone on it.
    let stranger = PhoneGreeting::new(&other, &me.public_text(), "Stranger", None);
    let mut pretend: Value = serde_json::from_str(&stranger.message).unwrap();
    pretend["phone"] = json!(phone.public_text());
    assert!(read_hello(pretend.to_string().as_bytes(), &me).is_err());
}

#[test]
fn what_is_not_a_hello_is_not_one() {
    let (me, phone) = (Keys::new().unwrap(), Keys::new().unwrap());
    let nonce = to_text(&[1; NONCE]);
    let short = json!({"t": "hello", "v": 1, "phone": "AAAA", "nonce": nonce, "box": "AA"});
    for text in [
        "",
        "{}",
        "null",
        "[]",
        "7",
        r#"{"t":"hello"}"#,
        r#"{"t":"hello","phone":"x","v":1}"#,
        r#"{"t":"hello","v":1,"phone":"AAAA","nonce":"AA","box":"AA"}"#,
        &short.to_string(),
        "\u{0}\u{1}",
    ] {
        assert!(read_hello(text.as_bytes(), &me).is_err(), "{text}");
    }
    let greeting = PhoneGreeting::new(&phone, &me.public_text(), "x", None);
    let mut newer: Value = serde_json::from_str(&greeting.message).unwrap();
    newer["v"] = json!(2);
    let answer = read_hello(newer.to_string().as_bytes(), &me).unwrap();
    assert_eq!(answer.err(), Some(Refusal::TooOld));
    assert_eq!(
        greeting
            .answer(&Refusal::NotPaired.message())
            .err()
            .unwrap(),
        "not_paired"
    );
    // A greeting that is fine, with a broken key inside.
    let mut broken = read(&greeting.message, &me);
    for fresh in ["", "AAAA", "?", &"A".repeat(5000)] {
        broken.hello.fresh = fresh.to_string();
        assert!(welcome(&me, &broken, "x", "1").is_err());
    }
}

#[test]
fn keys_survive_as_text() {
    let keys = Keys::new().unwrap();
    let again = Keys::from_text(&keys.secret_text()).unwrap();
    assert_eq!(again.public_text(), keys.public_text());
    assert_ne!(Keys::new().unwrap().public_text(), keys.public_text());
    for broken in ["", "AAAA", "not a key", &"A".repeat(44)] {
        assert!(Keys::from_text(broken).is_err(), "{broken}");
    }
}

#[test]
fn the_length_of_encrypted_text_is_known_before() {
    let (me, phone) = (Keys::new().unwrap(), Keys::new().unwrap());
    let mut m = meet(&me, &phone, None);
    for length in [0, 1, 2, 3, 100, 65_537] {
        let text = m.computer.0.seal(&"x".repeat(length)).unwrap();
        assert!(encrypted(length) - text.len() < 3, "{length}");
    }
    assert_eq!(MAX_TEXT, 33_554_432);
}

/// With these everybody knows the result, whoever has the other key.
#[test]
fn keys_that_keep_no_secret_are_refused() {
    let me = Keys::new().unwrap();
    let mut one = [0; 32];
    one[0] = 1;
    for key in [[0; 32], one] {
        assert!(shared(&key.into(), &me.0).is_err());
        let phone = to_text(&key);
        let nonce = to_text(&[0; NONCE]);
        let hello = json!({"t": "hello", "v": 1, "phone": phone, "nonce": nonce, "box": "AAAA"});
        assert!(read_hello(hello.to_string().as_bytes(), &me).is_err());
        let greeting = Greeting {
            phone: Keys::new().unwrap().public_text(),
            hello: serde_json::from_value(json!({"fresh": phone, "name": "x"})).unwrap(),
        };
        assert!(welcome(&me, &greeting, "Computer", "1").is_err());
    }
}
