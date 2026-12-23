//! Scale-out pieces shared by the Artemis stores (docs/development/sharding-plan.md):
//! a static hash ring that names the ingesters owning a key, and a durable
//! FIFO spool a distributor keeps per ingester.

pub mod holes;
pub mod live;
pub mod ring;
pub mod spool;

/// FNV-1a over `bytes`, finished with SplitMix64 so nearby keys spread. Stable
/// across versions: it decides where data lives.
pub fn hash64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}
