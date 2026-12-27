//! Offline motion segmentation and stratified Start -> Middle -> End selection
//! for local Auto-Timelapse editing (TASK-22).

use nitiscut_domain::{
    AutoEditConfig, AutoEditMode, AutoEditPlan, AutoEditSegment, AutoEditSensitivity,
    AutoEditTargetDuration, DomainError, MotionSample, PlaybackSpeed, SourceClipWindow,
    MIN_PLAYBACK_SPEED,
};
use rayon::prelude::*;

/// Minimum per-pixel luma delta (0..=255) required to count a pixel as changed.
const LUMA_NOISE_FLOOR: u8 = 16;
/// Upper speed limit when automatically adapting speed in `SpeedDrawing` mode to stay fluid.
const SPEED_DRAWING_MAX_AUTO_SPEED: f32 = 8.0;

/// Mode-specific segmentation parameters tuning cut cadence and continuity.
#[derive(Debug, Clone, Copy)]
struct SegmentationProfile {
    /// Pre/post padding added around detected active bursts (ms).
    padding_ms: u64,
    /// Idle gaps shorter than this threshold (ms) are bridged into a single continuous clip.
    max_bridge_gap_ms: u64,
    /// Minimum raw segment length (ms) kept after merging; shorter bursts are treated as noise.
    min_raw_segment_ms: u64,
    /// Minimum chronological buckets when fitting a fixed target duration.
    min_buckets: u32,
    /// Maximum chronological buckets when fitting a fixed target duration.
    max_buckets: u32,
    /// Approximate effective seconds per chronological bucket.
    secs_per_bucket: u32,
}

impl SegmentationProfile {
    const fn for_mode(mode: AutoEditMode) -> Self {
        match mode {
            AutoEditMode::Timelapse => Self {
                padding_ms: 500,
                max_bridge_gap_ms: 1_500,
                min_raw_segment_ms: 1_000,
                min_buckets: 4,
                max_buckets: 12,
                secs_per_bucket: 3,
            },
            AutoEditMode::SpeedDrawing => Self {
                padding_ms: 1_200,
                max_bridge_gap_ms: 4_000,
                min_raw_segment_ms: 2_500,
                min_buckets: 2,
                max_buckets: 6,
                secs_per_bucket: 12,
            },
        }
    }
}

/// Computes the fraction `[0.0, 1.0]` of grayscale pixels that changed by at least
/// [`LUMA_NOISE_FLOOR`] between two equal-sized luma frames.
#[must_use]
pub fn luma_change_fraction(prev: &[u8], curr: &[u8]) -> f32 {
    if prev.is_empty() || prev.len() != curr.len() {
        return 0.0;
    }
    let active_pixels: usize = if prev.len() >= 8_192 {
        prev.par_iter()
            .zip(curr.par_iter())
            .filter(|(&a, &b)| a.abs_diff(b) >= LUMA_NOISE_FLOOR)
            .count()
    } else {
        prev.iter()
            .zip(curr.iter())
            .filter(|(&a, &b)| a.abs_diff(b) >= LUMA_NOISE_FLOOR)
            .count()
    };
    (active_pixels as f32 / prev.len() as f32).clamp(0.0, 1.0)
}

/// Builds an [`AutoEditPlan`] from scanned motion samples across all timeline clips.
///
/// Guarantees:
/// - Static / low-change sections are discarded completely.
/// - When [`AutoEditTargetDuration::FixedSeconds`] is set and active footage exceeds the target,
///   segments are selected via **chronological stratified bucketing (`Start -> Middle -> End`)**
///   so the full painting progression is represented from beginning to end.
/// - All output segments remain strictly in chronological order.
pub fn build_auto_edit_plan(
    clips: &[SourceClipWindow],
    samples_per_clip: &[Vec<MotionSample>],
    config: &AutoEditConfig,
    original_duration_ms: u64,
) -> Result<AutoEditPlan, DomainError> {
    config.validate()?;
    if clips.is_empty() || clips.len() != samples_per_clip.len() {
        return Err(DomainError::EmptyTimeline);
    }

    let profile = SegmentationProfile::for_mode(config.mode);
    let threshold = compute_adaptive_threshold(samples_per_clip, config.sensitivity);

    let mut active_segments = Vec::new();
    for (clip_index, (clip, samples)) in clips.iter().zip(samples_per_clip.iter()).enumerate() {
        let mut clip_segments =
            extract_active_segments(clip_index, clip, samples, threshold, profile);
        active_segments.append(&mut clip_segments);
    }

    if active_segments.is_empty() {
        return Err(DomainError::PortFailure(
            "Nenhum trecho com movimento suficiente foi encontrado. Tente usar o nível Suave."
                .to_owned(),
        ));
    }

    let total_active_raw_ms: u64 = active_segments.iter().map(|s| s.raw_duration_ms()).sum();
    let desired_speed = config.speed;

    let (final_segments, applied_speed) = match config.target_duration {
        AutoEditTargetDuration::Auto => (active_segments, desired_speed),
        AutoEditTargetDuration::FixedSeconds(target_secs) => {
            let target_eff_ms = u64::from(target_secs) * 1_000;
            let est_eff_ms = desired_speed.effective_duration_ms(total_active_raw_ms);

            if est_eff_ms <= target_eff_ms {
                // Active footage fits inside target duration: keep 100% of active moments
                // and smoothly adapt speed to fill the requested target duration.
                let min_adapted = if config.mode == AutoEditMode::SpeedDrawing {
                    f64::from(desired_speed.value().min(1.0))
                } else {
                    f64::from(MIN_PLAYBACK_SPEED)
                };
                let raw_ratio = total_active_raw_ms as f64 / target_eff_ms as f64;
                let clamped = raw_ratio.clamp(min_adapted, f64::from(desired_speed.value()));
                let rounded = ((clamped * 10.0).round() / 10.0) as f32;
                let adapted = PlaybackSpeed::new(rounded).unwrap_or(desired_speed);
                (active_segments, adapted)
            } else if config.mode == AutoEditMode::SpeedDrawing {
                // Speed Drawing prefers continuous fluid speed-up over cutting out drawing steps:
                // if accelerating smoothly up to 8.0x fits the target duration, keep 100% of active footage.
                let max_fluid = f64::from(desired_speed.value().max(SPEED_DRAWING_MAX_AUTO_SPEED));
                let needed_ratio = total_active_raw_ms as f64 / target_eff_ms as f64;
                if needed_ratio <= max_fluid {
                    let rounded = ((needed_ratio * 10.0).round() / 10.0) as f32;
                    let adapted = PlaybackSpeed::new(rounded).unwrap_or(desired_speed);
                    (active_segments, adapted)
                } else {
                    let target_raw_ms =
                        (target_eff_ms as f64 * f64::from(desired_speed.value())).round() as u64;
                    let selected = select_stratified_segments(
                        &active_segments,
                        samples_per_clip,
                        target_raw_ms,
                        target_secs,
                        profile,
                    );
                    (selected, desired_speed)
                }
            } else {
                // Active footage exceeds target duration: stratified chronological selection
                // across equal buckets (Start -> Middle -> End) at the requested speed.
                let target_raw_ms =
                    (target_eff_ms as f64 * f64::from(desired_speed.value())).round() as u64;
                let selected = select_stratified_segments(
                    &active_segments,
                    samples_per_clip,
                    target_raw_ms,
                    target_secs,
                    profile,
                );
                (selected, desired_speed)
            }
        }
    };

    if final_segments.is_empty() {
        return Err(DomainError::PortFailure(
            "Não foi possível selecionar trechos válidos para a duração escolhida.".to_owned(),
        ));
    }

    let resulting_duration_ms: u64 = final_segments
        .iter()
        .map(|seg| applied_speed.effective_duration_ms(seg.raw_duration_ms()))
        .sum();

    Ok(AutoEditPlan {
        mode: config.mode,
        segments: final_segments,
        applied_speed,
        mute_audio: config.mute_original_audio,
        original_duration_ms,
        resulting_duration_ms,
    })
}

/// Estimates the background noise floor from the 25th percentile of all samples and derives
/// a sensitivity-adjusted activity threshold.
fn compute_adaptive_threshold(
    samples_per_clip: &[Vec<MotionSample>],
    sensitivity: AutoEditSensitivity,
) -> f32 {
    let mut scores: Vec<f32> = samples_per_clip
        .iter()
        .flat_map(|s| s.iter().map(|sample| sample.combined_score()))
        .filter(|score| score.is_finite())
        .collect();

    if scores.is_empty() {
        return match sensitivity {
            AutoEditSensitivity::Low => 0.012,
            AutoEditSensitivity::Balanced => 0.022,
            AutoEditSensitivity::Aggressive => 0.040,
        };
    }

    scores.sort_by(|a, b| a.total_cmp(b));
    let p25 = scores[scores.len() / 4];
    // Cap noise floor so a constantly busy video doesn't push threshold impossibly high.
    let noise_floor = p25.min(0.035);

    match sensitivity {
        AutoEditSensitivity::Low => (noise_floor + 0.008).max(0.012),
        AutoEditSensitivity::Balanced => (noise_floor + 0.016).max(0.022),
        AutoEditSensitivity::Aggressive => (noise_floor + 0.030).max(0.040),
    }
}

/// Extracts, pads, bridges, and filters active intervals from a single clip's motion samples.
fn extract_active_segments(
    clip_index: usize,
    clip: &SourceClipWindow,
    samples: &[MotionSample],
    threshold: f32,
    profile: SegmentationProfile,
) -> Vec<AutoEditSegment> {
    if samples.is_empty() || clip.out_ms <= clip.in_ms {
        return Vec::new();
    }

    let fallback_step_ms = if samples.len() >= 2 {
        samples[1]
            .timestamp_ms
            .saturating_sub(samples[0].timestamp_ms)
            .clamp(100, 6_000)
    } else {
        500
    };

    // 1. Collect raw contiguous active runs, adapting each sample's span to variable
    //    intervals (e.g. keyframe-based scans where GOP spacing varies slightly).
    let mut raw_runs: Vec<(u64, u64)> = Vec::new();
    let mut run_start: Option<u64> = None;
    let mut run_end: u64 = clip.in_ms;

    for (idx, sample) in samples.iter().enumerate() {
        let step_ms = samples
            .get(idx + 1)
            .map(|next| {
                next.timestamp_ms
                    .saturating_sub(sample.timestamp_ms)
                    .clamp(100, 6_000)
            })
            .unwrap_or(fallback_step_ms);
        let active = sample.combined_score() >= threshold;
        if active {
            if run_start.is_none() {
                run_start = Some(sample.timestamp_ms);
            }
            run_end = sample.timestamp_ms.saturating_add(step_ms);
        } else if let Some(start) = run_start.take() {
            raw_runs.push((start, run_end));
        }
    }
    if let Some(start) = run_start {
        raw_runs.push((start, run_end));
    }

    if raw_runs.is_empty() {
        return Vec::new();
    }

    // 2. Apply padding and clamp to the clip's source window.
    let padded: Vec<(u64, u64)> = raw_runs
        .into_iter()
        .map(|(start, end)| {
            let s = start.saturating_sub(profile.padding_ms).max(clip.in_ms);
            let e = end.saturating_add(profile.padding_ms).min(clip.out_ms);
            (s, e)
        })
        .filter(|(s, e)| e > s)
        .collect();

    // 3. Bridge short idle gaps so brief pauses (e.g., dipping brush) don't fragment the track.
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(padded.len());
    for (start, end) in padded {
        if let Some(last) = merged.last_mut() {
            if start <= last.1.saturating_add(profile.max_bridge_gap_ms) {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }

    // 4. Filter out tiny noise bursts and attach mean activity score.
    let min_keep_ms = profile.min_raw_segment_ms.min(clip.raw_duration_ms());
    merged
        .into_iter()
        .filter(|(s, e)| e.saturating_sub(*s) >= min_keep_ms)
        .map(|(in_ms, out_ms)| AutoEditSegment {
            source_clip_index: clip_index,
            in_ms,
            out_ms,
            activity_score: mean_score_in_range(samples, in_ms, out_ms),
        })
        .collect()
}

/// Selects chronologically distributed sub-segments across `Start -> Middle -> End` buckets
/// so a fixed-duration edit always represents the full progression of the artwork.
fn select_stratified_segments(
    active_segments: &[AutoEditSegment],
    samples_per_clip: &[Vec<MotionSample>],
    target_raw_ms: u64,
    target_secs: u32,
    profile: SegmentationProfile,
) -> Vec<AutoEditSegment> {
    let total_active_raw_ms: u64 = active_segments.iter().map(|s| s.raw_duration_ms()).sum();
    if total_active_raw_ms <= target_raw_ms || target_raw_ms == 0 {
        return active_segments.to_vec();
    }

    let bucket_count = usize::try_from(
        (target_secs / profile.secs_per_bucket.max(1))
            .clamp(profile.min_buckets, profile.max_buckets),
    )
    .unwrap_or(profile.min_buckets as usize);
    let bucket_span_ms = (total_active_raw_ms / bucket_count as u64).max(1);
    let quota_per_bucket_ms = (target_raw_ms / bucket_count as u64).max(250);

    // Build virtual timeline offsets for each active segment.
    let mut virtual_segments: Vec<(u64, u64, AutoEditSegment)> =
        Vec::with_capacity(active_segments.len());
    let mut cursor = 0u64;
    for &seg in active_segments {
        let len = seg.raw_duration_ms();
        virtual_segments.push((cursor, cursor + len, seg));
        cursor += len;
    }

    let mut chosen: Vec<AutoEditSegment> = Vec::with_capacity(bucket_count * 2);

    for bucket_idx in 0..bucket_count {
        let bucket_start = bucket_idx as u64 * bucket_span_ms;
        let bucket_end = if bucket_idx + 1 == bucket_count {
            total_active_raw_ms
        } else {
            (bucket_idx as u64 + 1) * bucket_span_ms
        };

        // Slice all active segments overlapping this chronological bucket.
        let mut candidates: Vec<AutoEditSegment> = Vec::new();
        for &(v_start, v_end, seg) in &virtual_segments {
            let ov_start = v_start.max(bucket_start);
            let ov_end = v_end.min(bucket_end);
            if ov_end <= ov_start {
                continue;
            }
            let src_in = seg.in_ms + (ov_start - v_start);
            let src_out = seg.in_ms + (ov_end - v_start);
            if src_out <= src_in {
                continue;
            }
            let score =
                mean_score_in_range(&samples_per_clip[seg.source_clip_index], src_in, src_out);
            candidates.push(AutoEditSegment {
                source_clip_index: seg.source_clip_index,
                in_ms: src_in,
                out_ms: src_out,
                activity_score: score,
            });
        }

        if candidates.is_empty() {
            continue;
        }

        let bucket_total: u64 = candidates.iter().map(|c| c.raw_duration_ms()).sum();
        if bucket_total <= quota_per_bucket_ms {
            chosen.extend(candidates);
            continue;
        }

        // Pick best window(s) inside this bucket:
        // - First bucket anchors to the start (showing the beginning of the painting).
        // - Last bucket anchors to the end (showing the finished piece).
        // - Middle buckets pick the highest-activity sub-window.
        let anchor = if bucket_idx == 0 {
            BucketAnchor::Start
        } else if bucket_idx + 1 == bucket_count {
            BucketAnchor::End
        } else {
            BucketAnchor::PeakActivity
        };

        let mut picked =
            pick_from_bucket(&candidates, samples_per_clip, quota_per_bucket_ms, anchor);
        chosen.append(&mut picked);
    }

    // Ensure strict chronological order and merge any touching slices from the same clip.
    chosen.sort_by_key(|seg| (seg.source_clip_index, seg.in_ms));
    let mut coalesced: Vec<AutoEditSegment> = Vec::with_capacity(chosen.len());
    for seg in chosen {
        if let Some(last) = coalesced.last_mut() {
            if last.source_clip_index == seg.source_clip_index && seg.in_ms <= last.out_ms {
                let prev_len = last.raw_duration_ms() as f32;
                let add_len = seg.out_ms.saturating_sub(last.out_ms) as f32;
                last.out_ms = last.out_ms.max(seg.out_ms);
                if prev_len + add_len > 0.0 {
                    last.activity_score = (last.activity_score * prev_len
                        + seg.activity_score * add_len)
                        / (prev_len + add_len);
                }
                continue;
            }
        }
        coalesced.push(seg);
    }

    coalesced
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BucketAnchor {
    Start,
    PeakActivity,
    End,
}

fn pick_from_bucket(
    candidates: &[AutoEditSegment],
    samples_per_clip: &[Vec<MotionSample>],
    quota_ms: u64,
    anchor: BucketAnchor,
) -> Vec<AutoEditSegment> {
    match anchor {
        BucketAnchor::Start => {
            let mut remaining = quota_ms;
            let mut out = Vec::new();
            for &cand in candidates {
                if remaining == 0 {
                    break;
                }
                let take = cand.raw_duration_ms().min(remaining);
                out.push(AutoEditSegment {
                    source_clip_index: cand.source_clip_index,
                    in_ms: cand.in_ms,
                    out_ms: cand.in_ms + take,
                    activity_score: cand.activity_score,
                });
                remaining = remaining.saturating_sub(take);
            }
            out
        }
        BucketAnchor::End => {
            let mut remaining = quota_ms;
            let mut out = Vec::new();
            for &cand in candidates.iter().rev() {
                if remaining == 0 {
                    break;
                }
                let take = cand.raw_duration_ms().min(remaining);
                out.push(AutoEditSegment {
                    source_clip_index: cand.source_clip_index,
                    in_ms: cand.out_ms.saturating_sub(take),
                    out_ms: cand.out_ms,
                    activity_score: cand.activity_score,
                });
                remaining = remaining.saturating_sub(take);
            }
            out.reverse();
            out
        }
        BucketAnchor::PeakActivity => {
            // If a single candidate can satisfy the whole quota, find the highest-activity
            // contiguous sub-window inside the best candidate.
            if let Some(best) = candidates
                .iter()
                .filter(|c| c.raw_duration_ms() >= quota_ms)
                .max_by(|a, b| a.activity_score.total_cmp(&b.activity_score))
            {
                let sub =
                    best_subwindow(*best, &samples_per_clip[best.source_clip_index], quota_ms);
                return vec![sub];
            }

            // Otherwise greedily select top-scoring candidates until quota is met, then restore order.
            let mut ranked: Vec<(usize, AutoEditSegment)> =
                candidates.iter().copied().enumerate().collect();
            ranked.sort_by(|(_, a), (_, b)| b.activity_score.total_cmp(&a.activity_score));

            let mut remaining = quota_ms;
            let mut selected: Vec<(usize, AutoEditSegment)> = Vec::new();
            for (idx, cand) in ranked {
                if remaining == 0 {
                    break;
                }
                if cand.raw_duration_ms() <= remaining {
                    remaining = remaining.saturating_sub(cand.raw_duration_ms());
                    selected.push((idx, cand));
                } else {
                    let sub =
                        best_subwindow(cand, &samples_per_clip[cand.source_clip_index], remaining);
                    remaining = 0;
                    selected.push((idx, sub));
                }
            }
            selected.sort_by_key(|(idx, _)| *idx);
            selected.into_iter().map(|(_, seg)| seg).collect()
        }
    }
}

/// Finds the contiguous sub-window of length `window_ms` inside `segment` with the highest
/// average activity score.
fn best_subwindow(
    segment: AutoEditSegment,
    samples: &[MotionSample],
    window_ms: u64,
) -> AutoEditSegment {
    let seg_len = segment.raw_duration_ms();
    if seg_len <= window_ms {
        return segment;
    }

    let step_ms = (window_ms / 4).clamp(500, 2_000);
    let mut best_in = segment.in_ms;
    let mut best_score = -1.0_f32;
    let max_start = segment.out_ms.saturating_sub(window_ms);

    let mut pos = segment.in_ms;
    loop {
        let end = (pos + window_ms).min(segment.out_ms);
        let score = mean_score_in_range(samples, pos, end);
        if score > best_score {
            best_score = score;
            best_in = pos;
        }
        if pos >= max_start {
            break;
        }
        pos = (pos + step_ms).min(max_start);
    }

    AutoEditSegment {
        source_clip_index: segment.source_clip_index,
        in_ms: best_in,
        out_ms: (best_in + window_ms).min(segment.out_ms),
        activity_score: best_score.max(0.0),
    }
}

fn mean_score_in_range(samples: &[MotionSample], in_ms: u64, out_ms: u64) -> f32 {
    if samples.is_empty() || out_ms <= in_ms {
        return 0.0;
    }
    let start_idx = samples.partition_point(|s| s.timestamp_ms < in_ms);
    let mut sum = 0.0_f32;
    let mut count = 0usize;
    for sample in &samples[start_idx..] {
        if sample.timestamp_ms >= out_ms {
            break;
        }
        sum += sample.combined_score();
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        sum / count as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nitiscut_domain::{CropFrame, VolumeLevel};
    use std::path::PathBuf;

    fn make_clip(duration_ms: u64) -> SourceClipWindow {
        SourceClipWindow {
            source_path: PathBuf::from("painting.mp4"),
            in_ms: 0,
            out_ms: duration_ms,
            source_duration_ms: duration_ms,
            crop: CropFrame::identity(),
            volume: VolumeLevel::normal(),
            muted: false,
        }
    }

    fn make_samples(
        duration_ms: u64,
        step_ms: u64,
        active_ranges: &[(u64, u64, f32)],
    ) -> Vec<MotionSample> {
        let mut out = Vec::new();
        let mut t = 0u64;
        while t < duration_ms {
            let mut score = 0.002_f32;
            for &(start, end, s) in active_ranges {
                if t >= start && t < end {
                    score = s;
                    break;
                }
            }
            out.push(MotionSample {
                timestamp_ms: t,
                motion_score: score,
                anchor_delta: score,
            });
            t += step_ms;
        }
        out
    }

    #[test]
    fn discards_idle_sections_and_keeps_active_bursts() {
        let clip = make_clip(60_000);
        // Active at 5s..15s and 40s..50s; idle everywhere else.
        let samples = make_samples(
            60_000,
            500,
            &[(5_000, 15_000, 0.12), (40_000, 50_000, 0.15)],
        );
        let config = AutoEditConfig::default();

        let plan = build_auto_edit_plan(&[clip], &[samples], &config, 60_000)
            .expect("should produce plan");

        assert_eq!(plan.segments.len(), 2);
        assert!(plan.segments[0].in_ms <= 5_000 && plan.segments[0].out_ms >= 15_000);
        assert!(plan.segments[1].in_ms <= 40_000 && plan.segments[1].out_ms >= 50_000);
        assert!((plan.applied_speed.value() - 16.0).abs() < f32::EPSILON);
        assert!(plan.mute_audio);
    }

    #[test]
    fn stratified_selection_covers_start_middle_and_end_for_fixed_duration() {
        // 30 minutes of continuous painting activity.
        let total_ms = 30 * 60 * 1_000;
        let clip = make_clip(total_ms);
        let samples = make_samples(total_ms, 1_000, &[(0, total_ms, 0.10)]);

        let config = AutoEditConfig {
            target_duration: AutoEditTargetDuration::FixedSeconds(30),
            speed: PlaybackSpeed::new(16.0).expect("16x"),
            ..AutoEditConfig::default()
        };

        let plan = build_auto_edit_plan(&[clip], &[samples], &config, total_ms)
            .expect("should produce stratified plan");

        // Resulting duration should be close to 30s (within ±3s tolerance).
        assert!(
            (27_000..=33_000).contains(&plan.resulting_duration_ms),
            "expected ~30s, got {}ms",
            plan.resulting_duration_ms
        );

        // Must include segments near the beginning, middle, and end of the 30-minute video.
        let first_in = plan.segments.first().expect("first").in_ms;
        let last_out = plan.segments.last().expect("last").out_ms;
        let has_middle = plan
            .segments
            .iter()
            .any(|s| s.in_ms >= total_ms / 3 && s.out_ms <= (total_ms * 2) / 3);

        assert!(
            first_in < 60_000,
            "should start near beginning, got {first_in}ms"
        );
        assert!(has_middle, "should represent the middle of the painting");
        assert!(
            last_out > total_ms - 60_000,
            "should finish near end, got {last_out}ms"
        );

        // Strictly chronological.
        for pair in plan.segments.windows(2) {
            assert!(pair[0].out_ms <= pair[1].in_ms);
        }
    }

    #[test]
    fn adapts_speed_when_active_footage_is_shorter_than_target_duration() {
        // 160s of active painting -> at 16x would be 10s, but user asked for 30s.
        let clip = make_clip(200_000);
        let samples = make_samples(200_000, 500, &[(20_000, 180_000, 0.12)]);

        let config = AutoEditConfig {
            target_duration: AutoEditTargetDuration::FixedSeconds(30),
            speed: PlaybackSpeed::new(16.0).expect("16x"),
            ..AutoEditConfig::default()
        };

        let plan = build_auto_edit_plan(&[clip], &[samples], &config, 200_000)
            .expect("should adapt speed");

        assert!(plan.applied_speed.value() < 16.0);
        assert!(
            (28_000..=32_000).contains(&plan.resulting_duration_ms),
            "expected ~30s after speed adaptation, got {}ms",
            plan.resulting_duration_ms
        );
    }

    #[test]
    fn speed_drawing_bridges_short_pauses_into_continuous_segments() {
        let clip = make_clip(60_000);
        // Two active drawing bursts separated by a 3.5s pause (e.g. dipping brush/switching pencil).
        let samples = make_samples(
            60_000,
            500,
            &[(5_000, 18_000, 0.12), (21_500, 40_000, 0.12)],
        );

        let timelapse_cfg = AutoEditConfig {
            mode: AutoEditMode::Timelapse,
            speed: PlaybackSpeed::new(16.0).expect("16x"),
            ..AutoEditConfig::default()
        };
        let speed_cfg = AutoEditConfig {
            mode: AutoEditMode::SpeedDrawing,
            speed: PlaybackSpeed::new(4.0).expect("4x"),
            ..AutoEditConfig::default()
        };

        let timelapse_plan = build_auto_edit_plan(
            std::slice::from_ref(&clip),
            std::slice::from_ref(&samples),
            &timelapse_cfg,
            60_000,
        )
        .expect("timelapse plan");
        let speed_plan = build_auto_edit_plan(&[clip], &[samples], &speed_cfg, 60_000)
            .expect("speed drawing plan");

        // Timelapse splits the 3.5s pause into 2 clips, whereas Speed Drawing keeps it fluid as 1 continuous clip.
        assert_eq!(timelapse_plan.segments.len(), 2);
        assert_eq!(speed_plan.segments.len(), 1);
        assert!((speed_plan.applied_speed.value() - 4.0).abs() < f32::EPSILON);
    }

    #[test]
    fn speed_drawing_adapts_fluid_speed_to_fit_target_without_dropping_footage() {
        // 5 minutes of continuous drawing; at 4x it would be 75s, target is 60s -> smoothly adapts to 5.0x.
        let total_ms = 5 * 60 * 1_000;
        let clip = make_clip(total_ms);
        let samples = make_samples(total_ms, 1_000, &[(0, total_ms, 0.10)]);

        let config = AutoEditConfig {
            mode: AutoEditMode::SpeedDrawing,
            speed: PlaybackSpeed::new(4.0).expect("4x"),
            target_duration: AutoEditTargetDuration::FixedSeconds(60),
            ..AutoEditConfig::default()
        };

        let plan = build_auto_edit_plan(&[clip], &[samples], &config, total_ms)
            .expect("should adapt speed smoothly");

        assert_eq!(plan.segments.len(), 1);
        assert!((plan.applied_speed.value() - 5.0).abs() < 0.15);
        assert!(
            (58_000..=62_000).contains(&plan.resulting_duration_ms),
            "expected ~60s, got {}ms",
            plan.resulting_duration_ms
        );
    }

    #[test]
    fn speed_drawing_uses_fewer_longer_blocks_for_very_long_fixed_duration() {
        // 30 minutes of continuous drawing with 60s target at 4x -> uses <= 6 longer fluid blocks.
        let total_ms = 30 * 60 * 1_000;
        let clip = make_clip(total_ms);
        let samples = make_samples(total_ms, 1_000, &[(0, total_ms, 0.10)]);

        let config = AutoEditConfig {
            mode: AutoEditMode::SpeedDrawing,
            speed: PlaybackSpeed::new(4.0).expect("4x"),
            target_duration: AutoEditTargetDuration::FixedSeconds(60),
            ..AutoEditConfig::default()
        };

        let plan = build_auto_edit_plan(&[clip], &[samples], &config, total_ms)
            .expect("should produce fluid speed drawing blocks");

        assert!(
            plan.segments.len() <= 6,
            "expected <= 6 continuous blocks, got {}",
            plan.segments.len()
        );
        assert!(
            (55_000..=65_000).contains(&plan.resulting_duration_ms),
            "expected ~60s, got {}ms",
            plan.resulting_duration_ms
        );
    }

    #[test]
    fn returns_error_when_entire_video_is_static() {
        let clip = make_clip(30_000);
        let samples = make_samples(30_000, 500, &[]);
        let config = AutoEditConfig::default();

        assert!(build_auto_edit_plan(&[clip], &[samples], &config, 30_000).is_err());
    }
}
