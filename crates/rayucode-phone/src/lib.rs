//! The computer's side of the RayuCode phone app.
//!
//! A phone is paired once, with a QR code and a yes on the computer. After that
//! it connects by itself, over the network at home, and uses the chats of this
//! computer. Everything between the two is encrypted.
//!
//! ```text
//!  phone ── WebSocket, encrypted ──▶ wire, channel ─▶ state ─▶ guest, work ─▶ engine
//!                                    who is it?       rights   one connection per line
//! ```
//!
//! - `wire` and `channel`: the messages. Nothing is trusted before a message
//!   could be decrypted with the key of a phone.
//! - `state`: which phones there are, who is connected, and who asks.
//! - `guest`, `events` and `work`: the lines of a phone. They stay open while it
//!   is away, so the AI goes on and nothing is lost.
//! - `rights` and `files`: what a phone may do.
//! - `command`: what the apps and the terminal can ask, `docs/PHONE.md`.

mod channel;
mod command;
mod computer;
mod events;
mod files;
mod guest;
mod json;
mod link;
mod list;
mod outbox;
mod places;
mod rights;
mod server;
#[cfg(test)]
mod server_tests;
mod state;
mod wire;
mod work;

pub use command::Phones;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::DuplexStream;
use tokio::task::JoinHandle;

pub const PORT: u16 = 47820;

/// Messages of this size are not looked at on a thread that others wait for.
const LONG: usize = 256 * 1024;

/// The connection, and the task that serves it. It ends a while after it.
pub type Connection = (DuplexStream, JoinHandle<()>);

/// The permission mode that somebody has chosen for a chat.
pub type ModeOf = Box<dyn Fn(&str) -> Option<&'static str> + Send + Sync>;

/// What this needs of the engine in which it runs.
pub struct Host {
    /// The version of the engine.
    pub version: String,
    pub user_home: PathBuf,
    /// `~/.rayu`. The phones are kept in it.
    pub rayu_home: PathBuf,
    /// Where phones connect.
    pub listen: SocketAddr,
    /// Opens a connection to the engine that speaks the Harness API.
    pub connect: Box<dyn Fn() -> Connection + Send + Sync>,
    pub mode: ModeOf,
    /// Desktop, VS Code and the terminal each have their own sign-in. Phones
    /// use one that exists.
    pub product: Box<dyn Fn() -> &'static str + Send + Sync>,
    /// The chats in which the AI is working, and since when, in milliseconds.
    pub working: Box<dyn Fn() -> HashMap<String, u64> + Send + Sync>,
    pub times: Times,
}

/// How long things take. The tests are in a hurry.
#[derive(Clone)]
pub struct Times {
    /// From the first byte until the phone has proved who it is.
    pub greeting: Duration,
    /// How long somebody who did not get in keeps their place, and how long a
    /// connection to the engine counts after its end.
    pub penalty: Duration,
    /// How long a phone that has to go may take to read what was said before.
    pub leave: Duration,
    /// How long a QR code can be used.
    pub code: Duration,
    /// Long enough to look at another app, or to ask somebody at the computer.
    pub confirm: Duration,
    /// Pieces of text are collected this long, so that the phone gets few
    /// messages and its battery lasts.
    pub collect: Duration,
    /// The list of chats.
    pub list: Duration,
    /// Pings notice a phone that is gone without a word.
    pub ping: Duration,
    /// How long an idle chat stays open for a phone that is away.
    pub idle_drive: Duration,
    pub idle_view: Duration,
    /// Work for a phone that never comes back does not keep the chat open for
    /// ever.
    pub longest_work: Duration,
    pub tidy: Duration,
    /// How long the engine may need to open a chat.
    pub attach: Duration,
    /// Before something is saved that has changed by itself.
    pub save: Duration,
    /// When the port was taken, or the disk was full.
    pub retry: Duration,
}

impl Default for Times {
    fn default() -> Self {
        let seconds = Duration::from_secs;
        Self {
            greeting: seconds(8),
            penalty: seconds(1),
            leave: seconds(10),
            code: seconds(5 * 60),
            confirm: seconds(3 * 60),
            collect: Duration::from_millis(40),
            list: seconds(4),
            ping: seconds(20),
            idle_drive: seconds(60),
            idle_view: seconds(10 * 60),
            longest_work: seconds(12 * 3600),
            tidy: seconds(20),
            attach: seconds(60),
            save: seconds(1),
            retry: seconds(5),
        }
    }
}
