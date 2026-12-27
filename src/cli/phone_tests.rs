use super::*;
use crate::cli::args::{Args, Command};
use clap::Parser;
use serde_json::{Value, json};

fn status(change: Value) -> PhoneStatus {
    let mut status = json!({"on": true, "name": "Dara's Mac", "port": 47820,
        "addresses": ["192.168.0.7"], "phones": []});
    for (name, value) in change.as_object().unwrap() {
        status[name] = value.clone();
    }
    serde_json::from_value(status).unwrap()
}

fn phone(key: &str, name: &str, online: bool) -> Value {
    json!({"key": key, "name": name, "may": "default", "added_ms": 1,
        "seen_ms": 1_798_360_000_000_u64, "online": online})
}

fn asking() -> Value {
    json!({"name": "Galaxy S24", "number": "4821", "expires_at_ms": 5})
}

fn code() -> Value {
    let link = format!(
        "rayucode://pair?v=1&k={}&c={}&a=192.168.0.7:47820,100.77.10.20:47820,macbook-pro.local:47820&n=MacBook%20Pro",
        "k".repeat(43),
        "c".repeat(16)
    );
    json!({"link": link, "expires_at_ms": 5})
}

fn text(window: &Window, width: u16, height: u16) -> String {
    let lines = window.lines(width, height);
    for line in &lines {
        assert!(line.width() <= width.into(), "{line} is wider than {width}");
    }
    let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

fn press(window: &mut Window, key: char) -> Step {
    window.press(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE))
}

#[test]
fn the_code_fits_into_a_usual_window_and_says_so_if_it_does_not() {
    let mut window = Window::new(status(json!({})));
    assert!(text(&window, 78, 40).contains("No phone is paired yet."));
    assert_eq!(press(&mut window, 'n'), ask(&["pair"]));
    window.take(status(json!({"code": code()})));
    let shown = text(&window, 78, 40);
    assert!(
        shown.contains("scan this:") && shown.contains('█'),
        "{shown}"
    );
    assert!(shown.contains("The code works once, for 5 minutes."));
    assert!(shown.lines().count() <= 40);
    for (width, height) in [(40, 60), (78, 24), (10, 5), (1, 1), (0, 0)] {
        let shown = text(&window, width, height);
        assert!(!shown.contains('█'), "{width}x{height}: {shown}");
    }
    assert!(text(&window, 60, 24).contains("Make this window larger."));
    window.take(status(json!({})));
    assert!(text(&window, 78, 40).contains("The code has ended. Press n for a new one."));
}

#[test]
fn the_question_needs_one_of_four_answers() {
    let mut window = Window::new(status(json!({"code": code()})));
    window.take(status(json!({"asking": asking()})));
    let shown = text(&window, 78, 24);
    for part in [
        "\"Galaxy S24\" wants to connect.",
        "this number?   4821",
        "Recommended",
        "n  No",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    for key in ['q', 'p', 'o', '1', 'r', 'ប'] {
        assert_eq!(press(&mut window, key), Step::Stay, "{key}");
    }
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(window.press(enter), Step::Stay);
    assert_eq!(
        press(&mut window, 'y'),
        ask(&["confirm", "4821", "default"])
    );
    assert_eq!(
        press(&mut window, 'E'),
        ask(&["confirm", "4821", "accept_edits"])
    );
    assert_eq!(
        press(&mut window, 'f'),
        ask(&["confirm", "4821", "full_manage"])
    );

    // Yes.
    window.take(status(json!({"phones": [phone("k", "Galaxy S24", true)]})));
    let shown = text(&window, 78, 24);
    assert!(shown.contains("● Galaxy S24"), "{shown}");
    assert!(shown.contains(FROM_NOW_ON) && shown.contains("Galaxy S24 is connected."));
    // Nobody has said anything.
    window.take(status(json!({"asking": asking()})));
    window.take(status(json!({})));
    assert!(text(&window, 78, 24).contains("Galaxy S24 did not connect."));
    // No.
    window.take(status(json!({"asking": asking()})));
    assert_eq!(press(&mut window, 'n'), ask(&["decline"]));
    window.take(status(json!({})));
    assert!(text(&window, 78, 24).contains("Galaxy S24 was not let in."));
    // Leaving is always possible.
    let leave = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    window.take(status(json!({"asking": asking()})));
    assert_eq!(window.press(leave), Step::Quit);
}

#[test]
fn phones_can_be_changed_and_removed() {
    let phones = json!([
        phone("k1", "Galaxy", true),
        phone("k2", "ទូរស័ព្ទរបស់ដារា", false)
    ]);
    let mut window = Window::new(status(json!({"phones": phones})));
    assert_eq!(press(&mut window, 'p'), Step::Stay);
    let shown = text(&window, 100, 24);
    assert!(
        shown.contains("1  Galaxy · connected · asks before"),
        "{shown}"
    );
    assert!(shown.contains("2  ទូរស័ព្ទរបស់ដារា · last seen 202"), "{shown}");
    for key in ['3', '9', '0', 'x'] {
        window.view = View::Phones;
        assert_eq!(press(&mut window, key), Step::Stay);
        assert_eq!(window.view, View::Main, "{key}");
    }
    let choose = |window: &mut Window| {
        window.view = View::Phones;
        assert_eq!(press(window, '2'), Step::Stay);
        assert!(text(window, 78, 24).contains("Remove this phone"));
    };
    choose(&mut window);
    assert!(text(&window, 78, 24).contains("It asks before changes and commands · now"));
    assert_eq!(press(&mut window, 'f'), ask(&["may", "k2", "full_manage"]));
    choose(&mut window);
    assert_eq!(press(&mut window, 'q'), Step::Stay, "it only goes back");
    choose(&mut window);
    assert_eq!(press(&mut window, 'r'), ask(&["remove", "k2"]));
    window.take(status(json!({"phones": [phone("k1", "Galaxy", true)]})));
    assert!(text(&window, 78, 24).contains("ទូរស័ព្ទរបស់ដារា was removed."));
    // Somebody else has removed the one on the screen.
    window.view = View::Phone("k1".into());
    window.take(status(json!({})));
    assert_eq!(window.view, View::Main);
    assert_eq!(press(&mut window, 'p'), Step::Stay);
    assert_eq!(window.view, View::Main, "there is nothing to show");
}

#[test]
fn it_can_be_switched_off_and_says_what_is_wrong() {
    let phones = json!([phone("k1", "Galaxy", false), phone("k2", "Pixel", false)]);
    let mut window = Window::new(status(json!({"phones": phones})));
    assert!(text(&window, 78, 24).contains("Waiting for Galaxy or Pixel."));
    assert_eq!(press(&mut window, 'o'), ask(&["off"]));
    window.note = Some((TEAL, "Galaxy is connected.".into()));
    window.take(status(json!({"on": false, "phones": phones})));
    let shown = text(&window, 78, 24);
    assert!(
        shown.contains("It is switched off.") && shown.contains("switch on"),
        "{shown}"
    );
    assert!(!shown.contains("Galaxy is connected."), "{shown}");
    assert_eq!(press(&mut window, 'o'), ask(&["on"]));
    let problem = "Port 47820 is used by another program.";
    window.take(status(json!({"problem": problem})));
    assert!(text(&window, 78, 24).contains(problem));
    assert_eq!(press(&mut window, 'q'), Step::Quit);
}

#[test]
fn a_line_is_cut_and_never_broken() {
    let line = |text: &'static str| Line::from(vec!["● ".fg(TEAL), text.bold()]);
    assert_eq!(fit(line("Galaxy"), 8).to_string(), "● Galaxy");
    assert_eq!(fit(line("Galaxy"), 7).to_string(), "● Gala…");
    assert_eq!(fit(line("日本語"), 6).to_string(), "● 日…");
    assert_eq!(fit(line("Galaxy"), 1).to_string(), "…");
}

#[test]
fn what_is_printed_without_a_window() {
    let phones = json!([phone("k1", "Galaxy", true)]);
    let all = status(json!({"phones": phones, "code": code()}));
    let printed = as_text(&all, "1 paired, 1 connected.");
    assert!(printed.starts_with("1 paired, 1 connected.\n\nrayucode://pair?v=1"));
    assert!(printed.ends_with("Galaxy · connected · asks before changes and commands\n  k1"));
    assert_eq!(as_text(&status(json!({})), "Off."), "Off.");
}

#[test]
fn the_command_is_understood() {
    let parse = |args: &'static [&'static str]| {
        let parsing = move || match Args::try_parse_from(args).unwrap().command {
            Some(Command::Phone(phone)) => (phone.request, phone.json),
            other => panic!("{other:?}"),
        };
        // The arguments of all commands need more room than a test thread has.
        let thread = std::thread::Builder::new().stack_size(8 << 20);
        thread.spawn(parsing).unwrap().join().unwrap()
    };
    assert_eq!(parse(&["rayu", "phone"]), (vec![], false));
    // The key of a phone can begin with a dash.
    let (request, json) = parse(&["rayu", "phone", "--json", "may", "-key", "plan"]);
    assert_eq!(
        (request.join(" "), json),
        ("may -key plan".to_string(), true)
    );
}
