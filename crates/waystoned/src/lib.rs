//! The Waystone self-hosted daemon.
//!
//! One binary serves two network services on two ports, with all administration
//! kept local to the CLI and a private Unix control socket:
//!
//! * the JSON signaling channel over WSS (`/ws`) on `TCP 8443`,
//! * STUN and TURN on `UDP 3478`.
//!
//! Devices are partitioned into isolated tenants (users). Each tenant has its
//! own device pool and can be onboarded with a single shareable invite URI.
//!
//! The library crate exists so the hub, store and pairing logic can be tested
//! without binding sockets; the binary in `main.rs` only wires them together.

pub mod challenge;
pub mod control;
pub mod http;
pub mod hub;
pub mod instance;
pub mod lan;
pub mod pairing;
pub mod ratelimit;
pub mod store;
pub mod tls;
pub mod turnserver;

pub use hub::Hub;
pub use instance::Instance;
pub use store::Store;
