//! Local-only CLI control channel over a private Unix domain socket.
//!
//! No TCP port is opened for administration. When the daemon is running on
//! Unix, it listens on `<data-dir>/control.sock` (mode `0600`) so local CLI
//! commands (`status`, `devices`, `users`, `device revoke`, `user remove`) can
//! inspect live presence/sessions and trigger immediate disconnection of
//! revoked devices.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::hub::{ActiveSession, Presence};

/// Socket filename inside the daemon's data directory.
pub const SOCKET_NAME: &str = "control.sock";

/// Returns the control socket path for `data_dir`.
pub fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SOCKET_NAME)
}

/// Live runtime snapshot returned by a running daemon.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveSnapshot {
    pub connected: HashMap<String, Presence>,
    pub sessions: Vec<ActiveSession>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Status,
    Refresh,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "ok", rename_all = "snake_case")]
enum Response {
    Status(LiveSnapshot),
    Refreshed,
    Error { message: String },
}

#[cfg(unix)]
mod unix_impl {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    use anyhow::{anyhow, Context, Result};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio_util::sync::CancellationToken;
    use tracing::{debug, warn};

    use super::{socket_path, LiveSnapshot, Request, Response};
    use crate::hub::Hub;

    const IO_TIMEOUT: Duration = Duration::from_secs(2);

    /// Binds `<data-dir>/control.sock` (mode `0600`) and serves local CLI requests
    /// until `cancel` is triggered.
    pub fn spawn(data_dir: &Path, hub: Hub, cancel: CancellationToken) -> Result<()> {
        let path = socket_path(data_dir);
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("binding control socket {}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", path.display()))?;

        let cleanup_path = path.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let hub = hub.clone();
                            tokio::spawn(async move {
                                if let Err(error) = handle_client(stream, hub).await {
                                    debug!("control socket client error: {error:#}");
                                }
                            });
                        }
                        Err(error) => {
                            warn!("control socket accept failed: {error}");
                            break;
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&cleanup_path);
        });
        Ok(())
    }

    async fn handle_client(stream: UnixStream, hub: Hub) -> Result<()> {
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        let n = tokio::time::timeout(IO_TIMEOUT, reader.read_line(&mut line))
            .await
            .context("control request timed out")??;
        if n == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str::<Request>(line.trim()) {
            Ok(Request::Status) => {
                let connected = hub
                    .presence()
                    .into_iter()
                    .map(|(id, presence)| (id.as_str().to_string(), presence))
                    .collect();
                Response::Status(LiveSnapshot {
                    connected,
                    sessions: hub.active_sessions(),
                })
            }
            Ok(Request::Refresh) => {
                let result = tokio::task::spawn_blocking(move || hub.refresh_devices())
                    .await
                    .context("refresh task failed")?;
                match result {
                    Ok(()) => Response::Refreshed,
                    Err(error) => Response::Error {
                        message: format!("{error:#}"),
                    },
                }
            }
            Err(error) => Response::Error {
                message: format!("invalid request: {error}"),
            },
        };
        let mut encoded = serde_json::to_string(&response)?;
        encoded.push('\n');
        tokio::time::timeout(IO_TIMEOUT, write_half.write_all(encoded.as_bytes()))
            .await
            .context("control response timed out")??;
        Ok(())
    }

    /// Queries the running daemon for live presence and active sessions.
    ///
    /// Returns `Ok(None)` when the daemon is not running.
    pub fn query_live(data_dir: &Path) -> Result<Option<LiveSnapshot>> {
        match roundtrip(data_dir, &Request::Status)? {
            None => Ok(None),
            Some(Response::Status(snapshot)) => Ok(Some(snapshot)),
            Some(Response::Error { message }) => Err(anyhow!("{message}")),
            Some(Response::Refreshed) => Err(anyhow!("unexpected control response")),
        }
    }

    /// Notifies a running daemon to reload the device pool immediately.
    ///
    /// Returns `Ok(true)` if the daemon acknowledged the refresh, `Ok(false)`
    /// if the daemon is not running.
    pub fn notify_refresh(data_dir: &Path) -> Result<bool> {
        match roundtrip(data_dir, &Request::Refresh)? {
            None => Ok(false),
            Some(Response::Refreshed) => Ok(true),
            Some(Response::Error { message }) => Err(anyhow!("{message}")),
            Some(Response::Status(_)) => Err(anyhow!("unexpected control response")),
        }
    }

    fn roundtrip(data_dir: &Path, request: &Request) -> Result<Option<Response>> {
        use std::io::{BufRead, BufReader as StdBufReader, Write};
        use std::os::unix::net::UnixStream as StdUnixStream;

        let path = socket_path(data_dir);
        let mut stream = match StdUnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("connecting to control socket {}", path.display()));
            }
        };
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let mut encoded = serde_json::to_string(request)?;
        encoded.push('\n');
        stream.write_all(encoded.as_bytes())?;
        stream.flush()?;

        let mut reader = StdBufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line.is_empty() {
            return Ok(None);
        }
        let response: Response = serde_json::from_str(line.trim())?;
        Ok(Some(response))
    }
}

#[cfg(not(unix))]
mod fallback_impl {
    use std::path::Path;

    use anyhow::Result;
    use tokio_util::sync::CancellationToken;

    use super::LiveSnapshot;
    use crate::hub::Hub;

    pub fn spawn(_data_dir: &Path, _hub: Hub, _cancel: CancellationToken) -> Result<()> {
        Ok(())
    }

    pub fn query_live(_data_dir: &Path) -> Result<Option<LiveSnapshot>> {
        Ok(None)
    }

    pub fn notify_refresh(_data_dir: &Path) -> Result<bool> {
        Ok(false)
    }
}

#[cfg(unix)]
pub use unix_impl::{notify_refresh, query_live, spawn};

#[cfg(not(unix))]
pub use fallback_impl::{notify_refresh, query_live, spawn};
