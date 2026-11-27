//! Dynacast: tell publishers which codecs and simulcast layers are actually
//! consumed, so unused encodings are paused at the source (LiveKit's
//! `SubscribedQualityUpdate` / `SubscribedAudioCodecUpdate`).
//!
//! Upgrades are sent immediately; downgrades wait `video.dynacast_pause_delay`
//! so a subscriber flapping between sizes doesn't make the publisher thrash
//! its encoder.

use std::time::Instant;

use crabkit_proto as pb;
use crabkit_sfu::Codec;
use pb::signal_response::Message as Resp;
use str0m::media::MediaKind;

use crate::engine::Engine;
use crate::state::TrackKey;

/// Codec name as LiveKit puts it in dynacast messages (`vp8`, `h264`, `opus`).
pub fn codec_name(c: Codec) -> &'static str {
    match c {
        Codec::Opus => "opus",
        Codec::Red => "red",
        Codec::Pcmu => "pcmu",
        Codec::Pcma => "pcma",
        Codec::G722 => "g722",
        Codec::Vp8 => "vp8",
        Codec::Vp9 => "vp9",
        Codec::H264 => "h264",
        Codec::H265 => "h265",
        Codec::Av1 => "av1",
        Codec::Rtx => "rtx",
        Codec::Other => "",
    }
}

impl Engine {
    /// Per codec, which of LOW/MEDIUM/HIGH any subscriber currently needs.
    fn needed_layers(&self, key: TrackKey) -> Vec<(Codec, [bool; 3])> {
        let Some(track) = self.tracks.get(&key) else { return Vec::new() };
        let mut out: Vec<(Codec, [bool; 3])> = track.codecs.iter().map(|c| (*c, [false; 3])).collect();
        for st in track.sub_states.values() {
            if st.disabled {
                continue;
            }
            // before negotiation the subscriber's codec is unknown: count it
            // against the primary so the publisher keeps encoding
            let codec = st.codec.unwrap_or(track.codec);
            let Some((_, layers)) = out.iter_mut().find(|(c, _)| *c == codec) else { continue };
            let max = st.desired_max.min(2) as usize;
            for l in layers.iter_mut().take(max + 1) {
                *l = true;
            }
        }
        self.link_wants(key, &mut out);
        out
    }

    /// Recompute and, if changed, signal the publisher.
    pub(crate) fn update_dynacast(&mut self, key: TrackKey, now: Instant) {
        let needed = self.needed_layers(key);
        let delay = self.cfg.dynacast_pause_delay;
        // a mirror's proxy track: the source decides (with its own delay)
        if self.tracks.get(&key).is_some_and(|t| t.proxy.is_some()) {
            let Some(track) = self.tracks.get_mut(&key) else { return };
            if track.dynacast_sent != needed {
                track.dynacast_sent = needed.clone();
                self.proxy_wants(key, &needed);
            }
            return;
        }
        let Some(track) = self.tracks.get_mut(&key) else { return };
        // publishers start with every layer enabled; nothing to say until
        // someone has subscribed (LiveKit only pauses after subscribers leave)
        if track.dynacast_sent.is_empty() && track.sub_states.is_empty() && track.link_subs.is_empty() {
            return;
        }
        if needed == track.dynacast_sent {
            track.dynacast_downgrade_at = None;
            return;
        }
        // is this purely a reduction of what was sent?
        let is_downgrade = !track.dynacast_sent.is_empty()
            && needed.iter().all(|(c, n)| {
                let old = track.dynacast_sent.iter().find(|(oc, _)| oc == c).map(|(_, l)| *l).unwrap_or([false; 3]);
                n.iter().zip(old.iter()).all(|(n, o)| !*n || *o)
            });
        if is_downgrade {
            match track.dynacast_downgrade_at {
                None => {
                    track.dynacast_downgrade_at = Some(now + delay);
                    return;
                }
                Some(at) if now < at => return,
                Some(_) => {}
            }
        }
        track.dynacast_downgrade_at = None;
        let first_send = track.dynacast_sent.is_empty();
        track.dynacast_sent = needed.clone();
        // nothing to say until a backup codec or a layer change matters
        let only_primary_all = needed.iter().skip(1).all(|(_, l)| !l.iter().any(|x| *x))
            && needed.first().is_some_and(|(_, l)| l.iter().all(|x| *x));
        if first_send && only_primary_all {
            return;
        }
        let sid = track.info.sid.clone();
        let kind = track.kind;
        let publisher = track.publisher;
        let Some(p) = self.parts.get(&publisher) else { return };
        if kind == MediaKind::Audio {
            let codecs = needed
                .iter()
                .enumerate()
                .map(|(i, (c, l))| pb::SubscribedAudioCodec {
                    codec: codec_name(*c).to_owned(),
                    // the primary audio codec always stays on
                    enabled: i == 0 || l[0],
                })
                .collect();
            p.send(Resp::SubscribedAudioCodecUpdate(pb::SubscribedAudioCodecUpdate {
                track_sid: sid,
                subscribed_audio_codecs: codecs,
            }));
            return;
        }
        let qualities = |l: &[bool; 3]| -> Vec<pb::SubscribedQuality> {
            [pb::VideoQuality::Low, pb::VideoQuality::Medium, pb::VideoQuality::High]
                .iter()
                .zip(l.iter())
                .map(|(q, e)| pb::SubscribedQuality { quality: *q as i32, enabled: *e })
                .collect()
        };
        let subscribed_codecs: Vec<pb::SubscribedCodec> = needed
            .iter()
            .map(|(c, l)| pb::SubscribedCodec { codec: codec_name(*c).to_owned(), qualities: qualities(l) })
            .collect();
        let legacy = needed.first().map(|(_, l)| qualities(l)).unwrap_or_default();
        p.send(Resp::SubscribedQualityUpdate(pb::SubscribedQualityUpdate {
            track_sid: sid,
            subscribed_qualities: legacy,
            subscribed_codecs,
        }));
    }

    /// Apply delayed downgrades.
    pub(crate) fn dynacast_tick(&mut self, now: Instant) {
        let due: Vec<TrackKey> = self
            .tracks
            .values()
            .filter(|t| t.dynacast_downgrade_at.is_some_and(|at| now >= at))
            .map(|t| t.key)
            .collect();
        for k in due {
            self.update_dynacast(k, now);
        }
    }
}
