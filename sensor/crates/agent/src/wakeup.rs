//! Wakeup link (phase 16.5): the request thread a client call's I/O thread
//! woke once it had read the response (bpf/wakeup.bpf.c).
//!
//! Lettuce, gRPC-Java and netty's WebClient send and read on an I/O thread,
//! so a client span names that thread and core-api cannot link it to the
//! request by thread. The thread the read woke is the one waiting for the
//! answer: a client span carries it as `artemis.caller.thread.id`, and only
//! when its read woke exactly one other thread of the process.

use std::collections::{HashMap, VecDeque};

/// The probe's time and the capture's time for one read differ by the two
/// probes on tcp_cleanup_rbuf running one after the other.
const SAME_READ_NS: u64 = 50_000;
/// Wakes older than this are dropped; a window's spans are read every few
/// seconds, and a wake may be read just after its span.
const KEEP_NS: u64 = 120_000_000_000;
/// Wakes kept per process thread, and threads kept in all.
const PER_THREAD: usize = 256;
const THREAD_LIMIT: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wake {
    pub read_ns: u64,
    pub wake_ns: u64,
    pub tgid: u32,
    pub waker: u32,
    pub wakee: u32,
}

/// `struct wake_event` in bpf/wakeup.bpf.c.
pub fn decode(data: &[u8]) -> Option<Wake> {
    if data.len() < 32 {
        return None;
    }
    let u64_at = |i: usize| u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
    let u32_at = |i: usize| u32::from_ne_bytes(data[i..i + 4].try_into().unwrap());
    Some(Wake {
        read_ns: u64_at(0),
        wake_ns: u64_at(8),
        tgid: u32_at(16),
        waker: u32_at(20),
        wakee: u32_at(24),
    })
}

#[derive(Default)]
pub struct Wakes {
    by_thread: HashMap<(u32, u32), VecDeque<Wake>>,
    pub received: u64,
    pub lost: u64,
    /// Client spans given a caller, and those whose read woke several threads.
    pub linked: u64,
    pub ambiguous: u64,
}

impl Wakes {
    pub fn push(&mut self, w: Wake) {
        self.received += 1;
        if self.by_thread.len() >= THREAD_LIMIT && !self.by_thread.contains_key(&(w.tgid, w.waker))
        {
            return;
        }
        let q = self.by_thread.entry((w.tgid, w.waker)).or_default();
        if q.len() == PER_THREAD {
            q.pop_front();
        }
        q.push_back(w);
    }

    /// The one thread `tid` of `tgid` woke after its read at `at`, if exactly one.
    pub fn caller(&mut self, tgid: u32, tid: u32, at: u64) -> Option<u32> {
        let q = self.by_thread.get(&(tgid, tid))?;
        let mut found: Option<u32> = None;
        for w in q.iter().filter(|w| w.read_ns.abs_diff(at) <= SAME_READ_NS) {
            match found {
                None => found = Some(w.wakee),
                Some(t) if t == w.wakee => {}
                Some(_) => {
                    self.ambiguous += 1;
                    return None;
                }
            }
        }
        if found.is_some() {
            self.linked += 1;
        }
        found
    }

    /// Forgets wakes older than KEEP_NS before `now`.
    pub fn prune(&mut self, now: u64) {
        let cutoff = now.saturating_sub(KEEP_NS);
        self.by_thread.retain(|_, q| {
            while q.front().is_some_and(|w| w.wake_ns < cutoff) {
                q.pop_front();
            }
            !q.is_empty()
        });
    }
}

/// Loads bpf/wakeup.bpf.o and reads its events on a thread; Linux only.
#[cfg(target_os = "linux")]
pub mod probe {
    use super::{decode, Wakes};
    use aya::maps::PerfEventArray;
    use aya::programs::{KProbe, RawTracePoint};
    use aya::Ebpf;
    use std::os::fd::AsRawFd;
    use std::sync::{Arc, Mutex};

    static OBJECT: &[u8] = aya::include_bytes_aligned!("../../../bpf/wakeup.bpf.o");

    pub fn start() -> Result<Arc<Mutex<Wakes>>, String> {
        crate::flows::probe::raise_memlock();
        let mut bpf = Ebpf::load(OBJECT).map_err(|e| format!("loading eBPF: {e:?}"))?;
        let p: &mut KProbe = bpf
            .program_mut("on_wake_read")
            .ok_or("no program on_wake_read")?
            .try_into()
            .map_err(|e| format!("on_wake_read: {e}"))?;
        p.load().map_err(|e| format!("on_wake_read: {e}"))?;
        p.attach("tcp_cleanup_rbuf", 0)
            .map_err(|e| format!("on_wake_read: {e:?}"))?;
        let p: &mut RawTracePoint = bpf
            .program_mut("on_waking")
            .ok_or("no program on_waking")?
            .try_into()
            .map_err(|e| format!("on_waking: {e}"))?;
        p.load().map_err(|e| format!("on_waking: {e}"))?;
        p.attach("sched_waking")
            .map_err(|e| format!("on_waking: {e:?}"))?;
        let mut events =
            PerfEventArray::try_from(bpf.take_map("wake_events").ok_or("no wake event map")?)
                .map_err(|e| e.to_string())?;
        let mut buffers = Vec::new();
        for cpu in aya::util::online_cpus().map_err(|(_, e)| e.to_string())? {
            // 16 pages (64 KiB) per CPU: about 2,000 wakes between reads.
            buffers.push(
                events
                    .open(cpu, Some(16))
                    .map_err(|e| format!("wake perf buffer: {e}"))?,
            );
        }
        let wakes = Arc::new(Mutex::new(Wakes::default()));
        let shared = Arc::clone(&wakes);
        std::thread::Builder::new()
            .name("wakeup".into())
            .spawn(move || {
                // The programs stay attached while `bpf` lives.
                let _bpf = bpf;
                let mut pollfds: Vec<_> = buffers
                    .iter()
                    .map(|b| libc::pollfd {
                        fd: b.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                let mut samples: Vec<_> = (0..64)
                    .map(|_| bytes::BytesMut::with_capacity(64))
                    .collect();
                loop {
                    if !buffers.iter().any(|b| b.readable()) {
                        // SAFETY: pollfds holds descriptors owned by buffers,
                        // which live as long as this loop.
                        unsafe {
                            libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 200)
                        };
                    }
                    let mut batch = Vec::new();
                    let mut lost = 0u64;
                    for buffer in &mut buffers {
                        while buffer.readable() {
                            match buffer.read_events(&mut samples) {
                                Ok(ev) => {
                                    lost += ev.lost as u64;
                                    batch.extend(
                                        samples.iter().take(ev.read).filter_map(|d| decode(d)),
                                    );
                                    if ev.read < samples.len() {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    if batch.is_empty() && lost == 0 {
                        continue;
                    }
                    if let Ok(mut w) = shared.lock() {
                        w.lost += lost;
                        for e in batch {
                            w.push(e);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(wakes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wake(read_ns: u64, waker: u32, wakee: u32) -> Wake {
        Wake {
            read_ns,
            wake_ns: read_ns + 300_000,
            tgid: 10,
            waker,
            wakee,
        }
    }

    #[test]
    fn the_one_thread_a_read_woke_is_the_caller() {
        let mut w = Wakes::default();
        w.push(wake(1_000_000, 7, 21));
        w.push(wake(5_000_000, 7, 22));
        assert_eq!(w.caller(10, 7, 1_000_010), Some(21));
        assert_eq!(w.caller(10, 7, 5_000_000), Some(22));
        // Another read, another thread, another process: nothing.
        assert_eq!(w.caller(10, 7, 3_000_000), None);
        assert_eq!(w.caller(10, 8, 1_000_000), None);
        assert_eq!(w.caller(11, 7, 1_000_000), None);
        assert_eq!(w.linked, 2);
    }

    #[test]
    fn a_read_that_woke_several_threads_links_nothing() {
        let mut w = Wakes::default();
        w.push(wake(1_000_000, 7, 21));
        w.push(wake(1_000_000, 7, 21));
        assert_eq!(
            w.caller(10, 7, 1_000_000),
            Some(21),
            "the same thread twice is one caller"
        );
        w.push(wake(9_000_000, 7, 21));
        w.push(wake(9_000_000, 7, 22));
        assert_eq!(w.caller(10, 7, 9_000_000), None);
        assert_eq!(w.ambiguous, 1);
    }

    #[test]
    fn old_wakes_are_forgotten() {
        let mut w = Wakes::default();
        w.push(wake(1_000_000, 7, 21));
        w.prune(1_000_000 + KEEP_NS + 1_000_000);
        assert_eq!(w.caller(10, 7, 1_000_000), None);
        assert!(w.by_thread.is_empty());
    }

    #[test]
    fn decodes_the_probe_record() {
        let mut d = Vec::new();
        d.extend_from_slice(&5u64.to_ne_bytes());
        d.extend_from_slice(&6u64.to_ne_bytes());
        for v in [10u32, 7, 21, 0] {
            d.extend_from_slice(&v.to_ne_bytes());
        }
        assert_eq!(
            decode(&d),
            Some(Wake {
                read_ns: 5,
                wake_ns: 6,
                tgid: 10,
                waker: 7,
                wakee: 21
            })
        );
        assert_eq!(decode(&d[..31]), None);
    }
}
