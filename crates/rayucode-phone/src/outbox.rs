//! What waits to be sent to one phone.

use crate::LONG;
use crate::channel::{MAX_TEXT, Sealer, encrypted};
use crate::wire::Writer;
use std::io::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::AsyncWrite;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// More than that, and the phone does not read what it asks for.
const MOST_WAITING: usize = 2 * MAX_TEXT;
/// What a message costs here, however short it is.
const EACH: usize = 64;
/// The phone gets the last message, and closes its side.
const GOODBYE: Duration = Duration::from_secs(2);

enum Out {
    Message(String),
    Ping,
    Pong(Vec<u8>),
    Close(u16, &'static str),
}

/// The connection of a phone, as the others see it.
#[derive(Clone)]
pub struct Outbox {
    pub id: u64,
    to: mpsc::UnboundedSender<Out>,
    waiting: Arc<AtomicUsize>,
    /// The connection is over, or has to be.
    gone: CancellationToken,
    /// So much time has a phone that has to go to read what was said before.
    leave: Duration,
}

pub struct Sending {
    from: mpsc::UnboundedReceiver<Out>,
    waiting: Arc<AtomicUsize>,
    gone: CancellationToken,
}

impl Outbox {
    pub fn new(id: u64, leave: Duration) -> (Self, Sending) {
        let (to, from) = mpsc::unbounded_channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let gone = CancellationToken::new();
        let sending = Sending {
            from,
            waiting: Arc::clone(&waiting),
            gone: gone.clone(),
        };
        let outbox = Self {
            id,
            to,
            waiting,
            gone,
            leave,
        };
        (outbox, sending)
    }

    pub fn say(&self, message: String) {
        self.put(encrypted(message.len()), Out::Message(message));
    }

    pub fn ping(&self) {
        self.put(0, Out::Ping);
    }

    pub fn pong(&self, payload: Vec<u8>) {
        self.put(payload.len(), Out::Pong(payload));
    }

    fn put(&self, size: usize, out: Out) {
        let size = size + EACH;
        let waiting = self.waiting.fetch_add(size, Ordering::Relaxed) + size;
        if waiting > MOST_WAITING || self.to.send(out).is_err() {
            self.cut();
        }
    }

    /// How many bytes have not left yet.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }

    /// Waits until at most `left` bytes have not left yet.
    pub async fn drain(&self, left: usize) {
        while self.waiting() > left && !self.gone.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    /// After everything that was said before, if the phone takes it.
    pub fn close(&self, code: u16, why: &'static str) {
        self.put(0, Out::Close(code, why));
        let (gone, leave) = (self.gone.clone(), self.leave);
        tokio::spawn(async move {
            tokio::time::sleep(leave).await;
            gone.cancel();
        });
    }

    /// At once.
    pub fn cut(&self) {
        self.gone.cancel();
    }

    pub async fn is_gone(&self) {
        self.gone.cancelled().await;
    }
}

impl Sending {
    /// Encrypts and sends, until the connection is over.
    pub async fn run<W: AsyncWrite + Unpin>(mut self, mut to: Writer<W>, mut sealer: Sealer) {
        let gone = self.gone.clone();
        let sending = async {
            while let Some(out) = self.from.recv().await {
                let left = match out {
                    Out::Message(text) => {
                        let size = encrypted(text.len());
                        let (back, sealed) = seal(sealer, text).await?;
                        sealer = back;
                        let less = |sent| {
                            self.waiting.fetch_sub(sent, Ordering::Relaxed);
                        };
                        to.text(&sealed, less).await?;
                        size - sealed.len()
                    }
                    Out::Ping => to.ping().await.map(|()| 0)?,
                    Out::Pong(payload) => to.pong(&payload).await.map(|()| payload.len())?,
                    Out::Close(code, why) => {
                        to.close(code, why).await?;
                        tokio::time::sleep(GOODBYE).await;
                        break;
                    }
                };
                self.waiting.fetch_sub(left + EACH, Ordering::Relaxed);
            }
            Result::Ok(())
        };
        tokio::select! {
            biased;
            () = gone.cancelled() => {}
            // Whatever it was, the phone comes back.
            _ = sending => gone.cancel(),
        }
    }
}

/// A long message would hold up everything that waits for this thread.
async fn seal(mut sealer: Sealer, text: String) -> Result<(Sealer, String)> {
    let is_long = text.len() > LONG;
    let work = move || {
        let sealed = sealer.seal(&text);
        (sealer, sealed)
    };
    let (sealer, sealed) = if is_long {
        tokio::task::spawn_blocking(work).await?
    } else {
        work()
    };
    Ok((sealer, sealed.map_err(Error::other)?))
}
