//! Prometheus exposition (served on `prometheus_port`, like livekit-server).
//!
//! Counters live as plain integers inside each shard's engine; a scrape asks
//! every shard for a snapshot over the mesh, so the media path never touches
//! a shared atomic.

use std::fmt::Write as _;
use std::rc::Rc;

use crabkit_http::Response;
use crabkit_rtc::EngineStats;

use crate::ctx::ShardState;

pub async fn render(st: &Rc<ShardState>) -> Response {
    let stats: Vec<EngineStats> = st.exec_all(|e, _| e.stats()).await;
    let sum = |f: fn(&EngineStats) -> u64| stats.iter().map(f).sum::<u64>();
    let mut out = String::with_capacity(4096);
    let node = &st.svc.node_id;
    let mut gauge = |name: &str, help: &str, v: u64| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge\n{name}{{node_id=\"{node}\"}} {v}");
    };
    gauge("livekit_room_total", "Rooms on this node", sum(|s| s.rooms as u64));
    gauge("livekit_participant_total", "Participants on this node", sum(|s| s.participants as u64));
    gauge("livekit_track_published_total", "Published tracks", sum(|s| s.tracks as u64));
    gauge("livekit_track_subscribed_total", "Subscribed tracks (downtracks)", sum(|s| s.downtracks as u64));
    gauge("crabkit_peer_connections", "WebRTC peer connections", sum(|s| s.peer_connections as u64));
    gauge("crabkit_publishers", "Participants publishing media", sum(|s| s.publishers as u64));
    let mut counter = |name: &str, help: &str, labels: &[(&str, u64)]| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} counter");
        for (l, v) in labels {
            let _ = writeln!(out, "{name}{{node_id=\"{node}\",{l}}} {v}");
        }
    };
    counter(
        "livekit_packet_total",
        "UDP packets by direction",
        &[("direction=\"incoming\"", sum(|s| s.udp_rx_packets)), ("direction=\"outgoing\"", sum(|s| s.udp_sent_packets))],
    );
    counter(
        "livekit_packet_bytes",
        "UDP bytes by direction",
        &[("direction=\"incoming\"", sum(|s| s.udp_rx_bytes)), ("direction=\"outgoing\"", sum(|s| s.udp_sent_bytes))],
    );
    counter(
        "crabkit_udp_dropped_total",
        "Datagrams dropped on send (full socket buffer / no route)",
        &[("kind=\"send\"", sum(|s| s.udp_dropped)), ("kind=\"unroutable\"", sum(|s| s.udp_unroutable))],
    );
    let _ = writeln!(out, "# HELP crabkit_shard_subscriber_sessions Subscriber sessions hosted per shard\n# TYPE crabkit_shard_subscriber_sessions gauge");
    for (i, s) in stats.iter().enumerate() {
        let _ = writeln!(out, "crabkit_shard_subscriber_sessions{{node_id=\"{node}\",shard=\"{i}\"}} {}", s.subscriber_sessions);
    }
    Response::bytes(200, "text/plain; version=0.0.4", out.into_bytes())
}
