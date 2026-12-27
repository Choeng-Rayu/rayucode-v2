use super::*;
use serde_json::{Value, json};

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn the_file_of_today_is_understood_and_what_is_not_ours_stays() {
    let keep = folder();
    let file = keep.path().join("phone/computer.json");
    let keys = Keys::new().unwrap();
    let before = json!({
        "secret": keys.secret_text(),
        "phones": [
            {"key": "k1", "name": "Galaxy S24", "added": 1_798_350_000_000_u64,
             "seen": 1_798_360_000_000_u64, "may": "full_manage", "push": "token"},
            {"key": "k2", "name": "Old", "added": 1, "seen": 2},
            {"key": "k3", "name": "Newer", "added": 1, "seen": 2, "may": "something_new"},
        ],
        "relay": "hYx0m3QmS1u2p0b9c8d7eA",
        "relayAddress": "wss://api.example.com/api/remote/phone/q8Vb",
    });
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, before.to_string()).unwrap();
    let mut computer = Computer::load(&file).unwrap().unwrap();
    assert!(!computer.on, "it was never switched on here");
    assert_eq!(computer.keys.public_text(), keys.public_text());
    let rights: Vec<May> = computer.phones.iter().map(|phone| phone.may).collect();
    assert_eq!(rights, [May::FullManage, May::Default, May::Plan]);

    computer.on = true;
    save(&file, &computer.to_text().unwrap()).unwrap();
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut expected = before;
    expected["on"] = json!(true);
    expected["phones"][1]["may"] = json!("default");
    expected["phones"][2]["may"] = json!("plan");
    assert_eq!(after, expected);
    computer.on = false;
    assert!(!computer.to_text().unwrap().contains("\"on\""));
}

#[test]
fn there_is_one_copy_and_only_this_user_can_read_it() {
    let keep = folder();
    let file = keep.path().join("phone/computer.json");
    assert!(Computer::load(&file).unwrap().is_none());
    let mut computer = Computer::new().unwrap();
    computer
        .phones
        .push(Phone::new("k1", "Galaxy", May::Default));
    save(&file, &computer.to_text().unwrap()).unwrap();
    computer.phones.clear();
    save(&file, &computer.to_text().unwrap()).unwrap();
    let names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        names,
        ["computer.json"],
        "a removed phone must not come back"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
    }
}

#[test]
fn a_file_that_cannot_be_read_says_so_and_nothing_of_what_is_in_it() {
    let keep = folder();
    let file = keep.path().join("computer.json");
    for text in [
        "",
        "{",
        "[]",
        r#"{"secret":"c2VjcmV0"}"#,
        r#"{"secret":7,"phones":[]}"#,
        r#"{"secret":"QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE","phones":{"c2VjcmV0":1}}"#,
    ] {
        std::fs::write(&file, text).unwrap();
        let error = format!("{:#}", Computer::load(&file).err().unwrap());
        assert!(error.contains("computer.json cannot be read."), "{error}");
        let said = error.replace(file.to_str().unwrap(), "");
        assert!(!said.contains("c2VjcmV0") && !said.contains('7'), "{said}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }
    assert!(Computer::load(keep.path()).is_err());
}

#[test]
fn names_are_plain() {
    for (name, plain) in [
        ("Galaxy S24", "Galaxy S24"),
        ("My \u{1b}[31mphone", "My [31mphone"),
        ("  ទូរស័ព្ទ\u{200b}របស់ខ្ញុំ \n", "ទូរស័ព្ទរបស់ខ្ញុំ"),
        ("\u{202e}enohP", "enohP"),
        ("", "Phone"),
        (" \u{7}\u{feff} ", "Phone"),
        ("📱", "📱"),
    ] {
        assert_eq!(plain_name(name), plain);
    }
    assert_eq!(plain_name(&"ក".repeat(100)).chars().count(), LONGEST_NAME);
}
