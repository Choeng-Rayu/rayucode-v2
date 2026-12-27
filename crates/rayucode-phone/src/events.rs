//! What the engine says, made ready for a phone, and kept until it has it.

use crate::channel::{MAX_TEXT, encrypted};
use crate::json::Frame;
use crate::rights::text;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;

/// What is kept for a phone that is away. More than that, and the phone loads
/// the chat again.
const KEEP_BYTES: usize = 3 * 1024 * 1024;
const KEEP_EVENTS: usize = 8000;
/// So much goes out at once, or one event more.
const AT_ONCE: usize = 250_000;
/// The phone hears about a message of this size before it comes.
pub const LARGE: usize = 200_000;
/// The phone shows the beginning and the end of a long output.
const LONG_OUTPUT: usize = 12_000;
const LARGE_PICTURE: usize = 400_000;
const PICTURES_OF_A_PAGE: usize = 3_000_000;

/// Nothing that the phone shows.
const SKIPPED: &[&str] = &[
    "side_panel_state",
    "applet_state",
    "side_pane_images",
    "kv_cache_miss",
    "tools",
    "tool_call",
];
/// Parts of one text. While they wait they are put together.
const PARTS: &[(&str, &str, &str)] = &[
    ("text_delta", "text", "message_id"),
    ("reasoning_delta", "text", "session_id"),
    ("tool_input_delta", "delta", "call_id"),
];
/// Only the newest matters while they wait.
const NEWEST: &[&str] = &[
    "token_usage",
    "connection_phase",
    "file_changes_state",
    "runtime_info",
    "rayu_credits",
    "todo_state",
    "swarm_status",
];

/// Something that goes to the phone.
pub struct Event {
    ev: String,
    is_answer: bool,
    body: Body,
    size: usize,
}

enum Body {
    /// As it is sent.
    Whole(Arc<str>),
    /// A part of a text. What comes next is put behind it.
    Part {
        frame: Frame,
        name: &'static str,
        /// The text that it belongs to.
        of: Value,
        text: String,
    },
}

impl Event {
    pub fn new(frame: Frame) -> Self {
        let ev = text(&frame, "ev").map_or_else(String::new, str::to_string);
        let is_answer = frame.contains_key("reply_to");
        Self {
            is_answer,
            ..Self::whole(ev, Value::Object(frame).to_string().into())
        }
    }

    /// An event of the engine that was made ready before.
    pub fn whole(ev: String, text: Arc<str>) -> Self {
        Self {
            ev,
            is_answer: false,
            size: text.len(),
            body: Body::Whole(text),
        }
    }

    pub fn error(reply_to: u64, code: &str, message: &str, detail: Option<&str>) -> Self {
        let mut frame = Frame::from_iter([
            ("v".to_string(), json!(1)),
            ("reply_to".to_string(), json!(reply_to)),
            ("ev".to_string(), json!("error")),
            ("code".to_string(), json!(code)),
            ("message".to_string(), json!(message)),
        ]);
        if let Some(detail) = detail {
            frame.insert("detail_code".to_string(), json!(detail));
        }
        Self::new(frame)
    }

    /// Puts `next` behind this one, if they belong together. Otherwise it comes
    /// back.
    fn join(&mut self, next: Event) -> Option<Event> {
        if self.ev != next.ev {
            return Some(next);
        }
        if let (
            Body::Part { of, text, .. },
            Body::Part {
                of: other,
                text: more,
                ..
            },
        ) = (&mut self.body, &next.body)
        {
            if of != other {
                return Some(next);
            }
            text.push_str(more);
            self.size += more.len();
            return None;
        }
        if NEWEST.contains(&&*self.ev) && !self.is_answer && !next.is_answer {
            *self = next;
            return None;
        }
        Some(next)
    }

    /// Nothing is put behind it any more.
    fn send(&mut self) -> Arc<str> {
        if let Body::Part {
            frame, name, text, ..
        } = &mut self.body
        {
            frame.insert((*name).to_string(), Value::String(std::mem::take(text)));
            let whole = Value::Object(std::mem::take(frame)).to_string();
            self.body = Body::Whole(whole.into());
        }
        match &self.body {
            Body::Whole(text) => Arc::clone(text),
            Body::Part { .. } => Arc::from("{}"),
        }
    }
}

/// A frame of the engine. This takes a while for a long history, so it is done
/// before anybody else has to wait for it.
pub struct Incoming {
    pub ev: String,
    pub reply_to: Option<u64>,
    /// Without the texts of a history.
    pub frame: Frame,
    /// `runtime_info`: everything in it but the counters.
    pub models: Option<String>,
    pub event: Event,
}

impl Incoming {
    /// `None` for what a phone does not need.
    pub fn new(mut frame: Frame) -> Option<Self> {
        let ev = text(&frame, "ev")?.to_string();
        let reply_to = frame.get("reply_to").and_then(Value::as_u64);
        if reply_to.is_none() && SKIPPED.contains(&&*ev) {
            return None;
        }
        // The engine sends the whole list of models after each request, because
        // of the usage counters in it.
        let models = (ev == "runtime_info").then(|| {
            let routes = frame.get_mut("routes").and_then(Value::as_array_mut);
            for route in routes.into_iter().flatten() {
                if let Some(route) = route.as_object_mut() {
                    route.remove("usage");
                }
            }
            let parts = ["model", "reasoning_effort", "routes"].map(|name| frame.get(name));
            json!(parts).to_string()
        });
        lighten(&ev, &mut frame);
        if reply_to.is_none()
            && let Some((_, name, of)) = PARTS.iter().find(|(kind, ..)| *kind == ev)
            && let Some(Value::String(text)) = frame.get_mut(*name).map(Value::take)
        {
            let event = Event {
                ev: ev.clone(),
                is_answer: false,
                size: 100 + text.len(),
                body: Body::Part {
                    of: frame.get(*of).cloned().unwrap_or(Value::Null),
                    frame,
                    name,
                    text,
                },
            };
            return Some(Self {
                ev,
                reply_to,
                frame: Frame::new(),
                models,
                event,
            });
        }
        let whole = Value::Object(frame);
        let mut event = Event {
            is_answer: reply_to.is_some(),
            ..Event::whole(ev.clone(), whole.to_string().into())
        };
        let Value::Object(mut frame) = whole else {
            return None;
        };
        if ev == "history" {
            frame.clear();
        }
        if encrypted(event.size) > MAX_TEXT - 2 * encrypted(LARGE) {
            // The app asks for less then. It could not open a longer one.
            let what = "This part of the chat is too large for the phone.";
            event = Event::error(reply_to?, "too_large", what, None);
        }
        Some(Self {
            ev,
            reply_to,
            frame,
            models,
            event,
        })
    }
}

/// Long outputs and large pictures stay on the computer: they would make the
/// phone slow.
fn lighten(ev: &str, frame: &mut Frame) {
    if ev == "tool_done" {
        if let Some(output) = frame.get_mut("output") {
            shorten(output);
        }
        return;
    }
    if ev != "history" {
        return;
    }
    let messages = frame.get_mut("messages").and_then(Value::as_array_mut);
    for message in messages.into_iter().flatten() {
        if message["role"] == "tool" {
            if let Some(content) = message.get_mut("content") {
                shorten(content);
            }
            // Also what the AI has written into a file is a long text.
            if let Some(input) = message.pointer_mut("/tool/input") {
                shorten_all(input);
            }
        }
    }
    // The newest pictures first.
    let mut room = PICTURES_OF_A_PAGE;
    let images = frame.get_mut("images").and_then(Value::as_array_mut);
    for image in images.into_iter().flatten().rev() {
        let Some(data) = image.get_mut("data") else {
            continue;
        };
        let size = data.as_str().map_or(0, str::len);
        if size > LARGE_PICTURE || size > room {
            *data = json!("");
        } else {
            room -= size;
        }
    }
}

fn shorten_all(value: &mut Value) {
    match value {
        Value::String(_) => shorten(value),
        Value::Array(list) => list.iter_mut().for_each(shorten_all),
        Value::Object(map) => map.values_mut().for_each(shorten_all),
        _ => {}
    }
}

fn shorten(value: &mut Value) {
    let Value::String(text) = value else { return };
    if text.len() <= LONG_OUTPUT {
        return;
    }
    let length = text.chars().count();
    if length <= LONG_OUTPUT {
        return;
    }
    let at = |count: usize| text.char_indices().nth(count).map_or(text.len(), |it| it.0);
    let (start, end) = (at(LONG_OUTPUT / 4 * 3), at(length - LONG_OUTPUT / 4));
    let missing = length - LONG_OUTPUT;
    *text = format!(
        "{}\n\n… {missing} more characters are on the computer …\n\n{}",
        &text[..start],
        &text[end..]
    );
}

/// The events of one line. Each has a number, so nothing is lost and nothing
/// comes twice when the connection breaks.
pub struct Events {
    kept: VecDeque<Event>,
    bytes: usize,
    /// Number of the first kept event.
    first: u64,
    /// Number of the last event that was sent.
    sent: u64,
}

pub struct Taken {
    /// Number of the first one.
    pub first: u64,
    pub frames: Vec<Arc<str>>,
    pub size: usize,
}

impl Events {
    pub fn new() -> Self {
        Self {
            kept: VecDeque::new(),
            bytes: 0,
            first: 1,
            sent: 0,
        }
    }

    fn last(&self) -> u64 {
        self.first + self.kept.len() as u64 - 1
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// `is_awaited`: the phone is there. Then nothing is dropped that it has
    /// not got yet. It would load the chat again and again.
    pub fn add(&mut self, event: Event, is_awaited: bool) {
        let mut event = Some(event);
        if self.last() > self.sent
            && let Some(before) = self.kept.back_mut()
            && let Some(next) = event.take()
        {
            let size = before.size;
            event = before.join(next);
            self.bytes = self.bytes - size + before.size;
        }
        if let Some(event) = event {
            self.bytes += event.size;
            self.kept.push_back(event);
        }
        while self.kept.len() > 1
            && (self.bytes > KEEP_BYTES || self.kept.len() > KEEP_EVENTS)
            && (!is_awaited || self.first <= self.sent)
        {
            self.drop_first();
        }
    }

    fn drop_first(&mut self) {
        if let Some(event) = self.kept.pop_front() {
            self.bytes -= event.size;
            self.first += 1;
        }
    }

    /// What has not been sent yet, at most about a quarter of a megabyte.
    pub fn take(&mut self) -> Option<Taken> {
        self.sent = self.sent.max(self.first - 1);
        let from = (self.sent + 1 - self.first) as usize;
        let mut taken = Taken {
            first: self.sent + 1,
            frames: Vec::new(),
            size: 0,
        };
        for event in self.kept.iter_mut().skip(from) {
            if taken.size >= AT_ONCE {
                break;
            }
            let before = event.size;
            let frame = event.send();
            event.size = frame.len();
            self.bytes = self.bytes - before + event.size;
            taken.size += event.size;
            taken.frames.push(frame);
            self.sent += 1;
        }
        (!taken.frames.is_empty()).then_some(taken)
    }

    /// The phone is back and has everything up to `after`. False if something
    /// is missing by now.
    pub fn resume(&mut self, after: u64) -> bool {
        // In this order, because a phone can send the largest number there is.
        if after > self.last() || after + 1 < self.first {
            return false;
        }
        while !self.kept.is_empty() && self.first <= after {
            self.drop_first();
        }
        self.sent = after;
        true
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
