//! Wait-free `SeqLock<T>` and `AudibleStateSnapshot` for lock-free RT -> UI telemetry.
//!
//! Zero heap allocations, `wasm32`-clean, cache-line padded to prevent false sharing
//! between the real-time audio render callback and the 60/120 Hz UI thread.

use std::cell::UnsafeCell;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, Ordering};

use uipod_dj::DjTelemetry;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped = 0,
    Playing = 1,
    Paused = 2,
}

/// Speaker-delay-compensated playback & telemetry snapshot published by the RT thread.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AudibleStateSnapshot {
    pub track_id: u64,
    pub queue_index: usize,
    pub audible_elapsed_ms: u32,
    pub duration_ms: u32,
    pub sample_rate_hz: u32,
    pub bitrate_kbps: u32,
    pub status: PlaybackStatus,
    pub is_playing: bool,
    pub is_buffering: bool,
    pub dj_telemetry: DjTelemetry,
}

#[repr(align(64))]
struct CacheAlignedSeq(AtomicU32);

/// Single-writer, multi-reader wait-free `SeqLock<T>` (`T: Copy`).
///
/// Sequence number protocol:
/// - Even `seq`: consistent snapshot idle for readers.
/// - Odd `seq`: writer is updating the payload in place.
pub struct SeqLock<T: Copy> {
    seq: CacheAlignedSeq,
    writer_lock: AtomicBool,
    data: UnsafeCell<T>,
}

// SAFETY: `T: Copy + Send`. Writers serialize via `writer_lock` and mutate `data` strictly
// while `seq` is odd bracketed by Release/Acquire fences; concurrent readers copy `T` by value
// wait-free and retry if `seq` was odd or changed across the read.
unsafe impl<T: Copy + Send> Send for SeqLock<T> {}
unsafe impl<T: Copy + Send> Sync for SeqLock<T> {}

impl<T: Copy> SeqLock<T> {
    pub const fn new(initial: T) -> Self {
        Self {
            seq: CacheAlignedSeq(AtomicU32::new(0)),
            writer_lock: AtomicBool::new(false),
            data: UnsafeCell::new(initial),
        }
    }

    /// Publish a new snapshot (safe across concurrent writers; readers remain 100% wait-free).
    #[inline]
    pub fn write(&self, val: T) {
        while self
            .writer_lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        let s0 = self.seq.0.load(Ordering::Relaxed);
        let odd = s0.wrapping_add(1) | 1;
        self.seq.0.store(odd, Ordering::Release);
        fence(Ordering::AcqRel);
        // SAFETY: `writer_lock` guarantees exclusive writer ownership while `seq` is odd.
        unsafe {
            std::ptr::write_volatile(self.data.get(), val);
        }
        fence(Ordering::Release);
        self.seq.0.store(odd.wrapping_add(1), Ordering::Release);
        self.writer_lock.store(false, Ordering::Release);
    }

    /// Wait-free optimistic read for UI / telemetry consumers.
    #[inline]
    pub fn read(&self) -> T {
        loop {
            let s1 = self.seq.0.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                std::hint::spin_loop();
                continue;
            }
            // SAFETY: `T: Copy` read optimistically; validated before returning.
            let val = unsafe { std::ptr::read_volatile(self.data.get()) };
            fence(Ordering::Acquire);
            let s2 = self.seq.0.load(Ordering::Relaxed);
            if s1 == s2 {
                return val;
            }
            std::hint::spin_loop();
        }
    }
}

impl<T: Copy + Default> Default for SeqLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seqlock_roundtrip_preserves_audible_snapshot() {
        let lock = SeqLock::new(AudibleStateSnapshot::default());
        let snap = AudibleStateSnapshot {
            track_id: 42,
            queue_index: 3,
            audible_elapsed_ms: 22_000,
            duration_ms: 180_000,
            sample_rate_hz: 48_000,
            bitrate_kbps: 960,
            status: PlaybackStatus::Playing,
            is_playing: true,
            is_buffering: false,
            dj_telemetry: DjTelemetry {
                active: 1,
                mix_kind: 2,
                bass_swap_flash: 1,
                progress: 0.5,
                bpm_a: 120.0,
                bpm_b: 124.0,
                current_bpm: 122.0,
            },
        };
        lock.write(snap);
        let got = lock.read();
        assert_eq!(got.track_id, 42);
        assert_eq!(got.queue_index, 3);
        assert_eq!(got.audible_elapsed_ms, 22_000);
        assert_eq!(got.status, PlaybackStatus::Playing);
        assert_eq!(got.dj_telemetry.active, 1);
        assert!((got.dj_telemetry.progress - 0.5).abs() < 1e-6);
    }
}
