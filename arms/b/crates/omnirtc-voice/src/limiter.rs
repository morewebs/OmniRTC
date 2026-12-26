use std::time::Instant;

/// A byte budget that refills steadily: a sender may burst up to one second's worth.
#[derive(Debug, Clone)]
pub struct Limiter {
    per_second: f64,
    tokens: f64,
    last: Option<Instant>,
}

impl Limiter {
    pub fn new(bytes_per_second: u32) -> Self {
        let per_second = f64::from(bytes_per_second);
        Self {
            per_second,
            tokens: per_second,
            last: None,
        }
    }

    /// Takes `bytes` from the budget, or returns false and takes nothing.
    pub fn allow(&mut self, bytes: usize, now: Instant) -> bool {
        if let Some(last) = self.last {
            let seconds = now.saturating_duration_since(last).as_secs_f64();
            self.tokens = (self.tokens + seconds * self.per_second).min(self.per_second);
        }
        self.last = Some(now);
        let allowed = bytes as f64 <= self.tokens;
        if allowed {
            self.tokens -= bytes as f64;
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn refills_with_time() {
        let start = Instant::now();
        let mut limiter = Limiter::new(1000);
        assert!(limiter.allow(1000, start));
        assert!(!limiter.allow(1, start));
        assert!(limiter.allow(500, start + Duration::from_millis(500)));
    }
}
