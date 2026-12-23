//! Hybrid logical clock. A timestamp is 64 bits: the high 52 bits are
//! wall-clock microseconds (enough until the year 144,000), the low 12 bits
//! a logical counter (4096 events per microsecond). Timestamps
//! are strictly monotonic per clock and roughly aligned with real time
//! across machines, which is what MVCC, time travel and CRDT ordering need.

use std::sync::atomic::{AtomicU64, Ordering};

pub type Timestamp = u64;

pub const LOGICAL_BITS: u32 = 12;
pub const LOGICAL_MASK: u64 = (1 << LOGICAL_BITS) - 1;

pub struct Hlc {
    last: AtomicU64,
}

impl Default for Hlc {
    fn default() -> Self {
        Self::new()
    }
}

impl Hlc {
    pub fn new() -> Self {
        Hlc { last: AtomicU64::new(0) }
    }

    /// Start from a timestamp recovered from durable state so that new
    /// timestamps are always greater than anything already written.
    pub fn with_floor(floor: Timestamp) -> Self {
        Hlc { last: AtomicU64::new(floor) }
    }

    fn physical_now() -> u64 {
        let micros = (crate::time::now_nanos() / 1000).max(0) as u64;
        micros << LOGICAL_BITS
    }

    /// Issue the next timestamp.
    pub fn now(&self) -> Timestamp {
        let phys = Self::physical_now();
        loop {
            let last = self.last.load(Ordering::Acquire);
            let next = if phys > last { phys } else { last + 1 };
            if self.last.compare_exchange_weak(last, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return next;
            }
        }
    }

    /// Observe a timestamp from another node and move past it.
    pub fn observe(&self, remote: Timestamp) -> Timestamp {
        let phys = Self::physical_now();
        loop {
            let last = self.last.load(Ordering::Acquire);
            let next = phys.max(last).max(remote) + 1;
            if self.last.compare_exchange_weak(last, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return next;
            }
        }
    }

    pub fn last(&self) -> Timestamp {
        self.last.load(Ordering::Acquire)
    }
}

/// Wall-clock part of a timestamp in nanoseconds since the epoch.
pub fn to_nanos(ts: Timestamp) -> i64 {
    ((ts >> LOGICAL_BITS) * 1000) as i64
}

/// The smallest HLC timestamp whose wall-clock part is at or after `nanos`.
pub fn from_nanos(nanos: i64) -> Timestamp {
    let micros = (nanos.max(0) as u64).div_ceil(1000);
    micros << LOGICAL_BITS
}

/// The largest HLC timestamp whose wall-clock part is at or before `nanos`
/// (useful for `asOf` reads: everything committed at or before that instant).
pub fn at_or_before_nanos(nanos: i64) -> Timestamp {
    let micros = (nanos.max(0) as u64) / 1000;
    (micros << LOGICAL_BITS) | LOGICAL_MASK
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn monotonic() {
        let c = Hlc::new();
        let mut prev = 0;
        for _ in 0..10_000 {
            let t = c.now();
            assert!(t > prev);
            prev = t;
        }
        let far = prev + (1 << 40);
        assert!(to_nanos(c.now()) > 1_700_000_000_000_000_000, "wall clock part must be after 2023");
        assert!(c.observe(far) > far);
        assert!(c.now() > far);
    }
}
