//! Lets paired phones use the engine of this computer.

use crate::channel::{self, Greeting, Keys, Opener, Refusal, Sealer};
use crate::computer::{self, Computer};
use crate::events::{Event, Incoming};
use crate::files::{self, Homes};
use crate::json;
use crate::link::{self, Link, Listener};
use crate::outbox::Outbox;
use crate::rights::{self, NOT_THIS_FILE, Role, Verdict, text};
use crate::state::{Known, State};
use crate::wire::{self, Reader, SMALL, Traffic, Writer};
use crate::work::{Request, Task, Work};
use crate::{Host, LONG, places};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit};
use tokio_util::sync::CancellationToken;

const MAX_STRANGERS: usize = 24;
/// So that one computer in the Wi-Fi cannot keep all the others out.
const MAX_STRANGERS_OF_ONE: usize = 8;

pub struct Server {
    pub host: Host,
    state: Mutex<State>,
    count: AtomicU64,
    saving: Arc<tokio::sync::Mutex<()>>,
    pub save_soon: Notify,
    /// A phone has come: for the list of chats, and for the engine.
    pub somebody: Notify,
    pub arrived: Notify,
    pub list_now: Notify,
}

impl Server {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            state: Mutex::new(State::new()),
            count: AtomicU64::new(1),
            saving: Arc::default(),
            save_soon: Notify::new(),
            somebody: Notify::new(),
            arrived: Notify::new(),
            list_now: Notify::new(),
        }
    }

    /// Only for a moment, and never while waiting for something.
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn next_id(&self) -> u64 {
        self.count.fetch_add(1, Ordering::Relaxed)
    }

    /// Four digits, for two screens next to each other.
    pub fn number(&self) -> Option<String> {
        match channel::random::<4>() {
            Ok(bytes) => Some((1000 + u32::from_le_bytes(bytes) % 9000).to_string()),
            Err(error) => {
                rayucode_logging::warn(&format!("phone: {error}"));
                None
            }
        }
    }

    // --- The file with the phones --------------------------------------------

    pub fn file(&self) -> PathBuf {
        self.host.rayu_home.join("phone").join("computer.json")
    }

    /// The newest state always wins, also when several save at once.
    pub async fn save(&self) -> Result<()> {
        let turn = Arc::clone(&self.saving).lock_owned().await;
        let text = {
            let mut state = self.state();
            state.is_changed = false;
            state.computer.as_ref().map(Computer::to_text)
        };
        let Some(text) = text.transpose()? else {
            return Ok(());
        };
        let file = self.file();
        // The turn ends when the file is written, also if nobody waits for it.
        let saving = tokio::task::spawn_blocking(move || {
            let saved = computer::save(&file, &text);
            drop(turn);
            saved
        });
        let saved = saving.await?.context("This could not be saved.");
        if let Err(error) = &saved {
            rayucode_logging::warn(&format!("phone: {error:#}"));
            self.state().is_changed = true;
            self.save_soon.notify_one();
        }
        saved
    }

    /// Keeps what changes by itself, such as when a phone was last here, and
    /// what could not be saved before. A full disk is no reason to keep a known
    /// phone out.
    async fn keep_saving(self: Arc<Self>) {
        loop {
            self.save_soon.notified().await;
            let mut pause = self.host.times.save;
            loop {
                // Several things often change together.
                tokio::time::sleep(pause).await;
                if !self.state().is_changed || self.save().await.is_ok() {
                    break;
                }
                pause = self.host.times.retry;
            }
        }
    }

    // --- Phones that come ----------------------------------------------------

    /// Runs until `stop`. What belongs to a phone goes on until it is dismissed.
    pub fn run(self: &Arc<Self>, listener: TcpListener, stop: &CancellationToken) {
        let until = |task: Task| {
            let stop = stop.clone();
            tokio::spawn(async move {
                stop.cancelled().await;
                drop(task);
            });
        };
        until(Task(tokio::spawn(Arc::clone(self).keep_saving())));
        until(Task(tokio::spawn(crate::list::run(Arc::clone(self)))));
        let server = Arc::clone(self);
        until(Task(tokio::spawn(async move {
            loop {
                tokio::time::sleep(server.host.times.tidy).await;
                server.state().tidy(&server);
            }
        })));
        tokio::spawn(Arc::clone(self).accept(listener, stop.clone()));
    }

    async fn accept(self: Arc<Self>, listener: TcpListener, stop: CancellationToken) {
        let strangers = Arc::new(Strangers::default());
        loop {
            let accepted = tokio::select! {
                () = stop.cancelled() => return,
                accepted = listener.accept() => accepted,
            };
            let (stream, from) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    // For example too many open files. It passes.
                    rayucode_logging::warn(&format!("phone: cannot accept: {error}"));
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            };
            let Some(stranger) = strangers.enter(from.ip()) else {
                drop(stream);
                // So a flood costs time, and mostly that of the others.
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            };
            let (server, stop) = (Arc::clone(&self), stop.clone());
            tokio::spawn(async move {
                let greeting =
                    tokio::time::timeout(server.host.times.greeting, server.greet(stream));
                let greeted = tokio::select! {
                    () = stop.cancelled() => return,
                    greeted = greeting => greeted,
                };
                let Ok(Ok(Some(phone))) = greeted else {
                    // Whoever does not get in cannot try again at once.
                    tokio::time::sleep(server.host.times.penalty).await;
                    return;
                };
                let known = phone.known;
                let (socket, sending) = Outbox::new(server.next_id(), server.host.times.leave);
                let is_in = server
                    .state()
                    .admit(&server, known, &phone.greeting, socket.clone());
                if !is_in {
                    return;
                }
                drop(stranger);
                tokio::spawn(sending.run(phone.writer, phone.sealer));
                let traffic = phone.traffic;
                server
                    .listen_to(&socket, phone.reader, phone.opener, &traffic)
                    .await;
                socket.cut();
                server.state().left(&server, socket.id);
            });
        }
    }

    /// Finds out who it is. `None` for a phone that was told why not, and for
    /// everybody else who left with an answer.
    async fn greet(&self, stream: TcpStream) -> Result<Option<Arrived>> {
        stream.set_nodelay(true)?;
        let Some((stream, ahead)) = wire::accept(stream).await? else {
            return Ok(None);
        };
        let traffic = Arc::new(Traffic::default());
        let (from, to) = stream.into_split();
        let mut reader = Reader::new(from, ahead, Arc::clone(&traffic));
        let mut writer = Writer::new(to, Arc::clone(&traffic));
        let hello = message(&mut reader).await?;
        let (keys, name) = {
            let state = self.state();
            let keys: Option<Keys> = state.computer.as_ref().map(|it| it.keys.clone());
            (keys.context("There is no key.")?, state.name.clone())
        };
        let greeting = channel::read_hello(&hello, &keys)?;
        let known = match &greeting {
            Ok(greeting) => Ok(self.state().who_is(greeting)),
            Err(refusal) => Err(*refusal),
        };
        let refusal = match known {
            Err(refusal) => Some(refusal),
            Ok(Known::NotPaired) => Some(Refusal::NotPaired),
            Ok(Known::CodeExpired) => Some(Refusal::CodeExpired),
            Ok(_) => None,
        };
        if let Some(refusal) = refusal {
            writer.text(&refusal.message(), |_| {}).await?;
            writer.close(4000, refusal.as_str()).await?;
            return Ok(None);
        }
        let (Ok(greeting), Ok(known)) = (greeting, known) else {
            return Ok(None);
        };
        let (welcome, sealer, mut opener) =
            channel::welcome(&keys, &greeting, &name, &self.host.version)?;
        writer.text(&welcome, |_| {}).await?;
        // Anybody can send a greeting again that was recorded. Only the phone
        // itself can go on from here.
        let first = message(&mut reader).await?;
        opener.open(&first)?;
        self.find_addresses().await;
        Ok(Some(Arrived {
            greeting,
            known,
            reader,
            writer,
            sealer,
            opener,
            traffic,
        }))
    }

    /// The address on the Wi-Fi changes.
    pub async fn find_addresses(&self) {
        match tokio::task::spawn_blocking(places::addresses).await {
            Ok(addresses) => self.state().addresses = addresses,
            Err(error) => rayucode_logging::warn(&format!("phone: {error}")),
        }
    }

    /// Until the phone is gone, or has to go.
    async fn listen_to(
        self: &Arc<Self>,
        socket: &Outbox,
        mut reader: Reader<OwnedReadHalf>,
        mut opener: Opener,
        traffic: &Traffic,
    ) {
        let mut pings = tokio::time::interval(self.host.times.ping);
        pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        pings.reset();
        let (mut is_alive, mut read, mut written) = (true, 0, None);
        loop {
            let frame = tokio::select! {
                // Whoever has to go is not heard any more.
                biased;
                () = socket.is_gone() => return,
                frame = reader.next(channel::MAX_TEXT) => frame,
                _ = pings.tick() => {
                    // A phone can be gone without a word. But while a long
                    // message is on its way, in either direction, it answers
                    // late, and somebody is there.
                    let comes = traffic.read() != read;
                    let goes = written.is_some_and(|before| traffic.written() != before);
                    if !(is_alive || comes || goes) {
                        return;
                    }
                    (is_alive, read) = (false, traffic.read());
                    // Only if more waits than the system takes without asking.
                    written = (socket.waiting() > LONG).then(|| traffic.written());
                    socket.ping();
                    continue;
                }
            };
            is_alive = true;
            match frame {
                Ok(wire::Frame::Text(text)) => {
                    // Nothing that a phone sends may end this program and the
                    // work of the AI. It loses its connection.
                    let Ok((back, (message, size))) = understand(opener, text).await else {
                        return;
                    };
                    opener = back;
                    self.state().hear(self, socket, message, size);
                }
                Ok(wire::Frame::Ping(payload)) => socket.pong(payload),
                Ok(wire::Frame::Pong) => {}
                Ok(wire::Frame::Close) | Err(_) => return,
            }
        }
    }

    /// Nobody has decided in time.
    pub fn forget_asking(self: &Arc<Self>, id: u64) {
        let server = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(server.host.times.confirm).await;
            server.state().decline(Some(id));
        });
    }

    // --- Lines ---------------------------------------------------------------

    pub fn new_work(self: &Arc<Self>, role: Role) -> Work {
        let mut work = Work::new(self.next_id(), role);
        let passing = Arc::clone(self).pass_on(work.id, Arc::clone(&work.wake));
        work.tasks.push(Task(tokio::spawn(passing)));
        work
    }

    /// Passes on the requests of a line, one after the other.
    async fn pass_on(self: Arc<Self>, work: u64, wake: Arc<Notify>) {
        loop {
            let Some(request) = self.state().work(work).map(Work::next) else {
                return;
            };
            let Some(mut request) = request else {
                wake.notified().await;
                continue;
            };
            self.pass(work, &mut request).await;
            self.state().done(work);
        }
    }

    async fn pass(self: &Arc<Self>, work: u64, request: &mut Request) {
        let id = request.id;
        let refuse = |why: &str, detail: &str| {
            let event = Event::error(id, "unsupported", why, Some(detail));
            self.state().answer(self, work, event);
        };
        const NOT_ALLOWED: &str = "not_allowed_from_phone";
        let frame = std::mem::take(&mut request.frame);
        (request.frame, request.is_plain) = if request.size > LONG {
            let reading = tokio::task::spawn_blocking(move || rights::read(frame));
            reading
                .await
                .unwrap_or_else(|_| (json::Frame::new(), false))
        } else {
            rights::read(frame)
        };
        let verdict = self.state().check(self, work, request);
        match verdict {
            None => return,
            Some(Verdict::Yes) => {}
            Some(Verdict::No(why)) => return refuse(why, NOT_ALLOWED),
            Some(Verdict::IfNotHidden { folder, file }) => {
                let server = Arc::clone(self);
                let looking = tokio::task::spawn_blocking(move || {
                    files::is_hidden_from_requests(&server.homes(), Path::new(&folder), &file)
                });
                if looking.await.unwrap_or(true) {
                    return refuse(NOT_THIS_FILE, NOT_ALLOWED);
                }
            }
        }
        let Some(link) = self.link(work).await else {
            return;
        };
        let req = text(&request.frame, "req").map_or_else(String::new, str::to_string);
        if matches!(&*req, "send_message" | "soft_interrupt") {
            // The chat may do more than this phone. Work that the phone starts
            // must not.
            let chosen = text(&request.frame, "session_id").and_then(|chat| (self.host.mode)(chat));
            let (may, state) = {
                let mut state = self.state();
                let may = state.may(work);
                let state = state.work(work);
                let state = state.map(|it| (it.is_above(may, chosen), it.is_working()));
                (may, state)
            };
            match state {
                Some((true, true)) => {
                    let why = "The AI is working without asking, and this phone may not add to that. Wait until it is done, or stop it.";
                    return refuse(why, "busy_elsewhere");
                }
                Some((true, false)) => {
                    let session = request.frame.get("session_id").cloned();
                    let lower = json::Frame::from_iter([
                        ("req".into(), json!("set_permission_mode")),
                        ("session_id".into(), session.unwrap_or(Value::Null)),
                        ("mode".into(), json!(may.as_str())),
                    ]);
                    let answer = link.ask(lower).await;
                    if text(&answer, "ev") == Some("error") {
                        let why = text(&answer, "message").unwrap_or("The engine said no.");
                        return refuse(why, NOT_ALLOWED);
                    }
                }
                Some((false, _)) => {}
                None => return,
            }
        }
        // Until this is answered nothing else of this line is looked at.
        let answered = if matches!(&*req, "attach_session" | "create_session") {
            self.state().work(work).map(|work| work.attach(id))
        } else {
            None
        };
        if link.send(&mut request.frame).await.is_err() {
            // The one who listens has noticed it too.
            return;
        }
        if let Some(answered) = answered {
            let within = self.host.times.attach;
            if tokio::time::timeout(within, answered).await.is_err() {
                self.state().end(work, "The engine did not answer.");
            }
        }
    }

    /// The connection of a line to the engine. It is made when it is needed.
    async fn link(self: &Arc<Self>, work: u64) -> Option<Arc<Link>> {
        let (link, role, places) = {
            let mut state = self.state();
            let places = state.places(work)?;
            let work = state.work(work)?;
            (work.link.clone(), work.role, places)
        };
        if link.is_some() {
            return link;
        }
        let Ok(place) = places.acquire_owned().await else {
            return None;
        };
        match self.connect(role, Some(place)).await {
            Ok((link, listener, _)) => {
                let mut state = self.state();
                let work = state.work(work)?;
                work.link = Some(Arc::clone(&link));
                let following = Arc::clone(self).follow(work.id, listener);
                work.tasks.push(Task(tokio::spawn(following)));
                Some(link)
            }
            Err(error) => {
                self.state().end(work, &error.to_string());
                None
            }
        }
    }

    /// `place` is taken until the engine has really finished with it. It can
    /// still be reading a long chat for a line that has ended.
    pub async fn connect(
        &self,
        role: Role,
        place: Option<OwnedSemaphorePermit>,
    ) -> Result<(Arc<Link>, Listener, Value)> {
        let (stream, serving) = (self.host.connect)();
        let penalty = self.host.times.penalty;
        tokio::spawn(async move {
            if let Err(error) = serving.await {
                rayucode_logging::warn(&format!("phone: a connection to the engine: {error}"));
            }
            tokio::time::sleep(penalty).await;
            drop(place);
        });
        link::connect(stream, role, (self.host.product)()).await
    }

    /// Passes on what the engine says to a line.
    async fn follow(self: Arc<Self>, work: u64, mut listener: Listener) {
        while let Some(heard) = listener.next().await {
            let said = if heard.is_long {
                let looking = tokio::task::spawn_blocking(move || Incoming::new(heard.frame));
                looking.await.unwrap_or(None)
            } else {
                Incoming::new(heard.frame)
            };
            if let Some(said) = said
                && !self.state().engine_says(&self, work, said)
            {
                return;
            }
        }
        self.state().end(work, "The engine was restarted.");
    }

    // --- Files ---------------------------------------------------------------

    fn homes(&self) -> Homes {
        Homes {
            user: self.host.user_home.clone(),
            rayu: self.host.rayu_home.clone(),
        }
    }

    /// One file after the other, and the next one when the phone has taken most
    /// of what it has asked for.
    pub fn read_files(self: &Arc<Self>, key: String) {
        let server = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let next = {
                    let mut state = server.state();
                    let Some(guest) = state.guest(&key) else {
                        return;
                    };
                    let next = guest.files.pop_front();
                    guest.is_reading = next.is_some();
                    let folder = next.as_ref().and_then(|next| next.chat.as_deref());
                    let folder = folder.and_then(|chat| state.folder_of(chat));
                    next.as_ref().map(|_| folder.map(str::to_string)).zip(next)
                };
                let Some((folder, wanted)) = next else {
                    return;
                };
                let file = match (folder, wanted.path) {
                    (None, _) => Err("This chat has no folder.".to_string()),
                    (_, None) => Err("This file does not exist any more.".to_string()),
                    (Some(folder), Some(path)) => {
                        let homes = server.homes();
                        let reading = move || files::read(&homes, &folder, &path);
                        let reading = tokio::task::spawn_blocking(reading).await;
                        reading.unwrap_or_else(|error| Err(error.to_string()))
                    }
                };
                let socket = server.state().guest(&key).and_then(|it| it.socket.clone());
                let Some(socket) = socket else {
                    continue;
                };
                match file {
                    Ok((name, data)) => {
                        if data.len() > crate::events::LARGE {
                            socket.say(json!({"t": "large", "size": data.len()}).to_string());
                        }
                        let file =
                            json!({"t": "read", "id": wanted.id, "name": name, "data": data});
                        socket.say(file.to_string());
                    }
                    Err(why) => {
                        let answer = json!({"t": "read", "id": wanted.id, "error": why});
                        socket.say(answer.to_string());
                    }
                }
                socket.drain(crate::events::LARGE).await;
            }
        });
    }
}

/// A phone that has proved who it is.
struct Arrived {
    greeting: Greeting,
    known: Known,
    reader: Reader<OwnedReadHalf>,
    writer: Writer<OwnedWriteHalf>,
    sealer: Sealer,
    opener: Opener,
    traffic: Arc<Traffic>,
}

/// The next message of somebody we do not know yet.
async fn message(reader: &mut Reader<OwnedReadHalf>) -> Result<Vec<u8>> {
    match reader.next(SMALL).await? {
        wire::Frame::Text(text) => Ok(text),
        _ => bail!("This is not a greeting."),
    }
}

/// Decrypts and reads a message. A long one would hold up everything that waits
/// for this thread.
async fn understand(mut opener: Opener, text: Vec<u8>) -> Result<(Opener, (Value, usize))> {
    let is_long = text.len() > LONG;
    let work = move || {
        let message = opener.open(&text).and_then(|it| Ok(json::read(&it)?));
        (opener, message)
    };
    let (opener, message) = if is_long {
        tokio::task::spawn_blocking(work).await?
    } else {
        work()
    };
    Ok((opener, message?))
}

/// Connections of which nobody knows yet whose they are.
#[derive(Default)]
struct Strangers(Mutex<HashMap<IpAddr, usize>>);

struct Stranger {
    from: IpAddr,
    all: Arc<Strangers>,
}

impl Strangers {
    fn count(&self) -> MutexGuard<'_, HashMap<IpAddr, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(self: &Arc<Self>, from: IpAddr) -> Option<Stranger> {
        let mut count = self.count();
        let of_one = count.get(&from).copied().unwrap_or(0);
        if of_one >= MAX_STRANGERS_OF_ONE || count.values().sum::<usize>() >= MAX_STRANGERS {
            return None;
        }
        count.insert(from, of_one + 1);
        Some(Stranger {
            from,
            all: Arc::clone(self),
        })
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        let mut count = self.all.count();
        let left = count.get(&self.from).copied().unwrap_or(1) - 1;
        if left == 0 {
            count.remove(&self.from);
        } else {
            count.insert(self.from, left);
        }
    }
}
