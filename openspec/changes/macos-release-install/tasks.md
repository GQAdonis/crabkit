## 1. Publish an Apple Silicon binary and install it with install.sh

- [x] 1.1 Add an aarch64-apple-darwin entry to .github/workflows/release.yml built natively on a macOS runner with cargo build --release, with the same smoke test and packaging; update the Linux-only header comment
- [x] 1.2 Add a Darwin branch to website/public/install.sh: arm64 maps to TARGET aarch64-apple-darwin, the CRABKIT_LIBC check is skipped, x86_64 Darwin is refused with a message containing "Intel Macs are not supported", and the /proc/cpuinfo and io_uring kernel checks run only on Linux; add a documented CRABKIT_REPO override (default sockudo/crabkit) so a fork release can be installed, and list it in the header comment

Task model assignments: see `.kbd-orchestrator/phases/macos-platform-support/plan.md`, section "TASK MODEL ASSIGNMENTS", rows with Change ID `macos-release-install`. Verification happens only at the phase boundary (VLBV B4).
