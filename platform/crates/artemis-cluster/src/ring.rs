//! A static consistent-hash ring. Each ingester owns `TOKENS` points on a
//! 64-bit circle; a key belongs to the first `replication` distinct ingesters
//! at or after its hash. Adding an ingester moves only about 1/N of the keys,
//! and since queriers ask every ingester, no data has to move.

use crate::hash64;

/// Virtual tokens per ingester: enough that 3 ingesters get within a few
/// percent of an even share.
pub const TOKENS: usize = 256;

#[derive(Clone, Debug)]
pub struct Ring {
    members: Vec<String>,
    tokens: Vec<(u64, usize)>,
    replication: usize,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RingError {
    #[error("the ring needs at least one ingester")]
    Empty,
    #[error("duplicate ingester {0}")]
    Duplicate(String),
    #[error("replication {replication} needs 1..={members} ingesters")]
    Replication { replication: usize, members: usize },
}

impl Ring {
    /// `members` are stable ingester names (their addresses); order does
    /// not matter.
    pub fn new(members: &[String], replication: usize) -> Result<Self, RingError> {
        if members.is_empty() {
            return Err(RingError::Empty);
        }
        let mut sorted = members.to_vec();
        sorted.sort();
        if let Some(pair) = sorted.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(RingError::Duplicate(pair[0].clone()));
        }
        if replication == 0 || replication > sorted.len() {
            return Err(RingError::Replication {
                replication,
                members: sorted.len(),
            });
        }
        let mut tokens = Vec::with_capacity(sorted.len() * TOKENS);
        for (index, name) in sorted.iter().enumerate() {
            for token in 0..TOKENS {
                tokens.push((hash64(format!("{name}#{token}").as_bytes()), index));
            }
        }
        tokens.sort_unstable();
        Ok(Self {
            members: sorted,
            tokens,
            replication,
        })
    }

    pub fn members(&self) -> &[String] {
        &self.members
    }

    pub fn replication(&self) -> usize {
        self.replication
    }

    /// Indexes into `members()` of the ingesters owning `key`, primary first.
    pub fn owners(&self, key: u64) -> Vec<usize> {
        let start = self.tokens.partition_point(|(token, _)| *token < key);
        let mut owners = Vec::with_capacity(self.replication);
        for step in 0..self.tokens.len() {
            let (_, member) = self.tokens[(start + step) % self.tokens.len()];
            if !owners.contains(&member) {
                owners.push(member);
                if owners.len() == self.replication {
                    break;
                }
            }
        }
        owners
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("ingester-{i}")).collect()
    }

    #[test]
    fn owners_are_distinct_and_spread_evenly() {
        let ring = Ring::new(&names(3), 2).unwrap();
        let mut primaries = [0usize; 3];
        for key in 0..30_000u64 {
            let owners = ring.owners(hash64(&key.to_le_bytes()));
            assert_eq!(owners.len(), 2);
            assert_ne!(owners[0], owners[1]);
            primaries[owners[0]] += 1;
        }
        for share in primaries {
            assert!((8_500..=11_500).contains(&share), "{primaries:?}");
        }
    }

    #[test]
    fn adding_an_ingester_moves_about_a_quarter_of_the_keys() {
        let three = Ring::new(&names(3), 1).unwrap();
        let four = Ring::new(&names(4), 1).unwrap();
        let moved = (0..20_000u64)
            .filter(|key| {
                let h = hash64(&key.to_le_bytes());
                three.members()[three.owners(h)[0]] != four.members()[four.owners(h)[0]]
            })
            .count();
        assert!((3_500..=6_500).contains(&moved), "{moved}");
    }

    #[test]
    fn member_order_does_not_matter_and_bad_rings_are_refused() {
        let mut shuffled = names(3);
        shuffled.reverse();
        let (a, b) = (
            Ring::new(&names(3), 2).unwrap(),
            Ring::new(&shuffled, 2).unwrap(),
        );
        assert_eq!(a.owners(42), b.owners(42));
        assert_eq!(Ring::new(&[], 1).unwrap_err(), RingError::Empty);
        assert!(Ring::new(&names(2), 3).is_err());
        assert!(Ring::new(&["a".into(), "a".into()], 1).is_err());
    }
}
