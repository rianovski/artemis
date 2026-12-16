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
    fn bit(&mut self) -> Option<bool> {
        let byte = *self.bytes.get(self.bit / 8)?;
        let value = byte & (0x80 >> (self.bit % 8)) != 0;
        self.bit += 1;
        Some(value)
    }

    fn read(&mut self, bits: u8) -> Option<u64> {
        let mut value = 0u64;
        for _ in 0..bits {
            value = (value << 1) | u64::from(self.bit()?);
        }
        Some(value)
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
                let mut prefix = 0u8;
                while prefix < 4 && self.reader.bit()? {
                    prefix += 1;
                }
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
