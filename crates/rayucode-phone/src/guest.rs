//! A phone that is here, or was here a moment ago, and its lines.

use crate::events::{Event, Events, Incoming, LARGE};
use crate::files::LONGEST_PATH;
use crate::json::Frame;
use crate::link::OURS;
use crate::outbox::Outbox;
use crate::rights::{Role, text};
use crate::server::Server;
use crate::work::{Request, Work};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio::time::Instant;

const MAX_LINES: usize = 12;
const LONGEST_NAME: usize = 60;
/// So much may wait for a phone that is there, on all of its lines. Then it is
/// really too slow, and loads the chat again.
const MOST_BYTES: usize = 40 * 1024 * 1024;
/// A slow connection gets less often more.
const SLOW: usize = 1_000_000;
/// What a phone may ask before the first of it is answered.
const MOST_REQUESTS: usize = 500;
const MOST_REQUEST_BYTES: usize = 64 * 1024 * 1024;
const MOST_FILES: usize = 20;
/// What the phone gets to know about a chat in the list.
const ABOUT_A_CHAT: &[&str] = &[
    "session_id",
    "title",
    "save_label",
    "agent_label",
    "parent_session_id",
    "working_dir",
    "saved",
    "updated_at_ms",
    "last_active_at_ms",
    "active_products",
    "edit_stats",
    "source",
];

/// A connection to the engine that stays open while the phone is away.
pub struct Line {
    name: String,
    /// The last request of the phone that has arrived.
    got: u64,
    /// The phone does not need this line any more, but the AI is still working
    /// on it.
    left: bool,
    /// The phone has opened this line on its present connection.
    here: bool,
    used_at: Instant,
    /// What the list says about it.
    waiting: Option<&'static str>,
    events: Events,
    pub work: Work,
}

/// A file that the phone wants.
pub struct Wanted {
    pub id: Value,
    pub chat: Option<String>,
    pub path: Option<String>,
}

impl Wanted {
    /// It waits in a queue, so only as much is kept as a file can need.
    pub fn new(message: &Frame) -> Self {
        let word = |name: &str| {
            let word = text(message, name).filter(|word| word.len() <= LONGEST_PATH);
            word.map(str::to_string)
        };
        let id = message.get("id").filter(|id| id.is_number());
        Self {
            id: id.cloned().unwrap_or(Value::Null),
            chat: word("chat"),
            path: word("path"),
        }
    }
}

pub struct Guest {
    /// The public key of the phone.
    pub key: String,
    /// In the order in which they were opened.
    pub lines: Vec<Line>,
    pub socket: Option<Outbox>,
    pub watches: bool,
    has_watched: bool,
    /// What the phone knows about each chat.
    known: HashMap<String, String>,
    is_flushing: bool,
    sent_at: Instant,
    /// Since then the phone is away, or has not opened again a line from
    /// before.
    away_since: Instant,
    pub files: VecDeque<Wanted>,
    pub is_reading: bool,
}

impl Guest {
    pub fn new(key: &str) -> Self {
        let now = Instant::now();
        Self {
            key: key.to_string(),
            lines: Vec::new(),
            socket: None,
            watches: false,
            has_watched: false,
            known: HashMap::new(),
            is_flushing: false,
            sent_at: now,
            away_since: now,
            files: VecDeque::new(),
            is_reading: false,
        }
    }

    /// The phone has another connection now, or none. What it does not open
    /// again is not sent to it: it would not know what to do with it.
    pub fn move_to(&mut self, socket: Option<Outbox>) -> Option<Outbox> {
        for line in &mut self.lines {
            line.here = false;
        }
        (self.watches, self.has_watched) = (false, false);
        self.known.clear();
        self.files.clear();
        self.is_flushing = false;
        self.away_since = Instant::now();
        std::mem::replace(&mut self.socket, socket)
    }

    pub fn say(&self, message: Value) {
        if let Some(socket) = &self.socket {
            socket.say(message.to_string());
        }
    }

    #[cfg(test)]
    pub fn kept_bytes(&self) -> usize {
        let lines: usize = self.lines.iter().map(|line| line.events.bytes()).sum();
        lines + self.socket.as_ref().map_or(0, Outbox::waiting)
    }

    pub fn is_busy(&self) -> bool {
        self.lines.iter().any(|line| line.work.is_busy())
    }

    fn at(&self, name: &str) -> Option<usize> {
        self.lines.iter().position(|line| line.name == name)
    }

    /// Opens a line, or continues an earlier one after event number `after`.
    pub fn open(&mut self, server: &Arc<Server>, name: String, role: Role, after: Option<u64>) {
        if name.chars().nth(LONGEST_NAME).is_some() {
            return;
        }
        let now = Instant::now();
        let earlier = self.at(&name);
        if let (Some(at), Some(after)) = (earlier, after)
            && self.lines[at].events.resume(after)
        {
            let line = &mut self.lines[at];
            (line.used_at, line.left, line.here) = (now, false, true);
            let got = line.got;
            self.say(json!({"t": "opened", "line": name, "resumed": true, "got": got}));
            return self.flush(server);
        }
        if earlier.is_none() && self.lines.len() >= 2 * MAX_LINES {
            return self.say_closed(&name, "Too many chats are open.");
        }
        let mut line = Line {
            name: name.clone(),
            got: 0,
            left: false,
            here: true,
            used_at: now,
            waiting: None,
            events: Events::new(),
            work: server.new_work(role),
        };
        match earlier {
            // More has happened than was kept. The phone loads the chat again,
            // but the work and its questions go on.
            Some(at) => {
                let before = &mut self.lines[at];
                if before.work.is_busy() && before.work.role == role {
                    std::mem::swap(&mut before.work, &mut line.work);
                    line.waiting = line.work.waiting();
                }
                *before = line;
            }
            None => self.lines.push(line),
        }
        self.say(json!({"t": "opened", "line": name, "resumed": false, "got": 0}));
        self.tidy();
    }

    fn say_closed(&self, name: &str, why: &str) {
        self.say(json!({"t": "closed", "line": name, "why": why}));
    }

    /// Closes what nobody needs any more, the oldest first.
    fn tidy(&mut self) {
        while self.lines.len() > MAX_LINES {
            let lines = self.lines.iter().enumerate();
            let idle = lines.filter(|(_, line)| !line.work.is_busy() && line.work.chat.is_some());
            let Some((at, _)) = idle.min_by_key(|(_, line)| line.used_at) else {
                return;
            };
            self.end(at, "Too many chats are open.");
        }
    }

    /// A request for the engine.
    pub fn ask(&mut self, server: &Arc<Server>, name: &str, frame: Option<Frame>, size: usize) {
        let (Some(mut at), Some(frame)) = (self.at(name), frame) else {
            return self.say_closed(name, "This chat was closed.");
        };
        let bytes = self.lines.iter().map(|line| line.work.queued().1);
        let bytes: usize = bytes.sum();
        let line = &mut self.lines[at];
        line.used_at = Instant::now();
        // The same request can come twice when the connection breaks.
        let id = frame.get("id").and_then(Value::as_u64);
        let Some(id) = id.filter(|id| *id > line.got && *id < OURS) else {
            return;
        };
        line.got = id;
        if line.work.queued().0 >= MOST_REQUESTS || bytes + size > MOST_REQUEST_BYTES {
            let what = "The phone has asked for too much at once.";
            return self.add(server, at, Event::error(id, "busy", what, None));
        }
        if text(&frame, "req") == Some("attach_session") && !line.work.has_open(&frame) {
            // The app was closed while the AI was working: go on with the same
            // connection.
            let role = line.work.role;
            let earlier = self.lines.iter().enumerate().position(|(i, one)| {
                i != at
                    && (one.left || !one.here)
                    && one.work.role == role
                    && one.work.has_open(&frame)
            });
            if let Some(earlier) = earlier {
                let mut work = self.lines.remove(earlier).work;
                at -= usize::from(earlier < at);
                work.take_requests(&mut self.lines[at].work);
                self.lines[at].work = work;
            }
        }
        self.lines[at].work.push(Request {
            id,
            frame,
            is_plain: false,
            size,
        });
    }

    /// The phone has left a chat. If the AI still works for it, the line stays
    /// open until it is done.
    pub fn leave(&mut self, name: &str) {
        if let Some(at) = self.at(name) {
            self.lines[at].left = true;
            self.end_if_done(at);
        }
    }

    pub fn end_if_done(&mut self, at: usize) {
        if self.lines[at].left && !self.lines[at].work.is_busy() {
            self.end(at, "");
        }
    }

    /// With the line ends its connection to the engine.
    pub fn end(&mut self, at: usize, why: &str) {
        let line = self.lines.remove(at);
        if !why.is_empty() && !line.left {
            self.say_closed(&line.name, why);
        }
    }

    /// Lines of a phone that is away do not stay for ever. One that takes part
    /// keeps the chat asking.
    pub fn end_old_lines(&mut self, server: &Server) {
        let times = &server.host.times;
        let away = self.away_since.elapsed();
        let is_away = self.socket.is_none();
        self.lines.retain(|line| {
            let longest = match line.work.role {
                // Work for a phone that never comes back.
                _ if line.work.is_busy() => times.longest_work,
                Role::Drive => times.idle_drive,
                Role::View => times.idle_view,
            };
            !((is_away || !line.here) && away > longest)
        });
    }

    /// True if the list of chats has to say something else now.
    pub fn hear(&mut self, server: &Arc<Server>, at: usize, said: Incoming) -> bool {
        if !self.lines[at].work.hear(&said) {
            return false;
        }
        self.add(server, at, said.event);
        self.is_news(at)
    }

    /// Has something begun to wait for an answer, or stopped?
    pub fn is_news(&mut self, at: usize) -> bool {
        let line = &mut self.lines[at];
        let waiting = line.work.waiting();
        std::mem::replace(&mut line.waiting, waiting) != waiting
    }

    // --- To the phone --------------------------------------------------------

    pub fn add(&mut self, server: &Arc<Server>, at: usize, event: Event) {
        let bytes = self.lines.iter().map(|line| line.events.bytes());
        let is_there = self.socket.is_some() && bytes.sum::<usize>() < MOST_BYTES;
        let line = &mut self.lines[at];
        line.events.add(event, is_there && line.here);
        self.soon(server);
    }

    /// Collects small pieces for a moment. The first one goes out at once.
    fn soon(&mut self, server: &Arc<Server>) {
        let Some(socket) = self.socket.as_ref().filter(|_| !self.is_flushing) else {
            return;
        };
        self.is_flushing = true;
        let (id, key) = (socket.id, self.key.clone());
        let at = self.sent_at + server.host.times.collect;
        let server = Arc::clone(server);
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            let mut state = server.state();
            let guest = state.guest(&key);
            // It can have another connection by now.
            let is_same = |guest: &&mut Self| guest.socket.as_ref().is_some_and(|it| it.id == id);
            if let Some(guest) = guest.filter(is_same) {
                guest.is_flushing = false;
                guest.flush(&server);
            }
        });
    }

    fn flush(&mut self, server: &Arc<Server>) {
        let Some(socket) = &self.socket else {
            return;
        };
        // Nothing is lost: it is only put together.
        let mut is_more = socket.waiting() > SLOW;
        if !is_more {
            for line in self.lines.iter_mut().filter(|line| line.here) {
                let Some(taken) = line.events.take() else {
                    continue;
                };
                if taken.size > LARGE {
                    socket.say(json!({"t": "large", "size": taken.size}).to_string());
                }
                socket.say(format!(
                    r#"{{"t":"events","line":{},"n":{},"frames":[{}]}}"#,
                    json!(line.name),
                    taken.first,
                    taken.frames.join(",")
                ));
                is_more = true;
            }
        }
        self.sent_at = Instant::now();
        if is_more {
            self.soon(server);
        }
    }

    /// Only what is new for this phone.
    pub fn tell_chats(&mut self, chats: &[Frame], ours: &HashSet<String>) {
        if !self.watches || self.socket.is_none() {
            return;
        }
        let is_all = self.known.is_empty();
        let mut known = HashMap::with_capacity(chats.len());
        let mut news = Vec::new();
        for chat in chats {
            let Some(id) = text(chat, "session_id") else {
                continue;
            };
            let mut told: Frame = chat.clone();
            let mut lines = self.lines.iter();
            let line = lines.find(|line| line.work.chat.as_deref() == Some(id));
            if let Some(waiting) = line.and_then(|line| line.work.waiting()) {
                told.insert("waiting".into(), json!(waiting));
            }
            let products = chat.get("active_products").and_then(Value::as_array);
            // It is open in a terminal, where the AI usually does not ask for
            // permission.
            if products.is_some_and(|it| it.contains(&json!("cli"))) && !ours.contains(id) {
                told.insert("terminal".into(), json!(true));
            }
            let told = Value::Object(told).to_string();
            if self.known.get(id) != Some(&told) {
                news.push(told.clone());
            }
            known.insert(id.to_string(), told);
        }
        let gone = self.known.keys().filter(|id| !known.contains_key(*id));
        let gone: Vec<&String> = gone.collect();
        if is_all || !news.is_empty() || !gone.is_empty() {
            let gone = if gone.is_empty() {
                String::new()
            } else {
                format!(r#","gone":{}"#, json!(gone))
            };
            let news = news.join(",");
            let message = format!(r#"{{"t":"chats","all":{is_all},"chats":[{news}]{gone}}}"#);
            if let Some(socket) = &self.socket {
                socket.say(message);
            }
        }
        self.known = known;
    }

    /// True for the first time on this connection.
    pub fn watch(&mut self, on: bool) -> bool {
        self.watches = on;
        self.known.clear();
        on && !std::mem::replace(&mut self.has_watched, true)
    }

    /// False if it asks for more than anybody can look at.
    pub fn want(&mut self, file: Wanted) -> bool {
        let is_fine = self.files.len() < MOST_FILES;
        if is_fine {
            self.files.push_back(file);
        } else {
            let what = "The phone has asked for too much at once.";
            self.say(json!({"t": "read", "id": file.id, "error": what}));
        }
        is_fine
    }
}

/// The part of a chat in the engine's list that a phone needs.
pub fn about(chat: Frame, working: &HashMap<String, u64>) -> Frame {
    let is_needed = |(name, _): &(String, Value)| ABOUT_A_CHAT.contains(&&**name);
    let mut chat: Frame = chat.into_iter().filter(is_needed).collect();
    if let Some(since) = text(&chat, "session_id").and_then(|id| working.get(id)) {
        chat.insert("working".into(), json!(since));
    }
    chat
}
