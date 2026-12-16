use std::time::Instant;

pub struct Bucket {
    tokens: f64,
    updated: Instant,
    rate: u32,
    burst: u32,
}

impl Bucket {
    pub fn new(rate: u32, burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            updated: Instant::now(),
            rate,
            burst,
        }
    }

    pub fn allow(&mut self, now: Instant) -> bool {
        self.tokens = (self.tokens
            + now.saturating_duration_since(self.updated).as_secs_f64() * f64::from(self.rate))
        .min(f64::from(self.burst));
        self.updated = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}
