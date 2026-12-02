//! Pairing credentials: token issuance, the pairing URI, and terminal QR rendering.

use std::time::Duration;

use anyhow::Result;

use waystone_proto::device::Role;
use waystone_proto::pairing::PairingUri;

use crate::store::{Store, INVITE_TOKEN_TTL, PAIRING_TOKEN_TTL};

/// Parameters for minting a pairing or invite URI.
#[derive(Debug, Clone, Copy)]
pub struct MintRequest<'a> {
    pub endpoint: &'a str,
    pub turn: &'a str,
    pub fingerprint: &'a str,
    pub tenant: &'a str,
    /// `Some(role)` locks the enrolled device's role; `None` mints a shareable
    /// invite token that accepts each device's declared role.
    pub role: Option<Role>,
    pub max_uses: u32,
    pub ttl: Option<Duration>,
}

/// Creates a pairing or invite URI for a device (or user) that is about to enroll.
pub fn create(store: &Store, req: MintRequest<'_>) -> Result<PairingUri> {
    let ttl = req.ttl.unwrap_or_else(|| default_ttl(req.role));
    let token = store.create_pairing_token(req.tenant, req.role, req.max_uses, ttl)?;
    Ok(PairingUri {
        endpoint: req.endpoint.to_string(),
        turn: req.turn.to_string(),
        fingerprint: req.fingerprint.to_string(),
        token: token.token,
    })
}

/// Default TTL when the caller does not pass `--ttl`.
///
/// Honors `WAYSTONE_PAIR_TTL` (seconds) when set for development scripts.
fn default_ttl(role: Option<Role>) -> Duration {
    let fallback = match role {
        Some(_) => PAIRING_TOKEN_TTL,
        None => INVITE_TOKEN_TTL,
    };
    match std::env::var("WAYSTONE_PAIR_TTL") {
        Ok(value) => value
            .trim()
            .parse::<u64>()
            .map(Duration::from_secs)
            .unwrap_or(fallback),
        Err(_) => fallback,
    }
}

/// Renders a pairing URI as a compact UTF-8 QR code for terminal output.
pub fn qr_terminal(uri: &str) -> Result<String> {
    use qrcode::render::unicode;
    use qrcode::QrCode;

    let code = QrCode::new(uri.as_bytes())?;
    Ok(code
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ConsumedToken, DEFAULT_TENANT};

    fn store() -> Store {
        let store = Store::open(":memory:").unwrap();
        store.ensure_instance("server", &"f".repeat(64)).unwrap();
        store
    }

    #[test]
    fn creates_a_parsable_uri() {
        let store = store();
        let fp = "a".repeat(64);
        let uri = create(
            &store,
            MintRequest {
                endpoint: "192.168.1.10:8443",
                turn: "192.168.1.10:3478",
                fingerprint: &fp,
                tenant: DEFAULT_TENANT,
                role: Some(Role::Controller),
                max_uses: 1,
                ttl: None,
            },
        )
        .unwrap();

        let text = uri.to_uri();
        assert!(text.starts_with("waystone://pair?"));
        let parsed: PairingUri = text.parse().unwrap();
        assert_eq!(parsed, uri);
        assert!(parsed.fingerprint_is_well_formed());

        // The token in the URI is the one stored and is immediately usable.
        assert_eq!(
            store.consume_pairing_token(&parsed.token).unwrap(),
            Some(ConsumedToken {
                tenant: DEFAULT_TENANT.into(),
                role: Some(Role::Controller),
            })
        );
    }

    #[test]
    fn renders_terminal_qr() {
        let qr = qr_terminal("waystone://pair?ep=a:1&turn=a:2&fp=00&tk=0123456789abcdef").unwrap();
        assert!(!qr.is_empty());
        assert!(qr.contains('\n'));
    }
}
