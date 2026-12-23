//! Ingesters that hold only part of their share.
//!
//! An ingester that was away for longer than the distributors' spools reach
//! (its volume failed, 2026-12-20), or that starts again on an empty volume,
//! answers reads as if nothing were missing. A metric querier would take it
//! for one of the replicas it needs and drop a slower one that has the
//! samples; a log querier would ask it alone for the streams it owns. Told of
//! the hole, a querier reads that span as if the ingester were down.

use serde::Deserialize;

use crate::ring::Ring;

/// A span of time one ingester does not hold in full.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Hole {
    /// The ingester, as `cluster.ingesters` names it.
    pub ingester: String,
    /// First millisecond (Unix time) that may be missing; from the start
    /// when left out.
    #[serde(default)]
    pub from_ms: i64,
    /// First millisecond it holds in full again; left out while it is still
    /// catching up.
    #[serde(default)]
    pub until_ms: Option<i64>,
}

/// The holes of a ring's members, by their place in `members`.
#[derive(Clone, Debug, Default)]
pub struct Holes(Vec<(usize, i64, i64)>);

impl Holes {
    /// Refused when a hole names no member, ends before it starts, or when
    /// more members than `ring` can miss have one at the same time: every
    /// read of that time would fail.
    pub fn new(members: &[String], ring: &Ring, holes: &[Hole]) -> Result<Self, &'static str> {
        let mut found = Vec::with_capacity(holes.len());
        for hole in holes {
            let name = hole.ingester.trim_end_matches('/');
            let member = members
                .iter()
                .position(|member| member.trim_end_matches('/') == name)
                .ok_or("cluster.holes names an ingester that is not in cluster.ingesters")?;
            let until = hole.until_ms.unwrap_or(i64::MAX);
            if hole.from_ms >= until {
                return Err("cluster.holes: until_ms must be after from_ms");
            }
            found.push((member, hole.from_ms, until));
        }
        let holes = Self(found);
        // Holes overlap at the start of one of them, if they do at all.
        if holes
            .0
            .iter()
            .any(|&(_, from, _)| holes.during(from, from).len() >= ring.replication())
        {
            return Err("cluster.holes: more ingesters at one time than replication can miss");
        }
        Ok(holes)
    }

    /// The members that may miss something of `start_ms..=end_ms`.
    pub fn during(&self, start_ms: i64, end_ms: i64) -> Vec<usize> {
        let mut members: Vec<usize> = self
            .0
            .iter()
            .filter(|&&(_, from, until)| from <= end_ms && start_ms < until)
            .map(|&(member, _, _)| member)
            .collect();
        members.sort_unstable();
        members.dedup();
        members
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hole(ingester: &str, from_ms: i64, until_ms: Option<i64>) -> Hole {
        Hole {
            ingester: ingester.into(),
            from_ms,
            until_ms,
        }
    }

    #[test]
    fn a_read_meets_the_holes_it_overlaps() {
        let members: Vec<String> = ["http://c", "http://a/", "http://b"]
            .map(String::from)
            .to_vec();
        let ring = Ring::new(&members, 2).unwrap();
        let holes = Holes::new(
            &members,
            &ring,
            &[
                hole("http://a", 100, Some(200)),
                hole("http://a", 300, Some(400)),
                hole("http://b/", 500, None),
            ],
        )
        .unwrap();
        assert_eq!(holes.during(0, 99), Vec::<usize>::new());
        assert_eq!(holes.during(0, 100), [1]);
        assert_eq!(holes.during(199, 199), [1]);
        assert_eq!(holes.during(200, 299), Vec::<usize>::new());
        assert_eq!(holes.during(0, 450), [1]);
        assert_eq!(holes.during(150, 500), [1, 2]);
        assert_eq!(holes.during(i64::MAX - 1, i64::MAX), [2]);
        assert!(Holes::default().during(0, i64::MAX).is_empty());
    }

    #[test]
    fn holes_that_no_read_could_work_around_are_refused() {
        let members: Vec<String> = ["http://a", "http://b", "http://c"]
            .map(String::from)
            .to_vec();
        let ring = Ring::new(&members, 2).unwrap();
        let open = |holes: &[Hole]| Holes::new(&members, &ring, holes);
        assert!(open(&[hole("http://d", 0, None)]).is_err());
        assert!(open(&[hole("http://a", 5, Some(5))]).is_err());
        assert!(open(&[hole("http://a", 0, Some(10)), hole("http://b", 9, None)]).is_err());
        assert!(open(&[hole("http://a", 0, Some(10)), hole("http://b", 10, None)]).is_ok());
        let single = Ring::new(&members, 1).unwrap();
        assert!(Holes::new(&members, &single, &[hole("http://a", 0, None)]).is_err());
    }
}
