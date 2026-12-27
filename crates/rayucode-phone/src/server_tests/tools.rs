use crate::channel::phone::PhoneGreeting;
use crate::channel::{Keys, Opener, Sealer};
use crate::{Host, Phones, Times};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, split};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub async fn wait(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// Looks again and again until there is something to see.
pub async fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1000 {
        if let Some(found) = look() {
            return found;
        }
        wait(5).await;
    }
    panic!("it never came: {what}");
}

/// Answers instead of the stand-in below, if it returns true.
pub type Act = Arc<dyn Fn(&Engine, &Value) -> bool + Send + Sync>;

/// Stands for the engine: remembers what it was asked, and says what a test
/// tells it to say.
#[derive(Clone)]
pub struct Engine {
    pub role: &'static str,
    asked: Arc<Mutex<Vec<Value>>>,
    to: mpsc::UnboundedSender<Option<Value>>,
    closed: Arc<AtomicBool>,
}

impl Engine {
    pub fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }

    /// The names of the requests, without those of the server itself.
    pub fn reqs(&self) -> Vec<String> {
        let asked = self.asked();
        asked
            .iter()
            .map(|it| it["req"].as_str().unwrap().into())
            .collect()
    }

    pub fn say(&self, frame: Value) {
        self.to.send(Some(frame)).unwrap();
    }

    pub fn answer(&self, request: &Value, mut answer: Value) {
        answer["reply_to"] = request["id"].clone();
        self.say(answer);
    }

    /// Like an update of the engine.
    pub fn end(&self) {
        self.to.send(None).unwrap();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Default)]
pub struct Play {
    /// The saved permission mode of the chats. The engine tells it before it
    /// says that the chat is open.
    pub mode: Option<&'static str>,
    /// The engine knows this mode, but has not told it.
    pub chosen: Option<&'static str>,
    /// How long the engine is busy with a connection after its end.
    pub linger: u64,
    pub act: Option<Act>,
    pub times: Times,
}

pub struct Lab {
    pub phones: Phones,
    pub engines: Arc<Mutex<Vec<Engine>>>,
    pub home: tempfile::TempDir,
    pub play: Play,
}

pub fn hurry() -> Times {
    Times {
        penalty: Duration::ZERO,
        collect: Duration::from_millis(5),
        tidy: Duration::from_millis(20),
        save: Duration::from_millis(5),
        retry: Duration::from_millis(50),
        ..Times::default()
    }
}

pub async fn lab() -> Lab {
    lab_with(Play {
        times: hurry(),
        ..Play::default()
    })
    .await
}

pub async fn lab_with(play: Play) -> Lab {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("shop/src")).unwrap();
    std::fs::write(home.path().join("shop/src/price.ts"), "1999\n").unwrap();
    std::fs::write(home.path().join("shop/.env"), "SECRET=1\n").unwrap();
    let engines = Arc::default();
    let phones = start(home.path(), &engines, &play, 0);
    Lab {
        phones,
        engines,
        home,
        play,
    }
}

fn start(home: &Path, engines: &Arc<Mutex<Vec<Engine>>>, play: &Play, port: u16) -> Phones {
    let (all, shop) = (Arc::clone(engines), home.join("shop"));
    let (act, mode) = (play.act.clone(), play.mode);
    let (chosen, linger) = (play.chosen, play.linger);
    Phones::new(Host {
        version: "3.0.136".into(),
        user_home: home.to_path_buf(),
        rayu_home: home.join(".rayu"),
        listen: ([127, 0, 0, 1], port).into(),
        connect: Box::new(move || {
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let running = run(theirs, Arc::clone(&all), act.clone(), mode, shop.clone());
            let serving = tokio::spawn(async move {
                running.await;
                wait(linger).await;
            });
            (ours, serving)
        }),
        mode: Box::new(move |_| chosen),
        product: Box::new(|| "desktop"),
        working: Box::new(|| HashMap::from([("c1".to_string(), 1_798_357_280_000)])),
        times: play.times.clone(),
    })
}

async fn run(
    stream: DuplexStream,
    engines: Arc<Mutex<Vec<Engine>>>,
    act: Option<Act>,
    mode: Option<&'static str>,
    shop: PathBuf,
) {
    let (from, mut to) = split(stream);
    let mut lines = BufReader::new(from).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(hello["req"], "hello");
    assert_eq!(hello["product"], "desktop");
    let drives = hello["supports_permissions"] == true && hello["supports_user_questions"] == true;
    let (say, mut said) = mpsc::unbounded_channel();
    let engine = Engine {
        role: if drives { "drive" } else { "view" },
        asked: Arc::default(),
        to: say,
        closed: Arc::default(),
    };
    engine.answer(
        &hello,
        json!({"ev": "hello_ok", "capabilities": ["context_usage_v1"]}),
    );
    engines.lock().unwrap().push(engine.clone());
    let reading = async {
        while let Ok(Some(line)) = lines.next_line().await {
            let mut frame: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(frame.as_object_mut().unwrap().remove("v"), Some(json!(1)));
            engine.asked.lock().unwrap().push(frame.clone());
            if !act.as_ref().is_some_and(|act| act(&engine, &frame)) {
                play(&engine, &frame, mode, &shop);
            }
        }
    };
    let writing = async {
        while let Some(Some(frame)) = said.recv().await {
            if to.write_all(format!("{frame}\n").as_bytes()).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = reading => {}
        () = writing => {}
    }
    engine.closed.store(true, Ordering::Relaxed);
}

fn play(engine: &Engine, frame: &Value, mode: Option<&str>, shop: &Path) {
    let session = frame["session_id"].as_str().unwrap_or("new");
    let mode_changed = |mode: &Value| {
        engine.say(json!({"ev": "permission_mode_changed", "session_id": session, "mode": mode}));
    };
    match frame["req"].as_str().unwrap() {
        "attach_session" | "create_session" => {
            if let Some(mode) = mode {
                mode_changed(&json!(mode));
            }
            let session = json!({"session_id": session, "status": "idle", "working_dir": shop});
            engine.answer(frame, json!({"ev": "attached", "session": session}));
        }
        "list_sessions" => {
            let sessions = json!([
                {"session_id": "c1", "title": "Shop", "working_dir": shop, "status": "idle",
                 "transcript_bytes": 5},
                {"session_id": "c2", "title": "Home", "working_dir": shop.parent(),
                 "active_products": ["cli"]},
            ]);
            engine.answer(frame, json!({"ev": "sessions", "sessions": sessions}));
        }
        "set_permission_mode" => {
            mode_changed(&frame["mode"]);
            engine.answer(frame, json!({"ev": "ok"}));
        }
        "send_message" => {}
        _ => engine.answer(frame, json!({"ev": "ok"})),
    }
}

pub struct Invitation {
    pub port: u16,
    pub key: String,
    pub code: String,
}

impl Lab {
    pub async fn command(&self, args: &[&str]) -> Result<Value, String> {
        let args: Vec<String> = args.iter().map(|it| (*it).to_string()).collect();
        let answer = self.phones.command(&args).await;
        let answer = answer.map(|it| serde_json::to_value(it.0).unwrap());
        answer.map_err(|error| format!("{error:#}"))
    }

    pub async fn status(&self) -> Value {
        self.command(&[]).await.unwrap()
    }

    pub async fn invite(&self) -> Invitation {
        let status = self.command(&["pair"]).await.unwrap();
        let link = status["code"]["link"].as_str().unwrap();
        let part = |name: &str| {
            let rest = link.split_once(&format!("{name}=")).unwrap().1;
            rest.split('&').next().unwrap().to_string()
        };
        Invitation {
            port: status["port"].as_u64().unwrap() as u16,
            key: part("&k"),
            code: part("&c"),
        }
    }

    /// The same computer after the engine was started again.
    pub async fn restart(&mut self) {
        self.command(&["off"]).await.unwrap();
        self.phones = start(self.home.path(), &self.engines, &self.play, 0);
    }

    pub fn listening_on(&self, port: u16) -> Phones {
        start(self.home.path(), &self.engines, &self.play, port)
    }

    pub fn file(&self) -> PathBuf {
        self.home.path().join(".rayu/phone/computer.json")
    }

    /// The connections for lines, without the one for the list.
    pub fn engine(&self, at: usize) -> Option<Engine> {
        let engines = self.engines.lock().unwrap();
        let first = |it: &Engine| it.reqs().into_iter().next();
        let is_line = |it: &&Engine| first(it).is_some_and(|req| req != "list_sessions");
        engines.iter().filter(is_line).nth(at).cloned()
    }

    pub async fn number(&self) -> String {
        for _ in 0..500 {
            if let Some(number) = self.status().await["asking"]["number"].as_str() {
                return number.to_string();
            }
            wait(5).await;
        }
        panic!("nobody asks");
    }

    /// A phone that was let in.
    pub async fn pair(&self, may: &str) -> (Phone, Keys, Invitation) {
        let (me, invitation) = (Keys::new().unwrap(), self.invite().await);
        let code = Some(invitation.code.as_str());
        let phone = Phone::connect(&invitation, &me, code).await.unwrap();
        phone.say(json!({"t": "ping"}));
        let number = self.number().await;
        self.command(&["confirm", &number, may]).await.unwrap();
        phone.is_in().await;
        (phone, me, invitation)
    }

    /// The same phone again.
    pub async fn back(&self, me: &Keys, invitation: &Invitation) -> Phone {
        let phone = Phone::connect(invitation, me, None).await.unwrap();
        phone.say(json!({"t": "ping"}));
        phone.is_in().await;
        phone
    }
}

/// Says exactly what it is told to say, also what the app never would.
pub struct Phone {
    got: Arc<Mutex<Vec<Value>>>,
    to: mpsc::UnboundedSender<Option<Message>>,
    sealer: Mutex<Sealer>,
    closed: Arc<AtomicBool>,
}

pub type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

pub async fn dial(port: u16) -> Socket {
    let url = format!("ws://127.0.0.1:{port}");
    tokio_tungstenite::connect_async(url).await.unwrap().0
}

/// The greeting is done. The computer waits for the first message.
pub async fn greet(
    invitation: &Invitation,
    me: &Keys,
    code: Option<&str>,
) -> Result<(Socket, Sealer, Opener), String> {
    let mut socket = dial(invitation.port).await;
    let greeting = PhoneGreeting::new(me, &invitation.key, "My \u{1b}[31mphone", code);
    socket
        .send(Message::Text(greeting.message.clone()))
        .await
        .unwrap();
    let Some(Ok(Message::Text(answer))) = socket.next().await else {
        return Err("no answer".into());
    };
    let (sealer, opener, _) = greeting.answer(&answer)?;
    Ok((socket, sealer, opener))
}

impl Phone {
    pub async fn connect(
        invitation: &Invitation,
        me: &Keys,
        code: Option<&str>,
    ) -> Result<Self, String> {
        let (socket, sealer, mut opener) = greet(invitation, me, code).await?;
        let (mut write, mut read) = socket.split();
        let (to, mut from) = mpsc::unbounded_channel::<Option<Message>>();
        let got = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (heard, is_closed) = (Arc::clone(&got), Arc::clone(&closed));
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    out = from.recv() => match out {
                        Some(Some(message)) => if write.send(message).await.is_err() { break },
                        // Gone without a word.
                        _ => break,
                    },
                    message = read.next() => match message {
                        Some(Ok(Message::Text(text))) => {
                            let text = opener.open(text.as_bytes()).unwrap();
                            heard.lock().unwrap().push(serde_json::from_slice(&text).unwrap());
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    },
                }
            }
            is_closed.store(true, Ordering::Relaxed);
        });
        Ok(Self {
            got,
            to,
            sealer: Mutex::new(sealer),
            closed,
        })
    }

    pub fn say(&self, message: Value) {
        let text = self
            .sealer
            .lock()
            .unwrap()
            .seal(&message.to_string())
            .unwrap();
        self.say_raw(Message::Text(text));
    }

    /// Not encrypted.
    pub fn say_raw(&self, message: Message) {
        if self.to.send(Some(message)).is_err() {
            assert!(self.is_closed());
        }
    }

    pub fn leave(&self) {
        self.to.send(None).unwrap_or(());
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub fn got(&self) -> Vec<Value> {
        self.got.lock().unwrap().clone()
    }

    pub fn forget(&self) {
        self.got.lock().unwrap().clear();
    }

    pub async fn hears(&self, what: &str, is_it: impl Fn(&Value) -> bool) -> Value {
        until(what, || self.got().into_iter().find(&is_it)).await
    }

    pub async fn is_in(&self) {
        self.hears("in", |it| it["t"] == "phone" && it["state"] == "paired")
            .await;
    }

    /// The frames of the engine that have arrived, on all lines.
    pub fn frames(&self) -> Vec<Value> {
        let got = self.got();
        let events = got.iter().filter(|it| it["t"] == "events");
        events
            .flat_map(|it| it["frames"].as_array().unwrap().clone())
            .collect()
    }

    pub async fn frame(&self, what: &str, is_it: impl Fn(&Value) -> bool) -> Value {
        until(what, || self.frames().into_iter().find(&is_it)).await
    }

    pub fn open(&self, line: &str, role: &str, after: Option<u64>) {
        let mut open = json!({"t": "open", "line": line, "role": role});
        if let Some(after) = after {
            open["after"] = json!(after);
        }
        self.say(open);
    }

    pub fn ask(&self, line: &str, id: u64, req: &str, mut rest: Value) {
        rest["id"] = json!(id);
        rest["req"] = json!(req);
        if rest.get("session_id").is_none() {
            rest["session_id"] = json!("c1");
        }
        self.say(json!({"t": "ask", "line": line, "frame": rest}));
    }

    pub async fn answer(&self, id: u64) -> Value {
        let what = format!("the answer to {id}");
        self.frame(&what, |it| it["reply_to"] == id).await
    }

    /// Asks, and gets a no with these words in it.
    pub async fn is_refused(&self, line: &str, id: u64, req: &str, rest: Value, why: &str) {
        self.ask(line, id, req, rest);
        let answer = self.answer(id).await;
        assert_eq!(answer["ev"], "error", "{req}: {answer}");
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains(why), "{req}: {message}");
    }

    /// A line with the chat `c1` on it.
    pub async fn attach(&self, line: &str, role: &str) {
        self.open(line, role, None);
        self.ask(line, 1, "attach_session", json!({}));
        let is_open = |it: &Value| {
            let mut frames = it["frames"].as_array().into_iter().flatten();
            it["line"] == line && frames.any(|frame| frame["reply_to"] == 1)
        };
        self.hears("the chat", is_open).await;
    }
}
