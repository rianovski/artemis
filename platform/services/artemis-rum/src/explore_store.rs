use super::*;
use crate::explore::{
    ExploredSession, SCAN_BUDGET, SessionFilter, SessionPage, SessionSummary, TimelineEvent,
    TimelinePage,
};

pub(super) fn explore_key(session: &Session) -> String {
    format!(
        "q:{}{:020}:{}",
        project(&session.scope),
        session.created_at_ms,
        session.id
    )
}
pub(super) fn timeline_suffix(event: &TimelineEvent) -> String {
    timeline_position(
        event.event.wall_time_ms,
        &event.stream_id,
        event.epoch,
        event.sequence,
    )
}
pub(super) fn timeline_position(time: u64, stream: &str, epoch: u64, sequence: u64) -> String {
    format!("{time:020}:{stream}:{epoch:020}:{sequence:020}")
}
fn valid_time_cursor(cursor: &str) -> bool {
    let Some((time, id)) = cursor.split_once(':') else {
        return false;
    };
    time.len() == 20
        && time
            .parse::<u64>()
            .is_ok_and(|v| format!("{v:020}") == time && v <= crate::model::MAX_TIMESTAMP_MS)
        && crate::model::valid_id(id)
}
fn valid_timeline_cursor(cursor: &str) -> bool {
    let parts: Vec<_> = cursor.split(':').collect();
    parts.len() == 4
        && valid_time_cursor(&format!("{}:{}", parts[0], parts[1]))
        && parts[2..]
            .iter()
            .all(|v| v.len() == 20 && v.parse::<u64>().is_ok_and(|n| format!("{n:020}") == *v))
}
pub(super) fn vital_instance(event: &Event) -> Option<(String, Option<f64>)> {
    if !matches!(event.kind, crate::model::EventKind::Vital)
        || !["CLS", "FCP", "INP", "LCP", "TTFB"].contains(&event.name.as_str())
    {
        return None;
    }
    let id = event.attributes.get("metric_id")?.as_str()?;
    if !crate::model::valid_id(id) {
        return None;
    }
    let available = event.attributes.get("available")?.as_bool()?;
    let value = if available {
        Some(
            event
                .attributes
                .get("value")?
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1e15)?,
        )
    } else {
        None
    };
    Some((format!("{}:{id}", event.name), value))
}
pub(super) fn project_vital(
    summary: &mut SessionSummary,
    event: &Event,
    old: Option<Option<f64>>,
    value: Option<f64>,
) {
    summary.unsupported_vital_count -= 1;
    let aggregate = summary.vitals.entry(event.name.clone()).or_default();
    if let Some(old) = old {
        if let Some(value) = old {
            aggregate.count -= 1;
            aggregate.sum = (aggregate.sum - value).max(0.0);
        } else {
            aggregate.missing -= 1;
        }
    }
    if let Some(value) = value {
        aggregate.count += 1;
        aggregate.sum += value;
    } else {
        aggregate.missing += 1;
    }
    if aggregate.count == 0 {
        aggregate.sum = 0.0;
    }
}
impl Engine {
    pub fn session_summary(&self, scope: &Scope, id: &str) -> Result<SessionSummary> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !crate::model::valid_id(id) {
            return Err(StoreError::Invalid("session ID"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        table
            .get(format!("z:{}", session_key(scope, id)).as_str())
            .map_err(storage)?
            .map(|v| decode(v.value()))
            .transpose()?
            .ok_or(StoreError::NotFound)
    }
    pub fn explore_sessions(
        &self,
        scope: &Scope,
        filter: &SessionFilter,
        after: Option<&str>,
        limit: usize,
    ) -> Result<SessionPage> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !filter.validate()
            || !(1..=100).contains(&limit)
            || after.is_some_and(|v| !valid_time_cursor(v))
        {
            return Err(StoreError::Invalid("explore parameters"));
        }
        if let Some(cursor) = after {
            let time = cursor[..20]
                .parse::<u64>()
                .map_err(|_| StoreError::Invalid("cursor"))?;
            if time < filter.from_ms || time > filter.to_ms {
                return Err(StoreError::Invalid("cursor outside window"));
            }
        }
        let prefix = format!("q:{}", project(scope));
        let start = after.map_or_else(
            || format!("{prefix}{:020}:", filter.from_ms),
            |v| format!("{prefix}{v}"),
        );
        let stop = format!("{prefix}{:020}:~", filter.to_ms);
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let mut range = table
            .range(start.as_str()..stop.as_str())
            .map_err(storage)?;
        let mut sessions = Vec::new();
        let mut scanned = 0;
        let mut last = None;
        for row in range.by_ref() {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let id: String = decode(v.value())?;
            let key = session_key(scope, &id);
            let session: Session = decode(
                table
                    .get(format!("s:{key}").as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if session.scope != *scope || session.id != id || explore_key(&session) != k.value() {
                return Err(StoreError::Storage);
            }
            let summary: SessionSummary = decode(
                table
                    .get(format!("z:{key}").as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            scanned += 1;
            last = Some(k.value()[prefix.len()..].to_owned());
            if filter.matches(&session, &summary) {
                sessions.push(ExploredSession {
                    session: session.public(),
                    summary,
                });
            }
            if scanned == SCAN_BUDGET || sessions.len() == limit {
                break;
            }
        }
        let more = range.next().transpose().map_err(storage)?.is_some();
        Ok(SessionPage {
            sessions,
            next_cursor: if more { last } else { None },
            scanned,
            complete: !more,
        })
    }
    pub fn timeline(
        &self,
        scope: &Scope,
        id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<TimelinePage> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !crate::model::valid_id(id)
            || !(1..=100).contains(&limit)
            || after.is_some_and(|v| !valid_timeline_cursor(v))
        {
            return Err(StoreError::Invalid("timeline parameters"));
        }
        let key = session_key(scope, id);
        let prefix = format!("y:{key}");
        let start = after.map_or_else(|| prefix.clone(), |v| format!("{prefix}{v}"));
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        if table
            .get(format!("s:{key}").as_str())
            .map_err(storage)?
            .is_none()
        {
            return Err(StoreError::NotFound);
        }
        let mut range = table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?;
        let mut events = Vec::new();
        for row in range.by_ref() {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let position = &k.value()[prefix.len()..];
            if !v.value().is_empty() || !valid_timeline_cursor(position) {
                return Err(StoreError::Storage);
            }
            let parts: Vec<_> = position.split(':').collect();
            let epoch = parts[2].parse().map_err(storage)?;
            let sequence = parts[3].parse().map_err(storage)?;
            let event_key = format!("e:{key}{}:{epoch:020}:{sequence:020}", hex(parts[1]));
            let event: Event = decode(
                table
                    .get(event_key.as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if format!("{:020}", event.wall_time_ms) != parts[0] {
                return Err(StoreError::Storage);
            }
            events.push(TimelineEvent {
                error_group_id: crate::errors::error_group_id(&event),
                stream_id: parts[1].to_owned(),
                epoch,
                sequence,
                event,
            });
            if events.len() == limit {
                break;
            }
        }
        let more = range.next().transpose().map_err(storage)?.is_some();
        let next_cursor = if more {
            events.last().map(timeline_suffix)
        } else {
            None
        };
        Ok(TimelinePage {
            events,
            next_cursor,
            complete: !more,
        })
    }
    // One-time projection backfill runs after deletion recovery and before readiness.
    pub(super) fn ensure_explore(&self) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage)?;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            if table.get("_explore_v2").map_err(storage)?.is_some() {
                return Ok(());
            }
            let mut last = String::from("s:");
            loop {
                let row = table
                    .range(last.as_str().."s:~")
                    .map_err(storage)?
                    .find_map(|r| match r {
                        Ok((k, v)) if k.value() != last => {
                            Some(Ok((k.value().to_owned(), v.value().to_vec())))
                        }
                        Ok(_) => None,
                        Err(e) => Some(Err(e)),
                    })
                    .transpose()
                    .map_err(storage)?;
                let Some((sk, bytes)) = row else { break };
                last = sk.clone();
                let session: Session = decode(&bytes)?;
                session.validate().map_err(StoreError::Invalid)?;
                let key = session_key(&session.scope, &session.id);
                if sk != format!("s:{key}") {
                    return Err(StoreError::Storage);
                }
                // Replace earlier projections without retaining their payloads in memory.
                let mut old_charge = 0u64;
                for row_key in [explore_key(&session), format!("z:{key}")] {
                    if let Some(old) = table.remove(row_key.as_str()).map_err(storage)? {
                        old_charge += (row_key.len() + old.value().len()) as u64;
                    }
                }
                for kind in ["y", "m"] {
                    let prefix = format!("{kind}:{key}");
                    loop {
                        let first = table
                            .range(prefix.as_str()..end(&prefix).as_str())
                            .map_err(storage)?
                            .next()
                            .transpose()
                            .map_err(storage)?
                            .map(|(k, v)| (k.value().to_owned(), v.value().len()));
                        let Some((row_key, len)) = first else { break };
                        old_charge += (row_key.len() + len) as u64;
                        table.remove(row_key.as_str()).map_err(storage)?;
                    }
                }
                let mut summary = SessionSummary::default();
                let prefix = format!("e:{key}");
                let mut event_last = prefix.clone();
                let mut charge = 0u64;
                loop {
                    let row = table
                        .range(event_last.as_str()..end(&prefix).as_str())
                        .map_err(storage)?
                        .find_map(|r| match r {
                            Ok((k, v)) if k.value() != event_last => {
                                Some(Ok((k.value().to_owned(), v.value().to_vec())))
                            }
                            Ok(_) => None,
                            Err(e) => Some(Err(e)),
                        })
                        .transpose()
                        .map_err(storage)?;
                    let Some((ek, bytes)) = row else { break };
                    event_last = ek.clone();
                    let parts: Vec<_> = ek[prefix.len()..].split(':').collect();
                    if parts.len() != 3 || parts[0].len() != 64 {
                        return Err(StoreError::Storage);
                    }
                    let stream_bytes: Vec<u8> = (0..64)
                        .step_by(2)
                        .map(|i| u8::from_str_radix(&parts[0][i..i + 2], 16).map_err(storage))
                        .collect::<Result<_>>()?;
                    let item = TimelineEvent {
                        error_group_id: None,
                        stream_id: String::from_utf8(stream_bytes).map_err(storage)?,
                        epoch: parts[1].parse().map_err(storage)?,
                        sequence: parts[2].parse().map_err(storage)?,
                        event: decode(&bytes)?,
                    };
                    summary.observe(&item.event);
                    if let Some((identity, value)) = vital_instance(&item.event) {
                        let mk = format!("m:{key}{identity}");
                        let old_bytes = table
                            .get(mk.as_str())
                            .map_err(storage)?
                            .map(|v| v.value().to_vec());
                        let old = old_bytes
                            .as_ref()
                            .map(|v| decode::<Option<f64>>(v))
                            .transpose()?;
                        project_vital(&mut summary, &item.event, old, value);
                        let bytes = encode(&value)?;
                        charge += (mk.len() + bytes.len()) as u64;
                        if let Some(old) = old_bytes {
                            charge -= (mk.len() + old.len()) as u64;
                        }
                        table
                            .insert(mk.as_str(), bytes.as_slice())
                            .map_err(storage)?;
                    }
                    let tk = format!("y:{key}{}", timeline_suffix(&item));
                    charge += tk.len() as u64;
                    table.insert(tk.as_str(), b"".as_slice()).map_err(storage)?;
                }
                let qk = explore_key(&session);
                let qv = encode(&session.id)?;
                let zk = format!("z:{key}");
                let zv = encode(&summary)?;
                charge += (qk.len() + qv.len() + zk.len() + zv.len()) as u64;
                table.insert(qk.as_str(), qv.as_slice()).map_err(storage)?;
                table.insert(zk.as_str(), zv.as_slice()).map_err(storage)?;
                let uk = format!("u:{key}");
                let mut usage: Usage = decode(
                    table
                        .get(uk.as_str())
                        .map_err(storage)?
                        .ok_or(StoreError::Storage)?
                        .value(),
                )?;
                usage.bytes = usage
                    .bytes
                    .checked_sub(old_charge)
                    .and_then(|v| v.checked_add(charge))
                    .ok_or(StoreError::Storage)?;
                table
                    .insert(uk.as_str(), encode(&usage)?.as_slice())
                    .map_err(storage)?;
                let bk = format!("b:{}", project(&session.scope));
                let mut budget: Budget = decode(
                    table
                        .get(bk.as_str())
                        .map_err(storage)?
                        .ok_or(StoreError::Storage)?
                        .value(),
                )?;
                budget.bytes = budget
                    .bytes
                    .checked_sub(old_charge)
                    .and_then(|v| v.checked_add(charge))
                    .ok_or(StoreError::Storage)?;
                table
                    .insert(bk.as_str(), encode(&budget)?.as_slice())
                    .map_err(storage)?;
            }
            table
                .insert("_explore_v2", b"1".as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Consent, EventKind, Platform, SessionStart};
    use std::collections::BTreeMap;

    fn assert_accounting(engine: &Engine, scope: &Scope, id: &str) -> u64 {
        let tx = engine.db.begin_read().unwrap();
        let table = tx.open_table(ROWS).unwrap();
        let key = session_key(scope, id);
        let session: Session = decode(
            table
                .get(format!("s:{key}").as_str())
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        let qk = explore_key(&session);
        let mut actual = 0;
        for row in table.iter().unwrap() {
            let (k, v) = row.unwrap();
            if k.value() == qk
                || ["s", "e", "d", "n", "y", "m", "z"]
                    .iter()
                    .any(|kind| k.value().starts_with(&format!("{kind}:{key}")))
            {
                actual += (k.value().len() + v.value().len()) as u64;
            }
        }
        let usage: Usage = decode(
            table
                .get(format!("u:{key}").as_str())
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        let budget: Budget = decode(
            table
                .get(format!("b:{}", project(scope)).as_str())
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        assert_eq!(usage.bytes, actual);
        assert_eq!(budget.bytes, actual);
        actual
    }

    #[test]
    fn legacy_backfill_and_replacement_accounting_are_atomic_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let storage = Storage {
            ledger_dir: dir.path().join("ledger"),
            anchor_dir: dir.path().join("anchor"),
            max_entries: 100,
        };
        let scope = Scope {
            tenant: "a".into(),
            project: "p".into(),
        };
        let id = format!("{:032x}", 1);
        Engine::initialize(&path, Limits::default(), &storage).unwrap();
        let engine = Engine::open(&path, Limits::default(), &storage).unwrap();
        engine
            .create_session(Session {
                id: id.clone(),
                scope: scope.clone(),
                created_at_ms: 100,
                expires_at_ms: 1000,
                capability_hash: "a".repeat(64),
                start: SessionStart {
                    schema_version: 1,
                    platform: Platform::Web,
                    application: "fixture".into(),
                    release: "1".into(),
                    build_id: "1".into(),
                    consent: Consent {
                        rum: true,
                        replay: false,
                    },
                },
            })
            .unwrap();
        let mut events = Vec::new();
        for (index, value) in [Some(10.0), None, Some(5.0)].into_iter().enumerate() {
            let mut attributes = BTreeMap::from([
                (
                    "metric_id".into(),
                    serde_json::json!(format!("{:032x}", 99)),
                ),
                ("available".into(), serde_json::json!(value.is_some())),
            ]);
            if let Some(value) = value {
                attributes.insert("value".into(), serde_json::json!(value));
            }
            events.push(Event {
                id: format!("{:032x}", index + 1),
                kind: EventKind::Vital,
                wall_time_ms: 200,
                monotonic_ms: index as u64,
                name: "LCP".into(),
                attributes,
                error_frames: None,
                trace_id: None,
                span_id: None,
            });
        }
        let batch = EventBatch {
            schema_version: 1,
            stream_id: id.clone(),
            epoch: 0,
            batch_id: id.clone(),
            first_sequence: 0,
            events,
        };
        engine.append(&scope, &id, &batch, 200).unwrap();
        let before = assert_accounting(&engine, &scope, &id);
        let summary = engine.session_summary(&scope, &id).unwrap();
        assert_eq!(summary.vitals["LCP"].count, 1);
        assert_eq!(summary.vitals["LCP"].sum, 5.0);
        // Reproduce the earlier full-payload timeline index, including its charge.
        let timeline = engine.timeline(&scope, &id, None, 100).unwrap();
        let tx = engine.db.begin_write().unwrap();
        {
            let mut table = tx.open_table(ROWS).unwrap();
            let mut extra = 0;
            for item in &timeline.events {
                let tk = format!("y:{}{}", session_key(&scope, &id), timeline_suffix(item));
                assert!(table.get(tk.as_str()).unwrap().unwrap().value().is_empty());
                let bytes = encode(item).unwrap();
                extra += bytes.len() as u64;
                table.insert(tk.as_str(), bytes.as_slice()).unwrap();
            }
            let uk = format!("u:{}", session_key(&scope, &id));
            let mut usage: Usage =
                decode(table.get(uk.as_str()).unwrap().unwrap().value()).unwrap();
            usage.bytes += extra;
            table
                .insert(uk.as_str(), encode(&usage).unwrap().as_slice())
                .unwrap();
            let bk = format!("b:{}", project(&scope));
            let mut budget: Budget =
                decode(table.get(bk.as_str()).unwrap().unwrap().value()).unwrap();
            budget.bytes += extra;
            table
                .insert(bk.as_str(), encode(&budget).unwrap().as_slice())
                .unwrap();
            table.remove("_explore_v2").unwrap();
            table.insert("_explore_v1", b"1".as_slice()).unwrap();
        }
        tx.commit().unwrap();
        drop(engine);
        let engine = Engine::open(&path, Limits::default(), &storage).unwrap();
        assert_eq!(assert_accounting(&engine, &scope, &id), before);
        assert_eq!(
            serde_json::to_value(engine.timeline(&scope, &id, None, 100).unwrap()).unwrap(),
            serde_json::to_value(timeline).unwrap()
        );
        // Strip only the projections and their logical charge to reproduce old metadata.
        let tx = engine.db.begin_write().unwrap();
        {
            let mut table = tx.open_table(ROWS).unwrap();
            let keys: Vec<_> = table
                .iter()
                .unwrap()
                .map(|r| {
                    let (k, v) = r.unwrap();
                    (k.value().to_owned(), v.value().len())
                })
                .filter(|(k, _)| {
                    ["q:", "z:", "y:", "m:"]
                        .iter()
                        .any(|prefix| k.starts_with(prefix))
                })
                .collect();
            let removed: u64 = keys.iter().map(|(k, n)| (k.len() + n) as u64).sum();
            for (key, _) in keys {
                table.remove(key.as_str()).unwrap();
            }
            table.remove("_explore_v2").unwrap();
            let uk = format!("u:{}", session_key(&scope, &id));
            let mut usage: Usage =
                decode(table.get(uk.as_str()).unwrap().unwrap().value()).unwrap();
            usage.bytes -= removed;
            table
                .insert(uk.as_str(), encode(&usage).unwrap().as_slice())
                .unwrap();
            let bk = format!("b:{}", project(&scope));
            let mut budget: Budget =
                decode(table.get(bk.as_str()).unwrap().unwrap().value()).unwrap();
            budget.bytes -= removed;
            table
                .insert(bk.as_str(), encode(&budget).unwrap().as_slice())
                .unwrap();
        }
        tx.commit().unwrap();
        drop(engine);
        let engine = Engine::open(
            &path,
            Limits {
                max_project_bytes: 1,
                ..Limits::default()
            },
            &storage,
        )
        .unwrap();
        assert_eq!(assert_accounting(&engine, &scope, &id), before);
        assert_eq!(
            engine.session_summary(&scope, &id).unwrap().vitals["LCP"].sum,
            5.0
        );
        let page = engine.timeline(&scope, &id, None, 1).unwrap();
        assert_eq!(page.events[0].sequence, 0);
        let page = engine
            .timeline(&scope, &id, page.next_cursor.as_deref(), 1)
            .unwrap();
        assert_eq!(page.events[0].sequence, 1);
        let page = engine
            .timeline(&scope, &id, page.next_cursor.as_deref(), 1)
            .unwrap();
        assert_eq!(page.events[0].sequence, 2);
        assert!(page.complete);
        drop(engine);
        let engine = Engine::open(&path, Limits::default(), &storage).unwrap();
        assert_eq!(assert_accounting(&engine, &scope, &id), before);
        engine.erase(&scope, &id, 400).unwrap();
        let tx = engine.db.begin_read().unwrap();
        let table = tx.open_table(ROWS).unwrap();
        for row in table.iter().unwrap() {
            let (k, _) = row.unwrap();
            assert!(
                !["q:", "z:", "y:", "m:"]
                    .iter()
                    .any(|prefix| k.value().starts_with(prefix))
            );
        }
    }
}
