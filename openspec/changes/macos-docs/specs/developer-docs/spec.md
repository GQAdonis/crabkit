## ADDED Requirements

### Requirement: Platform support docs

README.md and the website docs SHALL state that macOS on Apple Silicon is supported for development and testing and that Linux is recommended for production and benchmarks. They SHALL document the local demo (php -S, CRABKIT_URL) and CRABKIT_REPO, and SHALL contain no remaining "Linux only" claims.

#### Scenario: Platform support docs

- **WHEN** A developer reads the README or the website on a Mac
- **THEN** they learn what is supported and how to run the demo
- Acceptance scenario: SCN-MAC-DOCS-1 (adopted-contract.json)
