//! The WebSocket under a phone: text messages, pings, and nothing else.
//!
//! The bits of a frame come from `tungstenite`. Its streams are not used,
//! because whoever is on the other side may be a stranger:
//! - Until a phone is known, only a few kilobytes of it are kept.
//! - Memory grows with what has really arrived, not with what was announced.
//! - A long message counts as a sign of life while it is still on its way.
//! - A long message goes out piece by piece. The library moves all the rest of
//!   it for each piece, which costs seconds for a file over a slow Wi-Fi.

use std::io::{Cursor, Error, ErrorKind, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::frame::FrameHeader;
use tungstenite::protocol::frame::coding::{Control, Data, OpCode};

/// A greeting, or a request of a browser. Nothing longer is read of a stranger.
pub const SMALL: usize = 4096;
const PIECE: usize = 64 * 1024;
const LONGEST_CONTROL: usize = 125;

const PLAIN_ANSWER: &str = "RayuCode is running on this computer. Open the RayuCode app on your phone and scan the code.\n";

fn broken(why: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    Error::new(ErrorKind::InvalidData, why)
}

/// How many bytes have moved.
#[derive(Default)]
pub struct Traffic {
    read: AtomicU64,
    written: AtomicU64,
}

impl Traffic {
    pub fn read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Text(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Close,
}

/// Answers the HTTP request with which a WebSocket begins. `None` if it was
/// something else, for example a browser. It gets a sentence to read.
pub async fn accept<S>(mut stream: S) -> Result<Option<(S, Vec<u8>)>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut head = Vec::with_capacity(1024);
    let (rest, key) = loop {
        if head.len() >= 2 * SMALL {
            return Err(broken("the request is too long"));
        }
        if stream.read_buf(&mut head).await? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        if let httparse::Status::Complete(length) = request.parse(&head).map_err(broken)? {
            break (length, key(&request));
        }
    };
    let Some(key) = key else {
        let answer = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PLAIN_ANSWER}",
            PLAIN_ANSWER.len()
        );
        stream.write_all(answer.as_bytes()).await?;
        stream.shutdown().await?;
        return Ok(None);
    };
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {key}\r\n\r\n"
    );
    stream.write_all(answer.as_bytes()).await?;
    Ok(Some((stream, head.split_off(rest))))
}

fn key(request: &httparse::Request<'_, '_>) -> Option<String> {
    let header = |name: &str| {
        let found = request
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name));
        found.map(|header| header.value.trim_ascii())
    };
    let is_ours = request.method == Some("GET")
        && header("upgrade")?.eq_ignore_ascii_case(b"websocket")
        && header("sec-websocket-version")? == b"13";
    is_ours.then_some(derive_accept_key(header("sec-websocket-key")?))
}

/// The frame that is arriving.
struct Part {
    kind: OpCode,
    is_last: bool,
    mask: [u8; 4],
    /// Where it ends in the message.
    end: usize,
    start: usize,
}

pub struct Reader<R> {
    from: R,
    /// Read, but not looked at yet.
    ahead: Vec<u8>,
    part: Option<Part>,
    message: Vec<u8>,
    control: Vec<u8>,
    /// More frames of this message follow.
    is_open: bool,
    traffic: Arc<Traffic>,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(from: R, ahead: Vec<u8>, traffic: Arc<Traffic>) -> Self {
        Self {
            from,
            ahead,
            part: None,
            message: Vec::new(),
            control: Vec::new(),
            is_open: false,
            traffic,
        }
    }

    /// The next message, at most `limit` bytes long. Nothing is lost if this is
    /// dropped before it is done.
    pub async fn next(&mut self, limit: usize) -> Result<Frame> {
        loop {
            let Some(part) = &self.part else {
                let mut cursor = Cursor::new(&self.ahead);
                match FrameHeader::parse(&mut cursor).map_err(broken)? {
                    Some((header, length)) => {
                        let used = cursor.position() as usize;
                        self.ahead.drain(..used);
                        self.part = Some(self.begin(&header, length, limit)?);
                    }
                    None => {
                        self.ahead.reserve(SMALL);
                        let read = self.from.read_buf(&mut self.ahead).await?;
                        self.arrived(read)?;
                    }
                }
                continue;
            };
            let into = match part.kind {
                OpCode::Control(_) => &mut self.control,
                OpCode::Data(_) => &mut self.message,
            };
            let missing = part.end - into.len();
            if missing > 0 {
                let here = missing.min(self.ahead.len());
                if here > 0 {
                    into.extend(self.ahead.drain(..here));
                    continue;
                }
                into.reserve(missing.min(PIECE));
                let mut from = (&mut self.from).take(missing as u64);
                let read = from.read_buf(into).await?;
                self.arrived(read)?;
                continue;
            }
            for (byte, mask) in into[part.start..].iter_mut().zip(part.mask.iter().cycle()) {
                *byte ^= mask;
            }
            let (kind, is_last) = (part.kind, part.is_last);
            self.part = None;
            match kind {
                OpCode::Data(_) => {
                    self.is_open = !is_last;
                    if is_last {
                        return Ok(Frame::Text(std::mem::take(&mut self.message)));
                    }
                }
                OpCode::Control(kind) => {
                    let payload = std::mem::take(&mut self.control);
                    return Ok(match kind {
                        Control::Ping => Frame::Ping(payload),
                        Control::Pong => Frame::Pong,
                        _ => Frame::Close,
                    });
                }
            }
        }
    }

    fn arrived(&self, bytes: usize) -> Result<()> {
        if bytes == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.traffic.read.fetch_add(bytes as u64, Ordering::Relaxed);
        Ok(())
    }

    fn begin(&self, header: &FrameHeader, length: u64, limit: usize) -> Result<Part> {
        let mask = header.mask.ok_or_else(|| broken("a frame without mask"))?;
        if header.rsv1 || header.rsv2 || header.rsv3 {
            return Err(broken("a frame with unknown flags"));
        }
        let length = usize::try_from(length).map_err(broken)?;
        let (start, limit) = match header.opcode {
            OpCode::Control(_) if !header.is_final => {
                return Err(broken("a control frame in parts"));
            }
            OpCode::Control(_) => (0, LONGEST_CONTROL),
            OpCode::Data(Data::Text) if !self.is_open => (0, limit),
            OpCode::Data(Data::Continue) if self.is_open => (self.message.len(), limit),
            OpCode::Data(_) => return Err(broken("a frame that does not fit")),
        };
        if length > limit.saturating_sub(start) {
            return Err(broken("the message is too long"));
        }
        Ok(Part {
            kind: header.opcode,
            is_last: header.is_final,
            mask,
            end: start + length,
            start,
        })
    }
}

pub struct Writer<W> {
    to: W,
    traffic: Arc<Traffic>,
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    pub fn new(to: W, traffic: Arc<Traffic>) -> Self {
        Self { to, traffic }
    }

    /// `sent` hears about each piece that is on its way.
    pub async fn text(&mut self, text: &str, sent: impl Fn(usize)) -> Result<()> {
        self.frame(OpCode::Data(Data::Text), text.as_bytes(), sent)
            .await
    }

    pub async fn ping(&mut self) -> Result<()> {
        self.frame(OpCode::Control(Control::Ping), &[], |_| {})
            .await
    }

    pub async fn pong(&mut self, payload: &[u8]) -> Result<()> {
        self.frame(OpCode::Control(Control::Pong), payload, |_| {})
            .await
    }

    /// The last thing that is said.
    pub async fn close(&mut self, code: u16, why: &str) -> Result<()> {
        let mut payload = code.to_be_bytes().to_vec();
        payload.extend_from_slice(why.as_bytes());
        payload.truncate(LONGEST_CONTROL);
        self.frame(OpCode::Control(Control::Close), &payload, |_| {})
            .await?;
        self.to.shutdown().await
    }

    async fn frame(&mut self, kind: OpCode, payload: &[u8], sent: impl Fn(usize)) -> Result<()> {
        let header = FrameHeader {
            opcode: kind,
            ..FrameHeader::default()
        };
        let mut piece = Vec::with_capacity(payload.len().min(PIECE) + 10);
        header
            .format(payload.len() as u64, &mut piece)
            .map_err(broken)?;
        let (first, rest) = payload.split_at(payload.len().min(PIECE));
        piece.extend_from_slice(first);
        self.write(&piece).await?;
        sent(first.len());
        for piece in rest.chunks(PIECE) {
            self.write(piece).await?;
            sent(piece.len());
        }
        self.to.flush().await
    }

    async fn write(&mut self, mut piece: &[u8]) -> Result<()> {
        while !piece.is_empty() {
            let written = self.to.write(piece).await?;
            if written == 0 {
                return Err(ErrorKind::WriteZero.into());
            }
            let traffic = &self.traffic.written;
            traffic.fetch_add(written as u64, Ordering::Relaxed);
            piece = &piece[written..];
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
