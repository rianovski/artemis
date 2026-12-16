//! Reads with replication (docs/development/replication-plan.md): a querier
//! tells each ingester which ingesters are live (`x-artemis-live`), and an
//! ingester answers only the keys whose first live owner it is, so every key
//! is counted once while an ingester is down.
//!
//! Balanced reads (`;b` suffix, logs since 0.2.210): instead of always the
//! first live owner, the key's own hash picks one of its live owners. With
//! first-owner reads a busy namespace whose streams mostly hash to one
//! ingester made that ingester do all of its reads while the replica only
//! stored a copy (2026-12-10: logs ingesters at 3.7 / 0.4 / 4.9 cores).
//! Only for stores that know the key at read time: `answers_owners` keeps
//! the first-owner rule.

use crate::{hash64, ring::Ring};

/// `<fingerprint hex>;<ingester asked>;<live members, comma separated>`.
pub const HEADER: &str = "x-artemis-live";

/// A ring's identity (members and replication), so an ingester refuses a
/// querier configured with another ring.
pub fn fingerprint(ring: &Ring) -> u64 {
    let mut bytes = Vec::new();
    for member in ring.members() {
        bytes.extend_from_slice(member.trim_end_matches('/').as_bytes());
        bytes.push(0);
    }
    bytes.extend_from_slice(&(ring.replication() as u64).to_le_bytes());
    hash64(&bytes)
}

/// The header value for ring member `me` when `live` members answer.
pub fn header(ring: &Ring, me: usize, live: &[usize]) -> String {
    let live: Vec<String> = live.iter().map(usize::to_string).collect();
    format!("{:x};{me};{}", fingerprint(ring), live.join(","))
}

/// The balanced header for ring member `me` when `live` members answer:
/// each key is answered by the live owner its hash picks. Ingesters older
/// than this format refuse it, so roll ingesters before queriers.
pub fn balanced_header(ring: &Ring, me: usize, live: &[usize]) -> String {
    format!("{};b", header(ring, me, live))
}

/// What an ingester learns from the header.
#[derive(Clone, Debug)]
pub struct Live {
    me: usize,
    alive: Vec<bool>,
    balanced: bool,
}

impl Live {
    pub fn parse(ring: &Ring, header: &str) -> Result<Self, &'static str> {
        let mut parts = header.split(';');
        let (Some(fingerprint_hex), Some(me), Some(live), mode, None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err("bad x-artemis-live");
        };
        let balanced = match mode {
            None => false,
            Some("b") => true,
            Some(_) => return Err("bad x-artemis-live"),
        };
        if u64::from_str_radix(fingerprint_hex, 16).ok() != Some(fingerprint(ring)) {
            return Err("x-artemis-live names another ring");
        }
        let members = ring.members().len();
        let me: usize = me.parse().map_err(|_| "bad x-artemis-live")?;
        let mut alive = vec![false; members];
        for member in live.split(',').filter(|m| !m.is_empty()) {
            let member: usize = member.parse().map_err(|_| "bad x-artemis-live")?;
            *alive.get_mut(member).ok_or("bad x-artemis-live")? = true;
        }
        if me >= members || !alive[me] {
            return Err("bad x-artemis-live");
        }
        Ok(Self {
            me,
            alive,
            balanced,
        })
    }

    /// Whether the ingester asked answers for `key`.
    pub fn answers(&self, ring: &Ring, key: u64) -> bool {
        if !self.balanced {
            return self.answers_owners(ring.owners(key));
        }
        let live: Vec<usize> = ring
            .owners(key)
            .into_iter()
            .filter(|owner| self.alive.get(*owner).copied().unwrap_or(false))
            .collect();
        if live.is_empty() {
            return false;
        }
        // Rehash: the key's position on the ring already chose its owners.
        let pick = hash64(&key.to_le_bytes()) % live.len() as u64;
        live[pick as usize] == self.me
    }

    /// Whether the ingester asked answers for a key with these owners (in
    /// ring order), as recorded beside the data.
    pub fn answers_owners(&self, owners: impl IntoIterator<Item = usize>) -> bool {
        owners
            .into_iter()
            .find(|owner| self.alive.get(*owner).copied().unwrap_or(false))
            == Some(self.me)
    }
}

/// What a querier does when some ingesters did not answer: the live set to
/// ask again, or `None` when some key may have lost every owner.
pub fn without(ring: &Ring, live: &[usize], down: &[usize]) -> Option<Vec<usize>> {
    let rest: Vec<usize> = live.iter().copied().filter(|m| !down.contains(m)).collect();
    (ring.members().len() - rest.len() < ring.replication()).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_has_one_answering_owner_with_one_down() {
        let members: Vec<String> = (0..3).map(|i| format!("ingester-{i}")).collect();
        let ring = Ring::new(&members, 2).unwrap();
        for live in [vec![0, 1, 2], vec![1, 2], vec![0, 2], vec![0, 1]] {
            let asked: Vec<Live> = live
                .iter()
                .map(|&me| Live::parse(&ring, &header(&ring, me, &live)).unwrap())
                .collect();
            for key in 0..5_000u64 {
                let key = hash64(&key.to_le_bytes());
                assert_eq!(asked.iter().filter(|l| l.answers(&ring, key)).count(), 1);
            }
        }
        let other = Ring::new(&members[..2], 2).unwrap();
        assert!(Live::parse(&ring, &format!("{};x", header(&ring, 0, &[0, 1, 2]))).is_err());
        assert!(Live::parse(&ring, &header(&other, 0, &[0, 1])).is_err());
        assert!(Live::parse(&ring, &header(&ring, 2, &[0, 1])).is_err());
        assert!(Live::parse(&ring, "x").is_err());
        assert_eq!(without(&ring, &[0, 1, 2], &[1]), Some(vec![0, 2]));
        assert_eq!(without(&ring, &[0, 2], &[2]), None);
    }

    #[test]
    fn balanced_reads_answer_each_key_once_and_share_it_between_owners() {
        let members: Vec<String> = (0..3).map(|i| format!("ingester-{i}")).collect();
        let ring = Ring::new(&members, 2).unwrap();
        for live in [vec![0, 1, 2], vec![1, 2], vec![0, 2], vec![0, 1]] {
            let asked: Vec<Live> = live
                .iter()
                .map(|&me| Live::parse(&ring, &balanced_header(&ring, me, &live)).unwrap())
                .collect();
            for key in 0..5_000u64 {
                let key = hash64(&key.to_le_bytes());
                assert_eq!(asked.iter().filter(|l| l.answers(&ring, key)).count(), 1);
            }
        }
        // Keys one ingester first-owns are answered about half by each owner.
        let all = [0, 1, 2];
        let asked: Vec<Live> = all
            .iter()
            .map(|&me| Live::parse(&ring, &balanced_header(&ring, me, &all)).unwrap())
            .collect();
        let (mut first, mut answered_by_first) = (0, 0);
        for key in 0..30_000u64 {
            let key = hash64(&key.to_le_bytes());
            let owners = ring.owners(key);
            if owners[0] == 0 {
                first += 1;
                answered_by_first += usize::from(asked[0].answers(&ring, key));
            }
        }
        let share = answered_by_first as f64 / first as f64;
        assert!((0.45..=0.55).contains(&share), "{share}");
    }
}
