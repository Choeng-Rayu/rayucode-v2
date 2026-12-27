//! One connection to the engine. It speaks the same API as Desktop and VS Code,
//! but it stays inside the daemon.

use crate::LONG;
use crate::json::Frame;
use crate::rights::{Role, text};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, split,
};
use tokio::sync::oneshot;

const ANSWER_WITHIN: Duration = Duration::from_secs(15);
/// The numbers of our own questions begin here. Those of a phone end before, so
/// it cannot answer one of them.
pub const OURS: u64 = 1 << 52;

pub struct Link {
    to: tokio::sync::Mutex<WriteHalf<DuplexStream>>,
    /// Our own questions that are not answered yet.
    asked: Mutex<HashMap<u64, oneshot::Sender<Frame>>>,
    count: AtomicU64,
}

/// The side that listens. Answers to our own questions do not come out of it.
pub struct Listener {
    from: BufReader<ReadHalf<DuplexStream>>,
    link: Arc<Link>,
}

pub struct Heard {
    pub frame: Frame,
    /// It takes a while to look at it.
    pub is_long: bool,
}

/// The connection, and what the engine can do.
pub async fn connect(
    stream: DuplexStream,
    role: Role,
    product: &str,
) -> Result<(Arc<Link>, Listener, Value)> {
    let (from, to) = split(stream);
    let link = Arc::new(Link {
        to: tokio::sync::Mutex::new(to),
        asked: Mutex::default(),
        count: AtomicU64::new(OURS),
    });
    let mut listener = Listener {
        from: BufReader::new(from),
        link: Arc::clone(&link),
    };
    let drives = role == Role::Drive;
    let mut hello = Frame::from_iter([
        ("id".into(), json!(1)),
        ("req".into(), json!("hello")),
        ("min_version".into(), json!(1)),
        ("max_version".into(), json!(1)),
        ("client".into(), json!("rayucode-phone")),
        ("product".into(), json!(product)),
        ("supports_permissions".into(), json!(drives)),
        ("supports_user_questions".into(), json!(drives)),
    ]);
    let answer = tokio::time::timeout(ANSWER_WITHIN, async {
        link.send(&mut hello).await?;
        listener.next().await.context("The engine did not answer.")
    });
    let mut answer = answer.await.context("The engine did not answer.")??.frame;
    if text(&answer, "ev") != Some("hello_ok") {
        let why = text(&answer, "message").unwrap_or("The engine did not answer.");
        bail!("{why}");
    }
    let capabilities = answer.remove("capabilities").unwrap_or_else(|| json!([]));
    Ok((link, listener, capabilities))
}

impl Link {
    fn asked(&self) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<Frame>>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends a frame that already has its number, and waits until the engine
    /// has it. The answer comes through the [`Listener`].
    pub async fn send(&self, frame: &mut Frame) -> std::io::Result<()> {
        frame.insert("v".into(), json!(1));
        let mut line = serde_json::to_vec(frame)?;
        line.push(b'\n');
        self.to.lock().await.write_all(&line).await
    }

    /// For our own questions.
    pub async fn ask(&self, mut frame: Frame) -> Frame {
        let id = self.count.fetch_add(1, Ordering::Relaxed);
        frame.insert("id".into(), json!(id));
        let (answer, answered) = oneshot::channel();
        self.asked().insert(id, answer);
        let answer = tokio::time::timeout(ANSWER_WITHIN, async {
            self.send(&mut frame).await.context("It ended.")?;
            answered.await.context("It ended.")
        });
        let answer = answer.await;
        self.asked().remove(&id);
        let failure = |code: &str, message: &str| {
            Frame::from_iter([
                ("ev".into(), json!("error")),
                ("code".into(), json!(code)),
                ("message".into(), json!(message)),
            ])
        };
        match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => failure("disconnected", "The engine was restarted."),
            Err(_) => failure("timeout", "The engine did not answer."),
        }
    }
}

impl Listener {
    /// `None` when the connection has ended.
    pub async fn next(&mut self) -> Option<Heard> {
        loop {
            let mut line = Vec::new();
            let read = self.from.read_until(b'\n', &mut line).await;
            if !matches!(read, Ok(1..)) {
                self.link.asked().clear();
                return None;
            }
            let is_long = line.len() > LONG;
            let frame = if is_long {
                let reading = tokio::task::spawn_blocking(move || serde_json::from_slice(&line));
                match reading.await {
                    Ok(frame) => frame,
                    Err(_) => return None,
                }
            } else {
                serde_json::from_slice::<Frame>(&line)
            };
            // The engine writes one object on each line. Anything else is not
            // for us.
            let Ok(frame) = frame else { continue };
            let reply_to = frame.get("reply_to").and_then(Value::as_u64);
            let Some(ours) = reply_to.filter(|id| *id >= OURS) else {
                return Some(Heard { frame, is_long });
            };
            let asked = self.link.asked().remove(&ours);
            if asked.is_none_or(|asked| asked.send(frame).is_err()) {
                rayucode_logging::debug("phone: an answer of the engine came too late");
            }
        }
    }
}
