//! The encrypted channel between a phone and this computer.
//!
//! It does not matter what lies between them. Whoever carries the messages can
//! neither read nor change them, and cannot send any.
//!
//! 1. The computer shows an invitation as a QR code: its public key, its
//!    addresses and a code that works once.
//! 2. The phone says hello. The message is encrypted for that key, so only this
//!    computer can read it. It has the code the first time, and a fresh key.
//! 3. The computer answers, encrypted for the key of the phone, with a fresh
//!    key of its own. From then on both use the fresh keys. They are forgotten
//!    afterwards, so a key that is stolen later does not open what was said
//!    before.
//!
//! All of it is NaCl `box`: X25519, XSalsa20 and Poly1305. Bytes are written as
//! base64url without padding. `tests/vectors.json` was made by the app.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use crypto_secretbox::aead::{AeadInPlace, KeyInit};
use crypto_secretbox::{Nonce, Tag, XSalsa20Poly1305};
use salsa20::cipher::consts::U10;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use x25519_dalek::{PublicKey, StaticSecret as SecretKey};

const VERSION: u64 = 1;
/// Larger than any answer of the engine, small enough that nobody can fill the
/// memory. The app refuses longer ones too.
const MAX_MESSAGE: usize = 24 * 1024 * 1024;
/// A message of that size as encrypted text.
pub const MAX_TEXT: usize = MAX_MESSAGE / 3 * 4;
const TAG: usize = 16;
const NONCE: usize = 24;

/// Encrypted text needs a third more room.
pub fn encrypted(bytes: usize) -> usize {
    (bytes + TAG).div_ceil(3) * 4
}

pub fn to_text(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn to_bytes(text: impl AsRef<[u8]>) -> Result<Vec<u8>> {
    // Not the error itself: it can quote what was sent.
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| anyhow!("This is not a valid message."))
}

fn public_key(text: &str) -> Result<PublicKey> {
    let bytes: [u8; 32] = to_bytes(text)?
        .try_into()
        .map_err(|_| anyhow!("This is not a valid message."))?;
    Ok(bytes.into())
}

fn public_text(secret: &SecretKey) -> String {
    to_text(PublicKey::from(secret).as_bytes())
}

/// What only these two can know. In NaCl it is called `crypto_box_beforenm`.
fn shared(theirs: &PublicKey, mine: &SecretKey) -> Result<XSalsa20Poly1305> {
    let secret = mine.diffie_hellman(theirs);
    if !secret.was_contributory() {
        // With a few special keys everybody knows it. No app has such a key.
        bail!("This is not a valid message.");
    }
    let key = salsa20::hsalsa::<U10>(secret.as_bytes().into(), &[0; 16].into());
    Ok(XSalsa20Poly1305::new(&key))
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("No random numbers: {error}"))?;
    Ok(bytes)
}

#[derive(Clone)]
pub struct Keys(SecretKey);

impl Keys {
    pub fn new() -> Result<Self> {
        Ok(Self(random::<32>()?.into()))
    }

    pub fn from_text(secret: &str) -> Result<Self> {
        const DAMAGED: &str = "The key of this computer is damaged.";
        let bytes = to_bytes(secret).context(DAMAGED)?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| anyhow!(DAMAGED))?;
        Ok(Self(bytes.into()))
    }

    pub fn secret_text(&self) -> String {
        to_text(&self.0.to_bytes())
    }

    pub fn public_text(&self) -> String {
        public_text(&self.0)
    }
}

/// What the QR code says. Short, because every character makes it larger.
pub fn invitation_link(keys: &Keys, code: &str, places: &[String], name: &str) -> String {
    format!(
        "rayucode://pair?v={VERSION}&k={}&c={code}&a={}&n={}",
        keys.public_text(),
        places.join(","),
        escape(name)
    )
}

/// The same as `encodeURIComponent`.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => out.push(char::from(byte)),
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotPaired,
    CodeExpired,
    TooOld,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotPaired => "not_paired",
            Self::CodeExpired => "code_expired",
            Self::TooOld => "too_old",
        }
    }

    /// Not encrypted, so anybody on the way can send this. The app deletes
    /// nothing because of it.
    pub fn message(self) -> String {
        json!({"t": "refused", "why": self.as_str()}).to_string()
    }
}

/// What the phone tells about itself. Only this computer can read it.
#[derive(Deserialize)]
pub struct Hello {
    fresh: String,
    /// Only the first time.
    #[serde(default)]
    pub code: Option<String>,
    pub name: String,
}

pub struct Greeting {
    /// The lasting public key of the phone.
    pub phone: String,
    pub hello: Hello,
}

/// Who is it, and what do they want? An error if it is not meant for this
/// computer.
pub fn read_hello(text: &[u8], me: &Keys) -> Result<Result<Greeting, Refusal>> {
    let message: Value = serde_json::from_slice(text)?;
    let field = |name: &str| message[name].as_str().context("This is not a greeting.");
    let phone = field("phone")?;
    if field("t")? != "hello" {
        bail!("This is not a greeting.");
    }
    if message["v"].as_f64() != Some(VERSION as f64) {
        return Ok(Err(Refusal::TooOld));
    }
    let nonce = to_bytes(field("nonce")?)?;
    let nonce = <[u8; NONCE]>::try_from(&nonce[..])?;
    let mut sealed = to_bytes(field("box")?)?;
    let key = shared(&public_key(phone)?, &me.0)?;
    let plain = open(&key, &nonce, &mut sealed)?;
    Ok(Ok(Greeting {
        hello: serde_json::from_slice(plain)?,
        phone: phone.to_string(),
    }))
}

/// The answer to a greeting, and the two halves of the channel that begins
/// with it.
pub fn welcome(
    me: &Keys,
    greeting: &Greeting,
    name: &str,
    engine: &str,
) -> Result<(String, Sealer, Opener)> {
    welcome_with(
        me,
        greeting,
        name,
        engine,
        random::<32>()?.into(),
        random()?,
    )
}

fn welcome_with(
    me: &Keys,
    Greeting { phone, hello }: &Greeting,
    name: &str,
    engine: &str,
    fresh: SecretKey,
    nonce: [u8; NONCE],
) -> Result<(String, Sealer, Opener)> {
    let welcome = json!({
        "fresh": public_text(&fresh),
        // The hello that this answers, so that an old answer cannot be used again.
        "to": hello.fresh,
        "name": name,
        "engine": engine,
    });
    let sealed = seal(
        &shared(&public_key(phone)?, &me.0)?,
        &nonce,
        welcome.to_string().as_bytes(),
    )?;
    let message = json!({"t": "welcome", "nonce": to_text(&nonce), "box": to_text(&sealed)});
    let key = Arc::new(shared(&public_key(&hello.fresh)?, &fresh)?);
    Ok((
        message.to_string(),
        Sealer::new(Arc::clone(&key), FROM_COMPUTER),
        Opener::new(key, FROM_PHONE),
    ))
}

fn seal(key: &XSalsa20Poly1305, nonce: &[u8; NONCE], plain: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(TAG + plain.len());
    out.extend_from_slice(&[0; TAG]);
    out.extend_from_slice(plain);
    let (front, body) = out.split_at_mut(TAG);
    let tag = key
        .encrypt_in_place_detached(Nonce::from_slice(nonce), &[], body)
        .map_err(|_| anyhow!("The message could not be encrypted."))?;
    front.copy_from_slice(&tag);
    Ok(out)
}

fn open<'a>(key: &XSalsa20Poly1305, nonce: &[u8; NONCE], sealed: &'a mut [u8]) -> Result<&'a [u8]> {
    const NOT_THEIRS: &str = "This message is not from the paired device.";
    let (tag, body) = sealed.split_at_mut_checked(TAG).context(NOT_THEIRS)?;
    let tag = Tag::clone_from_slice(tag);
    key.decrypt_in_place_detached(Nonce::from_slice(nonce), &[], body, &tag)
        .map_err(|_| anyhow!(NOT_THEIRS))?;
    Ok(body)
}

const FROM_PHONE: u8 = 1;
const FROM_COMPUTER: u8 = 2;

/// Never the same twice for one key: the direction and the number of the
/// message. It is not sent. So a message that is missing, repeated or out of
/// order cannot be read.
struct Count {
    from: u8,
    number: u64,
}

impl Count {
    fn nonce(&self) -> [u8; NONCE] {
        let mut nonce = [0; NONCE];
        nonce[0] = self.from;
        nonce[1..7].copy_from_slice(&self.number.to_le_bytes()[..6]);
        nonce
    }
}

/// Encrypts what goes out.
pub struct Sealer {
    key: Arc<XSalsa20Poly1305>,
    count: Count,
}

impl Sealer {
    fn new(key: Arc<XSalsa20Poly1305>, from: u8) -> Self {
        let count = Count { from, number: 0 };
        Self { key, count }
    }

    pub fn seal(&mut self, text: &str) -> Result<String> {
        let sealed = seal(&self.key, &self.count.nonce(), text.as_bytes())?;
        self.count.number += 1;
        Ok(to_text(&sealed))
    }
}

/// Decrypts what comes in.
pub struct Opener {
    key: Arc<XSalsa20Poly1305>,
    count: Count,
}

impl Opener {
    fn new(key: Arc<XSalsa20Poly1305>, from: u8) -> Self {
        let count = Count { from, number: 0 };
        Self { key, count }
    }

    /// Fails for a message that is changed, repeated, missing one before it, or
    /// from somebody else.
    pub fn open(&mut self, text: &[u8]) -> Result<Vec<u8>> {
        if text.len() > MAX_TEXT {
            bail!("This message is too large.");
        }
        let mut sealed = to_bytes(text)?;
        let length = open(&self.key, &self.count.nonce(), &mut sealed)?.len();
        self.count.number += 1;
        sealed.drain(..TAG);
        sealed.truncate(length);
        Ok(sealed)
    }
}

/// The phone's side, for the tests of this crate.
#[cfg(test)]
pub mod phone {
    use super::*;

    pub struct PhoneGreeting {
        me: Keys,
        computer: PublicKey,
        fresh: SecretKey,
        pub message: String,
    }

    impl PhoneGreeting {
        pub fn new(me: &Keys, computer: &str, name: &str, code: Option<&str>) -> Self {
            let fresh = random::<32>().unwrap().into();
            Self::with(me, computer, name, code, fresh, random().unwrap())
        }

        pub fn with(
            me: &Keys,
            computer: &str,
            name: &str,
            code: Option<&str>,
            fresh: SecretKey,
            nonce: [u8; NONCE],
        ) -> Self {
            let computer = public_key(computer).unwrap();
            let mut hello = json!({"fresh": public_text(&fresh), "name": name});
            if let Some(code) = code {
                hello["code"] = json!(code);
            }
            let key = shared(&computer, &me.0).unwrap();
            let sealed = seal(&key, &nonce, hello.to_string().as_bytes()).unwrap();
            let message = json!({"t": "hello", "v": 1, "phone": me.public_text(),
                "nonce": to_text(&nonce), "box": to_text(&sealed)});
            Self {
                me: me.clone(),
                computer,
                fresh,
                message: message.to_string(),
            }
        }

        /// The channel and what the computer says about itself, or why it said no.
        pub fn answer(&self, text: &str) -> Result<(Sealer, Opener, Value), String> {
            let message: Value = serde_json::from_str(text).unwrap();
            if message["t"] == "refused" {
                return Err(message["why"].as_str().unwrap().to_string());
            }
            let not_ours = || "This is not the computer you paired with.".to_string();
            let nonce = to_bytes(message["nonce"].as_str().unwrap()).unwrap();
            let mut sealed = to_bytes(message["box"].as_str().unwrap()).unwrap();
            let key = shared(&self.computer, &self.me.0).unwrap();
            let plain = open(&key, &nonce.try_into().unwrap(), &mut sealed);
            let plain = plain.map_err(|_| not_ours())?;
            let welcome: Value = serde_json::from_slice(plain).unwrap();
            if welcome["to"] != public_text(&self.fresh) {
                return Err(not_ours());
            }
            let theirs = public_key(welcome["fresh"].as_str().unwrap()).unwrap();
            let key = Arc::new(shared(&theirs, &self.fresh).unwrap());
            Ok((
                Sealer::new(Arc::clone(&key), FROM_PHONE),
                Opener::new(key, FROM_COMPUTER),
                welcome,
            ))
        }
    }

    pub fn secret(byte: u8) -> SecretKey {
        [byte; 32].into()
    }

    pub fn welcome_like_the_app(
        me: &Keys,
        greeting: &Greeting,
        name: &str,
        engine: &str,
        fresh: SecretKey,
        nonce: [u8; NONCE],
    ) -> (String, Sealer, Opener) {
        welcome_with(me, greeting, name, engine, fresh, nonce).unwrap()
    }
}

#[cfg(test)]
#[path = "channel_tests.rs"]
mod tests;
