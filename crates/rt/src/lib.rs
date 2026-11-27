//! Thread-per-core runtime.
//!
//! The server runs `N` *shards*. Each shard is one OS thread, optionally pinned
//! to a CPU, driving its own single-threaded compio (io_uring) runtime. Shards
//! share nothing on the hot path: a room — with all its participants, tracks
//! and WebRTC sessions — lives on exactly one shard, so media forwarding never
//! takes a lock or crosses a cache line owned by another core.
//!
//! The only cross-shard communication is through per-shard crossfire MPSC
//! mailboxes ([`Mesh`]), used for control-plane traffic (handing a freshly
//! accepted signaling socket to the room's shard, API requests, stats).

use std::collections::HashSet;
use std::future::Future;
use std::io;
use std::sync::Arc;
use std::thread::JoinHandle;

pub use compio;
pub use crossfire;

use crossfire::mpsc::List;
use crossfire::{AsyncRx, MTx};

/// Index of a shard, `0..n`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShardId(pub u16);

impl ShardId {
    #[inline]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl std::fmt::Display for ShardId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "shard-{}", self.0)
    }
}

/// Senders to every shard's mailbox. Cheap to clone; `Send + Sync`.
pub struct Mesh<M: Send + 'static> {
    tx: Arc<[MTx<List<M>>]>,
}

impl<M: Send + 'static> Clone for Mesh<M> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone() }
    }
}

impl<M: Send + 'static> Mesh<M> {
    #[inline]
    pub fn len(&self) -> usize {
        self.tx.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tx.is_empty()
    }

    /// Post a message to `shard`. Never blocks (mailboxes are unbounded: control
    /// plane traffic is low-rate and must never deadlock two shards).
    ///
    /// Returns the message back if that shard has shut down.
    #[inline]
    pub fn send(&self, shard: ShardId, msg: M) -> Result<(), M> {
        self.tx[shard.index()].send(msg).map_err(|e| e.0)
    }

    pub fn shards(&self) -> impl ExactSizeIterator<Item = ShardId> + use<M> {
        (0..self.tx.len() as u16).map(ShardId)
    }
}

/// Everything a shard's main future receives.
pub struct ShardCtx<M: Send + 'static> {
    pub id: ShardId,
    pub mesh: Mesh<M>,
    pub inbox: AsyncRx<List<M>>,
}

/// Runtime settings.
#[derive(Debug, Clone)]
pub struct RtConfig {
    /// Number of shards; `0` = one per available CPU.
    pub threads: usize,
    /// Pin shard `i` to the i-th CPU in the process's affinity mask.
    pub pin: bool,
    /// io_uring submission queue entries per shard.
    pub ring_entries: u32,
}

impl Default for RtConfig {
    fn default() -> Self {
        Self { threads: 0, pin: true, ring_entries: 4096 }
    }
}

impl RtConfig {
    pub fn resolved_threads(&self) -> usize {
        if self.threads > 0 {
            self.threads
        } else {
            std::thread::available_parallelism().map_or(1, |n| n.get())
        }
    }
}

/// Running shards; join to wait for shutdown.
pub struct Runtime<M: Send + 'static> {
    pub mesh: Mesh<M>,
    threads: Vec<JoinHandle<()>>,
}

impl<M: Send + 'static> Runtime<M> {
    /// Spawn the shards. `main` is invoked once per shard *on that shard's
    /// thread* and its future is driven to completion there.
    pub fn start<F, Fut>(cfg: &RtConfig, main: F) -> io::Result<Self>
    where
        F: Fn(ShardCtx<M>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let n = cfg.resolved_threads();
        assert!(n <= u16::MAX as usize, "too many shards");
        let cpus = cpu_list();

        let mut txs = Vec::with_capacity(n);
        let mut rxs = Vec::with_capacity(n);
        for _ in 0..n {
            let (tx, rx) = crossfire::mpsc::unbounded_async::<M>();
            txs.push(tx);
            rxs.push(rx);
        }
        let mesh = Mesh { tx: txs.into() };
        let main = Arc::new(main);

        let mut threads = Vec::with_capacity(n);
        for (i, inbox) in rxs.into_iter().enumerate() {
            let id = ShardId(i as u16);
            let mesh = mesh.clone();
            let main = main.clone();
            let cpu = (cfg.pin && !cpus.is_empty()).then(|| cpus[i % cpus.len()]);
            let ring_entries = cfg.ring_entries;
            let handle = std::thread::Builder::new()
                .name(format!("crabkit-{i}"))
                .spawn(move || {
                    let mut proactor = compio::driver::ProactorBuilder::new();
                    proactor.capacity(ring_entries).coop_taskrun(true).single_issuer(true);
                    let mut builder = compio::runtime::RuntimeBuilder::new();
                    builder.with_proactor(proactor);
                    if let Some(cpu) = cpu {
                        builder.thread_affinity(HashSet::from([cpu]));
                    }
                    let rt = match builder.build() {
                        Ok(rt) => rt,
                        Err(e) => {
                            tracing::error!(shard = i, "failed to build runtime: {e}");
                            return;
                        }
                    };
                    tracing::debug!(shard = i, ?cpu, "shard started");
                    rt.block_on(main(ShardCtx { id, mesh, inbox }));
                })?;
            threads.push(handle);
        }
        Ok(Self { mesh, threads })
    }

    pub fn join(self) {
        for t in self.threads {
            let _ = t.join();
        }
    }
}

/// CPUs this process may run on, in order.
fn cpu_list() -> Vec<usize> {
    // SAFETY: plain libc calls on a zeroed, properly sized cpu_set_t.
    #[cfg(target_os = "linux")]
    unsafe {
        let mut set: libc_cpu::cpu_set_t = std::mem::zeroed();
        if libc_cpu::sched_getaffinity(0, size_of::<libc_cpu::cpu_set_t>(), &mut set) == 0 {
            return (0..libc_cpu::CPU_SETSIZE as usize)
                .filter(|&c| libc_cpu::cpu_isset(c, &set))
                .collect();
        }
    }
    (0..std::thread::available_parallelism().map_or(1, |n| n.get())).collect()
}

#[cfg(target_os = "linux")]
mod libc_cpu {
    pub const CPU_SETSIZE: i32 = 1024;
    #[repr(C)]
    pub struct cpu_set_t {
        bits: [u64; 16],
    }
    pub fn cpu_isset(cpu: usize, set: &cpu_set_t) -> bool {
        set.bits[cpu / 64] & (1 << (cpu % 64)) != 0
    }
    unsafe extern "C" {
        pub fn sched_getaffinity(pid: i32, size: usize, set: *mut cpu_set_t) -> i32;
    }
}

/// Stable shard assignment for a room name (FNV-1a; independent of process
/// hash seeds so every shard — and every node — agrees).
pub fn shard_for(key: &str, shards: usize) -> ShardId {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    ShardId((h % shards as u64) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_receive_messages() {
        let cfg = RtConfig { threads: 3, pin: false, ring_entries: 64 };
        let (done_tx, done_rx) = std::sync::mpsc::channel::<(u16, u32)>();
        let done_tx = std::sync::Mutex::new(done_tx);
        let done_tx = Arc::new(done_tx);
        let rt = Runtime::<u32>::start(&cfg, move |ctx| {
            let done = done_tx.lock().unwrap().clone();
            async move {
                // every shard posts its id to the next shard
                let next = ShardId((ctx.id.0 + 1) % ctx.mesh.len() as u16);
                ctx.mesh.send(next, u32::from(ctx.id.0) + 100).unwrap();
                let got = ctx.inbox.recv().await.unwrap();
                done.send((ctx.id.0, got)).unwrap();
            }
        })
        .unwrap();
        let mut got: Vec<_> = (0..3).map(|_| done_rx.recv().unwrap()).collect();
        got.sort();
        assert_eq!(got, vec![(0, 102), (1, 100), (2, 101)]);
        rt.join();
    }

    #[test]
    fn stable_sharding() {
        assert_eq!(shard_for("room-a", 16), shard_for("room-a", 16));
    }
}
