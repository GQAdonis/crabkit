---
title: Networking and TURN
description: Per-core media ports, ICE over UDP and TCP, and the embedded TURN server.
---

## Media ports

Each core (shard) has its own media ports:

- **UDP:** `rtc.udp_port + shard` (default base 7882)
- **ICE-TCP:** `rtc.tcp_port + shard` (default base 7881)

ICE candidates point each participant at the port of the core that owns its
session, so media arrives on the right core without any cross-core handoff.
`crabkit ports` prints the ranges to open in your firewall or security group.

Signaling and the API stay on one port (`port`, default 7880) on every core.

## Node IP

Clients send media straight to each node's IP. Set it explicitly with `--node-ip`
/ `NODE_IP` / `rtc.node_ip`, or set `rtc.use_external_ip: true` behind 1:1 NAT so
crabkit discovers it.

## Transports

- **ICE over UDP**, the default.
- **ICE-TCP** with RFC 6544 passive candidates and RFC 4571 framing, on
  `rtc.tcp_port + shard`. `rtc.force_tcp` restricts clients to TCP.
- **ICE fallback:** `SwitchCandidateProtocol(TLS)` makes the participant's next
  join TURN/TLS-only with `force_relay`, as in LiveKit.

As in LiveKit, the server runs full ICE unless `rtc.use_ice_lite: true` is set.

## Embedded TURN

Enable it with `turn.enabled`:

```yaml
turn:
  enabled: true
  domain: turn.example.com
  tls_port: 5349
  udp_port: 3478
  cert_file: /etc/crabkit/turn.crt
  key_file: /etc/crabkit/turn.key
  # behind a TLS-terminating load balancer instead:
  # external_tls: true
```

- **UDP and TLS**, or plain TCP behind a TLS load balancer with `external_tls`.
- **Credentials** are included in each participant's join and reconnect ICE
  servers, derived statelessly from the API secret. As in LiveKit they expire for
  new allocations only, and each user is limited to 12 allocations.
- **Per core.** Each core runs its own TURN server on a shared `SO_REUSEPORT`
  port, with its own slice of the relay range.

### Not an open relay

crabkit's TURN server relays only to this node's own media sockets. livekit-server
also relays to any public address; crabkit doesn't, so it works on private
networks without an allowlist and can't be used to reach other hosts.
