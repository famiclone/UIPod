//! Cache-line padded, allocation-free lock-free SPSC `f32` stereo ring buffer with:
//! - Strict backpressure (NEVER overwrites unread samples).
//! - Companion lock-free `FrameSpanTag` metadata ring so every single sample carries exact
//!   `(track_id, queue_index, duration_ms, sample_rate_hz, bitrate_kbps, elapsed_ms_f64, dj_telemetry)`.
//! - Atomic generation/epoch (`flush_epoch`) for `O(1)` instant seek/stop invalidation!

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering};

use uipod_dj::DjTelemetry;

#[repr(align(64))]
struct CachePaddedU64(AtomicU64);

/// Timeline & track metadata attached to a contiguous run of stereo frames in `SpscStereoRing`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameSpanTag {
    pub epoch: u64,
    pub track_id: u64,
    pub queue_index: usize,
    pub duration_ms: u32,
    pub sample_rate_hz: u32,
    pub bitrate_kbps: u32,
    /// Exact source elapsed position (ms) at frame `0` of this span.
    pub start_elapsed_ms: f64,
    /// Elapsed delta (ms) per source frame in this span (typically `1000.0 / engine_sr`).
    pub ms_per_frame: f64,
    pub dj_telemetry: DjTelemetry,
}

impl FrameSpanTag {
    #[inline]
    pub fn sub_span(&self, frame_offset: usize) -> Self {
        Self {
            start_elapsed_ms: self.start_elapsed_ms + (frame_offset as f64) * self.ms_per_frame,
            ..*self
        }
    }

    #[inline]
    pub fn end_elapsed_ms(&self, frames: usize) -> f64 {
        self.start_elapsed_ms + (frames as f64) * self.ms_per_frame
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RingTagSlot {
    start_frame_idx: u64,
    len_frames: u32,
    tag: FrameSpanTag,
}

const TAG_RING_CAP: usize = 1024;
const TAG_RING_MASK: usize = TAG_RING_CAP - 1;

/// Lock-free SPSC `f32` interleaved stereo ring buffer with `O(1)` atomic epoch flush.
///
/// Capacity is rounded up to a power of two stereo frames. Zero heap allocations occur
/// after `SpscStereoRing::new(capacity_frames)`.
pub struct SpscStereoRing {
    cap_frames: usize,
    mask: usize,
    write_pos: CachePaddedU64,
    read_pos: CachePaddedU64,
    flush_epoch: CachePaddedU64,
    tag_write_pos: CachePaddedU64,
    tag_read_pos: CachePaddedU64,
    samples: UnsafeCell<Box<[f32]>>,
    tags: UnsafeCell<Box<[RingTagSlot]>>,
}

// SAFETY: Single producer (`DecodeWorker`) writes `samples`/`tags` ahead of `write_pos`
// while single consumer (`RT callback`) reads behind `write_pos`; coordinated with Acquire/Release
// atomics and `flush_epoch` generation checks.
unsafe impl Send for SpscStereoRing {}
unsafe impl Sync for SpscStereoRing {}

impl SpscStereoRing {
    pub fn new(min_capacity_frames: usize) -> Self {
        let cap = min_capacity_frames.max(256).next_power_of_two();
        let samples = vec![0.0f32; cap * 2].into_boxed_slice();
        let tags = vec![RingTagSlot::default(); TAG_RING_CAP].into_boxed_slice();
        Self {
            cap_frames: cap,
            mask: cap - 1,
            write_pos: CachePaddedU64(AtomicU64::new(0)),
            read_pos: CachePaddedU64(AtomicU64::new(0)),
            flush_epoch: CachePaddedU64(AtomicU64::new(1)),
            tag_write_pos: CachePaddedU64(AtomicU64::new(0)),
            tag_read_pos: CachePaddedU64(AtomicU64::new(0)),
            samples: UnsafeCell::new(samples),
            tags: UnsafeCell::new(tags),
        }
    }

    #[inline]
    pub fn capacity_frames(&self) -> usize {
        self.cap_frames
    }

    #[inline]
    pub fn current_epoch(&self) -> u64 {
        self.flush_epoch.0.load(Ordering::Acquire)
    }

    #[inline]
    pub fn total_read_frames(&self) -> u64 {
        self.read_pos.0.load(Ordering::Acquire)
    }

    #[inline]
    pub fn total_written_frames(&self) -> u64 {
        self.write_pos.0.load(Ordering::Acquire)
    }

    /// Bump the atomic flush epoch (`O(1)`). Any unread pre-epoch frames in the ring are
    /// instantaneously invalidated for the RT consumer without locking or racing the producer!
    #[inline]
    pub fn bump_flush_epoch(&self) -> u64 {
        self.flush_epoch.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Producer-side reset to synchronize write cursors when starting a new epoch.
    /// Wait-free: advances `read_pos` up to `write_pos` if consumer hasn't drained stale frames yet.
    #[inline]
    pub fn producer_sync_to_epoch(&self) -> u64 {
        let epoch = self.flush_epoch.0.load(Ordering::Acquire);
        let w = self.write_pos.0.load(Ordering::Relaxed);
        let r = self.read_pos.0.load(Ordering::Acquire);
        if r < w {
            let _ = self
                .read_pos
                .0
                .compare_exchange(r, w, Ordering::AcqRel, Ordering::Relaxed);
        }
        let tw = self.tag_write_pos.0.load(Ordering::Relaxed);
        let tr = self.tag_read_pos.0.load(Ordering::Acquire);
        if tr < tw {
            let _ = self.tag_read_pos.0.compare_exchange(
                tr,
                tw,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
        epoch
    }

    /// Number of unread stereo frames currently queued in the ring.
    #[inline]
    pub fn available_read_frames(&self) -> usize {
        let w = self.write_pos.0.load(Ordering::Acquire);
        let r = self.read_pos.0.load(Ordering::Acquire);
        w.saturating_sub(r).min(self.cap_frames as u64) as usize
    }

    /// Free frame slots available for the producer (strict backpressure: never overwrites unread data).
    #[inline]
    pub fn available_write_frames(&self) -> usize {
        let w = self.write_pos.0.load(Ordering::Relaxed);
        let r = self.read_pos.0.load(Ordering::Acquire);
        let used = w.saturating_sub(r) as usize;
        let tw = self.tag_write_pos.0.load(Ordering::Relaxed);
        let tr = self.tag_read_pos.0.load(Ordering::Acquire);
        let used_tags = tw.saturating_sub(tr) as usize;
        if used >= self.cap_frames || used_tags >= TAG_RING_CAP - 2 {
            0
        } else {
            self.cap_frames - used
        }
    }

    /// Push up to `interleaved_f32.len() / 2` stereo frames tagged with `tag`.
    /// Strict backpressure: returns the exact number of stereo frames written (`0..=in_frames`),
    /// NEVER overwriting unread samples! If `tag.epoch != current_epoch()`, drops stale write cleanly.
    pub fn push_tagged(&self, interleaved_f32: &[f32], mut tag: FrameSpanTag) -> usize {
        let cur_epoch = self.current_epoch();
        if tag.epoch == 0 {
            tag.epoch = cur_epoch;
        } else if tag.epoch != cur_epoch {
            return 0;
        }

        let want_frames = interleaved_f32.len() / 2;
        if want_frames == 0 {
            return 0;
        }
        let space = self.available_write_frames();
        let n = want_frames.min(space);
        if n == 0 {
            return 0;
        }

        let w = self.write_pos.0.load(Ordering::Relaxed);
        let pos = (w as usize) & self.mask;
        let first = n.min(self.cap_frames - pos);

        // SAFETY: Producer exclusively owns `[pos .. pos + n)` (mod `cap_frames`) because `n <= space`.
        unsafe {
            let buf = &mut *self.samples.get();
            buf[pos * 2..(pos + first) * 2].copy_from_slice(&interleaved_f32[..first * 2]);
            if n > first {
                let rem = n - first;
                buf[..rem * 2].copy_from_slice(&interleaved_f32[first * 2..n * 2]);
            }
        }

        let tw = self.tag_write_pos.0.load(Ordering::Relaxed);
        let tslot = (tw as usize) & TAG_RING_MASK;
        unsafe {
            let tbuf = &mut *self.tags.get();
            tbuf[tslot] = RingTagSlot {
                start_frame_idx: w,
                len_frames: n as u32,
                tag,
            };
        }

        self.tag_write_pos.0.store(tw + 1, Ordering::Release);
        self.write_pos.0.store(w + (n as u64), Ordering::Release);
        n
    }

    /// Discard any stale pre-epoch frames at the head of the consumer queue in `O(1)`/`O(tags)`.
    fn consumer_discard_stale_epochs(&self, active_epoch: u64) {
        let mut tr = self.tag_read_pos.0.load(Ordering::Acquire);
        let tw = self.tag_write_pos.0.load(Ordering::Acquire);
        let mut new_r = self.read_pos.0.load(Ordering::Acquire);

        while tr < tw {
            let slot = unsafe { (&*self.tags.get())[(tr as usize) & TAG_RING_MASK] };
            let slot_end = slot.start_frame_idx + (slot.len_frames as u64);
            if slot_end <= new_r {
                tr += 1;
                continue;
            }
            if slot.tag.epoch < active_epoch {
                new_r = slot_end;
                tr += 1;
            } else {
                break;
            }
        }

        let w = self.write_pos.0.load(Ordering::Acquire);
        if new_r > w {
            new_r = w;
        }
        self.read_pos.0.store(new_r, Ordering::Release);
        self.tag_read_pos.0.store(tr, Ordering::Release);
    }

    /// Pop a contiguous homogeneous span of up to `dst_interleaved.len() / 2` stereo frames
    /// sharing the same `FrameSpanTag` (splitting cleanly at track / midpoint boundaries!).
    ///
    /// Returns `Some((frames_popped, span_tag))` or `None` if no valid active-epoch frames exist.
    pub fn pop_span(&self, dst_interleaved: &mut [f32]) -> Option<(usize, FrameSpanTag)> {
        let want_frames = dst_interleaved.len() / 2;
        if want_frames == 0 {
            return None;
        }
        let active_epoch = self.current_epoch();
        self.consumer_discard_stale_epochs(active_epoch);

        let r = self.read_pos.0.load(Ordering::Acquire);
        let w = self.write_pos.0.load(Ordering::Acquire);
        if r >= w {
            return None;
        }

        let mut tr = self.tag_read_pos.0.load(Ordering::Acquire);
        let tw = self.tag_write_pos.0.load(Ordering::Acquire);

        while tr < tw {
            let slot = unsafe { (&*self.tags.get())[(tr as usize) & TAG_RING_MASK] };
            let slot_end = slot.start_frame_idx + (slot.len_frames as u64);
            if slot_end <= r {
                tr += 1;
                self.tag_read_pos.0.store(tr, Ordering::Release);
                continue;
            }
            if r < slot.start_frame_idx {
                // Resync to tag start if needed
                let skip = (slot.start_frame_idx - r).min(w - r);
                self.read_pos.0.store(r + skip, Ordering::Release);
                return self.pop_span(dst_interleaved);
            }

            let offset_in_slot = (r - slot.start_frame_idx) as usize;
            let rem_in_slot = (slot_end - r) as usize;
            let avail_w = (w - r) as usize;
            let n = want_frames.min(rem_in_slot).min(avail_w);
            if n == 0 {
                return None;
            }

            let pos = (r as usize) & self.mask;
            let first = n.min(self.cap_frames - pos);
            unsafe {
                let buf = &*self.samples.get();
                dst_interleaved[..first * 2].copy_from_slice(&buf[pos * 2..(pos + first) * 2]);
                if n > first {
                    let rem = n - first;
                    dst_interleaved[first * 2..n * 2].copy_from_slice(&buf[..rem * 2]);
                }
            }

            let out_tag = slot.tag.sub_span(offset_in_slot);
            let next_r = r + (n as u64);
            self.read_pos.0.store(next_r, Ordering::Release);
            if next_r >= slot_end {
                self.tag_read_pos.0.store(tr + 1, Ordering::Release);
            }
            return Some((n, out_tag));
        }

        // Fallback if tags were exhausted
        self.read_pos.0.store(w, Ordering::Release);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_backpressure_never_overwrites_and_epoch_flushes_instantly() {
        let ring = SpscStereoRing::new(256);
        assert_eq!(ring.capacity_frames(), 256);

        let src: Vec<f32> = (0..600).map(|i| i as f32).collect(); // 300 frames > 256 cap
        let tag1 = FrameSpanTag {
            epoch: ring.current_epoch(),
            track_id: 1,
            queue_index: 0,
            duration_ms: 10_000,
            sample_rate_hz: 48_000,
            bitrate_kbps: 320,
            start_elapsed_ms: 1000.0,
            ms_per_frame: 1000.0 / 48_000.0,
            dj_telemetry: DjTelemetry::default(),
        };

        let wrote = ring.push_tagged(&src, tag1);
        assert_eq!(wrote, 256, "Backpressure must cap write to ring capacity");
        assert_eq!(ring.available_write_frames(), 0);
        assert_eq!(ring.push_tagged(&src[512..], tag1), 0);

        let mut out = vec![0.0f32; 200]; // 100 frames
        let (got, pop_tag) = ring.pop_span(&mut out).expect("pop 100");
        assert_eq!(got, 100);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[199], 199.0);
        assert!((pop_tag.start_elapsed_ms - 1000.0).abs() < 1e-6);

        // Next pop has exact sub-span timestamp offset by +100 frames
        let (got2, pop_tag2) = ring.pop_span(&mut out[..100]).expect("pop 50");
        assert_eq!(got2, 50);
        assert_eq!(out[0], 200.0);
        let expected_el = 1000.0 + 100.0 * (1000.0 / 48_000.0);
        assert!((pop_tag2.start_elapsed_ms - expected_el).abs() < 1e-5);

        // Bump flush epoch -> remaining 106 old frames vanish in O(1)!
        let new_epoch = ring.bump_flush_epoch();
        assert!(ring.pop_span(&mut out).is_none());

        ring.producer_sync_to_epoch();
        let tag2 = FrameSpanTag {
            epoch: new_epoch,
            track_id: 1,
            start_elapsed_ms: 22_000.0,
            ..tag1
        };
        assert_eq!(ring.push_tagged(&src[..128], tag2), 64);
        let (got3, pop_tag3) = ring.pop_span(&mut out).expect("post-seek pop");
        assert_eq!(got3, 64);
        assert!((pop_tag3.start_elapsed_ms - 22_000.0).abs() < 1e-6);
    }
}
