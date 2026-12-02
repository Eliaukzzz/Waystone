//! Compact binary multiplexing protocol for TCP port forwarding over the
//! reliable `tunnel` WebRTC data channel.
//!
//! Each frame starts with a 5-byte header:
//!
//! ```text
//! +----------+-------------------+-------------------+
//! | kind: u8 | stream_id: u32 LE | payload (0..N B)  |
//! +----------+-------------------+-------------------+
//! ```
//!
//! Hosts only dial `127.0.0.1:<port>` on behalf of an authenticated controller
//! so port forwarding stays scoped to local services on the target machine.

use thiserror::Error;

/// Recommended maximum payload size per `Data` frame (16 KiB) to stay well
/// below SCTP message size limits while keeping overhead minimal.
pub const MAX_TUNNEL_CHUNK: usize = 16 * 1024;

#[derive(Debug, Error)]
pub enum TunnelError {
    #[error("tunnel frame too short ({0} bytes)")]
    TooShort(usize),
    #[error("invalid tunnel Open length ({0} bytes)")]
    InvalidOpenLength(usize),
    #[error("tunnel target port must be non-zero")]
    ZeroPort,
    #[error("unknown tunnel frame kind {0:#04x}")]
    UnknownKind(u8),
}

mod kind {
    pub const OPEN: u8 = 0x01;
    pub const OPEN_OK: u8 = 0x02;
    pub const OPEN_ERR: u8 = 0x03;
    pub const DATA: u8 = 0x04;
    pub const CLOSE: u8 = 0x05;
}

/// One multiplexed TCP tunnel frame exchanged between controller and host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelFrame {
    /// Controller asks the host to open a TCP connection to `127.0.0.1:<port>`.
    Open { stream_id: u32, port: u16 },
    /// Host confirms the local TCP connection succeeded.
    OpenOk { stream_id: u32 },
    /// Host rejects or failed to open the requested local TCP connection.
    OpenErr { stream_id: u32, message: String },
    /// Bidirectional stream bytes for an open tunnel stream.
    Data { stream_id: u32, data: Vec<u8> },
    /// Graceful or abrupt end of a tunnel stream.
    Close { stream_id: u32 },
}

impl TunnelFrame {
    /// Encodes the frame into bytes ready for a binary WebRTC data channel.
    pub fn encode(&self) -> Vec<u8> {
        match self {
            TunnelFrame::Open { stream_id, port } => {
                let mut out = Vec::with_capacity(7);
                out.push(kind::OPEN);
                out.extend_from_slice(&stream_id.to_le_bytes());
                out.extend_from_slice(&port.to_le_bytes());
                out
            }
            TunnelFrame::OpenOk { stream_id } => {
                let mut out = Vec::with_capacity(5);
                out.push(kind::OPEN_OK);
                out.extend_from_slice(&stream_id.to_le_bytes());
                out
            }
            TunnelFrame::OpenErr { stream_id, message } => {
                let msg = message.as_bytes();
                let mut out = Vec::with_capacity(5 + msg.len());
                out.push(kind::OPEN_ERR);
                out.extend_from_slice(&stream_id.to_le_bytes());
                out.extend_from_slice(msg);
                out
            }
            TunnelFrame::Data { stream_id, data } => {
                let mut out = Vec::with_capacity(5 + data.len());
                out.push(kind::DATA);
                out.extend_from_slice(&stream_id.to_le_bytes());
                out.extend_from_slice(data);
                out
            }
            TunnelFrame::Close { stream_id } => {
                let mut out = Vec::with_capacity(5);
                out.push(kind::CLOSE);
                out.extend_from_slice(&stream_id.to_le_bytes());
                out
            }
        }
    }

    /// Decodes a binary data-channel message back into a [`TunnelFrame`].
    pub fn decode(bytes: &[u8]) -> Result<TunnelFrame, TunnelError> {
        if bytes.len() < 5 {
            return Err(TunnelError::TooShort(bytes.len()));
        }
        let tag = bytes[0];
        let stream_id = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let payload = &bytes[5..];
        match tag {
            kind::OPEN => {
                if payload.len() != 2 {
                    return Err(TunnelError::InvalidOpenLength(payload.len()));
                }
                let port = u16::from_le_bytes([payload[0], payload[1]]);
                if port == 0 {
                    return Err(TunnelError::ZeroPort);
                }
                Ok(TunnelFrame::Open { stream_id, port })
            }
            kind::OPEN_OK => Ok(TunnelFrame::OpenOk { stream_id }),
            kind::OPEN_ERR => {
                let message = String::from_utf8_lossy(payload).into_owned();
                Ok(TunnelFrame::OpenErr { stream_id, message })
            }
            kind::DATA => Ok(TunnelFrame::Data {
                stream_id,
                data: payload.to_vec(),
            }),
            kind::CLOSE => Ok(TunnelFrame::Close { stream_id }),
            other => Err(TunnelError::UnknownKind(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_all_tunnel_frames() {
        let frames = [
            TunnelFrame::Open {
                stream_id: 1,
                port: 22,
            },
            TunnelFrame::OpenOk { stream_id: 1 },
            TunnelFrame::OpenErr {
                stream_id: 2,
                message: "connection refused".into(),
            },
            TunnelFrame::Data {
                stream_id: 1,
                data: b"SSH-2.0-OpenSSH\r\n".to_vec(),
            },
            TunnelFrame::Close { stream_id: 1 },
        ];
        for frame in frames {
            let wire = frame.encode();
            let decoded = TunnelFrame::decode(&wire).unwrap();
            assert_eq!(decoded, frame);
        }
    }

    #[test]
    fn rejects_invalid_tunnel_frames() {
        assert!(TunnelFrame::decode(&[0x01, 0, 0]).is_err());
        assert!(TunnelFrame::decode(&[0x01, 1, 0, 0, 0, 0, 0]).is_err());
        assert!(TunnelFrame::decode(&[0xff, 1, 0, 0, 0]).is_err());
    }
}
