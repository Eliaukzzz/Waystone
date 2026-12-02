//! Persistent configuration, device key, and saved port-forwarding presets for
//! the Waystone desktop controller app.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};

use waystone_proto::device::{DeviceId, DeviceInfo, Platform, Role};
use waystone_proto::identity::{encode_public_key, Challenge, Identity};

/// One saved port-forwarding rule associated with a target host device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedForwardRule {
    pub id: String,
    pub label: String,
    pub local_port: u16,
    pub remote_port: u16,
    #[serde(default = "default_true")]
    pub auto_start: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopConfig {
    pub endpoint: String,
    pub turn: String,
    pub fingerprint: String,
    pub name: String,
    #[serde(default)]
    pub forwards: std::collections::HashMap<String, Vec<SavedForwardRule>>,
}

impl DesktopConfig {
    pub fn load(path: &Path) -> Result<DesktopConfig> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

pub struct DeviceKey {
    signing: SigningKey,
}

impl DeviceKey {
    pub fn load_or_create(path: &Path) -> Result<DeviceKey> {
        if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let bytes = hex::decode(text.trim()).context("decoding device key")?;
            let seed: [u8; 32] = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("device key must be 32 bytes"))?;
            return Ok(DeviceKey {
                signing: SigningKey::from_bytes(&seed),
            });
        }
        let mut seed = [0u8; 32];
        rand::Rng::fill(&mut rand::rng(), &mut seed);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, hex::encode(seed))
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(DeviceKey {
            signing: SigningKey::from_bytes(&seed),
        })
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_public_key(&self.public_key())
    }

    pub fn identity(&self) -> Identity {
        Identity {
            id: self.device_id(),
            public_key: encode_public_key(&self.public_key()),
        }
    }

    pub fn device_info(&self, name: String) -> DeviceInfo {
        DeviceInfo {
            id: self.device_id(),
            name,
            platform: current_platform(),
            role: Role::Controller,
            public_key: encode_public_key(&self.public_key()),
        }
    }

    pub fn sign(&self, challenge: &Challenge) -> String {
        let sig = self.signing.sign(&challenge.signing_payload());
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sig.to_bytes())
    }
}

pub fn current_platform() -> Platform {
    #[cfg(target_os = "macos")]
    {
        Platform::Macos
    }
    #[cfg(target_os = "windows")]
    {
        Platform::Windows
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Platform::Linux
    }
}

pub fn default_device_name() -> String {
    let base = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            #[cfg(target_os = "macos")]
            {
                "Mac".to_string()
            }
            #[cfg(target_os = "windows")]
            {
                "Windows PC".to_string()
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                "Desktop".to_string()
            }
        });
    format!("{base} (Desktop)")
}

pub fn state_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Library")
            .join("Application Support")
            .join("WaystoneDesktop")
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("WaystoneDesktop")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".config").join("waystone-desktop")
    }
}
