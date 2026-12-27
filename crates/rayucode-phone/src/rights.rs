//! What a phone may do. It is checked here for every request. The app hides
//! what is not allowed, but that is only for the eye.

use crate::json::Frame;
use rayucode_harness_api::ApiRequest;
use serde::Deserialize;
use serde_json::Value;

/// `Drive`: this line answers questions about permission. The engine then
/// follows the strictest of all apps that have the chat open, so it is not used
/// just for looking. `View`: this line only watches. The engine takes such a
/// connection for an old app and asks it nothing, so it may not start work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    View,
    Drive,
}

/// The highest permission mode that a phone may choose. It is set on the
/// computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum May {
    Plan,
    Default,
    AcceptEdits,
    FullManage,
}

impl May {
    const ALL: [Self; 4] = [
        Self::Plan,
        Self::Default,
        Self::AcceptEdits,
        Self::FullManage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Default => "default",
            Self::AcceptEdits => "accept_edits",
            Self::FullManage => "full_manage",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|may| may.as_str() == text)
    }

    pub fn rank(self) -> u8 {
        self as u8
    }
}

/// The same order as in the engine. An unknown mode counts as the most powerful
/// one. Without one the engine asks, because this phone is there.
pub fn rank(mode: Option<&str>) -> u8 {
    match mode {
        None => May::Default.rank(),
        Some(mode) => May::parse(mode).unwrap_or(May::FullManage).rank(),
    }
}

/// Never `detach_session`: after it the engine asks nobody any more, and the
/// connection still belongs to the chat. `list_sessions` and `peek_session` read
/// a lot, and the app gets its list from here.
const WATCH: &[&str] = &[
    "attach_session",
    "get_history",
    "get_runtime_info",
    "get_capabilities",
    "get_todo_state",
    "ping",
    // Stopping is always allowed.
    "cancel",
    "cancel_soft_interrupts",
    "rename_session",
    "set_session_saved",
    "archive_session",
    "restore_session",
];
/// Files of the chat that is open on the line.
const FILES: &[&str] = &[
    "find_files",
    "file_status",
    "read_file",
    "get_file_changes",
    "get_file_change_diff",
];
const TAKE_PART: &[&str] = &[
    "send_message",
    "soft_interrupt",
    "permission_response",
    "question_response",
    "set_permission_mode",
    "set_model",
    "set_reasoning_effort",
    "compact",
    "background_tool",
    "create_session",
    "fork_session",
    "file_change_action",
];

/// The commands behind `runtime_command`, and what may follow them. Never
/// `phone`: a phone does not decide about phones.
const COMMANDS: &[(&str, Option<&[&str]>)] = &[
    ("context", None),
    ("info", None),
    ("subscription", None),
    ("session_search", None),
    ("autocompact", None),
    ("background", Some(&["list", "status", "output", "cancel"])),
    ("swarm", Some(&["status", "show", "stats", "list", "board"])),
];

const ONLY_COMPUTER: &str = "This can only be done on the computer.";
const ONLY_PLANS: &str = "This phone may only plan. Allow more on the computer first.";
const NOT_UNDERSTOOD: &str = "The computer does not understand this. Update RayuCode on both.";
pub const NOT_THIS_FILE: &str = "This file stays on the computer.";

/// The line on which a request comes.
pub struct Place<'a> {
    pub role: Role,
    pub may: May,
    /// The chat that is open on this line, and its folder.
    pub chat: Option<&'a str>,
    pub folder: Option<&'a str>,
    /// The question that is being answered.
    pub question: Option<&'a Frame>,
    /// Is there already a chat in this folder?
    pub knows: &'a dyn Fn(&str) -> bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Yes,
    No(&'static str),
    /// Unless it is one of the hidden files. Finding out needs the disk.
    IfNotHidden {
        folder: String,
        file: String,
    },
}

pub fn text<'a>(frame: &'a Frame, name: &str) -> Option<&'a str> {
    frame.get(name).and_then(Value::as_str)
}

/// A request in plain words, and whether the engine understands it. The engine
/// reads some in more than one shape: a list for an object, `{"allow_always":
/// null}` for a word. What is checked has to be what it reads, so nothing else
/// goes on.
pub fn read(mut frame: Frame) -> (Frame, bool) {
    if text(&frame, "req").is_none() {
        return (frame, false);
    }
    let id = frame.remove("id");
    let said = Value::Object(frame);
    let plain = ApiRequest::deserialize(&said).and_then(serde_json::to_value);
    let is_plain = plain.is_ok();
    let Value::Object(mut frame) = plain.unwrap_or(said) else {
        return (Frame::new(), false);
    };
    frame.extend(id.map(|id| ("id".to_string(), id)));
    (frame, is_plain)
}

/// May the phone do this? Takes out what a phone must not add to a request.
/// `is_plain` comes from [`read`].
pub fn judge(frame: &mut Frame, is_plain: bool, place: &Place<'_>) -> Verdict {
    match refusal(frame, place) {
        Some(why) => Verdict::No(why),
        None if !is_plain => Verdict::No(NOT_UNDERSTOOD),
        None => match text(frame, "req") {
            Some("read_file" | "file_status" | "get_file_change_diff") => {
                match (place.folder, text(frame, "path")) {
                    (Some(folder), Some(file)) => Verdict::IfNotHidden {
                        folder: folder.to_string(),
                        file: file.to_string(),
                    },
                    _ => Verdict::No(NOT_THIS_FILE),
                }
            }
            _ => Verdict::Yes,
        },
    }
}

fn refusal(frame: &mut Frame, place: &Place<'_>) -> Option<&'static str> {
    let Some(req) = text(frame, "req").map(str::to_string) else {
        return Some(ONLY_COMPUTER);
    };
    let req = req.as_str();
    if req == "runtime_command" {
        return command_refusal(frame, place);
    }
    let (is_file, takes_part) = (FILES.contains(&req), TAKE_PART.contains(&req));
    if !(WATCH.contains(&req) || is_file || takes_part && place.role == Role::Drive) {
        return Some(ONLY_COMPUTER);
    }
    let session = text(frame, "session_id");
    // Without a chat the engine would begin a new one, in no folder at all.
    if req == "attach_session" && session.is_none_or(str::is_empty) {
        return Some("Open the chat first.");
    }
    let is_open = place.chat.is_some() && place.chat == session;
    // The folder, the mode and the questions are only known for the chat of the
    // line, and it has only one.
    if place.chat.is_some() && (req == "create_session" || req == "attach_session" && !is_open) {
        return Some("Another chat is open on this line.");
    }
    if req != "create_session" && (takes_part || is_file) && !is_open {
        return Some("Open the chat first.");
    }
    for field in ["system_reminder", "no_reply", "system_prompt", "force"] {
        frame.remove(field);
    }
    let may = place.may.rank();
    let only_plans = place.may == May::Plan;
    let is_too_much = match req {
        "set_permission_mode" => {
            // A mode that is missing or no text is nothing the engine knows.
            let mode = text(frame, "mode").unwrap_or("unknown");
            return (rank(Some(mode)) > may)
                .then_some("This phone may not do that. Allow it on the computer first.");
        }
        "permission_response" => {
            return match text(frame, "decision") {
                Some("deny") => None,
                _ if only_plans => Some(ONLY_PLANS),
                Some("allow") => None,
                _ if may_always(place.may) => None,
                _ => Some("This phone has to be asked every time."),
            };
        }
        // Undoing a change changes a file too.
        "file_change_action" => only_plans,
        "question_response" => match place.question {
            None => return Some("This question is not open any more."),
            Some(question) => approves(frame, question) > may,
        },
        // A folder can bring its own programs. The first time somebody opens it
        // at the computer.
        "create_session" => {
            return (!text(frame, "working_dir").is_some_and(place.knows))
                .then_some("Open this folder once on the computer first.");
        }
        _ => false,
    };
    let ask_instead =
        "This phone may not approve that. Choose \"Approve & Ask\", or do it on the computer.";
    is_too_much.then_some(if only_plans { ONLY_PLANS } else { ask_instead })
}

/// It may say that a tool does not have to ask again.
pub fn may_always(may: May) -> bool {
    may == May::FullManage
}

fn command_refusal(frame: &Frame, place: &Place<'_>) -> Option<&'static str> {
    let command = text(frame, "command");
    let arg = |at: usize| frame.get("args").and_then(|args| args.get(at));
    let Some((name, allowed)) = COMMANDS.iter().find(|(name, _)| Some(*name) == command) else {
        return Some(ONLY_COMPUTER);
    };
    let is_fine = match (*name, arg(0)) {
        (_, None) => true,
        // With a size it changes a setting for all chats.
        ("autocompact", _) => place.role == Role::Drive && place.may != May::Plan,
        // The engine makes a path of the number of a task.
        ("background", _) if !arg(1).is_none_or(is_plain_name) => false,
        (_, Some(first)) => {
            let is_first =
                |allowed: &[&str]| first.as_str().is_some_and(|it| allowed.contains(&it));
            allowed.is_none_or(is_first)
        }
    };
    (!is_fine).then_some(ONLY_COMPUTER)
}

fn is_plain_name(name: &Value) -> bool {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    name.as_str().is_some_and(|name| name.chars().all(is_plain))
}

/// A plan is approved together with a mode. The engine tells them apart by
/// their words. This is the highest rank among the chosen ones.
fn approves(frame: &Frame, question: &Frame) -> u8 {
    let answers = frame.get("response").and_then(|it| it.get("answers"));
    let questions = question.get("questions").and_then(Value::as_array);
    let mut most = 0;
    for one in questions.into_iter().flatten() {
        let answer = one["question"].as_str().and_then(|it| answers?.get(it));
        let chosen = answer.and_then(|it| it["selected"].as_array());
        for index in chosen.into_iter().flatten() {
            let Some(index) = index.as_u64() else {
                // Nobody knows how the engine will read it.
                return May::FullManage.rank();
            };
            // One that is not there is refused by the engine.
            let option = one["options"].get(index as usize);
            let label = option.and_then(|option| option["label"].as_str());
            most = most.max(label.map_or(0, rank_of_choice));
        }
    }
    most
}

fn rank_of_choice(label: &str) -> u8 {
    let Some(what) = label.strip_prefix("Approve & ") else {
        return 0;
    };
    let is = |word: &str| {
        what.strip_prefix(word)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    if is("Ask") {
        May::Default.rank()
    } else if is("Auto-edit") {
        May::AcceptEdits.rank()
    } else {
        May::FullManage.rank()
    }
}

#[cfg(test)]
#[path = "rights_tests.rs"]
mod tests;
