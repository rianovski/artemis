//! Performance counters through PDH, read raw: a counter's own total (bytes,
//! requests, 100 ns ticks), so rates are taken by the hub as for every other
//! counter. A counter whose object is missing (IIS not installed, say) is
//! added again later, so a role installed after the agent is picked up.

use super::{from_wide, wide};
use windows_sys::Win32::System::Performance::*;

pub struct Counter {
    path: String,
    handle: Option<PDH_HCOUNTER>,
}

pub struct Query {
    handle: PDH_HQUERY,
    counters: Vec<Counter>,
}

// SAFETY: a query and its counters are used by one thread at a time (the
// metrics loop owns the Query).
unsafe impl Send for Query {}

const VALID: [u32; 2] = [PDH_CSTATUS_VALID_DATA, PDH_CSTATUS_NEW_DATA];

impl Query {
    pub fn new(paths: &[String]) -> Result<Query, String> {
        let mut handle: PDH_HQUERY = std::ptr::null_mut();
        // SAFETY: a null data source is the live system; handle is written.
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut handle) };
        if status != 0 {
            return Err(format!("PdhOpenQuery: 0x{status:08x}"));
        }
        let mut q = Query {
            handle,
            counters: paths
                .iter()
                .map(|p| Counter {
                    path: p.clone(),
                    handle: None,
                })
                .collect(),
        };
        q.add_missing();
        Ok(q)
    }

    /// Adds the counters not added yet; returns how many are missing still.
    pub fn add_missing(&mut self) -> usize {
        let mut missing = 0;
        for c in self.counters.iter_mut().filter(|c| c.handle.is_none()) {
            let path = wide(&c.path);
            let mut h: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: path is NUL-terminated; h is written on success.
            if unsafe { PdhAddEnglishCounterW(self.handle, path.as_ptr(), 0, &mut h) } == 0 {
                c.handle = Some(h);
            } else {
                missing += 1;
            }
        }
        missing
    }

    pub fn collect(&self) -> bool {
        // SAFETY: an open query.
        unsafe { PdhCollectQueryData(self.handle) == 0 }
    }

    /// Every instance's raw first value of counter `i` (one unnamed
    /// instance for a counter without instances).
    pub fn read(&self, i: usize) -> Vec<(String, i64)> {
        let Some(Some(h)) = self.counters.get(i).map(|c| c.handle) else {
            return Vec::new();
        };
        if !self.counters[i].path.contains("(*)") {
            let mut kind = 0u32;
            // SAFETY: zeroed POD out-parameter.
            let mut raw: PDH_RAW_COUNTER = unsafe { std::mem::zeroed() };
            // SAFETY: a counter of this query; both pointers are writable.
            let status = unsafe { PdhGetRawCounterValue(h, &mut kind, &mut raw) };
            return if status == 0 && VALID.contains(&raw.CStatus) {
                vec![(String::new(), raw.FirstValue)]
            } else {
                Vec::new()
            };
        }
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: a size query with no buffer.
        let status =
            unsafe { PdhGetRawCounterArrayW(h, &mut size, &mut count, std::ptr::null_mut()) };
        if status != PDH_MORE_DATA || size == 0 {
            return Vec::new();
        }
        // u64 words keep the items aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
        let items = buf.as_mut_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>();
        // SAFETY: buf holds at least `size` bytes.
        if unsafe { PdhGetRawCounterArrayW(h, &mut size, &mut count, items) } != 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count as usize);
        for k in 0..count as usize {
            // SAFETY: PDH wrote `count` items, whose names point inside buf.
            let item = unsafe { &*items.add(k) };
            if !VALID.contains(&item.RawValue.CStatus) {
                continue;
            }
            // SAFETY: a NUL-terminated name inside buf.
            let name = unsafe { from_wide(item.szName) };
            out.push((name, item.RawValue.FirstValue));
        }
        out
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: closing the query this value opened.
        unsafe { PdhCloseQuery(self.handle) };
    }
}
