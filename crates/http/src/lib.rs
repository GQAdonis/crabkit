//! Minimal HTTP/1.1 server and WebSocket implementation for compio.
//!
//! The signaling plane only needs a small slice of HTTP: request routing,
//! fixed-length bodies (Twirp), and the WebSocket upgrade. Owning that slice
//! keeps the dependency tree small, avoids tokio entirely, and lets reads and
//! writes on one socket proceed concurrently from different tasks (the socket
//! halves are just clones of the same io_uring-registered fd).

mod conn;
mod request;
mod response;
pub mod ws;

pub use conn::{Conn, ReadError};
pub use request::{Method, Request, percent_decode};
pub use response::{Response, status_text};
