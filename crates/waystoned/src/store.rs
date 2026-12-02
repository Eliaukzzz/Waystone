//! Persistent state of a Waystone instance.
//!
//! Everything the server must remember lives in a single SQLite file next to the
//! TLS material: the instance identity, the pinned certificate fingerprint,
//! isolated tenants (users), each tenant's device pool, and pairing/invite
//! tokens.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use waystone_proto::device::{DeviceId, DeviceInfo, Platform, Role};
use waystone_proto::identity::Identity;

/// Default tenant used when an operator does not specify `--user`.
pub const DEFAULT_TENANT: &str = "default";

/// Default lifetime of a single-use, role-locked pairing token (`waystoned pair`).
pub const PAIRING_TOKEN_TTL: Duration = Duration::from_secs(600);

/// Default lifetime of a shareable multi-use invite token (`waystoned invite`).
pub const INVITE_TOKEN_TTL: Duration = Duration::from_secs(24 * 3600);

/// Default enrollment budget for a shareable invite link.
pub const DEFAULT_INVITE_USES: u32 = 5;

/// Maximum length of a tenant identifier.
const MAX_TENANT_LEN: usize = 32;

/// Validates and normalizes a tenant (user) name.
///
/// Names are lowercased and restricted to `[a-z0-9][a-z0-9_-]{0,31}` so they
/// are safe in CLI tables, logs, and scripts.
pub fn normalize_tenant(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() {
        bail!("user name cannot be empty");
    }
    if name.len() > MAX_TENANT_LEN {
        bail!("user name must be at most {MAX_TENANT_LEN} characters");
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        bail!("user name must start with a letter or digit");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        bail!("user name may only contain letters, digits, '-' and '_'");
    }
    Ok(name)
}

/// Summary of one tenant (user) in the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTenant {
    pub name: String,
    pub created_at: u64,
    pub device_count: usize,
    pub active_token_count: usize,
}

/// A device that belongs to a tenant's private pool.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredDevice {
    pub tenant: String,
    pub info: DeviceInfo,
    pub created_at: u64,
    pub last_seen_at: Option<u64>,
}

/// An enrollment token: either a single-use role-locked pairing token or a
/// multi-use shareable invite token (`role = None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredToken {
    pub token: String,
    pub tenant: String,
    pub role: Option<Role>,
    pub max_uses: u32,
    pub uses: u32,
    pub expires_at: u64,
    pub used_at: Option<u64>,
}

impl StoredToken {
    pub fn remaining_uses(&self) -> u32 {
        self.max_uses.saturating_sub(self.uses)
    }
}

/// Outcome of atomically consuming one use of a pairing/invite token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedToken {
    pub tenant: String,
    /// `Some(role)` forces the enrolled device's role; `None` accepts the role
    /// declared by the device (`Host` for `waystone-host`, `Controller` for
    /// mobile apps).
    pub role: Option<Role>,
}

/// Outcome of revoking a device or token by exact ID or unique prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeResult {
    Removed(String),
    NotFound,
    Ambiguous(Vec<String>),
}

/// Handle to the instance database.
///
/// The connection is behind a mutex because `rusqlite` connections are not `Sync`;
/// statements are short so the lock is never held across an await point.
pub struct Store {
    connection: Mutex<Connection>,
}

impl Store {
    /// Opens (or creates) the database at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let connection =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // Write ahead logging keeps the daemon responsive while a phone syncs.
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        // Several short lived connections may race during startup and tests; a
        // busy timeout turns a transient lock into a short wait instead of an
        // error.
        connection.busy_timeout(Duration::from_secs(5))?;
        let store = Store {
            connection: Mutex::new(connection),
        };
        store.migrate()?;
        Ok(store)
    }

    /// Default database path under `data_dir`.
    pub fn default_path(data_dir: impl AsRef<Path>) -> PathBuf {
        data_dir.as_ref().join("waystone.sqlite3")
    }

    /// Locks the connection for one short statement.
    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS instance (
                id               INTEGER PRIMARY KEY CHECK (id = 1),
                server_id        TEXT NOT NULL,
                fingerprint      TEXT NOT NULL,
                admin_token_hash TEXT,
                created_at       INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tenants (
                name       TEXT PRIMARY KEY,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS devices (
                id           TEXT PRIMARY KEY,
                tenant       TEXT NOT NULL DEFAULT 'default',
                name         TEXT NOT NULL,
                platform     TEXT NOT NULL,
                role         TEXT NOT NULL,
                public_key   TEXT NOT NULL,
                created_at   INTEGER NOT NULL,
                last_seen_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS pairing_tokens (
                token      TEXT PRIMARY KEY,
                tenant     TEXT NOT NULL DEFAULT 'default',
                role       TEXT,
                max_uses   INTEGER NOT NULL DEFAULT 1,
                uses       INTEGER NOT NULL DEFAULT 0,
                expires_at INTEGER NOT NULL,
                used_at    INTEGER
            );

            CREATE TABLE IF NOT EXISTS settings (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )?;

        // Online migration for pre-multi-tenant databases.
        if !has_column(&conn, "devices", "tenant")? {
            conn.execute(
                "ALTER TABLE devices ADD COLUMN tenant TEXT NOT NULL DEFAULT 'default'",
                [],
            )?;
        }

        if !has_column(&conn, "pairing_tokens", "tenant")?
            || !has_column(&conn, "pairing_tokens", "max_uses")?
        {
            // Rebuild pairing_tokens so `role` can be NULL (shareable invite)
            // and `tenant` / `max_uses` / `uses` are present.
            conn.execute_batch(
                r#"
                BEGIN IMMEDIATE;
                CREATE TABLE pairing_tokens_v2 (
                    token      TEXT PRIMARY KEY,
                    tenant     TEXT NOT NULL DEFAULT 'default',
                    role       TEXT,
                    max_uses   INTEGER NOT NULL DEFAULT 1,
                    uses       INTEGER NOT NULL DEFAULT 0,
                    expires_at INTEGER NOT NULL,
                    used_at    INTEGER
                );
                INSERT INTO pairing_tokens_v2 (token, tenant, role, max_uses, uses, expires_at, used_at)
                SELECT token, 'default', role, 1, CASE WHEN used_at IS NULL THEN 0 ELSE 1 END, expires_at, used_at
                FROM pairing_tokens;
                DROP TABLE pairing_tokens;
                ALTER TABLE pairing_tokens_v2 RENAME TO pairing_tokens;
                COMMIT;
                "#,
            )?;
        }

        // Backfill tenant rows for any pre-existing devices or tokens.
        let now = unix_now() as i64;
        conn.execute(
            "INSERT OR IGNORE INTO tenants (name, created_at)
             SELECT DISTINCT tenant, ?1 FROM devices",
            params![now],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO tenants (name, created_at)
             SELECT DISTINCT tenant, ?1 FROM pairing_tokens",
            params![now],
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_devices_tenant ON devices(tenant);
             CREATE INDEX IF NOT EXISTS idx_tokens_tenant ON pairing_tokens(tenant);",
        )?;
        Ok(())
    }

    /// SQLite's `PRAGMA data_version`, which changes whenever another process
    /// writes to the database.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .lock()
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    /// Creates the instance row on first boot and returns the stored values.
    pub fn ensure_instance(&self, server_id: &str, fingerprint: &str) -> Result<()> {
        let now = unix_now();
        self.lock().execute(
            "INSERT OR IGNORE INTO instance (id, server_id, fingerprint, created_at)
             VALUES (1, ?1, ?2, ?3)",
            params![server_id, fingerprint, now],
        )?;
        // A certificate reissue keeps the instance id but must update the pin.
        self.lock().execute(
            "UPDATE instance SET fingerprint = ?1 WHERE id = 1",
            params![fingerprint],
        )?;
        Ok(())
    }

    /// The instance id used inside challenge signatures.
    pub fn server_id(&self) -> Result<String> {
        self.lock()
            .query_row("SELECT server_id FROM instance WHERE id = 1", [], |row| {
                row.get::<_, String>(0)
            })
            .context("instance row is missing")
    }

    /// The pinned certificate fingerprint.
    pub fn fingerprint(&self) -> Result<String> {
        self.lock()
            .query_row("SELECT fingerprint FROM instance WHERE id = 1", [], |row| {
                row.get::<_, String>(0)
            })
            .context("instance row is missing")
    }

    /// Stores a small piece of daemon configuration.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Reads a value written by [`Store::set_setting`].
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    // ================================ tenants ================================

    /// Creates `name` if it does not exist yet and returns its normalized form.
    pub fn ensure_tenant(&self, name: &str) -> Result<String> {
        let normalized = normalize_tenant(name)?;
        self.lock().execute(
            "INSERT OR IGNORE INTO tenants (name, created_at) VALUES (?1, ?2)",
            params![normalized, unix_now() as i64],
        )?;
        Ok(normalized)
    }

    /// Lists every tenant along with its device and active-token counts.
    pub fn tenants(&self) -> Result<Vec<StoredTenant>> {
        let now = unix_now() as i64;
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT t.name, t.created_at,
                    (SELECT COUNT(*) FROM devices d WHERE d.tenant = t.name) AS device_count,
                    (SELECT COUNT(*) FROM pairing_tokens p
                     WHERE p.tenant = t.name AND p.uses < p.max_uses AND p.expires_at > ?1) AS token_count
             FROM tenants t
             ORDER BY t.created_at, t.name",
        )?;
        let rows = stmt.query_map(params![now], |row| {
            Ok(StoredTenant {
                name: row.get(0)?,
                created_at: row.get::<_, i64>(1)? as u64,
                device_count: row.get::<_, i64>(2)? as usize,
                active_token_count: row.get::<_, i64>(3)? as usize,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Removes a tenant together with all of its devices and tokens.
    ///
    /// Returns `true` if the tenant (or any device/token belonging to it) existed.
    pub fn remove_tenant(&self, name: &str) -> Result<bool> {
        let normalized = normalize_tenant(name)?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let tokens = tx.execute(
            "DELETE FROM pairing_tokens WHERE tenant = ?1",
            params![normalized],
        )?;
        let devices = tx.execute("DELETE FROM devices WHERE tenant = ?1", params![normalized])?;
        let tenants = tx.execute("DELETE FROM tenants WHERE name = ?1", params![normalized])?;
        tx.commit()?;
        Ok(tenants > 0 || devices > 0 || tokens > 0)
    }

    // ================================ tokens ================================

    /// Creates a pairing or invite token for `tenant`.
    ///
    /// `role = Some(role)` issues a role-locked token; `role = None` issues a
    /// shareable invite token that accepts each device's declared role.
    pub fn create_pairing_token(
        &self,
        tenant: &str,
        role: Option<Role>,
        max_uses: u32,
        ttl: Duration,
    ) -> Result<StoredToken> {
        if max_uses == 0 {
            bail!("max uses must be at least 1");
        }
        let tenant = self.ensure_tenant(tenant)?;
        // 128 bits of entropy, hex encoded, is what the pairing URI carries.
        let mut raw = [0u8; 16];
        rand::Rng::fill(&mut rand::rng(), &mut raw);
        let token = hex::encode(raw);
        let expires_at = unix_now() + ttl.as_secs();
        let role_str = role.map(|value| value.to_string());
        self.lock().execute(
            "INSERT INTO pairing_tokens (token, tenant, role, max_uses, uses, expires_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5)",
            params![token, tenant, role_str, max_uses as i64, expires_at as i64],
        )?;
        Ok(StoredToken {
            token,
            tenant,
            role,
            max_uses,
            uses: 0,
            expires_at,
            used_at: None,
        })
    }

    /// Validates and atomically consumes one use of a pairing or invite token.
    ///
    /// Returns the token's tenant and optional locked role, or `None` when the
    /// token is unknown, expired, or has no remaining uses. Validation and
    /// consumption happen in a single SQL statement so concurrent devices cannot
    /// oversubscribe `max_uses`, even across separate connections.
    pub fn consume_pairing_token(&self, token: &str) -> Result<Option<ConsumedToken>> {
        let now = unix_now() as i64;
        let row: Option<(String, Option<String>)> = self
            .lock()
            .query_row(
                "UPDATE pairing_tokens
                 SET uses = uses + 1,
                     used_at = CASE WHEN uses + 1 >= max_uses THEN ?1 ELSE used_at END
                 WHERE token = ?2 AND uses < max_uses AND expires_at > ?1
                 RETURNING tenant, role",
                params![now, token],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(tenant, role)| ConsumedToken {
            tenant,
            role: role.and_then(|value| value.parse().ok()),
        }))
    }

    /// Lists unexpired tokens that still have remaining uses.
    pub fn active_tokens(&self, tenant: Option<&str>) -> Result<Vec<StoredToken>> {
        let tenant = tenant.map(normalize_tenant).transpose()?;
        let now = unix_now() as i64;
        let conn = self.lock();
        let mut tokens = Vec::new();
        if let Some(tenant) = tenant {
            let mut stmt = conn.prepare(
                "SELECT token, tenant, role, max_uses, uses, expires_at, used_at
                 FROM pairing_tokens
                 WHERE tenant = ?1 AND uses < max_uses AND expires_at > ?2
                 ORDER BY expires_at, token",
            )?;
            let rows = stmt.query_map(params![tenant, now], map_token)?;
            for row in rows {
                tokens.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT token, tenant, role, max_uses, uses, expires_at, used_at
                 FROM pairing_tokens
                 WHERE uses < max_uses AND expires_at > ?1
                 ORDER BY tenant, expires_at, token",
            )?;
            let rows = stmt.query_map(params![now], map_token)?;
            for row in rows {
                tokens.push(row?);
            }
        }
        Ok(tokens)
    }

    /// Revokes a token matching `prefix` (exact or unique prefix).
    pub fn revoke_token_by_prefix(&self, prefix: &str) -> Result<RevokeResult> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Ok(RevokeResult::NotFound);
        }
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT token FROM pairing_tokens WHERE token LIKE ?1 ORDER BY token")?;
        let pattern = format!("{prefix}%");
        let matches: Vec<String> = stmt
            .query_map(params![pattern], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        match matches.as_slice() {
            [] => Ok(RevokeResult::NotFound),
            [only] => {
                conn.execute("DELETE FROM pairing_tokens WHERE token = ?1", params![only])?;
                Ok(RevokeResult::Removed(only.clone()))
            }
            _ => Ok(RevokeResult::Ambiguous(matches)),
        }
    }

    /// Prunes expired or exhausted pairing tokens; called on a timer.
    pub fn prune_tokens(&self) -> Result<usize> {
        let now = unix_now() as i64;
        let removed = self.lock().execute(
            "DELETE FROM pairing_tokens WHERE expires_at <= ?1 OR uses >= max_uses",
            params![now],
        )?;
        Ok(removed)
    }

    // ================================ devices ================================

    /// Inserts or refreshes a device inside `tenant`.
    pub fn upsert_device(&self, tenant: &str, info: &DeviceInfo) -> Result<()> {
        let tenant = self.ensure_tenant(tenant)?;
        let now = unix_now();
        self.lock().execute(
            "INSERT INTO devices (id, tenant, name, platform, role, public_key, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(id) DO UPDATE SET
                tenant = excluded.tenant,
                name = excluded.name,
                platform = excluded.platform,
                role = excluded.role,
                public_key = excluded.public_key,
                last_seen_at = excluded.last_seen_at",
            params![
                info.id.as_str(),
                tenant,
                info.name,
                info.platform.to_string(),
                info.role.to_string(),
                info.public_key,
                now as i64
            ],
        )?;
        Ok(())
    }

    /// Records that a device just connected.
    pub fn touch_device(&self, id: &DeviceId) -> Result<()> {
        self.lock().execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2",
            params![unix_now() as i64, id.as_str()],
        )?;
        Ok(())
    }

    /// Looks up one device.
    pub fn device(&self, id: &DeviceId) -> Result<Option<StoredDevice>> {
        let row = self
            .lock()
            .query_row(
                "SELECT id, tenant, name, platform, role, public_key, created_at, last_seen_at
                 FROM devices WHERE id = ?1",
                params![id.as_str()],
                map_device,
            )
            .optional()?;
        Ok(row)
    }

    /// Every device across all tenants.
    pub fn devices(&self) -> Result<Vec<StoredDevice>> {
        let connection = self.lock();
        let mut statement = connection.prepare(
            "SELECT id, tenant, name, platform, role, public_key, created_at, last_seen_at
             FROM devices ORDER BY tenant, created_at",
        )?;
        let rows = statement.query_map([], map_device)?;
        let mut devices = Vec::new();
        for row in rows {
            devices.push(row?);
        }
        Ok(devices)
    }

    /// Every device belonging to `tenant`.
    pub fn devices_for_tenant(&self, tenant: &str) -> Result<Vec<StoredDevice>> {
        let tenant = normalize_tenant(tenant)?;
        let connection = self.lock();
        let mut statement = connection.prepare(
            "SELECT id, tenant, name, platform, role, public_key, created_at, last_seen_at
             FROM devices WHERE tenant = ?1 ORDER BY created_at",
        )?;
        let rows = statement.query_map(params![tenant], map_device)?;
        let mut devices = Vec::new();
        for row in rows {
            devices.push(row?);
        }
        Ok(devices)
    }

    /// Removes a device from the pool by exact ID.
    pub fn remove_device(&self, id: &DeviceId) -> Result<bool> {
        let affected = self
            .lock()
            .execute("DELETE FROM devices WHERE id = ?1", params![id.as_str()])?;
        Ok(affected > 0)
    }

    /// Removes a device matching `prefix` (exact ID or unique prefix).
    pub fn remove_device_by_prefix(&self, prefix: &str) -> Result<RevokeResult> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Ok(RevokeResult::NotFound);
        }
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT id FROM devices WHERE id LIKE ?1 ORDER BY id")?;
        let pattern = format!("{prefix}%");
        let matches: Vec<String> = stmt
            .query_map(params![pattern], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        match matches.as_slice() {
            [] => Ok(RevokeResult::NotFound),
            [only] => {
                conn.execute("DELETE FROM devices WHERE id = ?1", params![only])?;
                Ok(RevokeResult::Removed(only.clone()))
            }
            _ => Ok(RevokeResult::Ambiguous(matches)),
        }
    }

    /// The identity of a device, ready for challenge verification.
    pub fn identity(&self, id: &DeviceId) -> Result<Option<Identity>> {
        Ok(self.device(id)?.map(|device| Identity {
            id: device.info.id.clone(),
            public_key: device.info.public_key.clone(),
        }))
    }

    /// Total number of paired devices across all tenants.
    pub fn device_count(&self) -> Result<i64> {
        Ok(self
            .lock()
            .query_row("SELECT COUNT(*) FROM devices", [], |row| row.get(0))?)
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn map_device(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredDevice> {
    let platform: String = row.get(3)?;
    let role: String = row.get(4)?;
    let created_at: i64 = row.get(6)?;
    let last_seen_at: Option<i64> = row.get(7)?;
    Ok(StoredDevice {
        tenant: row.get(1)?,
        info: DeviceInfo {
            id: DeviceId::new(row.get::<_, String>(0)?),
            name: row.get(2)?,
            platform: platform.parse().unwrap_or(Platform::Other),
            role: role.parse().unwrap_or(Role::Controller),
            public_key: row.get(5)?,
        },
        created_at: created_at as u64,
        last_seen_at: last_seen_at.map(|value| value as u64),
    })
}

fn map_token(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredToken> {
    let role: Option<String> = row.get(2)?;
    let max_uses: i64 = row.get(3)?;
    let uses: i64 = row.get(4)?;
    let expires_at: i64 = row.get(5)?;
    let used_at: Option<i64> = row.get(6)?;
    Ok(StoredToken {
        token: row.get(0)?,
        tenant: row.get(1)?,
        role: role.and_then(|value| value.parse().ok()),
        max_uses: max_uses.max(0) as u32,
        uses: uses.max(0) as u32,
        expires_at: expires_at.max(0) as u64,
        used_at: used_at.map(|value| value as u64),
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, role: Role) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new(format!("id-{name}")),
            name: name.to_string(),
            platform: Platform::Macos,
            role,
            public_key: waystone_proto::identity::encode_public_key(&[3u8; 32]),
        }
    }

    fn store() -> Store {
        Store::open(":memory:").expect("in memory store")
    }

    #[test]
    fn tenant_name_validation() {
        assert_eq!(normalize_tenant("Alice").unwrap(), "alice");
        assert_eq!(normalize_tenant(" bob_01-pc ").unwrap(), "bob_01-pc");
        assert!(normalize_tenant("").is_err());
        assert!(normalize_tenant("-bad").is_err());
        assert!(normalize_tenant("bad space").is_err());
        assert!(normalize_tenant("a/b").is_err());
        assert!(normalize_tenant(&"a".repeat(33)).is_err());
    }

    #[test]
    fn instance_identity_is_created_once() {
        let store = store();
        store.ensure_instance("server-a", &"a".repeat(64)).unwrap();
        assert_eq!(store.server_id().unwrap(), "server-a");

        // Reissuing the certificate updates only the fingerprint.
        store.ensure_instance("server-a", &"b".repeat(64)).unwrap();
        assert_eq!(store.server_id().unwrap(), "server-a");
        assert_eq!(store.fingerprint().unwrap(), "b".repeat(64));
    }

    #[test]
    fn settings_roundtrip() {
        let store = store();
        assert_eq!(store.setting("endpoint").unwrap(), None);
        store.set_setting("endpoint", "a:1").unwrap();
        store.set_setting("endpoint", "b:2").unwrap();
        assert_eq!(store.setting("endpoint").unwrap().as_deref(), Some("b:2"));
    }

    #[test]
    fn pairing_token_is_single_use_under_concurrency() {
        // Separate connections to one file, like the daemon and the CLI
        // subcommands, so the database itself has to arbitrate.
        let dir = std::env::temp_dir().join(format!("waystone-race-{}", rand::random::<u64>()));
        let path = Store::default_path(&dir);
        let token = Store::open(&path)
            .unwrap()
            .create_pairing_token(DEFAULT_TENANT, Some(Role::Host), 1, Duration::from_secs(60))
            .unwrap()
            .token;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let winners: usize = (0..8)
            .map(|_| {
                let store = Store::open(&path).unwrap();
                let token = token.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    store.consume_pairing_token(&token).unwrap().is_some()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap() as usize)
            .sum();
        assert_eq!(winners, 1, "exactly one consumer may win the token");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn invite_token_honors_max_uses_under_concurrency() {
        let dir =
            std::env::temp_dir().join(format!("waystone-invite-race-{}", rand::random::<u64>()));
        let path = Store::default_path(&dir);
        let token = Store::open(&path)
            .unwrap()
            .create_pairing_token("bob", None, 3, Duration::from_secs(60))
            .unwrap()
            .token;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let winners: Vec<ConsumedToken> = (0..8)
            .map(|_| {
                let store = Store::open(&path).unwrap();
                let token = token.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    store.consume_pairing_token(&token).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(winners.len(), 3, "exactly max_uses consumers may win");
        assert!(winners
            .iter()
            .all(|consumed| consumed.tenant == "bob" && consumed.role.is_none()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pairing_token_is_single_use() {
        let store = store();
        let token = store
            .create_pairing_token("alice", Some(Role::Controller), 1, Duration::from_secs(60))
            .unwrap();
        assert_eq!(token.token.len(), 32);
        assert_eq!(
            store.consume_pairing_token(&token.token).unwrap(),
            Some(ConsumedToken {
                tenant: "alice".into(),
                role: Some(Role::Controller),
            })
        );
        // Second use is rejected.
        assert_eq!(store.consume_pairing_token(&token.token).unwrap(), None);
    }

    #[test]
    fn expired_token_is_rejected() {
        let store = store();
        let token = store
            .create_pairing_token(DEFAULT_TENANT, Some(Role::Host), 1, Duration::from_secs(0))
            .unwrap();
        assert_eq!(store.consume_pairing_token(&token.token).unwrap(), None);
    }

    #[test]
    fn devices_and_tenants_roundtrip() {
        let store = store();
        store
            .upsert_device("alice", &device("mac", Role::Host))
            .unwrap();
        store
            .upsert_device("alice", &device("phone", Role::Controller))
            .unwrap();
        store
            .upsert_device("bob", &device("pc", Role::Host))
            .unwrap();
        assert_eq!(store.device_count().unwrap(), 3);
        assert_eq!(store.devices_for_tenant("alice").unwrap().len(), 2);
        assert_eq!(store.devices_for_tenant("bob").unwrap().len(), 1);

        let tenants = store.tenants().unwrap();
        assert_eq!(tenants.len(), 2);
        assert_eq!(tenants[0].name, "alice");
        assert_eq!(tenants[0].device_count, 2);

        // Upsert refreshes the name without duplicating the row.
        let mut renamed = device("mac", Role::Host);
        renamed.name = "Mac Studio".into();
        store.upsert_device("alice", &renamed).unwrap();
        assert_eq!(store.device_count().unwrap(), 3);
        assert_eq!(
            store
                .device(&DeviceId::new("id-mac"))
                .unwrap()
                .unwrap()
                .info
                .name,
            "Mac Studio"
        );

        // Removing a tenant deletes all of its devices and tokens.
        store
            .create_pairing_token("alice", None, 5, Duration::from_secs(60))
            .unwrap();
        assert!(store.remove_tenant("alice").unwrap());
        assert!(!store.remove_tenant("alice").unwrap());
        assert_eq!(store.devices_for_tenant("alice").unwrap().len(), 0);
        assert_eq!(store.active_tokens(Some("alice")).unwrap().len(), 0);
        assert_eq!(store.devices_for_tenant("bob").unwrap().len(), 1);
    }

    #[test]
    fn migrates_legacy_single_tenant_database() {
        let dir = std::env::temp_dir().join(format!("waystone-legacy-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = Store::default_path(&dir);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE instance (
                    id               INTEGER PRIMARY KEY CHECK (id = 1),
                    server_id        TEXT NOT NULL,
                    fingerprint      TEXT NOT NULL,
                    admin_token_hash TEXT,
                    created_at       INTEGER NOT NULL
                );
                CREATE TABLE devices (
                    id           TEXT PRIMARY KEY,
                    name         TEXT NOT NULL,
                    platform     TEXT NOT NULL,
                    role         TEXT NOT NULL,
                    public_key   TEXT NOT NULL,
                    created_at   INTEGER NOT NULL,
                    last_seen_at INTEGER
                );
                CREATE TABLE pairing_tokens (
                    token      TEXT PRIMARY KEY,
                    role       TEXT NOT NULL,
                    expires_at INTEGER NOT NULL,
                    used_at    INTEGER
                );
                INSERT INTO devices (id, name, platform, role, public_key, created_at)
                VALUES ('legacy-host', 'Old PC', 'windows', 'host', 'pk', 100);
                INSERT INTO pairing_tokens (token, role, expires_at, used_at)
                VALUES ('0123456789abcdef0123456789abcdef', 'controller', 9999999999, NULL);
                "#,
            )
            .unwrap();
        }

        let store = Store::open(&path).unwrap();
        let legacy = store
            .device(&DeviceId::new("legacy-host"))
            .unwrap()
            .unwrap();
        assert_eq!(legacy.tenant, DEFAULT_TENANT);
        assert_eq!(
            store
                .consume_pairing_token("0123456789abcdef0123456789abcdef")
                .unwrap(),
            Some(ConsumedToken {
                tenant: DEFAULT_TENANT.into(),
                role: Some(Role::Controller),
            })
        );
        // New invite token with NULL role works on the migrated schema.
        let invite = store
            .create_pairing_token("friend", None, 4, Duration::from_secs(60))
            .unwrap();
        assert_eq!(invite.role, None);
        assert_eq!(invite.max_uses, 4);
        std::fs::remove_dir_all(&dir).ok();
    }
}
