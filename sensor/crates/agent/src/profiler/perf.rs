//! CPU-clock sampling with `perf_event_open`, one event per CPU, read from
//! its ring buffer.

use super::{Profiler, Sample, HZ};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const PERF_TYPE_SOFTWARE: u32 = 1;
const PERF_COUNT_SW_CPU_CLOCK: u64 = 0;
const SAMPLE_IP: u64 = 1 << 0;
const SAMPLE_TID: u64 = 1 << 1;
const SAMPLE_TIME: u64 = 1 << 2;
const SAMPLE_CALLCHAIN: u64 = 1 << 5;
const SAMPLE_REGS_USER: u64 = 1 << 12;
const SAMPLE_STACK_USER: u64 = 1 << 13;
const RECORD_SAMPLE: u32 = 9;
const RECORD_LOST: u32 = 2;
/// x86_64 perf register indices: BP 6, SP 7, IP 8 (reported in that order).
const REGS: u64 = (1 << 6) | (1 << 7) | (1 << 8);
/// The user stack copied with each sample: deep enough for Go and JVM-free
/// native stacks, within perf's 64 KiB record limit.
pub const STACK_BYTES: u32 = 32 * 1024;
/// Callchain values above this are context markers, not addresses.
const CONTEXT_MAX: u64 = (-4095i64) as u64;
/// Ring buffer pages per CPU (a power of two), plus the header page.
const PAGES: usize = 64;

/// `struct perf_event_attr` (version 7, 128 bytes) with the fields set here.
#[repr(C)]
#[derive(Default)]
struct Attr {
    kind: u32,
    size: u32,
    config: u64,
    sample_freq: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
    config2: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    sample_max_stack: u16,
    reserved2: u16,
    aux_sample_size: u32,
    reserved3: u32,
    sig_data: u64,
}

// flags bits
const DISABLED: u64 = 1 << 0;
const EXCLUDE_HV: u64 = 1 << 6;
const EXCLUDE_CALLCHAIN_USER: u64 = 1 << 22;

struct Buffer {
    fd: i32,
    base: *mut u8,
    size: usize,
}

// SAFETY: the buffer is only touched by the reader thread.
unsafe impl Send for Buffer {}

impl Buffer {
    fn open(cpu: i32) -> Result<Buffer, String> {
        let attr = Attr {
            kind: PERF_TYPE_SOFTWARE,
            size: std::mem::size_of::<Attr>() as u32,
            config: PERF_COUNT_SW_CPU_CLOCK,
            // Without the FREQ flag this union is sample_period: a fixed
            // 1/HZ s of CPU per sample, so each sample weighs exactly what
            // the profile says. Frequency mode's adaptive period
            // over-counted busy processes by 20-45%.
            sample_freq: 1_000_000_000 / HZ,
            sample_type: SAMPLE_IP
                | SAMPLE_TID
                | SAMPLE_TIME
                | SAMPLE_CALLCHAIN
                | SAMPLE_REGS_USER
                | SAMPLE_STACK_USER,
            flags: DISABLED | EXCLUDE_HV | EXCLUDE_CALLCHAIN_USER,
            sample_regs_user: REGS,
            sample_stack_user: STACK_BYTES,
            sample_max_stack: 127,
            ..Default::default()
        };
        // SAFETY: perf_event_open with a valid attr for one CPU, all pids.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attr as *const Attr,
                -1i32,
                cpu,
                -1i32,
                8u64, // PERF_FLAG_FD_CLOEXEC
            )
        } as i32;
        if fd < 0 {
            return Err(format!(
                "perf_event_open on CPU {cpu}: {}",
                std::io::Error::last_os_error()
            ));
        }
        let size = (PAGES + 1) * 4096;
        // SAFETY: mapping the event's ring buffer.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            let e = std::io::Error::last_os_error();
            // SAFETY: closing our own descriptor.
            unsafe { libc::close(fd) };
            return Err(format!("perf ring buffer on CPU {cpu}: {e}"));
        }
        Ok(Buffer {
            fd,
            base: base as *mut u8,
            size,
        })
    }

    fn enable(&self) {
        const PERF_EVENT_IOC_ENABLE: libc::c_ulong = 0x2400;
        // SAFETY: an ioctl on our own perf descriptor.
        unsafe { libc::ioctl(self.fd, PERF_EVENT_IOC_ENABLE as _, 0) };
    }

    /// Calls `f` with every record since the last read, then frees them.
    fn drain(&mut self, scratch: &mut Vec<u8>, mut f: impl FnMut(u32, &[u8])) {
        let data_size = (PAGES * 4096) as u64;
        // SAFETY: data_head/data_tail live in the header page at 1024/1032.
        let head_ptr = unsafe { self.base.add(1024) as *const u64 };
        let tail_ptr = unsafe { self.base.add(1032) as *mut u64 };
        let head = unsafe { std::ptr::read_volatile(head_ptr) };
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        let mut tail = unsafe { std::ptr::read_volatile(tail_ptr) };
        // SAFETY: the data area follows the header page.
        let data = unsafe { std::slice::from_raw_parts(self.base.add(4096), PAGES * 4096) };
        while tail < head {
            let at = (tail % data_size) as usize;
            let read = |at: usize, out: &mut [u8]| {
                for (i, b) in out.iter_mut().enumerate() {
                    *b = data[(at + i) % data.len()];
                }
            };
            let mut hdr = [0u8; 8];
            read(at, &mut hdr);
            let kind = u32::from_ne_bytes(hdr[0..4].try_into().unwrap());
            let size = u16::from_ne_bytes(hdr[6..8].try_into().unwrap()) as usize;
            if size < 8 {
                break;
            }
            scratch.resize(size - 8, 0);
            if at + size <= data.len() {
                scratch.copy_from_slice(&data[at + 8..at + size]);
            } else {
                read(at + 8, scratch);
            }
            f(kind, scratch);
            tail += size as u64;
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        // SAFETY: handing the read records back to the kernel.
        unsafe { std::ptr::write_volatile(tail_ptr, tail) };
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: undoing open.
        unsafe {
            libc::munmap(self.base as *mut libc::c_void, self.size);
            libc::close(self.fd);
        }
    }
}

/// pid, user registers (ip, sp, bp), user stack.
pub type Decoded = (u32, Option<(u64, u64, u64)>, Vec<u8>);

/// Decodes a PERF_RECORD_SAMPLE body with this module's sample_type.
pub fn decode(body: &[u8], kernel: &mut Vec<u64>) -> Option<Decoded> {
    let mut at = 0usize;
    let u64_ = |at: &mut usize| -> Option<u64> {
        let v = u64::from_ne_bytes(body.get(*at..*at + 8)?.try_into().ok()?);
        *at += 8;
        Some(v)
    };
    let _ip = u64_(&mut at)?;
    let pid = u32::from_ne_bytes(body.get(at..at + 4)?.try_into().ok()?);
    at += 8;
    let _time = u64_(&mut at)?;
    let nr = u64_(&mut at)? as usize;
    kernel.clear();
    for _ in 0..nr.min(512) {
        let a = u64_(&mut at)?;
        if a < CONTEXT_MAX {
            kernel.push(a);
        }
    }
    let abi = u64_(&mut at)?;
    let regs = if abi != 0 {
        let bp = u64_(&mut at)?;
        let sp = u64_(&mut at)?;
        let ip = u64_(&mut at)?;
        Some((ip, sp, bp))
    } else {
        None
    };
    let size = u64_(&mut at)? as usize;
    let mut stack = Vec::new();
    if size > 0 {
        let bytes = body.get(at..at + size)?;
        at += size;
        let dyn_size = u64_(&mut at)? as usize;
        stack.extend_from_slice(&bytes[..dyn_size.min(size)]);
    }
    Some((pid, regs, stack))
}

/// Opens one event per CPU and samples on a thread; pushes are made by
/// `flush` every 15 seconds.
pub fn start(
    profiler: Arc<Mutex<Profiler>>,
    flush: impl FnMut(&Arc<Mutex<Profiler>>) + Send + 'static,
) -> Result<(), String> {
    let cpus = online_cpus()?;
    let mut buffers = Vec::new();
    for cpu in cpus {
        buffers.push(Buffer::open(cpu)?);
    }
    for b in &buffers {
        b.enable();
    }
    let mut flush = flush;
    std::thread::Builder::new()
        .name("profiler".into())
        .spawn(move || {
            let mut scratch = Vec::new();
            let mut kernel = Vec::new();
            let mut last = Instant::now();
            loop {
                // A fixed pace instead of poll: 100 ms of samples at the
                // highest rate is a quarter of each ring buffer.
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Ok(mut p) = profiler.lock() {
                    for b in &mut buffers {
                        b.drain(&mut scratch, |kind, body| match kind {
                            RECORD_SAMPLE => {
                                if let Some((pid, user, stack)) = decode(body, &mut kernel) {
                                    p.sample(&Sample {
                                        pid,
                                        kernel: &kernel,
                                        user,
                                        stack: &stack,
                                    });
                                }
                            }
                            RECORD_LOST if body.len() >= 16 => {
                                p.stats.lost += u64::from_ne_bytes(body[8..16].try_into().unwrap());
                            }
                            _ => {}
                        });
                    }
                }
                if last.elapsed() >= super::FLUSH {
                    last = Instant::now();
                    flush(&profiler);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn online_cpus() -> Result<Vec<i32>, String> {
    let s = std::fs::read_to_string("/sys/devices/system/cpu/online")
        .map_err(|e| format!("online CPUs: {e}"))?;
    let mut out = Vec::new();
    for part in s.trim().split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (i32, i32) = (
                    a.parse().map_err(|_| "cpu list")?,
                    b.parse().map_err(|_| "cpu list")?,
                );
                out.extend(a..=b);
            }
            None => out.push(part.parse().map_err(|_| "cpu list")?),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_sample_record() {
        let mut b = Vec::new();
        let w = |b: &mut Vec<u8>, v: u64| b.extend_from_slice(&v.to_ne_bytes());
        w(&mut b, 0x401000); // ip
        b.extend_from_slice(&42u32.to_ne_bytes()); // pid
        b.extend_from_slice(&43u32.to_ne_bytes()); // tid
        w(&mut b, 7); // time
        w(&mut b, 3); // callchain nr
        w(&mut b, (-128i64) as u64); // PERF_CONTEXT_KERNEL
        w(&mut b, 0xffffffff81000010);
        w(&mut b, 0xffffffff81000020);
        w(&mut b, 2); // abi 64
        w(&mut b, 0x7fff0010); // bp
        w(&mut b, 0x7fff0000); // sp
        w(&mut b, 0x401234); // ip
        w(&mut b, 16); // stack size
        b.extend_from_slice(&[1u8; 16]);
        w(&mut b, 8); // dyn size
        let mut k = Vec::new();
        let (pid, regs, stack) = decode(&b, &mut k).unwrap();
        assert_eq!(pid, 42);
        assert_eq!(k, vec![0xffffffff81000010, 0xffffffff81000020]);
        assert_eq!(regs, Some((0x401234, 0x7fff0000, 0x7fff0010)));
        assert_eq!(stack.len(), 8);
        assert_eq!(std::mem::size_of::<Attr>(), 128);
    }
}
