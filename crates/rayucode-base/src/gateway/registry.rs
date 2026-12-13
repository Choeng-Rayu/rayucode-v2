use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::storage;
use rayucode_gateway_types::{PairedDevice, PairingCode};

// ---------------------------------------------------------------------------
// Device registry (persisted to ~/.rayu/devices.json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DeviceRegistry {
    pub devices: Vec<PairedDevice>,
    #[serde(default)]
    pub pending_codes: Vec<PairingCode>,
}

/// Constant-time byte slice equality for pairing codes and token hashes.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = (a.len() ^ b.len()) as u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_unexpired(expires_at: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(expires_at)
        .map(|dt| dt.with_timezone(&chrono::Utc) > now)
        .unwrap_or(false)
}

impl DeviceRegistry {
    /// Load from ~/.rayu/devices.json
    pub fn load() -> Self {
        let path = match storage::rayu_dir() {
            Ok(d) => d.join("devices.json"),
            Err(_) => return Self::default(),
        };
        if !path.exists() {
            return Self::default();
        }
        match std::fs::read_to_string(&path) {
            Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Save atomically with owner-only permissions (0600 on Unix) because this
    /// file contains active pairing codes and paired device token hashes.
    pub fn save(&self) -> Result<()> {
        let path = storage::rayu_dir()?.join("devices.json");
        let contents = serde_json::to_string_pretty(self)?;
        storage::write_text_secret(&path, &contents)
    }

    /// Generate a 6-digit pairing code, valid for 5 minutes
    pub fn generate_pairing_code(&mut self) -> String {
        use rand::Rng;
        let code: String = format!("{:06}", rand::rng().random_range(0..1_000_000u32));
        let now = chrono::Utc::now();
        let expires = now + chrono::Duration::minutes(5);

        // Clean up expired codes
        self.pending_codes
            .retain(|c| is_unexpired(&c.expires_at, now));

        self.pending_codes.push(PairingCode {
            code: code.clone(),
            created_at: now.to_rfc3339(),
            expires_at: expires.to_rfc3339(),
        });

        let _ = self.save();
        code
    }

    /// Validate a pairing code and consume it. Returns true if valid.
    pub fn validate_code(&mut self, code: &str) -> bool {
        let now = chrono::Utc::now();
        self.pending_codes
            .retain(|c| is_unexpired(&c.expires_at, now));
        let mut matched_idx = None;
        for (idx, pending) in self.pending_codes.iter().enumerate() {
            if ct_eq(pending.code.as_bytes(), code.as_bytes()) && matched_idx.is_none() {
                matched_idx = Some(idx);
            }
        }
        if let Some(idx) = matched_idx {
            self.pending_codes.remove(idx);
            let _ = self.save();
            true
        } else {
            false
        }
    }

    /// Register a new paired device. Returns the auth token.
    pub fn pair_device(
        &mut self,
        device_id: String,
        device_name: String,
        apns_token: Option<String>,
    ) -> String {
        use rand::Rng;
        // Generate a random auth token
        let token_bytes: [u8; 32] = rand::rng().random();
        let token = hex::encode(token_bytes);

        // Store hash of token, not the token itself
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let token_hash = format!("sha256:{}", hex::encode(hasher.finalize()));

        let now = chrono::Utc::now().to_rfc3339();

        // Remove existing device with same ID (re-pairing)
        self.devices.retain(|d| d.id != device_id);

        self.devices.push(PairedDevice {
            id: device_id,
            name: device_name,
            apns_token,
            token_hash,
            paired_at: now.clone(),
            last_seen: now,
        });

        let _ = self.save();
        token
    }

    /// Validate an auth token. Returns the device if valid.
    pub fn validate_token(&self, token: &str) -> Option<&PairedDevice> {
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let token_hash = format!("sha256:{}", hex::encode(hasher.finalize()));

        let mut matched = None;
        for device in &self.devices {
            if ct_eq(device.token_hash.as_bytes(), token_hash.as_bytes()) && matched.is_none() {
                matched = Some(device);
            }
        }
        matched
    }

    /// Update last_seen for a device
    pub fn touch_device(&mut self, token: &str) {
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let token_hash = format!("sha256:{}", hex::encode(hasher.finalize()));
        let now = chrono::Utc::now().to_rfc3339();

        let mut matched_idx = None;
        for (idx, device) in self.devices.iter().enumerate() {
            if ct_eq(device.token_hash.as_bytes(), token_hash.as_bytes()) && matched_idx.is_none() {
                matched_idx = Some(idx);
            }
        }
        if let Some(idx) = matched_idx {
            self.devices[idx].last_seen = now;
            let _ = self.save();
        }
    }
}
