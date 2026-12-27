//! What a line of a phone does at the engine: its connection, its chat, and
//! the requests that wait. When the app was closed in between, all of it moves
//! to a new line. If the connection ended, the engine would stop the work.

use crate::events::{Event, Incoming};
use crate::json::Frame;
use crate::link::Link;
use crate::rights::{May, Place, Role, Verdict, judge, rank, text};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

/// The latest of each describes the chat for somebody who comes later.
const STATE: &[&str] = &[
    "model_info",
    "runtime_info",
    "permission_mode_changed",
    "todo_state",
    "file_changes_state",
    "token_usage",
];
const STARTS: &[&str] = &[
    "message_accepted",
    "text_delta",
    "reasoning_delta",
    "tool_start",
    "tool_exec",
    "permission_request",
    "question_request",
];
const WORKING: &[&str] = &["running", "generating", "processing", "tool_running"];

/// A task that ends together with what it belongs to.
pub struct Task(pub JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct Request {
    pub id: u64,
    pub frame: Frame,
    /// See [`crate::rights::read`].
    pub is_plain: bool,
    pub size: usize,
}

struct Question {
    id: String,
    frame: Frame,
    text: Arc<str>,
}

pub struct Work {
    pub id: u64,
    pub role: Role,
    pub chat: Option<String>,
    working: bool,
    session: Frame,
    /// Questions of the AI that nobody has answered yet.
    open: Vec<Question>,
    /// Questions that the phone has answered, by the number of the answer. The
    /// engine can still say no to it.
    answered: Vec<(u64, Question)>,
    /// The phone has allowed something for as long as this connection lasts.
    pub has_allowed_always: bool,
    state: Vec<(String, Arc<str>)>,
    /// The permission mode of the chat, if it has one.
    mode: Option<String>,
    models: Option<String>,
    /// Until this is answered the folder and the mode of the chat are not known.
    attaching: Option<(u64, oneshot::Sender<()>)>,
    /// Requests go to the engine one after the other.
    queue: VecDeque<Request>,
    queued_bytes: usize,
    is_passing: bool,
    pub wake: Arc<Notify>,
    /// The connection to the engine. It is made when something has to be asked.
    pub link: Option<Arc<Link>>,
    /// The one who passes on the requests, and the one who listens.
    pub tasks: Vec<Task>,
}

impl Work {
    pub fn new(id: u64, role: Role) -> Self {
        Self {
            id,
            role,
            chat: None,
            working: false,
            session: Frame::new(),
            open: Vec::new(),
            answered: Vec::new(),
            has_allowed_always: false,
            state: Vec::new(),
            mode: None,
            models: None,
            attaching: None,
            queue: VecDeque::new(),
            queued_bytes: 0,
            is_passing: false,
            wake: Arc::new(Notify::new()),
            link: None,
            tasks: Vec::new(),
        }
    }

    /// Work or a question that must not be lost.
    pub fn is_busy(&self) -> bool {
        self.working || !self.open.is_empty() || self.is_passing || !self.queue.is_empty()
    }

    /// What the AI waits for.
    pub fn waiting(&self) -> Option<&'static str> {
        let question = self.open.first()?;
        let is_permission = text(&question.frame, "ev") == Some("permission_request");
        Some(if is_permission {
            "permission"
        } else {
            "question"
        })
    }

    // --- From the phone ------------------------------------------------------

    pub fn queued(&self) -> (usize, usize) {
        (self.queue.len(), self.queued_bytes)
    }

    pub fn push(&mut self, request: Request) {
        self.queued_bytes += request.size;
        self.queue.push_back(request);
        self.wake.notify_one();
    }

    /// The next request. It is done when `done` is called.
    pub fn next(&mut self) -> Option<Request> {
        let request = self.queue.pop_front()?;
        self.is_passing = true;
        self.queued_bytes -= request.size;
        Some(request)
    }

    pub fn done(&mut self) {
        self.is_passing = false;
    }

    /// What somebody else wanted to ask comes after our own.
    pub fn take_requests(&mut self, other: &mut Self) {
        for request in other.queue.drain(..) {
            self.queued_bytes += request.size;
            self.queue.push_back(request);
        }
    }

    /// Checks a request when everything before it is done. Only then the chat,
    /// its mode and its questions are known.
    pub fn check(
        &mut self,
        request: &mut Request,
        may: May,
        folder: Option<&str>,
        knows: &dyn Fn(&str) -> bool,
    ) -> Verdict {
        let asked = text(&request.frame, "request_id");
        let question = self
            .open
            .iter()
            .position(|question| Some(&*question.id) == asked);
        let place = Place {
            role: self.role,
            may,
            chat: self.chat.as_deref(),
            folder: text(&self.session, "working_dir").or(folder),
            question: question.map(|at| &self.open[at].frame),
            knows,
        };
        let verdict = judge(&mut request.frame, request.is_plain, &place);
        let is_answer = matches!(
            text(&request.frame, "req"),
            Some("permission_response" | "question_response")
        );
        if verdict == Verdict::Yes && text(&request.frame, "decision") == Some("allow_always") {
            self.has_allowed_always = true;
        }
        if verdict == Verdict::Yes
            && is_answer
            && let Some(at) = question
        {
            let question = self.open.remove(at);
            self.answered.push((request.id, question));
        }
        verdict
    }

    /// Is this the wish to open the chat that is open here?
    pub fn has_open(&self, frame: &Frame) -> bool {
        text(frame, "req") == Some("attach_session")
            && self.chat.is_some()
            && self.chat.as_deref() == text(frame, "session_id")
    }

    /// Everything about the chat that a phone needs which comes to it now. The
    /// engine does not attach twice while it is working, but what it would say
    /// is known.
    pub fn present(&self, reply_to: u64) -> Vec<Event> {
        let mut session = self.session.clone();
        let status = if self.working { "processing" } else { "idle" };
        session.insert("status".into(), json!(status));
        let attached = Event::new(Frame::from_iter([
            ("v".into(), json!(1)),
            ("reply_to".into(), json!(reply_to)),
            ("ev".into(), json!("attached")),
            ("session".into(), Value::Object(session)),
        ]));
        let state = self.state.iter().map(|(ev, text)| (ev.clone(), text));
        let open = self.open.iter().map(|question| {
            let ev = text(&question.frame, "ev").map_or_else(String::new, str::to_string);
            (ev, &question.text)
        });
        let rest = state.chain(open);
        let rest = rest.map(|(ev, text)| Event::whole(ev, Arc::clone(text)));
        std::iter::once(attached).chain(rest).collect()
    }

    /// The chat may do more than this phone. Work that the phone starts must
    /// not. `chosen`: what the engine knows. What it has said here can be older,
    /// or still on its way.
    pub fn is_above(&self, may: May, chosen: Option<&str>) -> bool {
        let chosen = chosen.map_or(0, |mode| rank(Some(mode)));
        rank(self.mode.as_deref()).max(chosen) > may.rank()
    }

    pub fn is_working(&self) -> bool {
        self.working
    }

    /// Ends when the engine has answered this request.
    pub fn attach(&mut self, id: u64) -> oneshot::Receiver<()> {
        let (done, answered) = oneshot::channel();
        self.attaching = Some((id, done));
        answered
    }

    // --- From the engine -----------------------------------------------------

    /// False if the phone knows it already.
    pub fn hear(&mut self, said: &Incoming) -> bool {
        if said.models.is_some() {
            if said.reply_to.is_none() && said.models == self.models {
                return false;
            }
            self.models.clone_from(&said.models);
        }
        self.follow(said);
        if let Some(reply_to) = said.reply_to {
            self.settle(reply_to, said);
        }
        true
    }

    fn follow(&mut self, said: &Incoming) {
        let Incoming { ev, frame, .. } = said;
        let ev = ev.as_str();
        if STATE.contains(&ev) {
            self.remember(ev, frame);
        }
        let request = || text(frame, "request_id");
        match ev {
            // Not after a fork: the connection stays with the chat it came from.
            "attached" => {
                let session = frame.get("session").and_then(Value::as_object);
                self.session = session.cloned().unwrap_or_else(Frame::new);
                self.chat = text(&self.session, "session_id").map(str::to_string);
                self.working = is_working(text(&self.session, "status"));
            }
            "permission_request" | "question_request" => {
                if let Some(id) = request() {
                    self.put(Question {
                        id: id.to_string(),
                        text: Value::Object(frame.clone()).to_string().into(),
                        frame: frame.clone(),
                    });
                }
            }
            "question_closed" | "permission_resolved" => {
                let is_it = |question: &Question| Some(&*question.id) == request();
                self.open.retain(|question| !is_it(question));
                self.answered.retain(|(_, question)| !is_it(question));
            }
            "turn_done" | "turn_stopped" => {
                self.open.clear();
                self.answered.clear();
                self.working = false;
            }
            "session_status" => match text(frame, "status") {
                Some("idle" | "cancelled") => self.working = false,
                status => self.working |= is_working(status),
            },
            _ => {}
        }
        if STARTS.contains(&ev) {
            self.working = true;
        }
    }

    fn remember(&mut self, ev: &str, frame: &Frame) {
        if ev == "permission_mode_changed" {
            self.mode = text(frame, "mode").map(str::to_string);
        }
        let mut frame = frame.clone();
        frame.remove("reply_to");
        let text: Arc<str> = Value::Object(frame).to_string().into();
        match self.state.iter_mut().find(|(kind, _)| kind == ev) {
            Some((_, latest)) => *latest = text,
            None => self.state.push((ev.to_string(), text)),
        }
    }

    fn put(&mut self, question: Question) {
        match self.open.iter_mut().find(|one| one.id == question.id) {
            Some(one) => *one = question,
            None => self.open.push(question),
        }
    }

    fn settle(&mut self, reply_to: u64, said: &Incoming) {
        if let Some((id, done)) = self.attaching.take() {
            if id != reply_to {
                self.attaching = Some((id, done));
            } else if done.send(()).is_err() {
                rayucode_logging::debug("phone: nobody waits for the chat any more");
            }
        }
        let Some(at) = self.answered.iter().position(|(id, _)| *id == reply_to) else {
            return;
        };
        let (_, question) = self.answered.remove(at);
        // A wrong answer does not close a question.
        let is_closed = || {
            let why = text(&said.frame, "message").map(str::to_lowercase);
            why.is_some_and(|why| why.contains("unknown or closed"))
        };
        if said.ev == "error" && !is_closed() {
            self.put(question);
        }
    }
}

fn is_working(status: Option<&str>) -> bool {
    status.is_some_and(|status| WORKING.contains(&status))
}
