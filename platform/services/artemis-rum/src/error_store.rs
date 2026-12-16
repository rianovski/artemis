use super::*;
use crate::errors::{
    ErrorCoverage, ErrorGroup, ErrorGroupDetail, ErrorPage, ErrorRelease, ErrorSession,
    SessionErrorGroup, identity, valid_group_id,
};

type ErrorTable<'a> = redb::Table<'a, &'static str, &'static [u8]>;
const MAX_ERROR_RESERVATION: u64 = 8192;

fn group_key(scope: &Scope, group: &str) -> String {
    format!("g:{}{group}", project(scope))
}
fn membership_key(session: &Session, group: &str) -> String {
    format!("h:{}{group}", session_key(&session.scope, &session.id))
}
fn reverse_key(session: &Session, group: &str) -> String {
    format!("i:{}{group}:{}", project(&session.scope), session.id)
}
fn release_key(scope: &Scope, group: &str, release: &str) -> String {
    format!("j:{}{group}:{}", project(scope), hex(release))
}
fn increment(value: u64, delta: u64) -> Result<u64> {
    value.checked_add(delta).ok_or(StoreError::Storage)
}
fn subtract(value: u64, delta: u64) -> Result<u64> {
    value.checked_sub(delta).ok_or(StoreError::Storage)
}
fn read_row<T: DeserializeOwned>(table: &ErrorTable<'_>, key: &str) -> Result<Option<T>> {
    table
        .get(key)
        .map_err(storage)?
        .map(|value| decode(value.value()))
        .transpose()
}
fn put<T: Serialize>(table: &mut ErrorTable<'_>, key: &str, value: &T) -> Result<()> {
    table
        .insert(key, encode(value)?.as_slice())
        .map_err(storage)?;
    Ok(())
}
fn error_reservation(session: &Session, candidate: &ErrorGroup) -> Result<u64> {
    let gk = group_key(&session.scope, &candidate.id);
    let hk = membership_key(session, &candidate.id);
    let ik = reverse_key(session, &candidate.id);
    let jk = release_key(&session.scope, &candidate.id, &session.start.release);
    let mut candidate = candidate.clone();
    candidate.event_count = u64::MAX;
    candidate.session_count = u64::MAX;
    let max_release = ErrorRelease {
        release: session.start.release.clone(),
        event_count: u64::MAX,
        session_count: u64::MAX,
    };
    let reservation = (gk.len()
        + encode(&candidate)?.len()
        + hk.len()
        + encode(&u64::MAX)?.len()
        + ik.len()
        + encode(&u64::MAX)?.len()
        + jk.len()
        + encode(&max_release)?.len()) as u64;
    if reservation > MAX_ERROR_RESERVATION {
        return Err(StoreError::Invalid("error projection reservation"));
    }
    Ok(reservation)
}
pub(super) fn observe_error(
    table: &mut ErrorTable<'_>,
    session: &Session,
    event: &Event,
) -> Result<u64> {
    let Some(candidate) = identity(event) else {
        return Ok(0);
    };
    let gk = group_key(&session.scope, &candidate.id);
    let hk = membership_key(session, &candidate.id);
    let ik = reverse_key(session, &candidate.id);
    let jk = release_key(&session.scope, &candidate.id, &session.start.release);
    let reservation = error_reservation(session, &candidate)?;
    let mut group: ErrorGroup = read_row(table, &gk)?.unwrap_or_else(|| {
        let mut group = candidate.clone();
        group.event_count = 0;
        group.session_count = 0;
        group
    });
    if group.name != candidate.name
        || group.error_type != candidate.error_type
        || group.id != candidate.id
    {
        return Err(StoreError::Storage);
    }
    let member: Option<u64> = read_row(table, &hk)?;
    if member.is_some_and(|value| value == 0) {
        return Err(StoreError::Storage);
    }
    let reverse: Option<u64> = read_row(table, &ik)?;
    if reverse != member {
        return Err(StoreError::Storage);
    }
    let is_new = u64::from(member.is_none());
    let count = increment(member.unwrap_or(0), 1)?;
    let mut release: ErrorRelease = read_row(table, &jk)?.unwrap_or(ErrorRelease {
        release: session.start.release.clone(),
        event_count: 0,
        session_count: 0,
    });
    if release.release != session.start.release {
        return Err(StoreError::Storage);
    }
    group.event_count = increment(group.event_count, 1)?;
    group.session_count = increment(group.session_count, is_new)?;
    release.event_count = increment(release.event_count, 1)?;
    release.session_count = increment(release.session_count, is_new)?;
    put(table, &gk, &group)?;
    put(table, &hk, &count)?;
    put(table, &ik, &count)?;
    put(table, &jk, &release)?;
    Ok(reservation)
}
pub(super) fn erase_error_groups(
    table: &mut ErrorTable<'_>,
    key: &str,
    session: Option<&Session>,
) -> Result<()> {
    let prefix = format!("h:{key}");
    loop {
        let row = table
            .range(prefix.as_str()..end(&prefix).as_str())
            .map_err(storage)?
            .next()
            .transpose()
            .map_err(storage)?
            .map(|(k, v)| (k.value().to_owned(), v.value().to_vec()));
        let Some((hk, bytes)) = row else { break };
        let session = session.ok_or(StoreError::Storage)?;
        let id = &hk[prefix.len()..];
        if !valid_group_id(id) {
            return Err(StoreError::Storage);
        }
        let count: u64 = decode(&bytes)?;
        if count == 0 {
            return Err(StoreError::Storage);
        }
        let gk = group_key(&session.scope, id);
        let ik = reverse_key(session, id);
        let jk = release_key(&session.scope, id, &session.start.release);
        let mut group: ErrorGroup = read_row(table, &gk)?.ok_or(StoreError::Storage)?;
        let mut release: ErrorRelease = read_row(table, &jk)?.ok_or(StoreError::Storage)?;
        if read_row::<u64>(table, &ik)? != Some(count)
            || group.id != id
            || release.release != session.start.release
        {
            return Err(StoreError::Storage);
        }
        group.event_count = subtract(group.event_count, count)?;
        group.session_count = subtract(group.session_count, 1)?;
        release.event_count = subtract(release.event_count, count)?;
        release.session_count = subtract(release.session_count, 1)?;
        if (group.event_count == 0) != (group.session_count == 0)
            || (release.event_count == 0) != (release.session_count == 0)
        {
            return Err(StoreError::Storage);
        }
        if group.session_count == 0 {
            table.remove(gk.as_str()).map_err(storage)?;
        } else {
            put(table, &gk, &group)?;
        }
        if release.session_count == 0 {
            table.remove(jk.as_str()).map_err(storage)?;
        } else {
            put(table, &jk, &release)?;
        }
        table.remove(hk.as_str()).map_err(storage)?;
        table.remove(ik.as_str()).map_err(storage)?;
    }
    Ok(())
}
fn valid_limit(limit: usize) -> Result<()> {
    if (1..=100).contains(&limit) {
        Ok(())
    } else {
        Err(StoreError::Invalid("page limit"))
    }
}
fn valid_release_cursor(cursor: &str) -> bool {
    if cursor.is_empty()
        || cursor.len() > 256
        || !cursor.len().is_multiple_of(2)
        || !cursor
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    let bytes: Option<Vec<u8>> = (0..cursor.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&cursor[i..i + 2], 16).ok())
        .collect();
    bytes
        .and_then(|v| String::from_utf8(v).ok())
        .is_some_and(|v| !v.is_empty() && !v.chars().any(char::is_control))
}

impl Engine {
    pub fn error_groups(
        &self,
        scope: &Scope,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ErrorPage<ErrorGroup>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_limit(limit)?;
        if after.is_some_and(|v| !valid_group_id(v)) {
            return Err(StoreError::Invalid("group cursor"));
        }
        let prefix = format!("g:{}", project(scope));
        let start = after.map_or_else(|| prefix.clone(), |v| format!("{prefix}{v}"));
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let mut range = table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?;
        let mut items = Vec::new();
        for row in range.by_ref() {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let group: ErrorGroup = decode(v.value())?;
            if !valid_group_id(&group.id)
                || k.value() != group_key(scope, &group.id)
                || group.event_count == 0
                || group.session_count == 0
            {
                return Err(StoreError::Storage);
            }
            items.push(group);
            if items.len() == limit {
                break;
            }
        }
        let more = range.next().transpose().map_err(storage)?.is_some();
        let next_cursor = if more {
            items.last().map(|group| group.id.clone())
        } else {
            None
        };
        Ok(ErrorPage {
            items,
            next_cursor,
            complete: !more,
            coverage: ErrorCoverage::default(),
        })
    }
    pub fn error_group(&self, scope: &Scope, id: &str) -> Result<ErrorGroupDetail> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !valid_group_id(id) {
            return Err(StoreError::Invalid("group ID"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let group: ErrorGroup = table
            .get(group_key(scope, id).as_str())
            .map_err(storage)?
            .map(|v| decode(v.value()))
            .transpose()?
            .ok_or(StoreError::NotFound)?;
        if group.id != id || group.event_count == 0 || group.session_count == 0 {
            return Err(StoreError::Storage);
        }
        Ok(ErrorGroupDetail {
            group,
            coverage: ErrorCoverage::default(),
        })
    }
    pub fn error_group_sessions(
        &self,
        scope: &Scope,
        id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ErrorPage<ErrorSession>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_limit(limit)?;
        if !valid_group_id(id) || after.is_some_and(|v| !crate::model::valid_id(v)) {
            return Err(StoreError::Invalid("group session parameters"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        if table
            .get(group_key(scope, id).as_str())
            .map_err(storage)?
            .is_none()
        {
            return Err(StoreError::NotFound);
        }
        let prefix = format!("i:{}{id}:", project(scope));
        let start = after.map_or_else(|| prefix.clone(), |v| format!("{prefix}{v}"));
        let mut range = table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?;
        let mut items = Vec::new();
        for row in range.by_ref() {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let sid = &k.value()[prefix.len()..];
            if !crate::model::valid_id(sid) {
                return Err(StoreError::Storage);
            }
            let session: Session = decode(
                table
                    .get(format!("s:{}", session_key(scope, sid)).as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            let event_count: u64 = decode(v.value())?;
            if session.scope != *scope || session.id != sid || event_count == 0 {
                return Err(StoreError::Storage);
            }
            items.push(ErrorSession {
                session: session.public(),
                event_count,
            });
            if items.len() == limit {
                break;
            }
        }
        let more = range.next().transpose().map_err(storage)?.is_some();
        let next_cursor = if more {
            items.last().map(|item| item.session.id.clone())
        } else {
            None
        };
        Ok(ErrorPage {
            items,
            next_cursor,
            complete: !more,
            coverage: ErrorCoverage::default(),
        })
    }
    pub fn error_group_releases(
        &self,
        scope: &Scope,
        id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ErrorPage<ErrorRelease>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_limit(limit)?;
        if !valid_group_id(id) || after.is_some_and(|v| !valid_release_cursor(v)) {
            return Err(StoreError::Invalid("group release parameters"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        if table
            .get(group_key(scope, id).as_str())
            .map_err(storage)?
            .is_none()
        {
            return Err(StoreError::NotFound);
        }
        let prefix = format!("j:{}{id}:", project(scope));
        let start = after.map_or_else(|| prefix.clone(), |v| format!("{prefix}{v}"));
        let mut range = table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?;
        let mut items = Vec::new();
        for row in range.by_ref() {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let release: ErrorRelease = decode(v.value())?;
            if k.value() != release_key(scope, id, &release.release)
                || release.event_count == 0
                || release.session_count == 0
            {
                return Err(StoreError::Storage);
            }
            items.push(release);
            if items.len() == limit {
                break;
            }
        }
        let more = range.next().transpose().map_err(storage)?.is_some();
        let next_cursor = if more {
            items.last().map(|item| hex(&item.release))
        } else {
            None
        };
        Ok(ErrorPage {
            items,
            next_cursor,
            complete: !more,
            coverage: ErrorCoverage::default(),
        })
    }
    pub fn session_error_groups(
        &self,
        scope: &Scope,
        id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ErrorPage<SessionErrorGroup>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_limit(limit)?;
        if !crate::model::valid_id(id) || after.is_some_and(|v| !valid_group_id(v)) {
            return Err(StoreError::Invalid("session group parameters"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let key = session_key(scope, id);
        if table
            .get(format!("s:{key}").as_str())
            .map_err(storage)?
            .is_none()
        {
            return Err(StoreError::NotFound);
        }
        let prefix = format!("h:{key}");
        let start = after.map_or_else(|| prefix.clone(), |v| format!("{prefix}{v}"));
        let mut range = table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?;
        let mut items = Vec::new();
        for row in range.by_ref() {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let gid = &k.value()[prefix.len()..];
            if !valid_group_id(gid) {
                return Err(StoreError::Storage);
            }
            let group: ErrorGroup = decode(
                table
                    .get(group_key(scope, gid).as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            let session_event_count: u64 = decode(v.value())?;
            if group.id != gid || session_event_count == 0 {
                return Err(StoreError::Storage);
            }
            items.push(SessionErrorGroup {
                group,
                session_event_count,
            });
            if items.len() == limit {
                break;
            }
        }
        let more = range.next().transpose().map_err(storage)?.is_some();
        let next_cursor = if more {
            items.last().map(|item| item.group.id.clone())
        } else {
            None
        };
        Ok(ErrorPage {
            items,
            next_cursor,
            complete: !more,
            coverage: ErrorCoverage::default(),
        })
    }
    pub(super) fn ensure_error_groups(&self) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage)?;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            if let Some(marker) = table.get("_error_groups_v1").map_err(storage)? {
                if marker.value() != b"1" {
                    return Err(StoreError::Invalid("error projection version"));
                }
                return Ok(());
            }
            for prefix in ["g:", "h:", "i:", "j:"] {
                if table
                    .range(prefix..end(prefix).as_str())
                    .map_err(storage)?
                    .next()
                    .transpose()
                    .map_err(storage)?
                    .is_some()
                {
                    return Err(StoreError::Invalid(
                        "error projections without version marker",
                    ));
                }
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
                    event_last = ek;
                    charge = increment(
                        charge,
                        observe_error(&mut table, &session, &decode::<Event>(&bytes)?)?,
                    )?;
                }
                let uk = format!("u:{key}");
                let mut usage: Usage = read_row(&table, &uk)?.ok_or(StoreError::Storage)?;
                usage.bytes = increment(usage.bytes, charge)?;
                put(&mut table, &uk, &usage)?;
                let bk = format!("b:{}", project(&session.scope));
                let mut budget: Budget = read_row(&table, &bk)?.ok_or(StoreError::Storage)?;
                budget.bytes = increment(budget.bytes, charge)?;
                put(&mut table, &bk, &budget)?;
            }
            table
                .insert("_error_groups_v1", b"1".as_slice())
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
    fn fixture_session(scope: &Scope, n: u64) -> Session {
        Session {
            id: format!("{n:032x}"),
            scope: scope.clone(),
            created_at_ms: 100 + n,
            expires_at_ms: 10000,
            capability_hash: "a".repeat(64),
            start: SessionStart {
                schema_version: 1,
                platform: Platform::Web,
                application: "fixture".into(),
                release: format!("release{n}"),
                build_id: "1".into(),
                consent: Consent {
                    rum: true,
                    replay: false,
                },
            },
        }
    }
    fn fixture_batch(n: u64) -> EventBatch {
        EventBatch {
            schema_version: 1,
            stream_id: format!("{:032x}", 1),
            epoch: 0,
            batch_id: format!("{n:032x}"),
            first_sequence: 0,
            events: (1..=n)
                .map(|index| Event {
                    id: format!("{index:032x}"),
                    kind: EventKind::Error,
                    wall_time_ms: 200 + index,
                    monotonic_ms: index,
                    name: "Checkout".into(),
                    attributes: BTreeMap::from([(
                        "error.type".into(),
                        serde_json::json!("StateError"),
                    )]),
                    error_frames: None,
                    trace_id: None,
                    span_id: None,
                })
                .collect(),
        }
    }
    fn usage(engine: &Engine, session: &Session) -> u64 {
        let tx = engine.db.begin_read().unwrap();
        let table = tx.open_table(ROWS).unwrap();
        decode::<Usage>(
            table
                .get(format!("u:{}", session_key(&session.scope, &session.id)).as_str())
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap()
        .bytes
    }
    fn assert_reservations(engine: &Engine, scope: &Scope) -> u64 {
        let tx = engine.db.begin_read().unwrap();
        let table = tx.open_table(ROWS).unwrap();
        let mut allocated = 0;
        let mut usage_total = 0;
        for row in table
            .range(
                format!("s:{}", project(scope)).as_str()
                    ..end(&format!("s:{}", project(scope))).as_str(),
            )
            .unwrap()
        {
            let (_, v) = row.unwrap();
            let session: Session = decode(v.value()).unwrap();
            let key = session_key(scope, &session.id);
            let prefix = format!("e:{key}");
            let mut reservation = 0;
            for row in table.range(prefix.as_str()..end(&prefix).as_str()).unwrap() {
                let (_, v) = row.unwrap();
                let event: Event = decode(v.value()).unwrap();
                if let Some(group) = identity(&event) {
                    reservation += error_reservation(&session, &group).unwrap();
                }
            }
            let mut base = 0;
            let qk = explore_store::explore_key(&session);
            for row in table.iter().unwrap() {
                let (k, v) = row.unwrap();
                if k.value() == qk
                    || ["s", "e", "d", "n", "y", "m", "z"]
                        .iter()
                        .any(|kind| k.value().starts_with(&format!("{kind}:{key}")))
                {
                    base += (k.value().len() + v.value().len()) as u64;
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
            assert_eq!(usage.bytes, base + reservation);
            allocated += reservation;
            usage_total += usage.bytes;
        }
        let mut actual = 0;
        for kind in ["g", "h", "i", "j"] {
            let prefix = format!("{kind}:{}", project(scope));
            for row in table.range(prefix.as_str()..end(&prefix).as_str()).unwrap() {
                let (k, v) = row.unwrap();
                actual += (k.value().len() + v.value().len()) as u64;
            }
        }
        assert!(
            actual <= allocated,
            "actual {actual} exceeds allocated {allocated}"
        );
        let prefix = format!("t:{}", project(scope));
        for row in table.range(prefix.as_str()..end(&prefix).as_str()).unwrap() {
            let (k, v) = row.unwrap();
            usage_total += (k.value().len() + v.value().len()) as u64;
        }
        let budget: Budget = decode(
            table
                .get(format!("b:{}", project(scope)).as_str())
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        assert_eq!(usage_total, budget.bytes);
        allocated
    }
    #[test]
    fn shared_reservations_backfill_and_deletion_recovery_preserve_other_sessions_charge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let witnesses = Storage {
            ledger_dir: dir.path().join("ledger"),
            anchor_dir: dir.path().join("anchor"),
            max_entries: 100,
        };
        let scope = Scope {
            tenant: "a".into(),
            project: "p".into(),
        };
        Engine::initialize(&path, Limits::default(), &witnesses).unwrap();
        let engine = Engine::open(&path, Limits::default(), &witnesses).unwrap();
        let a = fixture_session(&scope, 1);
        let b = fixture_session(&scope, 2);
        for session in [&a, &b] {
            engine.create_session(session.clone()).unwrap();
        }
        let first = fixture_batch(2);
        let second = fixture_batch(1);
        engine.append(&scope, &a.id, &first, 200).unwrap();
        engine.append(&scope, &b.id, &second, 200).unwrap();
        let group = identity(&first.events[0]).unwrap();
        let reserved_a = first
            .events
            .iter()
            .map(|event| error_reservation(&a, &identity(event).unwrap()).unwrap())
            .sum::<u64>();
        let reserved_b = error_reservation(&b, &group).unwrap();
        assert_eq!(
            assert_reservations(&engine, &scope),
            reserved_a + reserved_b
        );
        let b_charge = usage(&engine, &b);
        drop(engine);
        let backup = dir.path().join("old.redb");
        fs::copy(path.join("metadata.redb"), &backup).unwrap();
        let engine = Engine::open(&path, Limits::default(), &witnesses).unwrap();
        engine.erase(&scope, &a.id, 500).unwrap();
        assert_eq!(usage(&engine, &b), b_charge);
        assert_eq!(assert_reservations(&engine, &scope), reserved_b);
        drop(engine);
        fs::copy(backup, path.join("metadata.redb")).unwrap();
        // Reconstruct a pre-error-projection snapshot while retaining current witnesses.
        let db = Database::open(path.join("metadata.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut table = tx.open_table(ROWS).unwrap();
            let keys: Vec<_> = table
                .iter()
                .unwrap()
                .map(|row| row.unwrap().0.value().to_owned())
                .filter(|key| {
                    ["g:", "h:", "i:", "j:"]
                        .iter()
                        .any(|prefix| key.starts_with(prefix))
                })
                .collect();
            for key in keys {
                table.remove(key.as_str()).unwrap();
            }
            table.remove("_error_groups_v1").unwrap();
            for (session, reservation) in [(&a, reserved_a), (&b, reserved_b)] {
                let key = format!("u:{}", session_key(&scope, &session.id));
                let mut value: Usage = read_row(&table, &key).unwrap().unwrap();
                value.bytes -= reservation;
                put(&mut table, &key, &value).unwrap();
            }
            let key = format!("b:{}", project(&scope));
            let mut value: Budget = read_row(&table, &key).unwrap().unwrap();
            value.bytes -= reserved_a + reserved_b;
            put(&mut table, &key, &value).unwrap();
        }
        tx.commit().unwrap();
        drop(db);
        let engine = Engine::open(
            &path,
            Limits {
                max_project_bytes: 1,
                ..Limits::default()
            },
            &witnesses,
        )
        .unwrap();
        assert!(
            engine
                .session_error_groups(&scope, &a.id, None, 100)
                .is_err()
        );
        let surviving = engine.error_group(&scope, &group.id).unwrap().group;
        assert_eq!((surviving.event_count, surviving.session_count), (1, 1));
        assert_eq!(
            engine
                .error_group_releases(&scope, &group.id, None, 100)
                .unwrap()
                .items[0]
                .release,
            b.start.release
        );
        assert_eq!(usage(&engine, &b), b_charge);
        assert_eq!(assert_reservations(&engine, &scope), reserved_b);
        drop(engine);
        let engine = Engine::open(&path, Limits::default(), &witnesses).unwrap();
        assert_eq!(usage(&engine, &b), b_charge);
        assert_eq!(assert_reservations(&engine, &scope), reserved_b);
    }
}
