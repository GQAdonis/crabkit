# Design: Publish an Apple Silicon binary and install it with install.sh

Plan: `.kbd-orchestrator/phases/macos-platform-support/plan.md` (change "macos-release-install"). Verification is VLBV: nothing runs until the phase boundary packet.

## Decisions

- release.yml: a matrix entry { target: aarch64-apple-darwin, runner: macos-latest, native: true } that builds with cargo build --release --target instead of zigbuild, with the same smoke test and packaging. Update the header comment that says Linux is the only platform.
- install.sh:
  - branch on uname -s. Darwin+arm64 sets TARGET=aarch64-apple-darwin; Darwin+x86_64 dies with "Intel Macs are not supported".
  - the CRABKIT_LIBC validation, the /proc/cpuinfo check and the kernel check run only on Linux.
  - REPO="${CRABKIT_REPO:-sockudo/crabkit}", documented in the header comment.

## Risks

See plan.md "Trade-offs, cuts and risks".
