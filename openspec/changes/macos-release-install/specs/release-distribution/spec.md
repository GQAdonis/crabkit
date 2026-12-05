## ADDED Requirements

### Requirement: macOS install

release.yml SHALL publish an aarch64-apple-darwin binary, and website/public/install.sh SHALL install it on Apple Silicon Macs. On Darwin, install.sh SHALL skip the libc choice, the /proc/cpuinfo check and the io_uring kernel check; it SHALL refuse x86_64 Darwin with "Intel Macs are not supported"; and it SHALL accept CRABKIT_REPO (default sockudo/crabkit) to choose the release repository.

#### Scenario: macOS install

- **WHEN** A Mac user runs install.sh with a release tag that has a macOS asset
- **THEN** the aarch64-apple-darwin asset is installed, its checksum matches SHA256SUMS, and crabkit --version prints the tag
- Acceptance scenario: SCN-MAC-RELEASE-1 (adopted-contract.json)
