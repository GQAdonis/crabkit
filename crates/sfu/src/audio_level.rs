//! Active-speaker detection from the RFC 6464 audio-level header extension.
//!
//! Port of livekit-server `pkg/sfu/audio/audiolevel.go`: levels (0..127 dBov,
//! lower = louder) are aggregated over `update_interval`; a participant is
//! speaking when enough of that interval was above `active_level`. The output
//! is a smoothed linear level in `[0, 1]`.

/// Silence in dBov.
const SILENT: u8 = 127;

#[derive(Debug, Clone, Copy)]
pub struct AudioLevelConfig {
    pub active_level: u8,
    pub min_percentile: u8,
    pub update_interval_ms: u32,
    pub smooth_intervals: u32,
}

impl Default for AudioLevelConfig {
    fn default() -> Self {
        Self { active_level: 35, min_percentile: 40, update_interval_ms: 400, smooth_intervals: 2 }
    }
}

#[derive(Debug, Clone)]
pub struct AudioLevel {
    cfg: AudioLevelConfig,
    clock_rate: u32,
    min_active_ms: u32,
    smooth_factor: f64,
    active_threshold: f64,

    smoothed: f64,
    loudest: u8,
    active_ms: u32,
    observed_ms: u32,
    last_observed_ms: u64,
    highest_ts: Option<u32>,
}

/// dBov → linear.
#[inline]
pub fn convert_audio_level(level: f64) -> f64 {
    10f64.powf(-level / 20.0)
}

impl AudioLevel {
    pub fn new(cfg: AudioLevelConfig, clock_rate: u32) -> Self {
        let smooth_factor =
            if cfg.smooth_intervals > 0 { 2.0 / f64::from(cfg.smooth_intervals + 1) } else { 1.0 };
        Self {
            cfg,
            clock_rate: clock_rate.max(1),
            min_active_ms: u32::from(cfg.min_percentile) * cfg.update_interval_ms / 100,
            smooth_factor,
            active_threshold: convert_audio_level(f64::from(cfg.active_level)),
            smoothed: 0.0,
            loudest: SILENT,
            active_ms: 0,
            observed_ms: 0,
            last_observed_ms: 0,
            highest_ts: None,
        }
    }

    /// Observe one packet's level with its RTP timestamp; duration is derived
    /// from the timestamp advance. `now_ms` is a monotonic clock in ms.
    pub fn observe(&mut self, level: u8, rtp_ts: u32, now_ms: u64) {
        let prev = *self.highest_ts.get_or_insert(rtp_ts);
        let delta = rtp_ts.wrapping_sub(prev);
        if delta < (1 << 31) {
            let duration_ms = (u64::from(delta) * 1000 / u64::from(self.clock_rate)) as u32;
            self.observe_duration(level, duration_ms, now_ms);
            self.highest_ts = Some(rtp_ts);
        }
    }

    pub fn observe_duration(&mut self, level: u8, duration_ms: u32, now_ms: u64) {
        if self.cfg.update_interval_ms == 0 {
            return;
        }
        self.last_observed_ms = now_ms;
        self.observed_ms += duration_ms;
        if level <= self.cfg.active_level {
            self.active_ms += duration_ms;
            self.loudest = self.loudest.min(level);
        }
        if self.observed_ms >= self.cfg.update_interval_ms {
            let mut smoothed = 0.0;
            if self.active_ms >= self.min_active_ms {
                let activity_weight = 20.0
                    * (f64::from(self.active_ms) / f64::from(self.cfg.update_interval_ms)).log10();
                let adjusted = f64::from(self.loudest) - activity_weight;
                let linear = convert_audio_level(adjusted);
                smoothed = self.smoothed + (linear - self.smoothed) * self.smooth_factor;
            }
            self.reset(smoothed);
        }
    }

    /// Current smoothed level and whether it counts as speaking.
    pub fn level(&mut self, now_ms: u64) -> (f64, bool) {
        if self.cfg.update_interval_ms == 0 {
            return (0.0, false);
        }
        if now_ms.saturating_sub(self.last_observed_ms) >= 2 * u64::from(self.cfg.update_interval_ms) {
            self.reset(0.0);
        }
        (self.smoothed, self.smoothed >= self.active_threshold)
    }

    fn reset(&mut self, smoothed: f64) {
        self.smoothed = smoothed;
        self.loudest = SILENT;
        self.active_ms = 0;
        self.observed_ms = 0;
    }
}

/// Quantize to 1/8 steps as LiveKit does before comparing speaker updates.
pub fn quantize_level(level: f64) -> f32 {
    ((level * 8.0).round() / 8.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaking_and_silence() {
        let mut a = AudioLevel::new(AudioLevelConfig::default(), 48_000);
        let mut ts = 0u32;
        let mut now = 0u64;
        // 20 ms opus frames at -20 dBov for 1s
        for _ in 0..50 {
            ts = ts.wrapping_add(960);
            now += 20;
            a.observe(20, ts, now);
        }
        let (lvl, active) = a.level(now);
        assert!(active, "level {lvl}");
        // silence
        for _ in 0..50 {
            ts = ts.wrapping_add(960);
            now += 20;
            a.observe(127, ts, now);
        }
        let (_, active) = a.level(now);
        assert!(!active);
        // stale after 2 intervals without packets
        assert_eq!(a.level(now + 1000).0, 0.0);
    }
}
