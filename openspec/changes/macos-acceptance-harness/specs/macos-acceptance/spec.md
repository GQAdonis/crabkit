## ADDED Requirements

### Requirement: Two-party demo

Two browser participants in the demo room on localhost SHALL publish to and subscribe from each other through a macOS-built crabkit. demo/token.php SHALL return the server URL from CRABKIT_URL when set, defaulting to wss://crabkit.test.

#### Scenario: Two-party demo

- **WHEN** The demo is served with php -S and CRABKIT_URL=ws://localhost:7880, and two participants join one room
- **THEN** ListParticipants shows both with audio and video tracks, and each page decodes the other's video frames
- Acceptance scenario: SCN-MAC-DEMO-1 (adopted-contract.json)
