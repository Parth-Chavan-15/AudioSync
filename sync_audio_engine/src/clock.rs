// sync_audio_engine/src/clock.rs
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("Time went backwards")
        .as_micros() as u64
}

/// Process-wide jump-free monotonic microsecond clock anchored to a single startup epoch.
#[derive(Clone, Copy, Debug)]
pub struct MonoClock {
    mono_epoch: Instant,
    wall_epoch_us: u64,
}

impl MonoClock {
    pub fn new() -> Self {
        Self {
            mono_epoch: Instant::now(),
            wall_epoch_us: now_micros(),
        }
    }

    #[inline]
    pub fn wall_epoch_us(&self) -> u64 {
        self.wall_epoch_us
    }

    #[inline]
    pub fn local_now_us(&self) -> f64 {
        self.wall_epoch_us as f64 + (self.mono_epoch.elapsed().as_nanos() as f64) * 1e-3
    }

    #[inline]
    pub fn now_us(&self) -> u64 {
        self.local_now_us().round() as u64
    }
}

impl Default for MonoClock {
    fn default() -> Self {
        Self::new()
    }
}

/// Lock-free seqlock storing a window-centered linear mapping from local clock to master Hub time:
/// `master_now = local_now + theta + (alpha - 1.0) * (local_now - t_ref)`.
///
/// Centering `t_ref` inside the active OLS window keeps `|local_now - t_ref|` small (< ~30 s) even
/// across multi-hour sessions, eliminating high-leverage slope extrapolation drift.
pub struct ClockState {
    seq: AtomicU64,
    t_ref: AtomicU64,
    alpha: AtomicU64,
    theta: AtomicU64,
}

impl ClockState {
    pub fn new(t_ref: f64, alpha: f64, theta: f64) -> Self {
        Self {
            seq: AtomicU64::new(0),
            t_ref: AtomicU64::new(t_ref.to_bits()),
            alpha: AtomicU64::new(alpha.to_bits()),
            theta: AtomicU64::new(theta.to_bits()),
        }
    }

    /// Creates a zero-offset identity clock (used when Hub renders locally on its own `MonoClock`).
    pub fn identity(mono: &MonoClock) -> Self {
        Self::new(mono.local_now_us(), 1.0, 0.0)
    }

    #[inline]
    pub fn get(&self) -> (f64, f64, f64) {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let t_ref = f64::from_bits(self.t_ref.load(Ordering::Relaxed));
            let alpha = f64::from_bits(self.alpha.load(Ordering::Relaxed));
            let theta = f64::from_bits(self.theta.load(Ordering::Relaxed));
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                return (t_ref, alpha, theta);
            }
        }
    }

    pub fn set(&self, t_ref: f64, alpha: f64, theta: f64) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        self.t_ref.store(t_ref.to_bits(), Ordering::Relaxed);
        self.alpha.store(alpha.to_bits(), Ordering::Relaxed);
        self.theta.store(theta.to_bits(), Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    #[inline]
    pub fn master_now_us(&self, mono: &MonoClock) -> f64 {
        let local_now = mono.local_now_us();
        let (t_ref, alpha, theta) = self.get();
        (local_now + theta + (alpha - 1.0) * (local_now - t_ref)).max(0.0)
    }
}
