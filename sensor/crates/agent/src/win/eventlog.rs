//! Windows Event Log (phase 18.9): each channel is read every few seconds
//! from the last record sent (kept with the log positions), at the chosen
//! level and above. The message is formatted from the publisher's own text;
//! when that fails the event's data values are sent instead.
//!
//! Security events (`wintext::SECURITY_WATCHES`) are read beside them at any
//! level and sent as `event=…` lines with fixed fields, for the detection
//! rules of Artemis Insight.

use super::{from_wide_buf, wide};
use crate::logs::EventEntry;
use crate::wintext;
use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::time::Duration;
use windows_sys::Win32::System::EventLog::*;

const EVERY: Duration = Duration::from_secs(5);
const BATCH: usize = 64;
const MAX_MESSAGE: usize = 16 * 1024;

struct Handle(EVT_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: closing a handle this module opened.
            unsafe { EvtClose(self.0) };
        }
    }
}

/// What is read of a channel, and the name its position is kept under.
struct Watch {
    channel: String,
    position: String,
    /// The XPath condition of a security watch; else levels up to `level`.
    condition: Option<&'static str>,
}

/// Starts the reader; `level` is the highest level sent (3 = warning).
/// `security` adds the security events.
pub fn start(
    state_dir: &std::path::Path,
    channels: Vec<String>,
    level: u8,
    security: bool,
) -> Receiver<EventEntry> {
    let (tx, rx) = sync_channel(10_000);
    let mut positions = crate::logs::event_positions(state_dir);
    let mut watches: Vec<Watch> = channels
        .into_iter()
        .map(|c| Watch {
            position: c.clone(),
            channel: c,
            condition: None,
        })
        .collect();
    if security {
        watches.extend(wintext::SECURITY_WATCHES.iter().map(|(c, q)| Watch {
            channel: c.to_string(),
            position: format!("{c}#security"),
            condition: Some(q),
        }));
    }
    let spawned = std::thread::Builder::new()
        .name("eventlog".into())
        .spawn(move || {
            let mut publishers: HashMap<String, Handle> = HashMap::new();
            let mut warned: HashMap<String, bool> = HashMap::new();
            loop {
                for watch in &watches {
                    let last = match positions.get(&watch.position) {
                        Some(n) => *n,
                        None => {
                            // First run: start at the newest record.
                            let newest = newest_record(&watch.channel).unwrap_or(0);
                            positions.insert(watch.position.clone(), newest);
                            newest
                        }
                    };
                    match read(watch, last, level, &tx, &mut publishers) {
                        Ok(Some(n)) => {
                            positions.insert(watch.position.clone(), n);
                            warned.remove(&watch.position);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            if !warned.insert(watch.position.clone(), true).unwrap_or(false) {
                                crate::log::warn(
                                    "reading the event log failed",
                                    &[("channel", &watch.position), ("err", &e)],
                                );
                            }
                        }
                    }
                }
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = spawned {
        crate::log::warn("the event log reader is off", &[("err", &e.to_string())]);
    }
    rx
}

fn query(channel: &str, xpath: &str, flags: u32) -> Result<Handle, String> {
    let (c, q) = (wide(channel), wide(xpath));
    // SAFETY: NUL-terminated channel and query; the local session.
    let h = unsafe { EvtQuery(0, c.as_ptr(), q.as_ptr(), EvtQueryChannelPath | flags) };
    if h == 0 {
        // SAFETY: no arguments.
        let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        return Err(format!("EvtQuery error {code}"));
    }
    Ok(Handle(h))
}

fn next(results: &Handle) -> Vec<Handle> {
    let mut events = [0isize; BATCH];
    let mut returned = 0u32;
    // SAFETY: room for BATCH handles.
    let ok = unsafe {
        EvtNext(
            results.0,
            BATCH as u32,
            events.as_mut_ptr(),
            0,
            0,
            &mut returned,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    events[..returned as usize]
        .iter()
        .map(|h| Handle(*h))
        .collect()
}

fn render_xml(event: &Handle) -> Option<String> {
    let (mut used, mut props) = (0u32, 0u32);
    // SAFETY: a size query.
    unsafe {
        EvtRender(
            0,
            event.0,
            EvtRenderEventXml,
            0,
            std::ptr::null_mut(),
            &mut used,
            &mut props,
        )
    };
    if used == 0 {
        return None;
    }
    let mut buf = vec![0u16; used as usize / 2 + 1];
    // SAFETY: buf holds `used` bytes.
    let ok = unsafe {
        EvtRender(
            0,
            event.0,
            EvtRenderEventXml,
            (buf.len() * 2) as u32,
            buf.as_mut_ptr().cast(),
            &mut used,
            &mut props,
        )
    };
    (ok != 0).then(|| from_wide_buf(&buf))
}

fn newest_record(channel: &str) -> Option<u64> {
    let results = query(channel, "*", EvtQueryReverseDirection).ok()?;
    let first = next(&results).into_iter().next()?;
    wintext::event(&render_xml(&first)?).map(|e| e.record_id)
}

fn format_message(
    publishers: &mut HashMap<String, Handle>,
    provider: &str,
    event: &Handle,
) -> Option<String> {
    let meta = publishers.entry(provider.to_string()).or_insert_with(|| {
        let p = wide(provider);
        // SAFETY: NUL-terminated provider name; 0 = local, default locale.
        Handle(unsafe { EvtOpenPublisherMetadata(0, p.as_ptr(), std::ptr::null(), 0, 0) })
    });
    if meta.0 == 0 {
        return None;
    }
    let mut used = 0u32;
    // SAFETY: a size query.
    unsafe {
        EvtFormatMessage(
            meta.0,
            event.0,
            0,
            0,
            std::ptr::null(),
            EvtFormatMessageEvent,
            0,
            std::ptr::null_mut(),
            &mut used,
        )
    };
    if used == 0 {
        return None;
    }
    let mut buf = vec![0u16; used as usize + 1];
    // SAFETY: buf holds `used` characters.
    let ok = unsafe {
        EvtFormatMessage(
            meta.0,
            event.0,
            0,
            0,
            std::ptr::null(),
            EvtFormatMessageEvent,
            buf.len() as u32,
            buf.as_mut_ptr(),
            &mut used,
        )
    };
    (ok != 0).then(|| from_wide_buf(&buf))
}

/// Sends the records after `last`; returns the newest record read.
fn read(
    watch: &Watch,
    last: u64,
    level: u8,
    tx: &SyncSender<EventEntry>,
    publishers: &mut HashMap<String, Handle>,
) -> Result<Option<u64>, String> {
    let channel = watch.channel.as_str();
    let levels: Vec<String> = (1..=level.max(1)).map(|l| format!("Level={l}")).collect();
    let xpath = match watch.condition {
        Some(condition) => wintext::watch_query(condition, last),
        None => format!(
            "*[System[({}) and EventRecordID > {last}]]",
            levels.join(" or ")
        ),
    };
    let results = query(channel, &xpath, EvtQueryForwardDirection)?;
    let mut newest = None;
    loop {
        let batch = next(&results);
        if batch.is_empty() {
            break;
        }
        for event in batch {
            let Some(e) = render_xml(&event).as_deref().and_then(wintext::event) else {
                continue;
            };
            newest = Some(e.record_id);
            let mut message = if watch.condition.is_some() {
                let Some(line) = wintext::security_line(&e) else {
                    continue;
                };
                line
            } else {
                format_message(publishers, &e.provider, &event)
                    .map(|m| m.trim().replace("\r\n", "\n"))
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| wintext::data_line(&e))
            };
            if message.len() > MAX_MESSAGE {
                let mut cut = MAX_MESSAGE;
                while !message.is_char_boundary(cut) {
                    cut -= 1;
                }
                message.truncate(cut);
            }
            let entry = EventEntry {
                channel: if e.channel.is_empty() {
                    channel.to_string()
                } else {
                    e.channel.clone()
                },
                record_id: e.record_id,
                position: watch.position.clone(),
                provider: e.provider.clone(),
                level: wintext::level_name(e.level),
                event_id: e.event_id,
                time_ns: if e.time_ns == 0 {
                    crate::logs::now_ns()
                } else {
                    e.time_ns
                },
                message,
            };
            // A full queue means the hub is behind: wait rather than skip.
            if tx.send(entry).is_err() {
                return Ok(newest);
            }
        }
    }
    Ok(newest)
}
