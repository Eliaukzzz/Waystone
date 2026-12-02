//! The `waystoned` binary: multi-tenant WSS signaling, TURN relay, and local CLI.
//!
//! `waystoned` (no subcommand) runs the daemon. All administration happens
//! locally through subcommands (`invite`, `pair`, `status`, `users`, `devices`,
//! `tokens`) — no web UI or HTTP admin API is exposed.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use waystone_proto::device::Role;
use waystone_proto::{DEFAULT_HTTPS_PORT, DEFAULT_TURN_PORT};
use waystoned::control::{self, LiveSnapshot};
use waystoned::http::{router, AppState};
use waystoned::hub::{Hub, TurnConfig, TURN_CREDENTIAL_TTL};
use waystoned::instance::{self, Instance};
use waystoned::store::{RevokeResult, Store, DEFAULT_INVITE_USES, DEFAULT_TENANT};

/// Settings keys under which the daemon records what it advertises, so CLI
/// subcommands produce the same URIs as the running daemon.
const ENDPOINT_SETTING: &str = "endpoint";
const TURN_ENDPOINT_SETTING: &str = "turn_endpoint";

/// Self-hosted multi-tenant signaling and TURN relay for Waystone.
#[derive(Parser, Debug)]
#[command(name = "waystoned", version, about)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Directory holding the database, certificate, key, TURN secret and control socket.
    #[arg(
        long,
        env = "WAYSTONE_DATA_DIR",
        default_value = "./data",
        global = true
    )]
    data_dir: PathBuf,

    /// Public authority clients connect to, e.g. `home.example.com:8443`.
    /// Defaults to the primary LAN IPv4 and the listen port.
    #[arg(long, env = "WAYSTONE_ENDPOINT", global = true)]
    endpoint: Option<String>,

    /// Public authority of the STUN/TURN service. Defaults to the primary LAN
    /// IPv4 and the TURN listen port.
    #[arg(long, env = "WAYSTONE_TURN_ENDPOINT", global = true)]
    turn_endpoint: Option<String>,

    /// Address of the HTTPS/WSS signaling listener (`/ws` only).
    #[arg(long, env = "WAYSTONE_LISTEN", default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_HTTPS_PORT)))]
    listen: SocketAddr,

    /// Address the TURN server binds.
    #[arg(long, env = "WAYSTONE_TURN_LISTEN", default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_TURN_PORT)))]
    turn_listen: SocketAddr,

    /// Public IP the TURN server advertises for relayed candidates. Defaults to
    /// the primary LAN IPv4; set it to the public IP behind a NAT.
    #[arg(long, env = "WAYSTONE_TURN_PUBLIC_IP")]
    turn_public_ip: Option<String>,

    /// UDP ports relayed allocations use, e.g. `49160-49200`, so a cloud
    /// firewall can open exactly these. Any ephemeral port by default.
    #[arg(long, env = "WAYSTONE_RELAY_PORTS", value_parser = parse_port_range)]
    relay_ports: Option<RangeInclusive<u16>>,

    /// Shared secret for TURN credentials. Defaults to a random secret stored
    /// in `<data-dir>/turn.secret`.
    #[arg(long, env = "WAYSTONE_TURN_SECRET", hide_env_values = true)]
    turn_secret: Option<String>,

    /// Video bitrate ceiling (bits per second) hosts must respect while a
    /// session is relayed through TURN. `0` disables the clamp.
    #[arg(
        long,
        env = "WAYSTONE_RELAY_BITRATE_CEILING",
        default_value_t = 4_000_000
    )]
    relay_bitrate_ceiling: u32,

    /// Additional DNS name or IP to put into a newly generated certificate.
    #[arg(long = "hostname", env = "WAYSTONE_HOSTNAMES", value_delimiter = ',')]
    hostnames: Vec<String>,

    /// Disable the built-in TURN relay.
    #[arg(long, env = "WAYSTONE_NO_TURN", default_value_t = false)]
    no_turn: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Mint a shareable invite URI for a user (auto-creates the user if needed).
    ///
    /// A single invite URI enrolls both hosts and controllers into that user's
    /// isolated pool — send one link to a friend and they can pair their PC and
    /// phone without extra configuration.
    Invite {
        /// User (tenant) name, e.g. `alice` or `bob`.
        user: String,
        /// Maximum number of devices this invite link can enroll.
        #[arg(long, default_value_t = DEFAULT_INVITE_USES)]
        uses: u32,
        /// Lifetime of the invite link, e.g. `30m`, `24h`, `7d` (default: 24h).
        #[arg(long, value_parser = parse_duration)]
        ttl: Option<Duration>,
        /// Also render a scannable QR code in the terminal.
        #[arg(long, default_value_t = false)]
        qr: bool,
    },

    /// Mint a single-use, role-locked pairing URI for one device.
    Pair {
        /// Role the enrolled device gets.
        #[arg(long, value_enum)]
        role: RoleArg,
        /// User (tenant) that owns the device (default: `default`).
        #[arg(long, default_value = DEFAULT_TENANT)]
        user: String,
        /// Lifetime of the pairing token, e.g. `10m`, `1h` (default: 10m).
        #[arg(long, value_parser = parse_duration)]
        ttl: Option<Duration>,
        /// Also render a scannable QR code in the terminal.
        #[arg(long, default_value_t = false)]
        qr: bool,
    },

    /// Show instance status, counts, and live sessions (if the daemon is running).
    Status,

    /// List all users (shorthand for `user list`).
    Users,

    /// Manage users (isolated device pools).
    User {
        #[command(subcommand)]
        action: UserAction,
    },

    /// List paired devices (shorthand for `device list`).
    Devices {
        /// Filter by user name.
        #[arg(long)]
        user: Option<String>,
    },

    /// Manage paired devices.
    Device {
        #[command(subcommand)]
        action: DeviceAction,
    },

    /// List active pairing and invite tokens (shorthand for `token list`).
    Tokens {
        /// Filter by user name.
        #[arg(long)]
        user: Option<String>,
    },

    /// Manage active pairing and invite tokens.
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
}

#[derive(Subcommand, Debug)]
enum UserAction {
    /// List all users.
    List,
    /// Create a user explicitly.
    Add {
        /// User name.
        user: String,
    },
    /// Remove a user together with all of their devices and tokens.
    #[command(alias = "rm", alias = "delete")]
    Remove {
        /// User name.
        user: String,
    },
}

#[derive(Subcommand, Debug)]
enum DeviceAction {
    /// List paired devices.
    List {
        /// Filter by user name.
        #[arg(long)]
        user: Option<String>,
    },
    /// Revoke a device by exact ID or unique prefix.
    #[command(alias = "rm", alias = "remove")]
    Revoke {
        /// Device ID (or unique prefix).
        id: String,
    },
}

#[derive(Subcommand, Debug)]
enum TokenAction {
    /// List active (unexpired, unused) tokens.
    List {
        /// Filter by user name.
        #[arg(long)]
        user: Option<String>,
    },
    /// Revoke a token by exact value or unique prefix.
    #[command(alias = "rm", alias = "remove")]
    Revoke {
        /// Token (or unique prefix).
        token: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum RoleArg {
    Host,
    Controller,
}

impl From<RoleArg> for Role {
    fn from(role: RoleArg) -> Role {
        match role {
            RoleArg::Host => Role::Host,
            RoleArg::Controller => Role::Controller,
        }
    }
}

fn main() -> Result<()> {
    // Logs go to stderr so `waystoned pair` / `waystoned invite` leave only the
    // URI on stdout when `--qr` is not passed.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "waystoned=info,warn".into()),
        )
        .init();

    let args = Args::parse();
    match args.command.as_ref() {
        Some(Command::Invite {
            user,
            uses,
            ttl,
            qr,
        }) => mint_uri(&args, user, None, *uses, *ttl, *qr),
        Some(Command::Pair {
            role,
            user,
            ttl,
            qr,
        }) => mint_uri(&args, user, Some((*role).into()), 1, *ttl, *qr),
        Some(Command::Status) => cmd_status(&args),
        Some(Command::Users) => cmd_user_list(&args),
        Some(Command::User { action }) => match action {
            UserAction::List => cmd_user_list(&args),
            UserAction::Add { user } => cmd_user_add(&args, user),
            UserAction::Remove { user } => cmd_user_remove(&args, user),
        },
        Some(Command::Devices { user }) => cmd_device_list(&args, user.as_deref()),
        Some(Command::Device { action }) => match action {
            DeviceAction::List { user } => cmd_device_list(&args, user.as_deref()),
            DeviceAction::Revoke { id } => cmd_device_revoke(&args, id),
        },
        Some(Command::Tokens { user }) => cmd_token_list(&args, user.as_deref()),
        Some(Command::Token { action }) => match action {
            TokenAction::List { user } => cmd_token_list(&args, user.as_deref()),
            TokenAction::Revoke { token } => cmd_token_revoke(&args, token),
        },
        None => tokio::runtime::Runtime::new()
            .context("starting the async runtime")?
            .block_on(serve(args)),
    }
}

/// Endpoints advertised in pairing URIs and relay credentials.
struct Advertised {
    endpoint: String,
    turn_endpoint: String,
    lan_ip: Option<String>,
}

/// Resolves what to advertise: explicit flags first, then (for CLI commands)
/// what the daemon recorded, then the detected LAN address.
fn advertised(args: &Args, store: Option<&Store>) -> Result<Advertised> {
    let recorded = |key: &str| -> Result<Option<String>> {
        match store {
            Some(store) => store.setting(key),
            None => Ok(None),
        }
    };
    let endpoint = match &args.endpoint {
        Some(value) => Some(value.clone()),
        None => recorded(ENDPOINT_SETTING)?,
    };
    let turn_endpoint = match &args.turn_endpoint {
        Some(value) => Some(value.clone()),
        None => recorded(TURN_ENDPOINT_SETTING)?,
    };

    // The relay address only matters to the daemon, not to CLI subcommands.
    let needs_relay_ip = store.is_none() && args.turn_public_ip.is_none();
    let needs_lan = endpoint.is_none() || turn_endpoint.is_none() || needs_relay_ip;
    let lan_ip = if needs_lan {
        match waystoned::lan::primary_ipv4() {
            Some(candidate) => {
                info!(
                    "detected LAN address {} on {}",
                    candidate.ip, candidate.interface
                );
                Some(candidate.ip.to_string())
            }
            None => {
                warn!("no LAN IPv4 found; advertising 127.0.0.1, pass --endpoint to fix");
                None
            }
        }
    } else {
        None
    };
    let host = lan_ip.clone().unwrap_or_else(|| "127.0.0.1".to_string());
    Ok(Advertised {
        endpoint: endpoint.unwrap_or_else(|| format!("{host}:{}", args.listen.port())),
        turn_endpoint: turn_endpoint
            .unwrap_or_else(|| format!("{host}:{}", args.turn_listen.port())),
        lan_ip,
    })
}

fn open_existing(args: &Args) -> Result<(Instance, Store)> {
    let initialized =
        instance::cert_path(&args.data_dir).exists() && instance::key_path(&args.data_dir).exists();
    if !initialized {
        bail!(
            "{} holds no instance yet; start the daemon once with the same --data-dir",
            args.data_dir.display()
        );
    }
    let instance = Instance::load_or_create(&args.data_dir, &[])?;
    let store = Store::open(Store::default_path(&args.data_dir))?;
    store.ensure_instance(&instance.server_id, &instance.fingerprint)?;
    Ok((instance, store))
}

fn mint_uri(
    args: &Args,
    user: &str,
    role: Option<Role>,
    max_uses: u32,
    ttl: Option<Duration>,
    show_qr: bool,
) -> Result<()> {
    let (instance, store) = open_existing(args)?;
    let advertised = advertised(args, Some(&store))?;
    let uri = waystoned::pairing::create(
        &store,
        waystoned::pairing::MintRequest {
            endpoint: &advertised.endpoint,
            turn: &advertised.turn_endpoint,
            fingerprint: &instance.fingerprint,
            tenant: user,
            role,
            max_uses,
            ttl,
        },
    )?;
    let rendered = uri.to_uri();
    if show_qr {
        let qr = waystoned::pairing::qr_terminal(&rendered)?;
        println!("{qr}");
    }
    println!("{rendered}");
    Ok(())
}

fn cmd_status(args: &Args) -> Result<()> {
    let (instance, store) = open_existing(args)?;
    let advertised = advertised(args, Some(&store))?;
    let live = control::query_live(&args.data_dir)?;
    let tenants = store.tenants()?;
    let devices = store.devices()?;
    let active_tokens = store.active_tokens(None)?;

    println!(
        "Daemon:      {}",
        if live.is_some() { "running" } else { "stopped" }
    );
    println!("Signaling:   wss://{}/ws", advertised.endpoint);
    println!("STUN/TURN:   {}", advertised.turn_endpoint);
    println!("Fingerprint: {}", instance.fingerprint);
    println!("Users:       {}", tenants.len());
    if let Some(live) = &live {
        println!(
            "Devices:     {} paired, {} online",
            devices.len(),
            live.connected.len()
        );
        println!("Sessions:    {} active", live.sessions.len());
        println!("Tokens:      {} active", active_tokens.len());
        if !live.sessions.is_empty() {
            println!();
            println!("{:<16} {:<20} {:<20} SESSION", "USER", "CONTROLLER", "HOST");
            for session in &live.sessions {
                println!(
                    "{:<16} {:<20} {:<20} {}",
                    session.tenant,
                    truncate(&session.controller_name, 20),
                    truncate(&session.host_name, 20),
                    &session.session_id[..session.session_id.len().min(12)],
                );
            }
        }
    } else {
        println!("Devices:     {} paired", devices.len());
        println!("Tokens:      {} active", active_tokens.len());
    }
    Ok(())
}

fn cmd_user_list(args: &Args) -> Result<()> {
    let (_, store) = open_existing(args)?;
    let tenants = store.tenants()?;
    let live = control::query_live(&args.data_dir)?;
    let mut online_by_tenant: HashMap<String, usize> = HashMap::new();
    if let Some(live) = &live {
        for presence in live.connected.values() {
            *online_by_tenant.entry(presence.tenant.clone()).or_default() += 1;
        }
    }
    if tenants.is_empty() {
        println!("No users yet. Run `waystoned invite <user>` to onboard someone.");
        return Ok(());
    }
    println!(
        "{:<18} {:<8} {:<8} {:<8}",
        "USER", "DEVICES", "ONLINE", "TOKENS"
    );
    for tenant in tenants {
        let online = if live.is_some() {
            online_by_tenant
                .get(&tenant.name)
                .copied()
                .unwrap_or(0)
                .to_string()
        } else {
            "-".to_string()
        };
        println!(
            "{:<18} {:<8} {:<8} {:<8}",
            tenant.name, tenant.device_count, online, tenant.active_token_count
        );
    }
    Ok(())
}

fn cmd_user_add(args: &Args, user: &str) -> Result<()> {
    let (_, store) = open_existing(args)?;
    let normalized = store.ensure_tenant(user)?;
    println!("Added user `{normalized}`.");
    Ok(())
}

fn cmd_user_remove(args: &Args, user: &str) -> Result<()> {
    let (_, store) = open_existing(args)?;
    let normalized = waystoned::store::normalize_tenant(user)?;
    if !store.remove_tenant(&normalized)? {
        bail!("user `{normalized}` not found");
    }
    let kicked = control::notify_refresh(&args.data_dir)?;
    if kicked {
        println!("Removed user `{normalized}` and disconnected active devices.");
    } else {
        println!("Removed user `{normalized}`.");
    }
    Ok(())
}

fn cmd_device_list(args: &Args, user: Option<&str>) -> Result<()> {
    let (_, store) = open_existing(args)?;
    let devices = match user {
        Some(user) => store.devices_for_tenant(user)?,
        None => store.devices()?,
    };
    if devices.is_empty() {
        println!("No paired devices.");
        return Ok(());
    }
    let live: Option<LiveSnapshot> = control::query_live(&args.data_dir)?;
    println!(
        "{:<14} {:<18} {:<10} {:<10} {:<10} {:<8} {:<14} LAST SEEN",
        "USER", "NAME", "ROLE", "PLATFORM", "STATE", "RTT", "ID"
    );
    let now = unix_now();
    for device in devices {
        let (state, rtt) = match live
            .as_ref()
            .and_then(|snap| snap.connected.get(device.info.id.as_str()))
        {
            Some(presence) => {
                let state = if presence.busy {
                    "in-session"
                } else {
                    "online"
                };
                let rtt = presence
                    .rtt_ms
                    .map(|ms| format!("{ms}ms"))
                    .unwrap_or_else(|| "-".to_string());
                (state, rtt)
            }
            None => (
                if live.is_some() { "offline" } else { "-" },
                "-".to_string(),
            ),
        };
        let last_seen = device
            .last_seen_at
            .map(|ts| format_age(now.saturating_sub(ts)))
            .unwrap_or_else(|| "never".to_string());
        println!(
            "{:<14} {:<18} {:<10} {:<10} {:<10} {:<8} {:<14} {}",
            truncate(&device.tenant, 14),
            truncate(&device.info.name, 18),
            device.info.role,
            device.info.platform.label(),
            state,
            rtt,
            truncate(device.info.id.as_str(), 12),
            last_seen
        );
    }
    Ok(())
}

fn cmd_device_revoke(args: &Args, id_prefix: &str) -> Result<()> {
    let (_, store) = open_existing(args)?;
    match store.remove_device_by_prefix(id_prefix)? {
        RevokeResult::Removed(id) => {
            let kicked = control::notify_refresh(&args.data_dir)?;
            if kicked {
                println!("Revoked device `{id}` and disconnected it.");
            } else {
                println!("Revoked device `{id}`.");
            }
            Ok(())
        }
        RevokeResult::NotFound => bail!("no device matches `{id_prefix}`"),
        RevokeResult::Ambiguous(matches) => bail!(
            "prefix `{id_prefix}` matches multiple devices: {}",
            matches.join(", ")
        ),
    }
}

fn cmd_token_list(args: &Args, user: Option<&str>) -> Result<()> {
    let (_, store) = open_existing(args)?;
    let tokens = store.active_tokens(user)?;
    if tokens.is_empty() {
        println!("No active tokens.");
        return Ok(());
    }
    let now = unix_now();
    println!(
        "{:<14} {:<12} {:<10} {:<12} TOKEN",
        "USER", "ROLE", "USES", "EXPIRES IN"
    );
    for token in tokens {
        let role = token
            .role
            .map(|r| r.to_string())
            .unwrap_or_else(|| "any (invite)".to_string());
        let uses = format!("{}/{}", token.uses, token.max_uses);
        let remaining = format_duration(token.expires_at.saturating_sub(now));
        println!(
            "{:<14} {:<12} {:<10} {:<12} {}",
            truncate(&token.tenant, 14),
            role,
            uses,
            remaining,
            truncate(&token.token, 12),
        );
    }
    Ok(())
}

fn cmd_token_revoke(args: &Args, prefix: &str) -> Result<()> {
    let (_, store) = open_existing(args)?;
    match store.revoke_token_by_prefix(prefix)? {
        RevokeResult::Removed(token) => {
            println!("Revoked token `{}`.", truncate(&token, 12));
            Ok(())
        }
        RevokeResult::NotFound => bail!("no token matches `{prefix}`"),
        RevokeResult::Ambiguous(matches) => bail!(
            "prefix `{prefix}` matches multiple tokens: {}",
            matches
                .iter()
                .map(|t| truncate(t, 12))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

async fn serve(args: Args) -> Result<()> {
    std::fs::create_dir_all(&args.data_dir)
        .with_context(|| format!("creating {}", args.data_dir.display()))?;
    let advertised = advertised(&args, None)?;
    info!(
        "advertising signaling wss://{}/ws and relay {}",
        advertised.endpoint, advertised.turn_endpoint
    );

    let instance =
        Instance::load_or_create(&args.data_dir, &certificate_names(&args, &advertised))?;
    info!(
        "instance {} fingerprint {}",
        instance.server_id, instance.fingerprint
    );

    let store = Arc::new(Store::open(Store::default_path(&args.data_dir))?);
    // The instance row must exist before the hub starts signing challenges.
    store.ensure_instance(&instance.server_id, &instance.fingerprint)?;
    store.set_setting(ENDPOINT_SETTING, &advertised.endpoint)?;
    store.set_setting(TURN_ENDPOINT_SETTING, &advertised.turn_endpoint)?;

    let cancel = CancellationToken::new();
    let turn = if args.no_turn {
        None
    } else {
        Some(start_turn(&args, &advertised, &cancel)?)
    };

    let hub = Hub::new(instance.server_id.clone(), store.clone())?.with_turn(turn);
    control::spawn(&args.data_dir, hub.clone(), cancel.clone())?;
    spawn_maintenance(store.clone(), hub.clone(), cancel.clone());

    let state = AppState {
        hub,
        endpoint: advertised.endpoint.clone(),
        limiter: waystoned::ratelimit::RateLimiter::default(),
    };

    let tls = waystoned::tls::config(&instance).await?;
    let server = axum_server::bind_rustls(args.listen, tls)
        .serve(router(state).into_make_service_with_connect_info::<SocketAddr>());

    info!("signaling on wss://{}/ws (no web UI exposed)", args.listen);
    tokio::select! {
        result = server => result.context("https server failed")?,
        _ = shutdown_signal() => {
            info!("shutting down");
            cancel.cancel();
        }
    }
    Ok(())
}

/// Names put into a newly generated certificate.
fn certificate_names(args: &Args, advertised: &Advertised) -> Vec<String> {
    let mut names = args.hostnames.clone();
    if names.is_empty() {
        names.push("waystone.local".to_string());
    }
    let endpoint_host = authority_host(&advertised.endpoint);
    let extras = [Some("localhost"), Some("127.0.0.1"), endpoint_host]
        .into_iter()
        .flatten()
        .map(str::to_string)
        .chain(advertised.lan_ip.clone());
    for extra in extras {
        if !names.contains(&extra) {
            names.push(extra);
        }
    }
    names
}

/// Host part of a `host:port` authority (IPv6 literals in brackets included).
fn authority_host(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next();
    }
    authority
        .rsplit_once(':')
        .map(|(host, _)| host)
        .or(Some(authority))
}

fn start_turn(
    args: &Args,
    advertised: &Advertised,
    cancel: &CancellationToken,
) -> Result<TurnConfig> {
    let secret = match &args.turn_secret {
        Some(secret) if !secret.is_empty() => secret.clone(),
        _ => instance::load_or_create_turn_secret(&args.data_dir)?,
    };
    let public_ip = args
        .turn_public_ip
        .clone()
        .or_else(|| advertised.lan_ip.clone())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let ceiling = (args.relay_bitrate_ceiling > 0).then_some(args.relay_bitrate_ceiling);
    info!(
        "turn relay advertises {public_ip}, bitrate ceiling {}",
        ceiling
            .map(|value| format!("{value} bps"))
            .unwrap_or_else(|| "disabled".into())
    );

    let listen = args.turn_listen;
    let relay_ports = args.relay_ports.clone();
    let turn_secret = secret.clone();
    let cancel = cancel.clone();
    tokio::spawn(async move {
        if let Err(error) =
            waystoned::turnserver::run(listen, &public_ip, &turn_secret, relay_ports, cancel).await
        {
            warn!("turn server stopped: {error:#}");
        }
    });
    Ok(TurnConfig {
        server: advertised.turn_endpoint.clone(),
        secret,
        ttl: TURN_CREDENTIAL_TTL,
        relay_bitrate_ceiling: ceiling,
    })
}

/// Parses `low-high` into an inclusive port range.
fn parse_port_range(text: &str) -> Result<RangeInclusive<u16>, String> {
    let (low, high) = text
        .split_once('-')
        .ok_or_else(|| format!("expected LOW-HIGH, got {text:?}"))?;
    let low: u16 = low
        .trim()
        .parse()
        .map_err(|_| format!("bad port {low:?}"))?;
    let high: u16 = high
        .trim()
        .parse()
        .map_err(|_| format!("bad port {high:?}"))?;
    if low == 0 || low > high {
        return Err(format!("{text:?} is not a range of ports"));
    }
    Ok(low..=high)
}

/// Parses human-friendly durations like `30s`, `10m`, `24h`, `7d`, or raw seconds.
fn parse_duration(text: &str) -> Result<Duration, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("duration cannot be empty".into());
    }
    let (num, multiplier) = if let Some(v) = trimmed.strip_suffix('s') {
        (v, 1u64)
    } else if let Some(v) = trimmed.strip_suffix('m') {
        (v, 60u64)
    } else if let Some(v) = trimmed.strip_suffix('h') {
        (v, 3600u64)
    } else if let Some(v) = trimmed.strip_suffix('d') {
        (v, 86_400u64)
    } else {
        (trimmed, 1u64)
    };
    let value: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("invalid duration {text:?} (use e.g. 10m, 24h, 7d)"))?;
    let seconds = value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("duration {text:?} is too large"))?;
    if seconds == 0 {
        return Err("duration must be at least 1 second".into());
    }
    Ok(Duration::from_secs(seconds))
}

/// Runs periodic token pruning and watches SQLite `data_version` as a fallback
/// sync in case the database was modified without hitting the control socket.
fn spawn_maintenance(store: Arc<Store>, hub: Hub, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut prune_tick = tokio::time::interval(Duration::from_secs(300));
        let mut sync_tick = tokio::time::interval(Duration::from_secs(5));
        let mut last_version = store.data_version().unwrap_or(0);
        loop {
            tokio::select! {
                _ = prune_tick.tick() => {
                    if let Err(error) = store.prune_tokens() {
                        warn!("pruning pairing tokens failed: {error}");
                    }
                }
                _ = sync_tick.tick() => {
                    if let Ok(version) = store.data_version() {
                        if version != last_version {
                            last_version = version;
                            if let Err(error) = hub.refresh_devices() {
                                warn!("refreshing devices after external update failed: {error}");
                            }
                        }
                    }
                }
                _ = cancel.cancelled() => break,
            }
        }
    });
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        value.chars().take(max).collect()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn format_duration(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d{}h", secs / 86_400, (secs % 86_400) / 3600)
    } else if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

fn format_age(secs: u64) -> String {
    if secs < 5 {
        "just now".to_string()
    } else {
        format!("{} ago", format_duration(secs))
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_human_durations() {
        assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86_400));
        assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("abc").is_err());
    }
}
