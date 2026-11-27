//! Simulcast spatial-layer selection for one downtrack.
//!
//! The selector decides, per incoming packet, whether it is forwarded. Layer
//! switches happen only on keyframes of the target layer so the subscriber's
//! decoder never sees a dependency on frames it did not receive.

/// Spatial layer index (0 = lowest; LiveKit rids q/h/f = 0/1/2).
pub type Layer = u8;
pub const MAX_LAYERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Forward,
    /// First packet of a new layer: rebase the munger, then forward.
    SwitchAndForward,
    Drop,
}

#[derive(Debug, Clone)]
pub struct LayerSelector {
    current: Option<Layer>,
    /// Highest layer the subscriber wants (quality/size based).
    desired_max: Layer,
    /// Highest layer the bandwidth allocator allows.
    allocated_max: Layer,
    /// Which publisher layers are currently flowing.
    available: [bool; MAX_LAYERS],
    paused: bool,
}

impl Default for LayerSelector {
    fn default() -> Self {
        Self {
            current: None,
            desired_max: (MAX_LAYERS - 1) as Layer,
            allocated_max: (MAX_LAYERS - 1) as Layer,
            available: [false; MAX_LAYERS],
            paused: false,
        }
    }
}

impl LayerSelector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current(&self) -> Option<Layer> {
        self.current
    }

    pub fn set_desired_max(&mut self, layer: Layer) {
        self.desired_max = layer.min((MAX_LAYERS - 1) as Layer);
    }

    pub fn desired_max(&self) -> Layer {
        self.desired_max
    }

    pub fn set_allocated_max(&mut self, layer: Layer) {
        self.allocated_max = layer.min((MAX_LAYERS - 1) as Layer);
    }

    /// Subscriber disabled the track (or allocator paused it).
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.current = None;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_available(&mut self, layer: Layer, available: bool) {
        if let Some(a) = self.available.get_mut(layer as usize) {
            *a = available;
        }
        if !available && self.current == Some(layer) {
            // current layer stopped: wait for a keyframe on the new target
            self.current = None;
        }
    }

    pub fn is_available(&self, layer: Layer) -> bool {
        self.available.get(layer as usize).copied().unwrap_or(false)
    }

    /// The layer we want to be forwarding right now.
    pub fn target(&self) -> Option<Layer> {
        if self.paused {
            return None;
        }
        let cap = self.desired_max.min(self.allocated_max);
        // best available at or below the cap, else the lowest available above it
        (0..=cap)
            .rev()
            .find(|&l| self.is_available(l))
            .or_else(|| (cap + 1..MAX_LAYERS as Layer).find(|&l| self.is_available(l)))
    }

    /// Whether a keyframe on the target layer is needed to make progress.
    pub fn needs_keyframe(&self) -> Option<Layer> {
        match (self.target(), self.current) {
            (Some(t), c) if c != Some(t) => Some(t),
            _ => None,
        }
    }

    /// Decide what to do with a packet from `layer`.
    pub fn on_packet(&mut self, layer: Layer, keyframe: bool) -> Decision {
        if self.paused {
            return Decision::Drop;
        }
        // a layer that sends is available
        if let Some(a) = self.available.get_mut(layer as usize) {
            *a = true;
        }
        let target = self.target();
        if target == Some(layer) && self.current != Some(layer) {
            if keyframe {
                self.current = Some(layer);
                return Decision::SwitchAndForward;
            }
            return if self.current == Some(layer) { Decision::Forward } else { self.keep_current(layer) };
        }
        self.keep_current(layer)
    }

    fn keep_current(&self, layer: Layer) -> Decision {
        if self.current == Some(layer) { Decision::Forward } else { Decision::Drop }
    }
}

/// Map LiveKit's `VideoQuality` (LOW=0, MEDIUM=1, HIGH=2, OFF=3) to a layer cap.
pub fn layer_for_quality(quality: i32) -> Option<Layer> {
    match quality {
        0 => Some(0),
        1 => Some(1),
        2 => Some(2),
        _ => None,
    }
}

/// Pick the smallest layer whose dimensions cover the requested size,
/// given `(width, height)` per layer (index = layer). Mirrors LiveKit's
/// adaptive-stream behaviour of choosing by the larger requested dimension.
pub fn layer_for_dimensions(layers: &[(u32, u32)], width: u32, height: u32) -> Layer {
    let want = width.max(height);
    for (i, &(w, h)) in layers.iter().enumerate() {
        if w.max(h) >= want {
            return i as Layer;
        }
    }
    layers.len().saturating_sub(1) as Layer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_keyframe_then_switches() {
        let mut s = LayerSelector::new();
        s.set_available(0, true);
        s.set_available(2, true);
        assert_eq!(s.target(), Some(2));
        assert_eq!(s.on_packet(2, false), Decision::Drop);
        assert_eq!(s.needs_keyframe(), Some(2));
        assert_eq!(s.on_packet(2, true), Decision::SwitchAndForward);
        assert_eq!(s.on_packet(2, false), Decision::Forward);
        assert_eq!(s.on_packet(0, true), Decision::Drop);

        // subscriber wants low quality now
        s.set_desired_max(0);
        assert_eq!(s.on_packet(2, false), Decision::Forward, "keep current until switch point");
        assert_eq!(s.on_packet(0, false), Decision::Drop);
        assert_eq!(s.on_packet(0, true), Decision::SwitchAndForward);
        assert_eq!(s.on_packet(2, true), Decision::Drop);
    }

    #[test]
    fn falls_back_when_layer_stops() {
        let mut s = LayerSelector::new();
        for l in 0..3 {
            s.set_available(l, true);
        }
        s.on_packet(2, true);
        s.set_available(2, false);
        assert_eq!(s.current(), None);
        assert_eq!(s.target(), Some(1));
        assert_eq!(s.on_packet(1, true), Decision::SwitchAndForward);
    }

    #[test]
    fn dims() {
        let layers = [(320, 180), (640, 360), (1280, 720)];
        assert_eq!(layer_for_dimensions(&layers, 300, 100), 0);
        assert_eq!(layer_for_dimensions(&layers, 600, 400), 1);
        assert_eq!(layer_for_dimensions(&layers, 4000, 2000), 2);
    }
}
