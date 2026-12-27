//! What `RuntimeCommand::Phone` answers, whatever it was asked to do.

use serde::{Deserialize, Serialize};

/// The phones of this computer. A page asks for it once a second while it is
/// open.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhoneStatus {
    /// Phones can connect. Off by default, and then there is no open port.
    #[serde(default)]
    pub on: bool,
    /// What the computer is called on the phone.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub port: u16,
    /// Where phones can reach the computer, the best first.
    #[serde(default)]
    pub addresses: Vec<String>,
    /// What a new phone has to scan. It works once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<PhoneCode>,
    /// A new phone that waits for a yes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asking: Option<PhoneAsking>,
    #[serde(default)]
    pub phones: Vec<PairedPhone>,
    /// Why phones cannot connect, as a sentence for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhoneCode {
    /// The content of the QR code.
    pub link: String,
    pub expires_at_ms: u64,
}

impl std::fmt::Debug for PhoneCode {
    /// Whoever has the link can ask to be let in. It does not belong in a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhoneCode")
            .field("link", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhoneAsking {
    pub name: String,
    /// The phone shows the same number. `confirm` needs it.
    pub number: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairedPhone {
    /// Its public key. `may` and `remove` need it.
    pub key: String,
    pub name: String,
    /// The highest permission mode it can choose: `plan`, `default`,
    /// `accept_edits` or `full_manage`.
    pub may: String,
    pub added_ms: u64,
    pub seen_ms: u64,
    pub online: bool,
}
