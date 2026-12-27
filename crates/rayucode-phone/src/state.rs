//! The phones, and who waits to become one. Everything here happens at once,
//! while nobody else looks: no disk, no network, no waiting.

use crate::channel::Greeting;
use crate::computer::{Computer, Phone, now_ms, plain_name};
use crate::events::{Event, Incoming};
use crate::guest::{Guest, Line, Wanted};
use crate::json::Frame;
use crate::outbox::Outbox;
use crate::rights::{May, Role, Verdict, may_always, text};
use crate::server::Server;
use crate::work::{Request, Work};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::DropGuard;

const WRONG_CODES: u32 = 5;
/// What a phone can keep busy in the engine, however often it opens and closes
/// its lines.
const MOST_CONNECTIONS: usize = 24;

/// What the QR code says, besides who this computer is.
pub struct Code {
    pub value: String,
    pub until: Instant,
    pub until_ms: u64,
    pub wrong: u32,
}

/// A phone that has the code and waits for a yes on the computer. It may be
/// away in between: people look at another app.
pub struct Asking {
    pub id: u64,
    key: String,
    code: Option<String>,
    pub name: String,
    /// The same number is on the phone.
    pub number: String,
    pub until_ms: u64,
    here: Option<Outbox>,
    /// Somebody has said yes, and the phone is being stored.
    is_decided: bool,
}

/// Whose connection it is.
enum Seat {
    Asking,
    Phone(String),
}

/// What the computer knows about somebody who greets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    Phone,
    /// Nobody has decided yet.
    Asking(u64),
    Invited,
    NotPaired,
    CodeExpired,
}

pub struct Listening {
    pub port: u16,
    /// Everything that belongs to it ends together with this.
    pub _until: DropGuard,
}

/// What the engine says about itself, or why there is none.
pub enum Engine {
    /// In a moment it is known.
    Starting,
    Ready(Value),
    Down(String),
}

pub struct State {
    /// `None` as long as nothing was ever stored.
    pub computer: Option<Computer>,
    pub name: String,
    pub addresses: Vec<String>,
    pub listening: Option<Listening>,
    pub file_problem: Option<String>,
    pub port_problem: Option<String>,
    pub code: Option<Code>,
    pub asking: Option<Asking>,
    pub engine: Engine,
    /// There is something new to save.
    pub is_changed: bool,
    guests: Vec<Guest>,
    /// The connections of each phone to the engine that are left.
    places: HashMap<String, Arc<Semaphore>>,
    /// By the number of the connection.
    seats: HashMap<u64, Seat>,
    chats: Vec<Frame>,
    /// Phones count as a terminal, because that is where the user has signed in.
    counts_as_terminal: bool,
}

impl State {
    pub fn new() -> Self {
        Self {
            computer: None,
            name: String::new(),
            addresses: Vec::new(),
            listening: None,
            file_problem: None,
            port_problem: None,
            code: None,
            asking: None,
            engine: Engine::Starting,
            is_changed: false,
            guests: Vec::new(),
            places: HashMap::new(),
            seats: HashMap::new(),
            chats: Vec::new(),
            counts_as_terminal: false,
        }
    }

    pub fn is_on(&self) -> bool {
        self.computer.as_ref().is_some_and(|computer| computer.on)
    }

    pub fn phones(&self) -> &[Phone] {
        self.computer
            .as_ref()
            .map_or(&[], |computer| &computer.phones)
    }

    pub fn phone(&mut self, key: &str) -> Option<&mut Phone> {
        let phones = &mut self.computer.as_mut()?.phones;
        phones.iter_mut().find(|phone| phone.key == key)
    }

    pub fn guest(&mut self, key: &str) -> Option<&mut Guest> {
        self.guests.iter_mut().find(|guest| guest.key == key)
    }

    pub fn is_online(&self, key: &str) -> bool {
        self.online().any(|guest| guest.key == key)
    }

    fn online(&self) -> impl Iterator<Item = &Guest> {
        self.guests.iter().filter(|guest| guest.socket.is_some())
    }

    pub fn anybody_online(&self) -> bool {
        self.online().next().is_some()
    }

    pub fn anybody_watches(&self) -> bool {
        self.online().any(|guest| guest.watches)
    }

    /// A phone is connected, or the AI works for one.
    pub fn is_busy(&self) -> bool {
        self.anybody_online() || self.guests.iter().any(Guest::is_busy)
    }

    /// What waits for the phones, on their lines and on the way.
    #[cfg(test)]
    pub fn kept_bytes(&self) -> usize {
        self.guests.iter().map(Guest::kept_bytes).sum()
    }

    // --- Greeting ------------------------------------------------------------

    /// The code, if it can still be used.
    pub fn code_now(&mut self) -> Option<&mut Code> {
        self.code.take_if(|code| Instant::now() >= code.until);
        self.code.as_mut()
    }

    /// Does the computer know this phone, or has it the code of the QR code?
    pub fn who_is(&mut self, greeting: &Greeting) -> Known {
        let (key, code) = (&greeting.phone, &greeting.hello.code);
        if let Some(asking) = &self.asking
            && asking.key == *key
            && asking.code == *code
        {
            return Known::Asking(asking.id);
        }
        if self.phone(key).is_some() {
            return Known::Phone;
        }
        let Some(code) = code else {
            return Known::NotPaired;
        };
        let Some(ours) = self.code_now() else {
            return Known::CodeExpired;
        };
        if ours.value == *code {
            return Known::Invited;
        }
        ours.wrong += 1;
        if ours.wrong >= WRONG_CODES {
            self.code = None;
        }
        Known::CodeExpired
    }

    /// Lets in whoever it was before, if that is still so: in the meantime the
    /// phone can have been removed, or another one has used the code.
    pub fn admit(
        &mut self,
        server: &Arc<Server>,
        known: Known,
        greeting: &Greeting,
        socket: Outbox,
    ) -> bool {
        if self.listening.is_none() || self.who_is(greeting) != known {
            return false;
        }
        match known {
            Known::Phone => {
                if let Some(phone) = self.phone(&greeting.phone) {
                    phone.name = plain_name(&greeting.hello.name);
                    phone.seen = now_ms();
                }
                self.save_soon(server);
                self.enter(server, &greeting.phone, socket);
            }
            Known::Asking(_) => self.join(socket),
            Known::Invited => {
                let is_decided = |asking: &Asking| asking.is_decided;
                let Some(number) = server.number() else {
                    return false;
                };
                if self.asking.as_ref().is_some_and(is_decided) {
                    return false;
                }
                // The code has done its work. It does not bring in a second
                // phone. And whoever has asked before is not meant any more.
                self.code = None;
                self.decline(None);
                let id = server.next_id();
                self.asking = Some(Asking {
                    id,
                    key: greeting.phone.clone(),
                    code: greeting.hello.code.clone(),
                    name: plain_name(&greeting.hello.name),
                    number,
                    until_ms: now_ms() + server.host.times.confirm.as_millis() as u64,
                    here: None,
                    is_decided: false,
                });
                self.join(socket);
                server.forget_asking(id);
            }
            Known::NotPaired | Known::CodeExpired => return false,
        }
        true
    }

    /// A photo of the QR code is not enough: somebody at the computer has to
    /// say yes.
    fn join(&mut self, socket: Outbox) {
        let Some(asking) = &mut self.asking else {
            return;
        };
        self.seats.insert(socket.id, Seat::Asking);
        let waiting = json!({"t": "phone", "state": "waiting", "number": asking.number});
        socket.say(waiting.to_string());
        if let Some(before) = asking.here.replace(socket) {
            self.seats.remove(&before.id);
            before.cut();
        }
    }

    /// Nobody has said yes. With `only`, if it is still the same one.
    pub fn decline(&mut self, only: Option<u64>) {
        let asking = self
            .asking
            .take_if(|asking| only.is_none_or(|id| id == asking.id && !asking.is_decided));
        if let Some(socket) = asking.and_then(|asking| asking.here) {
            self.seats.remove(&socket.id);
            socket.say(json!({"t": "bye", "why": "declined"}).to_string());
            socket.close(4000, "declined");
        }
    }

    /// Somebody has said yes. Now the phone has to be stored.
    pub fn accept(&mut self, may: May) -> Option<String> {
        let asking = self.asking.as_mut()?;
        asking.is_decided = true;
        let phone = Phone::new(&asking.key, &asking.name, may);
        let key = asking.key.clone();
        self.computer.as_mut()?.phones.push(phone);
        Some(key)
    }

    /// If it is away at the moment, it is known when it comes back.
    pub fn let_in(&mut self, server: &Arc<Server>, key: &str) {
        if let Some(socket) = self.asking.take().and_then(|asking| asking.here) {
            self.enter(server, key, socket);
        }
    }

    // --- Phones --------------------------------------------------------------

    fn enter(&mut self, server: &Arc<Server>, key: &str, socket: Outbox) {
        if self.guest(key).is_none() {
            self.guests.push(Guest::new(key));
        }
        self.seats.insert(socket.id, Seat::Phone(key.to_string()));
        let before = self.guest(key).and_then(|it| it.move_to(Some(socket)));
        if let Some(before) = before {
            self.seats.remove(&before.id);
            before.cut();
        }
        self.tell_rights(key);
        let port = self.listening.as_ref().map_or(0, |it| it.port);
        let urls = self.addresses.iter().map(|it| format!("ws://{it}:{port}"));
        let urls: Vec<String> = urls.collect();
        let about = json!({"t": "computer", "name": self.name, "urls": urls});
        let engine = self.about_the_engine(server);
        if let Some(guest) = self.guest(key) {
            guest.say(about);
            if let Some(engine) = engine {
                guest.say(engine);
            }
        }
        server.somebody.notify_one();
        server.arrived.notify_one();
    }

    /// The connection is over.
    pub fn left(&mut self, server: &Arc<Server>, socket: u64) {
        match self.seats.remove(&socket) {
            Some(Seat::Phone(key)) => {
                if let Some(guest) = self.guest(&key) {
                    guest.move_to(None);
                }
                if let Some(phone) = self.phone(&key) {
                    phone.seen = now_ms();
                }
                self.save_soon(server);
            }
            Some(Seat::Asking) => {
                if let Some(asking) = &mut self.asking {
                    asking.here = None;
                }
            }
            None => {}
        }
    }

    fn save_soon(&mut self, server: &Server) {
        self.is_changed = true;
        server.save_soon.notify_one();
    }

    /// It is out at once, and so is everything that it has started.
    pub fn dismiss(&mut self, key: &str, why: &'static str) {
        self.places.remove(key);
        let Some(at) = self.guests.iter().position(|guest| guest.key == key) else {
            return;
        };
        if let Some(socket) = self.guests.swap_remove(at).socket {
            self.seats.remove(&socket.id);
            socket.say(json!({"t": "bye", "why": why}).to_string());
            socket.close(4001, why);
        }
    }

    /// Nobody is let in any more, and nobody stays.
    pub fn close(&mut self) {
        self.listening = None;
        self.code = None;
        self.decline(None);
        let keys: Vec<String> = self.guests.iter().map(|guest| guest.key.clone()).collect();
        for key in keys {
            self.dismiss(&key, "off");
        }
    }

    pub fn tell_rights(&mut self, key: &str) {
        let Some(may) = self.phone(key).map(|phone| phone.may) else {
            return;
        };
        let (name, always) = (may.as_str(), may_always(may));
        if let Some(guest) = self.guest(key) {
            guest.say(json!({"t": "phone", "state": "paired", "may": name, "always": always}));
        }
    }

    /// What a phone has allowed for ever is remembered by its connection to the
    /// engine. It ends when the phone has to be asked every time again.
    pub fn end_what_is_always_allowed(&mut self, key: &str) {
        let may = self.phone(key).map(|phone| phone.may);
        let Some(guest) = self.guest(key).filter(|_| !may.is_some_and(may_always)) else {
            return;
        };
        let is_it = |line: &Line| line.work.has_allowed_always;
        while let Some(at) = guest.lines.iter().position(is_it) {
            guest.end(at, "This phone has to be asked every time now.");
        }
    }

    pub fn tell_engine(&self, server: &Server) {
        if let Some(message) = self.about_the_engine(server) {
            for guest in &self.guests {
                guest.say(message.clone());
            }
        }
    }

    fn about_the_engine(&self, server: &Server) -> Option<Value> {
        match &self.engine {
            Engine::Starting => None,
            Engine::Ready(capabilities) => Some(json!({
                "t": "engine",
                "ready": true,
                "version": server.host.version,
                "capabilities": capabilities,
                "home": server.host.user_home,
            })),
            Engine::Down(why) => Some(json!({"t": "engine", "ready": false, "why": why})),
        }
    }

    /// The list of chats has changed.
    pub fn tell_chats(&mut self, chats: Vec<Frame>, counts_as_terminal: bool) {
        self.chats = chats;
        self.counts_as_terminal = counts_as_terminal;
        for at in 0..self.guests.len() {
            self.tell_chats_to(at);
        }
    }

    fn tell_chats_to(&mut self, at: usize) {
        let lines = self.guests.iter().flat_map(|guest| &guest.lines);
        let ours: HashSet<String> = lines
            .filter(|_| self.counts_as_terminal)
            .filter_map(|line| line.work.chat.clone())
            .collect();
        self.guests[at].tell_chats(&self.chats, &ours);
    }

    pub fn folder_of(&self, chat: &str) -> Option<&str> {
        folder_of(&self.chats, chat)
    }

    /// Called now and then: nothing is kept for ever.
    pub fn tidy(&mut self, server: &Server) {
        for guest in &mut self.guests {
            guest.end_old_lines(server);
        }
        self.guests
            .retain(|guest| guest.socket.is_some() || !guest.lines.is_empty());
    }

    // --- What a phone says ---------------------------------------------------

    pub fn hear(&mut self, server: &Arc<Server>, socket: &Outbox, message: Value, size: usize) {
        let Value::Object(mut message) = message else {
            return socket.cut();
        };
        let kind = message.remove("t");
        let kind = kind.as_ref().and_then(Value::as_str);
        let key = match self.seats.get(&socket.id) {
            Some(Seat::Phone(key)) => key,
            Some(Seat::Asking) if kind == Some("ping") => {
                return socket.say(PONG.to_string());
            }
            _ => return,
        };
        let Some(at) = self.guests.iter().position(|guest| guest.key == *key) else {
            return;
        };
        let guest = &mut self.guests[at];
        let line = text(&message, "line").map(str::to_string);
        match (kind, line) {
            (Some("ping"), _) => socket.say(PONG.to_string()),
            (Some("open"), Some(line)) => {
                let drives = text(&message, "role") == Some("drive");
                let role = if drives { Role::Drive } else { Role::View };
                let after = message.get("after").and_then(Value::as_u64);
                guest.open(server, line, role, after);
            }
            (Some("ask"), Some(line)) => {
                let frame = match message.remove("frame") {
                    Some(Value::Object(frame)) => Some(frame),
                    _ => None,
                };
                guest.ask(server, &line, frame, size);
            }
            (Some("close"), Some(line)) => guest.leave(&line),
            (Some("watch"), _) => {
                let is_new = guest.watch(message.get("on") == Some(&json!(true)));
                if is_new && !self.chats.is_empty() {
                    self.tell_chats_to(at);
                }
                server.list_now.notify_one();
            }
            (Some("read"), _) => {
                if guest.want(Wanted::new(&message)) && !guest.is_reading {
                    guest.is_reading = true;
                    server.read_files(guest.key.clone());
                }
            }
            // A newer app can say more.
            _ => {}
        }
    }

    // --- Requests of a line, one after the other -----------------------------

    /// The phone and the line that this work belongs to now.
    fn find(&self, work: u64) -> Option<(usize, usize)> {
        self.guests.iter().enumerate().find_map(|(guest, one)| {
            let line = one.lines.iter().position(|line| line.work.id == work)?;
            Some((guest, line))
        })
    }

    /// Where the connections of this phone to the engine are counted.
    pub fn places(&mut self, work: u64) -> Option<Arc<Semaphore>> {
        let key = self.guests[self.find(work)?.0].key.clone();
        let places = self.places.entry(key);
        let places = places.or_insert_with(|| Arc::new(Semaphore::new(MOST_CONNECTIONS)));
        Some(Arc::clone(places))
    }

    pub fn work(&mut self, work: u64) -> Option<&mut Work> {
        let (guest, line) = self.find(work)?;
        Some(&mut self.guests[guest].lines[line].work)
    }

    /// What the phone may do now. It can be changed on the computer at any
    /// time.
    pub fn may(&self, work: u64) -> May {
        let guest = self.find(work).map(|(guest, _)| &self.guests[guest]);
        let phone = |guest: &Guest| self.phones().iter().find(|phone| phone.key == guest.key);
        guest.and_then(phone).map_or(May::Plan, |phone| phone.may)
    }

    /// May this go to the engine? `None` if it is answered already.
    pub fn check(
        &mut self,
        server: &Arc<Server>,
        work: u64,
        request: &mut Request,
    ) -> Option<Verdict> {
        let may = self.may(work);
        let (at, line) = self.find(work)?;
        let State { guests, chats, .. } = self;
        let guest = &mut guests[at];
        let work = &mut guest.lines[line].work;
        if work.has_open(&request.frame) {
            for event in work.present(request.id) {
                guest.add(server, line, event);
            }
            if guest.is_news(line) {
                self.tell_chats_to(at);
            }
            return None;
        }
        let folder = text(&request.frame, "session_id").and_then(|chat| folder_of(chats, chat));
        let folder = folder.map(str::to_string);
        let knows = |folder: &str| {
            let mut folders = chats.iter().filter_map(|chat| text(chat, "working_dir"));
            folders.any(|one| one == folder)
        };
        Some(work.check(request, may, folder.as_deref(), &knows))
    }

    pub fn answer(&mut self, server: &Arc<Server>, work: u64, event: Event) {
        if let Some((guest, line)) = self.find(work) {
            self.guests[guest].add(server, line, event);
        }
    }

    /// A request is done, and the next one can come.
    pub fn done(&mut self, work: u64) {
        if let Some((guest, line)) = self.find(work) {
            self.guests[guest].lines[line].work.done();
            self.guests[guest].end_if_done(line);
        }
    }

    /// False if nobody needs this connection to the engine any more.
    pub fn engine_says(&mut self, server: &Arc<Server>, work: u64, said: Incoming) -> bool {
        let Some((at, line)) = self.find(work) else {
            return false;
        };
        if self.guests[at].hear(server, line, said) {
            self.tell_chats_to(at);
        }
        self.guests[at].end_if_done(line);
        true
    }

    pub fn end(&mut self, work: u64, why: &str) {
        if let Some((guest, line)) = self.find(work) {
            self.guests[guest].end(line, why);
        }
    }
}

const PONG: &str = r#"{"t":"pong"}"#;

fn folder_of<'a>(chats: &'a [Frame], chat: &str) -> Option<&'a str> {
    let mut chats = chats.iter();
    let chat = chats.find(|one| text(one, "session_id") == Some(chat))?;
    text(chat, "working_dir")
}
