//! Smoothed, anti-jitter ETA estimator for long-running tasks (Auto-Edit & Export).
//!
//! Avoids common progress-bar pitfalls:
//! - Ignores pre-cached work so ETA reflects only actual remaining work in this run.
//! - Uses an Exponential Moving Average (EMA) of throughput blended with overall speed.
//! - Applies display throttling and upward hysteresis so the label never bounces
//!   back and forth (e.g. `5s -> 6s -> 5s`) due to brief disk or decoder jitter.

use std::time::{Duration, Instant};

/// Minimum elapsed time before displaying a concrete ETA.
const WARMUP_SECS: f64 = 1.5;
/// Minimum fraction of uncached work completed before displaying a concrete ETA.
const WARMUP_FRAC: f64 = 0.02;
/// Minimum interval between visible ETA label updates.
const DISPLAY_REFRESH_INTERVAL: Duration = Duration::from_millis(800);
/// EMA smoothing factor for recent throughput (0..1; lower = smoother).
const RATE_EMA_ALPHA: f64 = 0.16;

/// Tracks progress over uncached work units and produces a stable ETA in seconds.
#[derive(Debug)]
pub struct EtaEstimator {
    total_work: f64,
    started_at: Instant,
    last_sample_at: Instant,
    last_sample_done: f64,
    ema_rate: Option<f64>,
    last_displayed_secs: Option<u64>,
    last_display_at: Option<Instant>,
}

impl EtaEstimator {
    /// Creates a new estimator for `total_work` units (e.g. milliseconds of uncached video, or `1.0` for normalized progress).
    #[must_use]
    pub fn new(total_work: f64, now: Instant) -> Self {
        Self {
            total_work: total_work.max(f64::EPSILON),
            started_at: now,
            last_sample_at: now,
            last_sample_done: 0.0,
            ema_rate: None,
            last_displayed_secs: None,
            last_display_at: None,
        }
    }

    /// Updates progress (`done_work` in `0.0..=total_work`) and returns the smoothed remaining
    /// seconds, or `None` while still warming up.
    pub fn update(&mut self, done_work: f64, now: Instant) -> Option<u64> {
        let clamped_done = done_work.clamp(0.0, self.total_work);
        let frac = clamped_done / self.total_work;
        let elapsed = now.duration_since(self.started_at).as_secs_f64();

        // Update EMA of recent rate when enough time & progress have accumulated.
        let dt = now.duration_since(self.last_sample_at).as_secs_f64();
        let dwork = clamped_done - self.last_sample_done;
        if dt >= 0.25 && dwork > 0.0 {
            let instant_rate = dwork / dt;
            self.ema_rate = Some(match self.ema_rate {
                Some(prev) => prev * (1.0 - RATE_EMA_ALPHA) + instant_rate * RATE_EMA_ALPHA,
                None => instant_rate,
            });
            self.last_sample_at = now;
            self.last_sample_done = clamped_done;
        }

        if frac < WARMUP_FRAC || elapsed < WARMUP_SECS {
            return None;
        }

        if frac >= 0.995 {
            self.last_displayed_secs = Some(1);
            self.last_display_at = Some(now);
            return Some(1);
        }

        // Throttle visible updates so the number changes calmly instead of flickering every 100ms.
        if let (Some(last_at), Some(last_secs)) = (self.last_display_at, self.last_displayed_secs) {
            if now.duration_since(last_at) < DISPLAY_REFRESH_INTERVAL {
                return Some(last_secs);
            }
        }

        let avg_rate = clamped_done / elapsed.max(0.001);
        // Blend overall average rate (very stable) with recent EMA rate (responsive to real slowdowns).
        let blended_rate = match self.ema_rate {
            Some(ema) if ema.is_finite() && ema > 0.0 => avg_rate * 0.70 + ema * 0.30,
            _ => avg_rate,
        };

        if !blended_rate.is_finite() || blended_rate <= 0.0 {
            return self.last_displayed_secs;
        }

        let remaining_work = (self.total_work - clamped_done).max(0.0);
        let raw_rem_secs = (remaining_work / blended_rate).max(1.0).round() as u64;

        // Hysteresis: prevent annoying +1s/+2s upward jitter (e.g. 5s -> 6s -> 5s).
        // Only allow the displayed ETA to increase if the estimate rose significantly (>= 15% and >= 3s).
        let smoothed_secs = match self.last_displayed_secs {
            Some(prev) if raw_rem_secs > prev => {
                let diff = raw_rem_secs - prev;
                let pct_increase = (diff as f64) / (prev.max(1) as f64);
                if diff >= 3 && pct_increase >= 0.15 {
                    // Step partway toward the higher estimate instead of jumping abruptly.
                    prev + (diff / 2).max(1)
                } else {
                    prev
                }
            }
            Some(prev) => {
                // Allow smooth downward countdown without huge jumps.
                let drop = prev.saturating_sub(raw_rem_secs);
                if prev > 10 && drop > prev / 3 {
                    prev.saturating_sub((drop / 2).max(1))
                } else {
                    raw_rem_secs
                }
            }
            None => raw_rem_secs,
        };

        self.last_displayed_secs = Some(smoothed_secs);
        self.last_display_at = Some(now);
        Some(smoothed_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_none_during_warmup_then_counts_down_without_jitter() {
        let t0 = Instant::now();
        let mut eta = EtaEstimator::new(100_000.0, t0);

        // Too early -> None
        assert_eq!(eta.update(5_000.0, t0 + Duration::from_millis(800)), None);

        // At t = 2s, 20% done -> ~8s remaining
        let est1 = eta
            .update(20_000.0, t0 + Duration::from_secs(2))
            .expect("past warmup");
        assert!((7..=9).contains(&est1), "expected ~8s, got {est1}");

        // Small hiccup (slightly slower burst) should NOT bounce ETA up by 1s (e.g. 8 -> 9)
        let est2 = eta
            .update(24_000.0, t0 + Duration::from_millis(2700))
            .expect("steady");
        assert!(
            est2 <= est1,
            "minor jitter should not bump ETA upward: prev={est1}, next={est2}"
        );

        // Near completion -> 1s
        let est_end = eta
            .update(99_800.0, t0 + Duration::from_secs(9))
            .expect("near end");
        assert_eq!(est_end, 1);
    }

    #[test]
    fn adapts_upward_only_on_genuine_sustained_slowdown() {
        let t0 = Instant::now();
        let mut eta = EtaEstimator::new(100_000.0, t0);

        let est1 = eta
            .update(50_000.0, t0 + Duration::from_secs(5))
            .expect("initial");
        assert!((4..=6).contains(&est1));

        // Genuine 5x slowdown over several seconds -> should adapt upward cleanly
        let est2 = eta
            .update(52_000.0, t0 + Duration::from_secs(12))
            .expect("slowdown");
        assert!(
            est2 > est1,
            "genuine slowdown should adjust ETA upward: {est1} -> {est2}"
        );
    }
}
