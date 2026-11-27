//! LiveKit protocol types.
//!
//! Generated from the vendored `.proto` files in `protos/` by `cargo xtask proto`
//! and checked in, so builds never run protoc. JSON (protojson) lives in
//! `crabkit-protojson`, driven by [`DESCRIPTOR_SET`].

#![allow(clippy::all, clippy::pedantic, missing_docs, rustdoc::all)]

pub use prost::{self, Message};
pub use prost_types;

/// Encoded `FileDescriptorSet` for every message in this crate.
pub const DESCRIPTOR_SET: &[u8] = include_bytes!("gen/descriptor.bin");

pub mod livekit {
    include!("gen/livekit.rs");

    pub mod agent {
        include!("gen/livekit.agent.rs");
    }
}

pub mod logger {
    include!("gen/logger.rs");
}

pub mod rpc {
    include!("gen/rpc.rs");
}

/// psrpc method options (only referenced by the `rpc` descriptors).
pub mod psrpc {
    include!("gen/psrpc.rs");
}

pub use livekit::*;
