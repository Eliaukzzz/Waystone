# waystoned

The self-hosted multi-tenant Waystone daemon: WSS signaling (`/ws`) on
`TCP 8443`, STUN/TURN on `UDP 3478`, and all state in one data directory.

There is no web admin UI or HTTP management API — all inspection and user /
device administration happens locally through the `waystoned` CLI and a private
Unix control socket (`<data-dir>/control.sock`, mode `0600`).

## Run with Docker

Build from the repository root, then run with host networking (TURN relays
use extra UDP ports, and the daemon advertises the host's LAN address):

```bash
docker build -f crates/waystoned/Dockerfile -t waystoned .
docker run -d --name waystoned --network host -v waystone-data:/data waystoned
```

Behind NAT or on a cloud VM, tell clients where to reach you:

```bash
docker run -d --name waystoned --network host -v waystone-data:/data \
  -e WAYSTONE_ENDPOINT=home.example.com:8443 \
  -e WAYSTONE_TURN_ENDPOINT=home.example.com:3478 \
  -e WAYSTONE_TURN_PUBLIC_IP=203.0.113.7 \
  waystoned
```

Without `--endpoint` the daemon advertises its primary LAN IPv4 and logs the
choice at startup.

## Multi-tenant onboarding (one link per user)

Each user (tenant) gets an isolated device pool: users can only see and stream
from their own hosts.

To onboard yourself or share the relay with a friend, mint a single shareable
invite link (`waystone://pair?...`):

```bash
# Auto-creates user `bob` and prints one invite URI (5 uses, valid 24h)
docker exec waystoned waystoned invite bob

# Print a scannable terminal QR code alongside the URI
docker exec waystoned waystoned invite bob --uses 5 --ttl 7d --qr
```

Send that single link to `bob`. He pastes it into `waystone-host` on his PC and
scans/pastes the exact same link in his iOS or Android app — hosts register as
`host`, phones/tablets register as `controller`, all inside `bob`'s isolated
pool with zero extra configuration.

For strict single-use, role-locked enrollment (default user `default`):

```bash
docker exec waystoned waystoned pair --role host
docker exec waystoned waystoned pair --role controller --user alice --qr
```

## CLI inspection & management

All commands read the data directory directly and talk to the running daemon
over `<data-dir>/control.sock` for live presence, active sessions, and instant
disconnection on revoke:

```bash
waystoned status                     # instance info, online counts & active sessions
waystoned users                      # list users with device / online / token counts
waystoned user remove bob            # delete user, devices & tokens; kicks live sockets
waystoned devices [--user bob]       # list devices with live state & RTT
waystoned device revoke <id-prefix>  # revoke device by ID prefix; kicks live socket
waystoned tokens [--user bob]        # list active invite / pairing tokens
waystoned token revoke <prefix>      # revoke an unused token
```

## Options

| Flag | Env | Default |
|---|---|---|
| `--data-dir` | `WAYSTONE_DATA_DIR` | `./data` (`/data` in Docker) |
| `--listen` | `WAYSTONE_LISTEN` | `0.0.0.0:8443` |
| `--endpoint` | `WAYSTONE_ENDPOINT` | `<LAN IPv4>:<listen port>` |
| `--turn-endpoint` | `WAYSTONE_TURN_ENDPOINT` | `<LAN IPv4>:<TURN port>` |
| `--turn-listen` | `WAYSTONE_TURN_LISTEN` | `0.0.0.0:3478` |
| `--turn-public-ip` | `WAYSTONE_TURN_PUBLIC_IP` | LAN IPv4 |
| `--relay-ports` | `WAYSTONE_RELAY_PORTS` | any ephemeral port; e.g. `49160-49200` to open exactly those in a cloud firewall |
| `--turn-secret` | `WAYSTONE_TURN_SECRET` | random, kept in `<data-dir>/turn.secret` |
| `--relay-bitrate-ceiling` | `WAYSTONE_RELAY_BITRATE_CEILING` | `4000000` bps; `0` disables |
| `--no-turn` | `WAYSTONE_NO_TURN` | off |
| `--hostname` | `WAYSTONE_HOSTNAMES` | extra certificate names |

The data directory holds the TLS key, the TURN secret, the SQLite database, and
the `0600` local control socket. Back it up and keep it private.
