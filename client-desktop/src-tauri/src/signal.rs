//! Pinned-TLS WebSocket signaling connection to `waystoned`.

use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use waystone_proto::signal::{ClientMessage, ServerMessage};

pub struct Signal {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Signal {
    pub async fn connect(endpoint: &str, fingerprint: &str) -> Result<Signal> {
        let expected = parse_fingerprint(fingerprint)?;
        let verifier = Arc::new(PinnedCertificate { expected });
        let tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .context("selecting TLS protocol versions")?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth();

        let url = format!("wss://{endpoint}/ws");
        let (socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            &url,
            None,
            false,
            Some(Connector::Rustls(Arc::new(tls))),
        )
        .await
        .with_context(|| format!("connecting to {url}"))?;
        Ok(Signal { socket })
    }

    pub async fn send(&mut self, message: &ClientMessage) -> Result<()> {
        self.socket
            .send(Message::Text(message.to_json().into()))
            .await
            .context("sending signaling message")
    }

    pub async fn next(&mut self) -> Result<Option<ServerMessage>> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let message = ServerMessage::from_json(&text)
                        .with_context(|| format!("decoding signaling message: {text}"))?;
                    return Ok(Some(message));
                }
                Some(Ok(Message::Ping(payload))) => {
                    let _ = self.socket.send(Message::Pong(payload)).await;
                }
                Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                Some(Ok(Message::Binary(_))) => bail!("unexpected binary signaling frame"),
                Some(Err(error)) => return Err(error).context("reading signaling socket"),
            }
        }
    }
}

fn parse_fingerprint(hex_str: &str) -> Result<[u8; 32]> {
    let clean: String = hex_str.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let bytes = hex::decode(clean).context("decoding TLS fingerprint")?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("TLS fingerprint must be 32 bytes (64 hex chars)"))
}

#[derive(Debug)]
struct PinnedCertificate {
    expected: [u8; 32],
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        let digest = Sha256::digest(end_entity.as_ref());
        if digest.as_slice() == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General(format!(
                "certificate fingerprint mismatch (got {})",
                hex::encode(digest)
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
