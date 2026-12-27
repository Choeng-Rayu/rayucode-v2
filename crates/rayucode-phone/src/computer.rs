//! Who this computer is, and which phones it knows. Kept in
//! `~/.rayu/phone/computer.json`, readable only by this user.

use crate::channel::Keys;
use crate::json::Frame;
use crate::rights::May;
use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const LONGEST_NAME: usize = 40;

pub fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Phone {
    /// Its public key.
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub seen: u64,
    #[serde(default = "ask")]
    pub may: May,
    /// What somebody else has written here.
    #[serde(flatten)]
    rest: Frame,
}

fn ask() -> May {
    May::Default
}

impl Phone {
    pub fn new(key: &str, name: &str, may: May) -> Self {
        let now = now_ms();
        Self {
            key: key.to_string(),
            name: plain_name(name),
            added: now,
            seen: now,
            may,
            rest: Frame::new(),
        }
    }
}

impl Serialize for May {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for May {
    /// Something that this version does not know gives no rights.
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = String::deserialize(from)?;
        Ok(Self::parse(&text).unwrap_or(Self::Plan))
    }
}

pub struct Computer {
    pub keys: Keys,
    pub phones: Vec<Phone>,
    /// Phones may connect.
    pub on: bool,
    rest: Frame,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
    #[serde(default)]
    phones: Vec<Phone>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    on: bool,
    /// `relay` and `relayAddress`, and what a newer version keeps here.
    #[serde(flatten)]
    rest: Frame,
}

impl Computer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            keys: Keys::new()?,
            phones: Vec::new(),
            on: false,
            rest: Frame::new(),
        })
    }

    /// `None` if there is no file yet. A file that cannot be read must not be
    /// replaced: every phone would have to pair again.
    pub fn load(file: &Path) -> Result<Option<Self>> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| unreadable(file)),
        };
        // Not the error itself: it can quote the file.
        let stored: Stored =
            serde_json::from_str(&text).map_err(|_| anyhow::anyhow!(unreadable(file)))?;
        let keys = match &stored.secret {
            Some(secret) => Keys::from_text(secret).with_context(|| unreadable(file))?,
            None => Keys::new()?,
        };
        Ok(Some(Self {
            keys,
            phones: stored.phones,
            on: stored.on,
            rest: stored.rest,
        }))
    }

    pub fn to_text(&self) -> Result<String> {
        let stored = Stored {
            secret: Some(self.keys.secret_text()),
            phones: self.phones.clone(),
            on: self.on,
            rest: self.rest.clone(),
        };
        Ok(serde_json::to_string_pretty(&stored)? + "\n")
    }
}

fn unreadable(file: &Path) -> String {
    format!("{} cannot be read.", file.display())
}

/// Replaces the file, or leaves the old one as it was.
pub fn save(file: &Path, text: &str) -> Result<()> {
    // How the tests fill the disk.
    #[cfg(test)]
    anyhow::ensure!(!file.with_extension("full").exists(), "No space is left.");
    rayucode_storage::write_text_secret(file, text)?;
    // The copy of the file before still has the phones that were removed.
    match std::fs::remove_file(file.with_extension("bak")) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// The name comes from the phone and is shown in a terminal.
pub fn plain_name(name: &str) -> String {
    let plain: String = name.chars().filter(|c| !is_invisible(*c)).collect();
    let short: String = plain.trim().chars().take(LONGEST_NAME).collect();
    if short.is_empty() {
        "Phone".to_string()
    } else {
        short
    }
}

/// Control characters, and those that change how the text around them looks
/// (the Unicode categories Cc and Cf).
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
            | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}'
            | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}' | '\u{e0020}'..='\u{e007f}')
}

#[cfg(test)]
#[path = "computer_tests.rs"]
mod tests;
