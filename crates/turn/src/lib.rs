//! Embedded TURN server for crabkit.
//!
//! - [`stun`]: STUN/TURN message codec with long-term-credential integrity.
//! - [`server`]: sans-IO allocation state machine (UDP relays only).
//! - [`auth`]: stateless credentials derived from the API secrets.

pub mod auth;
pub mod server;
pub mod stun;

pub use auth::Credentials;
pub use server::{Client, ClientAction, Config, RelayId, RelayPolicy, Server, Transport};

/// Realm advertised by the embedded TURN server (same as LiveKit).
pub const REALM: &str = "livekit";
