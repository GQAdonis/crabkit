//! Items of a participant's signal queue.
//!
//! Most signal messages are addressed to one participant and queued as an
//! [`SignalItem::Owned`] message. A room-wide broadcast whose content is the
//! same for every receiver (a ParticipantUpdate batch, a RoomUpdate, a
//! SpeakersChanged) is built once as a [`SharedSignal`] and queued by
//! reference: in a 10k-participant room that is one message and one
//! protobuf/JSON encoding instead of 10k deep copies and 10k encodings. The
//! first writer to need an encoding produces it; the others reuse its bytes.

use std::cell::OnceCell;
use std::rc::Rc;

use bytes::Bytes;
use crabkit_proto as pb;
use prost::Message as _;

/// A signal message shared by several receivers, with its encodings cached.
pub struct SharedSignal {
    msg: pb::SignalResponse,
    /// protobuf size, computed once (queue byte accounting)
    len: usize,
    proto: OnceCell<Bytes>,
    /// `None`: the JSON encoder refused the message
    json: OnceCell<Option<Bytes>>,
}

impl SharedSignal {
    pub fn new(message: pb::signal_response::Message) -> Rc<Self> {
        let msg = pb::SignalResponse { message: Some(message) };
        let len = msg.encoded_len();
        Rc::new(Self { msg, len, proto: OnceCell::new(), json: OnceCell::new() })
    }

    pub fn message(&self) -> &pb::SignalResponse {
        &self.msg
    }

    /// Protobuf encoding (`encode_to_vec`), produced on first use.
    pub fn proto(&self) -> Bytes {
        self.proto.get_or_init(|| Bytes::from(self.msg.encode_to_vec())).clone()
    }

    /// JSON encoding by `encode`, produced on first use (the encoder must be
    /// the same for every caller: it is only run once).
    pub fn json(&self, encode: impl FnOnce(&pb::SignalResponse) -> Option<Vec<u8>>) -> Option<Bytes> {
        self.json.get_or_init(|| encode(&self.msg).map(Bytes::from)).clone()
    }

    /// Whether the protobuf encoding has been produced.
    pub fn proto_cached(&self) -> bool {
        self.proto.get().is_some()
    }
}

/// One message in a participant's signal queue.
// unboxed, as the queue always held its messages: boxing would cost an
// allocation per owned message
#[allow(clippy::large_enum_variant)]
pub enum SignalItem {
    /// addressed to this participant alone
    Owned(pb::SignalResponse),
    /// a broadcast identical for every receiver
    Shared(Rc<SharedSignal>),
}

impl SignalItem {
    pub fn message(&self) -> &pb::SignalResponse {
        match self {
            Self::Owned(m) => m,
            Self::Shared(s) => &s.msg,
        }
    }

    /// The message by value (a clone if other receivers still hold it).
    pub fn into_message(self) -> pb::SignalResponse {
        match self {
            Self::Owned(m) => m,
            Self::Shared(s) => Rc::try_unwrap(s).map_or_else(|s| s.msg.clone(), |s| s.msg),
        }
    }

    /// Protobuf size of the message (what it costs in a queue's byte budget).
    pub fn encoded_len(&self) -> usize {
        match self {
            Self::Owned(m) => m.encoded_len(),
            Self::Shared(s) => s.len,
        }
    }

    /// Protobuf encoding (cached for a shared message).
    pub fn proto(&self) -> Bytes {
        match self {
            Self::Owned(m) => Bytes::from(m.encode_to_vec()),
            Self::Shared(s) => s.proto(),
        }
    }

    /// JSON encoding by `encode` (cached for a shared message).
    pub fn json(&self, encode: impl FnOnce(&pb::SignalResponse) -> Option<Vec<u8>>) -> Option<Bytes> {
        match self {
            Self::Owned(m) => encode(m).map(Bytes::from),
            Self::Shared(s) => s.json(encode),
        }
    }
}

impl From<pb::SignalResponse> for SignalItem {
    fn from(m: pb::SignalResponse) -> Self {
        Self::Owned(m)
    }
}

impl std::ops::Deref for SignalItem {
    type Target = pb::SignalResponse;

    fn deref(&self) -> &pb::SignalResponse {
        self.message()
    }
}

impl std::fmt::Debug for SignalItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Owned(m) => f.debug_tuple("Owned").field(m).finish(),
            Self::Shared(s) => f.debug_tuple("Shared").field(&s.msg).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::LocalQueue;
    use pb::signal_response::Message as Resp;

    fn update(n: usize) -> Resp {
        Resp::Update(pb::ParticipantUpdate {
            participants: (0..n)
                .map(|i| pb::ParticipantInfo {
                    sid: format!("PA_{i}"),
                    identity: format!("user-{i}"),
                    name: format!("User {i}"),
                    metadata: "{\"k\":\"v\"}".into(),
                    state: pb::participant_info::State::Active as i32,
                    joined_at_ms: 1_700_000_000_000 + i as i64,
                    ..Default::default()
                })
                .collect(),
        })
    }

    #[test]
    fn receivers_share_one_message_and_one_encoding() {
        let shared = SharedSignal::new(update(10));
        let queues: Vec<_> = (0..100).map(|_| LocalQueue::signal()).collect();
        for q in &queues {
            assert!(q.push(SignalItem::Shared(shared.clone())));
        }
        assert_eq!(Rc::strong_count(&shared), 101, "one allocation, referenced by every queue");
        assert!(!shared.proto_cached());
        let first = queues[0].take_all().remove(0).proto();
        assert!(shared.proto_cached());
        for q in &queues[1..] {
            let b = q.take_all().remove(0).proto();
            assert_eq!(b.as_ptr(), first.as_ptr(), "encoded once, bytes reused");
        }
        let mut runs = 0;
        for _ in 0..3 {
            shared.json(|m| {
                runs += 1;
                Some(format!("{}", m.encoded_len()).into_bytes())
            });
        }
        assert_eq!(runs, 1, "JSON encoded once");
    }

    #[test]
    fn shared_encoding_matches_owned() {
        let msg = pb::SignalResponse { message: Some(update(25)) };
        let shared = SignalItem::Shared(SharedSignal::new(update(25)));
        let owned = SignalItem::Owned(msg.clone());
        assert_eq!(&*shared.proto(), msg.encode_to_vec().as_slice());
        assert_eq!(shared.proto(), owned.proto());
        assert_eq!(shared.encoded_len(), msg.encoded_len());
        assert_eq!(shared.message(), &msg);
        assert_eq!(shared.into_message(), msg);
    }

    #[test]
    fn shared_counts_full_size_in_every_queue() {
        // the byte budget bounds a receiver's lag, so a shared message counts
        // its full size in each queue it sits in, as an owned copy would
        let big = SharedSignal::new(Resp::RefreshToken("x".repeat(crate::queue::SIGNAL_QUEUE_MAX_BYTES / 2)));
        let (a, b) = (LocalQueue::signal(), LocalQueue::signal());
        for q in [&a, &b] {
            assert!(q.push(SignalItem::Shared(big.clone())));
            assert!(q.queued_bytes() > crate::queue::SIGNAL_QUEUE_MAX_BYTES / 2);
        }
        // b keeps up, a does not
        let _ = b.take_all();
        assert!(b.push(SignalItem::Shared(big.clone())));
        assert!(!a.push(SignalItem::Shared(big.clone())));
        assert!(a.overflowed() && a.is_closed() && a.is_empty());
        assert!(!b.overflowed());
        drop(a);
        assert_eq!(Rc::strong_count(&big), 2, "a dropped its backlog");
    }

    #[test]
    fn shared_counts_toward_item_limit() {
        let small = SharedSignal::new(Resp::Pong(1));
        let q = LocalQueue::signal();
        for _ in 0..crate::queue::SIGNAL_QUEUE_MAX_ITEMS {
            assert!(q.push(SignalItem::Shared(small.clone())));
        }
        assert!(!q.push(SignalItem::Shared(small.clone())));
        assert!(q.overflowed());
        assert_eq!(Rc::strong_count(&small), 1);
    }

    /// Cost of one ParticipantUpdate broadcast to 10k receivers, per-receiver
    /// copies + encodes (before) vs one shared message (after).
    /// `cargo test -p crabkit-rtc --release -- --ignored broadcast_10k --nocapture`
    #[test]
    #[ignore]
    fn broadcast_10k_timing() {
        use std::time::Instant;
        const N: usize = 10_000;
        let infos = update(50);
        let queues: Vec<_> = (0..N).map(|_| LocalQueue::signal()).collect();

        let t = Instant::now();
        for q in &queues {
            q.push(SignalItem::Owned(pb::SignalResponse { message: Some(infos.clone()) }));
        }
        let mut bytes = 0;
        for q in &queues {
            for m in q.take_all() {
                bytes += m.proto().len();
            }
        }
        let before = t.elapsed();

        let t = Instant::now();
        let shared = SharedSignal::new(infos.clone());
        for q in &queues {
            q.push(SignalItem::Shared(shared.clone()));
        }
        drop(shared);
        let mut bytes2 = 0;
        for q in &queues {
            for m in q.take_all() {
                bytes2 += m.proto().len();
            }
        }
        let after = t.elapsed();
        assert_eq!(bytes, bytes2);
        println!("10k-receiver ParticipantUpdate (50 infos): owned {before:?}, shared {after:?}");
    }
}
