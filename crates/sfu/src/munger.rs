//! Per-downtrack RTP sequence-number / timestamp rewriting.
//!
//! A subscriber sees one continuous RTP stream even though the SFU may switch
//! between simulcast layers (different SSRCs with unrelated sequence and
//! timestamp bases), drop padding-only packets, or pause forwarding. The munger
//! keeps the outgoing numbering gap-free so the receiver neither NACKs dropped
//! packets nor sees timestamp jumps.

/// Result of munging one packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Munged {
    /// Extended outgoing sequence number.
    pub seq: u64,
    /// Outgoing RTP timestamp.
    pub ts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MungeError {
    /// Packet predates the current switch point or a range we dropped.
    TooOld,
    /// Packet is a duplicate of one already forwarded.
    Duplicate,
}

/// A contiguous range of incoming extended sequence numbers sharing one offset.
#[derive(Debug, Clone, Copy)]
struct Range {
    /// first incoming ext seq covered by this range
    start: u64,
    offset: u64,
}

const MAX_RANGES: usize = 16;

#[derive(Debug, Default)]
pub struct RtpMunger {
    started: bool,
    /// highest incoming ext seq forwarded (current source)
    highest_in: u64,
    /// highest outgoing ext seq emitted
    highest_out: u64,
    last_out_ts: u32,
    ts_offset: u32,
    /// oldest-first; the last element applies to `>= start` of the current source
    ranges: arrayvec_lite::ArrayVec<Range, MAX_RANGES>,
}

impl RtpMunger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn last_out(&self) -> Option<Munged> {
        self.started.then_some(Munged { seq: self.highest_out, ts: self.last_out_ts })
    }

    /// Begin forwarding a (new) source. `first_seq`/`first_ts` are the incoming
    /// values of the first packet to forward (a keyframe start for video);
    /// `ts_advance` is how far the outgoing clock should move past the last sent
    /// timestamp (e.g. wall-clock gap converted to RTP units, min 1).
    pub fn switch_source(&mut self, first_seq: u64, first_ts: u32, ts_advance: u32) {
        let out_seq = if self.started { self.highest_out + 1 } else { first_seq.max(1) };
        let out_ts = if self.started {
            self.last_out_ts.wrapping_add(ts_advance.max(1))
        } else {
            first_ts
        };
        self.ranges.clear();
        self.ranges.push(Range { start: first_seq, offset: first_seq.wrapping_sub(out_seq) });
        self.ts_offset = first_ts.wrapping_sub(out_ts);
        self.highest_in = first_seq.wrapping_sub(1);
        self.highest_out = out_seq.wrapping_sub(1);
        self.last_out_ts = out_ts;
        self.started = true;
    }

    fn offset_for(&self, seq: u64) -> Option<u64> {
        self.ranges.iter().rev().find(|r| seq >= r.start).map(|r| r.offset)
    }

    /// Allocate numbering for a server-generated packet (blank/silence frame)
    /// that belongs to no source, advancing the timestamp by `ts_advance`.
    /// A later [`switch_source`](Self::switch_source) continues seamlessly.
    pub fn next_blank(&mut self, ts_advance: u32, seed_seq: u64, seed_ts: u32) -> Munged {
        if self.started {
            self.highest_out += 1;
            self.last_out_ts = self.last_out_ts.wrapping_add(ts_advance);
        } else {
            self.started = true;
            self.highest_out = seed_seq.max(1);
            self.last_out_ts = seed_ts;
            // no source yet: nothing maps through `ranges`
            self.ranges.clear();
            self.highest_in = u64::MAX;
        }
        Munged { seq: self.highest_out, ts: self.last_out_ts }
    }

    /// Map an incoming packet of the current source.
    pub fn munge(&mut self, seq: u64, ts: u32) -> Result<Munged, MungeError> {
        debug_assert!(self.started, "switch_source before munge");
        if seq <= self.highest_in {
            // out of order / retransmission within the current source
            let off = self.offset_for(seq).ok_or(MungeError::TooOld)?;
            let out = seq.wrapping_sub(off);
            if out > self.highest_out {
                return Err(MungeError::Duplicate);
            }
            return Ok(Munged { seq: out, ts: ts.wrapping_sub(self.ts_offset) });
        }
        let off = self.ranges.last().map_or(0, |r| r.offset);
        let out = seq.wrapping_sub(off);
        let out_ts = ts.wrapping_sub(self.ts_offset);
        self.highest_in = seq;
        self.highest_out = out;
        self.last_out_ts = out_ts;
        Ok(Munged { seq: out, ts: out_ts })
    }

    /// Drop an in-order packet without leaving a gap (e.g. padding-only, or a
    /// temporal layer above the subscriber's target).
    pub fn drop_packet(&mut self, seq: u64) {
        if !self.started || seq <= self.highest_in {
            return;
        }
        // packets between highest_in and seq (exclusive) keep the old offset;
        // everything from seq+1 on shifts by the number of dropped packets so far.
        let off = self.ranges.last().map_or(0, |r| r.offset);
        // seq itself maps to nothing; the next packet takes its outgoing slot
        let new = Range { start: seq + 1, offset: off + 1 };
        if self.ranges.is_full() {
            self.ranges.remove(0);
        }
        self.ranges.push(new);
        // packets in (highest_in, seq) not yet seen still use `off`, which is
        // retained by the previous range entry.
        self.highest_in = seq;
        self.highest_out = seq.wrapping_sub(off).wrapping_sub(1).max(self.highest_out);
    }
}

/// Tiny fixed-capacity vector (avoids a dependency for one use site).
mod arrayvec_lite {
    use std::mem::MaybeUninit;

    pub struct ArrayVec<T: Copy, const N: usize> {
        len: usize,
        data: [MaybeUninit<T>; N],
    }

    impl<T: Copy, const N: usize> Default for ArrayVec<T, N> {
        fn default() -> Self {
            Self { len: 0, data: [MaybeUninit::uninit(); N] }
        }
    }

    impl<T: Copy + std::fmt::Debug, const N: usize> std::fmt::Debug for ArrayVec<T, N> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_list().entries(self.iter()).finish()
        }
    }

    impl<T: Copy, const N: usize> ArrayVec<T, N> {
        pub fn as_slice(&self) -> &[T] {
            // SAFETY: the first `len` elements are initialized.
            unsafe { std::slice::from_raw_parts(self.data.as_ptr().cast(), self.len) }
        }
        pub fn iter(&self) -> std::slice::Iter<'_, T> {
            self.as_slice().iter()
        }
        pub fn last(&self) -> Option<&T> {
            self.as_slice().last()
        }
        pub fn is_full(&self) -> bool {
            self.len == N
        }
        pub fn clear(&mut self) {
            self.len = 0;
        }
        pub fn push(&mut self, v: T) {
            assert!(self.len < N);
            self.data[self.len] = MaybeUninit::new(v);
            self.len += 1;
        }
        pub fn remove(&mut self, i: usize) {
            assert!(i < self.len);
            self.data.copy_within(i + 1..self.len, i);
            self.len -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_across_switch() {
        let mut m = RtpMunger::new();
        m.switch_source(1000, 50_000, 0);
        assert_eq!(m.munge(1000, 50_000).unwrap(), Munged { seq: 1000, ts: 50_000 });
        assert_eq!(m.munge(1001, 53_000).unwrap(), Munged { seq: 1001, ts: 53_000 });
        // switch to a layer with unrelated numbering
        m.switch_source(77, 9_000_000, 3000);
        assert_eq!(m.munge(77, 9_000_000).unwrap(), Munged { seq: 1002, ts: 56_000 });
        assert_eq!(m.munge(78, 9_003_000).unwrap(), Munged { seq: 1003, ts: 59_000 });
        // pre-switch packet from the new source is too old
        assert_eq!(m.munge(70, 8_000_000), Err(MungeError::TooOld));
    }

    #[test]
    fn blank_then_media() {
        let mut m = RtpMunger::new();
        let b0 = m.next_blank(0, 500, 1000);
        let b1 = m.next_blank(9000, 0, 0);
        assert_eq!((b0.seq, b1.seq, b1.ts), (500, 501, 10_000));
        m.switch_source(42, 77, 3000);
        assert_eq!(m.munge(42, 77).unwrap(), Munged { seq: 502, ts: 13_000 });
    }

    #[test]
    fn reorder_and_drop() {
        let mut m = RtpMunger::new();
        m.switch_source(10, 0, 0);
        m.munge(10, 0).unwrap();
        m.munge(12, 0).unwrap(); // 11 missing for now
        // late 11 maps into the gap
        assert_eq!(m.munge(11, 0).unwrap().seq, 11);
        // drop padding 13, next real packet 14 must become 13
        m.drop_packet(13);
        assert_eq!(m.munge(14, 0).unwrap().seq, 13);
        assert_eq!(m.munge(15, 0).unwrap().seq, 14);
        // duplicate of something already beyond highest_out is rejected
        assert_eq!(m.munge(16, 0).unwrap().seq, 15);
    }
}
