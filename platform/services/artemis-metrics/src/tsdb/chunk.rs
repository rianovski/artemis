//! Gorilla-compressed sample chunks, the encoding of Prometheus' XOR chunk:
//! timestamps as delta-of-delta in variable-width buckets, values XOR-ed
//! with the previous value with the leading/trailing zero window reused when
//! it fits. Regular scrape intervals cost 1 bit per timestamp and flat
//! series 1 bit per value.

/// Samples per chunk, as Prometheus cuts them.
pub const MAX_SAMPLES: u16 = 120;

#[derive(Clone, Default)]
struct Bits {
    bytes: Vec<u8>,
    /// Bits used in the last byte (0 = the last byte is full or there is none).
    used: u8,
}

impl Bits {
    fn push_bit(&mut self, bit: bool) {
        if self.used == 0 {
            self.bytes.push(0);
        }
        if bit {
            let last = self.bytes.len() - 1;
            self.bytes[last] |= 0x80 >> self.used;
        }
        self.used = (self.used + 1) % 8;
    }

    fn push(&mut self, value: u64, bits: u8) {
        for i in (0..bits).rev() {
            self.push_bit((value >> i) & 1 == 1);
        }
    }

    fn push_uvarint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.push((value & 0x7f) | 0x80, 8);
            value >>= 7;
        }
        self.push(value, 8);
    }

    fn push_varint(&mut self, value: i64) {
        self.push_uvarint(((value << 1) ^ (value >> 63)) as u64);
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl Reader<'_> {
    /// The next 64 bits, left-aligned; those past the end are zero. Only the
    /// first 57 or more are valid when `bit` is not on a byte boundary.
    #[inline]
    fn peek(&self) -> u64 {
        let at = self.bit / 8;
        let word = match self.bytes.get(at..at + 8) {
            Some(bytes) => u64::from_be_bytes(bytes.try_into().expect("eight bytes")),
            None => {
                let mut bytes = [0u8; 8];
                let rest = self.bytes.get(at..).unwrap_or_default();
                bytes[..rest.len()].copy_from_slice(rest);
                u64::from_be_bytes(bytes)
            }
        };
        word << (self.bit % 8)
    }

    /// Moves past `bits`, or fails when the bytes end before them.
    #[inline]
    fn skip(&mut self, bits: usize) -> Option<()> {
        let bit = self.bit + bits;
        (bit <= self.bytes.len() * 8).then(|| self.bit = bit)
    }

    #[inline]
    fn bit(&mut self) -> Option<bool> {
        let value = self.peek() >> 63 != 0;
        self.skip(1)?;
        Some(value)
    }

    #[inline]
    fn read(&mut self, bits: u8) -> Option<u64> {
        match bits {
            0 => Some(0),
            1..=57 => {
                let value = self.peek() >> (64 - bits);
                self.skip(usize::from(bits))?;
                Some(value)
            }
            _ => {
                let high = self.read(32)?;
                let low = bits - 32;
                Some(high << low | self.read(low)?)
            }
        }
    }

    fn uvarint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.read(8)?;
            value |= (byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn varint(&mut self) -> Option<i64> {
        let raw = self.uvarint()?;
        Some(((raw >> 1) as i64) ^ -((raw & 1) as i64))
    }
}

/// An appendable chunk. Timestamps must increase strictly.
#[derive(Clone, Default)]
pub struct Chunk {
    bits: Bits,
    count: u16,
    first_t: i64,
    last_t: i64,
    delta: i64,
    last_v: u64,
    leading: u8,
    trailing: u8,
}

/// Delta-of-delta buckets: (prefix, prefix bits, value bits).
const BUCKETS: [(u64, u8, u8); 3] = [(0b10, 2, 14), (0b110, 3, 17), (0b1110, 4, 20)];

fn fits(dod: i64, bits: u8) -> bool {
    let half = 1i64 << (bits - 1);
    -half < dod && dod <= half
}

impl Chunk {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> u16 {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn is_full(&self) -> bool {
        self.count >= MAX_SAMPLES
    }

    pub fn min_time(&self) -> i64 {
        self.first_t
    }

    pub fn max_time(&self) -> i64 {
        self.last_t
    }

    pub fn last_value(&self) -> f64 {
        f64::from_bits(self.last_v)
    }

    /// The encoded bytes; `count` samples decode from them.
    pub fn bytes(&self) -> &[u8] {
        &self.bits.bytes
    }

    /// Heap bytes held.
    pub fn capacity(&self) -> usize {
        self.bits.bytes.capacity()
    }

    pub fn shrink(&mut self) {
        self.bits.bytes.shrink_to_fit();
    }

    /// Appends a sample after the last one. Returns false (and changes
    /// nothing) when the chunk is full or the timestamp does not increase.
    pub fn append(&mut self, t: i64, v: f64) -> bool {
        let v = v.to_bits();
        match self.count {
            0 => {
                self.bits.push_varint(t);
                self.bits.push(v, 64);
                self.first_t = t;
            }
            _ if self.is_full() || t <= self.last_t => return false,
            1 => {
                let delta = t - self.last_t;
                self.bits.push_uvarint(delta as u64);
                self.write_value(v);
                self.delta = delta;
            }
            _ => {
                let delta = t - self.last_t;
                let dod = delta.wrapping_sub(self.delta);
                if dod == 0 {
                    self.bits.push_bit(false);
                } else if let Some((prefix, width, bits)) = BUCKETS
                    .iter()
                    .copied()
                    .find(|(_, _, bits)| fits(dod, *bits))
                {
                    self.bits.push(prefix, width);
                    self.bits.push(dod as u64 & ((1 << bits) - 1), bits);
                } else {
                    self.bits.push(0b1111, 4);
                    self.bits.push(dod as u64, 64);
                }
                self.write_value(v);
                self.delta = delta;
            }
        }
        self.last_t = t;
        self.last_v = v;
        self.count += 1;
        true
    }

    fn write_value(&mut self, v: u64) {
        let xor = v ^ self.last_v;
        if xor == 0 {
            self.bits.push_bit(false);
            return;
        }
        self.bits.push_bit(true);
        let leading = (xor.leading_zeros() as u8).min(31);
        let trailing = xor.trailing_zeros() as u8;
        // The previous window is reusable when this value's significant bits
        // fall inside it (never for the first XOR: the window is unset).
        if self.leading != 0xff
            && (self.leading != 0 || self.trailing != 0)
            && leading >= self.leading
            && trailing >= self.trailing
        {
            self.bits.push_bit(false);
            self.bits
                .push(xor >> self.trailing, 64 - self.leading - self.trailing);
            return;
        }
        self.bits.push_bit(true);
        let significant = 64 - leading - trailing;
        self.bits.push(u64::from(leading), 5);
        // 64 significant bits are written as 0, as in Prometheus.
        self.bits.push(u64::from(significant) & 0x3f, 6);
        self.bits.push(xor >> trailing, significant);
        self.leading = leading;
        self.trailing = trailing;
    }

    pub fn iter(&self) -> Iter<'_> {
        Iter::new(&self.bits.bytes, self.count)
    }
}

/// Decodes `count` samples from chunk bytes (a block's mapped file or a head
/// chunk).
pub struct Iter<'a> {
    reader: Reader<'a>,
    remaining: u16,
    read: u16,
    t: i64,
    delta: i64,
    v: u64,
    leading: u8,
    trailing: u8,
}

impl<'a> Iter<'a> {
    pub fn new(bytes: &'a [u8], count: u16) -> Self {
        Self {
            reader: Reader { bytes, bit: 0 },
            remaining: count,
            read: 0,
            t: 0,
            delta: 0,
            v: 0,
            leading: 0,
            trailing: 0,
        }
    }

    /// Appends the samples in `[start, end]` to `out`, given that the chunk
    /// holds none outside `[min, max]`.
    pub fn read_into(
        mut self,
        (min, max): (i64, i64),
        (start, end): (i64, i64),
        out: &mut Vec<(i64, f64)>,
    ) {
        if start <= min && max <= end {
            out.reserve(usize::from(self.remaining));
            self.each(|t, v| out.push((t, v)));
        } else {
            self.each(|t, v| {
                if (start..=end).contains(&t) {
                    out.push((t, v));
                }
            });
        }
    }

    /// Hands every sample left to `take`, as iterating does. Most of a range
    /// query's time went to decoding, so the bulk of a chunk is read with its
    /// state in locals and no end-of-bytes check for each field.
    #[inline]
    fn each(&mut self, mut take: impl FnMut(i64, f64)) {
        // The first two samples are written differently.
        while self.read < 2 {
            let Some((t, v)) = self.next() else {
                return;
            };
            take(t, v);
        }
        let bytes = self.reader.bytes;
        if !self.bulk(bytes, bytes.len() * 8, &mut take) || self.remaining == 0 {
            return;
        }
        // Too near the end for whole loads: go on in a padded copy.
        let start = (self.reader.bit / 8).min(bytes.len());
        let rest = &bytes[start..];
        let mut padded = [0u8; 80];
        let Some(copy) = padded.get_mut(..rest.len()) else {
            return;
        };
        copy.copy_from_slice(rest);
        self.reader.bit -= start * 8;
        self.bulk(&padded, rest.len() * 8, &mut take);
    }

    /// Decodes from `bytes` while a whole sample can be loaded from them.
    /// False once a sample does not end within `limit` bits.
    #[inline]
    fn bulk(&mut self, bytes: &[u8], limit: usize, take: &mut impl FnMut(i64, f64)) -> bool {
        let load = |bit: usize| -> Option<u64> {
            let word = bytes.get(bit / 8..bit / 8 + 8)?;
            Some(u64::from_be_bytes(word.try_into().ok()?) << (bit % 8))
        };
        // Up to 64 bits, of which one load gives 57.
        let wide = |bit: usize, bits: u32| -> Option<u64> {
            Some(match bits {
                0 => 0,
                1..=57 => load(bit)? >> (64 - bits),
                _ => {
                    let low = bits - 32;
                    load(bit)? >> 32 << low | load(bit + 32)? >> (64 - low)
                }
            })
        };
        let (mut bit, mut t, mut delta, mut v) = (self.reader.bit, self.t, self.delta, self.v);
        let (mut leading, mut trailing) = (u32::from(self.leading), u32::from(self.trailing));
        let mut remaining = self.remaining;
        // A sample is at most 145 bits, the last of them loaded with up to
        // eight bytes.
        while remaining > 0 && bit / 8 + 32 <= bytes.len() {
            let Some(mut word) = load(bit) else {
                break;
            };
            // At most 24 of the 57 bits go to the usual timestamps.
            let mut used = 1;
            if word >> 63 != 0 {
                let prefix = word.leading_ones().min(4);
                let dod = if prefix < 4 {
                    let bits = u32::from(BUCKETS[prefix as usize - 1].2);
                    let raw = (word << (prefix + 1) >> (64 - bits)) as i64;
                    used = prefix + 1 + bits;
                    // Sign-extend from `bits`.
                    if raw > (1 << (bits - 1)) {
                        raw - (1 << bits)
                    } else {
                        raw
                    }
                } else {
                    let Some(raw) = wide(bit + 4, 64) else {
                        break;
                    };
                    bit += 68;
                    used = 0;
                    word = load(bit).unwrap_or_default();
                    raw as i64
                };
                delta = delta.wrapping_add(dod);
            }
            word <<= used;
            bit += used as usize;
            t += delta;
            if word >> 63 == 0 {
                bit += 1;
            } else {
                if word >> 62 == 0b10 {
                    bit += 2;
                } else {
                    // 13 bits: two of prefix, the leading zeros and the
                    // significant bits, 64 written as 0.
                    leading = (word >> 57) as u32 & 0x1f;
                    let significant = match (word >> 51) as u32 & 0x3f {
                        0 => 64,
                        bits => bits,
                    };
                    if leading + significant > 64 {
                        // Damaged bytes; no chunk is written so.
                        return false;
                    }
                    trailing = 64 - leading - significant;
                    bit += 13;
                }
                let significant = 64 - leading - trailing;
                let Some(xor) = wide(bit, significant) else {
                    break;
                };
                v ^= xor << trailing;
                bit += significant as usize;
            }
            if bit > limit {
                return false;
            }
            remaining -= 1;
            take(t, f64::from_bits(v));
        }
        self.reader.bit = bit;
        (self.t, self.delta, self.v) = (t, delta, v);
        (self.leading, self.trailing) = (leading as u8, trailing as u8);
        self.remaining = remaining;
        true
    }

    #[inline]
    fn value(&mut self) -> Option<()> {
        if !self.reader.bit()? {
            return Some(());
        }
        if self.reader.bit()? {
            self.leading = self.reader.read(5)? as u8;
            let mut significant = self.reader.read(6)? as u8;
            if significant == 0 {
                significant = 64;
            }
            self.trailing = 64 - self.leading - significant;
        }
        let significant = 64 - self.leading - self.trailing;
        self.v ^= self.reader.read(significant)? << self.trailing;
        Some(())
    }

    #[inline]
    fn step(&mut self) -> Option<(i64, f64)> {
        match self.read {
            0 => {
                self.t = self.reader.varint()?;
                self.v = self.reader.read(64)?;
            }
            1 => {
                self.delta = self.reader.uvarint()? as i64;
                self.t += self.delta;
                self.value()?;
            }
            _ => {
                let prefix = self.reader.peek().leading_ones().min(4) as u8;
                self.reader.skip(usize::from(prefix.min(3)) + 1)?;
                let dod = match prefix {
                    0 => 0,
                    4 => self.reader.read(64)? as i64,
                    n => {
                        let bits = BUCKETS[usize::from(n - 1)].2;
                        let raw = self.reader.read(bits)? as i64;
                        // Sign-extend from `bits`.
                        if raw > (1 << (bits - 1)) {
                            raw - (1 << bits)
                        } else {
                            raw
                        }
                    }
                };
                self.delta = self.delta.wrapping_add(dod);
                self.t += self.delta;
                self.value()?;
            }
        }
        self.read += 1;
        Some((self.t, f64::from_bits(self.v)))
    }
}

impl Iterator for Iter<'_> {
    type Item = (i64, f64);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let sample = self.step();
        if sample.is_none() {
            self.remaining = 0;
        }
        sample
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(usize::from(self.remaining)))
    }
}

#[cfg(test)]
mod tests {
    use proptest::strategy::Strategy as _;

    use super::*;

    /// What `read_into` gives for a whole chunk.
    fn bulk(bytes: &[u8], count: u16) -> Vec<(i64, u64)> {
        let (mut out, all) = (Vec::new(), (i64::MIN, i64::MAX));
        Iter::new(bytes, count).read_into(all, all, &mut out);
        out.into_iter().map(|(t, v)| (t, v.to_bits())).collect()
    }

    fn one_by_one(bytes: &[u8], count: u16) -> Vec<(i64, u64)> {
        Iter::new(bytes, count)
            .map(|(t, v)| (t, v.to_bits()))
            .collect()
    }

    proptest::proptest! {
        #[test]
        fn bulk_reads_are_the_iterator(
            samples in proptest::collection::vec(
                (
                    proptest::prop_oneof![
                        4 => proptest::strategy::Just(15_000i64),
                        3 => 14_900..15_100i64,
                        2 => 1..600_000i64,
                        1 => 1..(1i64 << 45),
                    ],
                    proptest::prop_oneof![
                        3 => (0..5_000i64).prop_map(|v| (v as f64).to_bits()),
                        2 => (0..5_000i64).prop_map(|v| (v as f64 / 7.0).to_bits()),
                        1 => proptest::num::u64::ANY,
                    ],
                ),
                0..130,
            ),
            cut in 0..64usize,
        ) {
            let mut chunk = Chunk::new();
            let mut t = -1_000_000;
            for (delta, value) in samples {
                t += delta;
                chunk.append(t, f64::from_bits(value));
            }
            proptest::prop_assert_eq!(
                bulk(chunk.bytes(), chunk.len()),
                one_by_one(chunk.bytes(), chunk.len())
            );
            // Bytes that end early give the same samples before they do.
            let bytes = &chunk.bytes()[..chunk.bytes().len().saturating_sub(cut)];
            proptest::prop_assert_eq!(
                bulk(bytes, chunk.len()),
                one_by_one(bytes, chunk.len())
            );
        }
    }

    fn roundtrip(samples: &[(i64, f64)]) -> Chunk {
        let mut chunk = Chunk::new();
        for (t, v) in samples {
            assert!(chunk.append(*t, *v));
        }
        let decoded: Vec<_> = chunk.iter().collect();
        assert_eq!(decoded.len(), samples.len());
        for ((t, v), (dt, dv)) in samples.iter().zip(&decoded) {
            assert_eq!(t, dt);
            assert_eq!(v.to_bits(), dv.to_bits());
        }
        chunk
    }

    #[test]
    fn regular_samples_are_small() {
        let gauge: Vec<_> = (0..120)
            .map(|i| (1_700_000_000_000 + i * 15_000, 42.0))
            .collect();
        let chunk = roundtrip(&gauge);
        // 17 header bytes, then 2 bits per sample.
        assert!(chunk.bytes().len() <= 48, "{} bytes", chunk.bytes().len());
        let counter: Vec<_> = (0..120)
            .map(|i| (1_700_000_000_000 + i * 30_000 + (i % 3), (i * 7) as f64))
            .collect();
        let chunk = roundtrip(&counter);
        let per_sample = chunk.bytes().len() as f64 / 120.0;
        assert!(per_sample < 3.0, "{per_sample} bytes per sample");
    }

    /// Values as the load driver writes them (hubgen's shapes), 30 s apart
    /// with a few milliseconds of scrape jitter. Measured: 1.77 bytes per
    /// sample; the jitter makes most timestamps a 16-bit delta-of-delta.
    #[test]
    fn hub_shaped_values_stay_under_two_bytes_per_sample() {
        let mut bytes = 0usize;
        let mut samples = 0usize;
        for seed in 0..300u64 {
            let mut chunk = Chunk::new();
            for step in 0..120u64 {
                let t = 1_700_000_000_000 + (step * 30_000 + (step * seed) % 7) as i64;
                let v = match seed % 3 {
                    0 => ((1 + seed % 7) * step + seed) as f64,
                    1 => ((seed * 7) % 100 + (step / 4) % 10) as f64,
                    _ => 1.0,
                };
                assert!(chunk.append(t, v));
            }
            bytes += chunk.bytes().len();
            samples += 120;
        }
        let per_sample = bytes as f64 / samples as f64;
        assert!(per_sample < 2.0, "{per_sample:.2} bytes per sample");
    }

    #[test]
    fn irregular_and_special_values() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut t = -5_000i64;
        let mut samples = vec![];
        for i in 0..120 {
            t += match i % 5 {
                0 => 1,
                1 => 9_000,
                2 => 70_000,
                3 => 600_000,
                _ => 10_000_000_000,
            };
            let v = match i % 6 {
                0 => f64::NAN,
                1 => f64::from_bits(0x7ff0000000000002),
                2 => f64::INFINITY,
                3 => -0.0,
                4 => f64::from_bits(next()),
                _ => 1e-300,
            };
            samples.push((t, v));
        }
        roundtrip(&samples);
    }

    #[test]
    fn refuses_full_and_out_of_order() {
        let mut chunk = Chunk::new();
        assert!(chunk.append(10, 1.0));
        assert!(!chunk.append(10, 2.0));
        assert!(!chunk.append(9, 2.0));
        for i in 1..MAX_SAMPLES {
            assert!(chunk.append(10 + i64::from(i), 1.0));
        }
        assert!(chunk.is_full());
        assert!(!chunk.append(1_000, 1.0));
        assert_eq!(chunk.iter().count(), usize::from(MAX_SAMPLES));
    }

    #[test]
    fn truncated_bytes_stop_cleanly() {
        let mut chunk = Chunk::new();
        for i in 0..50 {
            chunk.append(i * 1000, i as f64 * 1.5);
        }
        let bytes = &chunk.bytes()[..chunk.bytes().len() / 2];
        assert!(Iter::new(bytes, 50).count() < 50);
    }
}
