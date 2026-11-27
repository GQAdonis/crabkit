//! Developer tasks.
//!
//! `cargo xtask proto` regenerates `crates/proto/src/gen` from the vendored
//! LiveKit protobufs. Generated code is checked in so that regular builds
//! never run protoc/prost-build (faster, hermetic builds).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let res = match task.as_deref() {
        Some("proto") => gen_proto(),
        _ => {
            eprintln!("usage: cargo xtask <proto>");
            return ExitCode::FAILURE;
        }
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

type Res = Result<(), Box<dyn std::error::Error>>;

fn gen_proto() -> Res {
    let proto_root = root().join("crates/proto/protos");
    let out = root().join("crates/proto/src/gen");
    std::fs::create_dir_all(&out)?;

    let mut files: Vec<PathBuf> = std::fs::read_dir(&proto_root)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "proto"))
        .collect();
    // rpc: the psrpc services LiveKit's egress/ingress/sip/agents speak
    for sub in ["agent", "logger", "infra", "rpc"] {
        for e in std::fs::read_dir(proto_root.join(sub))? {
            let p = e?.path();
            if p.extension().is_some_and(|e| e == "proto") {
                files.push(p);
            }
        }
    }
    files.sort();

    // `rpc/*.proto` import psrpc's method options as "options.proto"
    let fds = protox::compile(&files, [proto_root.clone(), proto_root.join("psrpc")])?;
    let fds_bytes = prost::Message::encode_to_vec(&fds);

    // Descriptor set for runtime protojson (prost-reflect) — lets one binary
    // speak both Twirp's snake_case+defaults and webhooks' camelCase styles.
    std::fs::write(out.join("descriptor.bin"), &fds_bytes)?;

    let mut cfg = prost_build::Config::new();
    cfg.out_dir(&out).bytes(["."]).enable_type_names();
    cfg.compile_fds(fds)?;

    // rustfmt the output for readable diffs
    let generated: Vec<_> = std::fs::read_dir(&out)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .collect();
    let _ = std::process::Command::new("rustfmt")
        .arg("--edition=2024")
        .args(&generated)
        .status();
    println!("generated {} files into {}", generated.len(), out.display());
    gen_psrpc_internal()
}

/// psrpc's own envelope messages (`internal.proto`) for `crabkit-psrpc`.
fn gen_psrpc_internal() -> Res {
    let dir = root().join("crates/psrpc/proto");
    let out = root().join("crates/psrpc/src/gen");
    std::fs::create_dir_all(&out)?;
    let fds = protox::compile([dir.join("internal.proto")], [&dir])?;
    let mut cfg = prost_build::Config::new();
    cfg.out_dir(&out).bytes(["."]).enable_type_names();
    cfg.compile_fds(fds)?;
    let _ = std::process::Command::new("rustfmt").arg("--edition=2024").arg(out.join("internal.rs")).status();
    Ok(())
}
