//! Keyframe interpolation for adjustment columns.
//!
//! Every adjustment column is treated independently. Values between two
//! keyframes are interpolated; outside the outermost keyframes the nearest
//! value is held. Smooth mode uses a cubic smoothstep so exposure and colour
//! ramps don't kick at the keyframe boundaries.

use crate::core::model::{AdjustColumn, ImageEntry, TransitionMode};
use std::collections::BinaryHeap;

/// Split the interval with the greatest departure from a straight ramp.
/// The spacing term keeps long, steady sections represented as well.
pub fn choose_keyframes(images: &[ImageEntry], count: usize) -> Vec<bool> {
    let n = images.len();
    let mut keys = vec![false; n];
    if n == 0 || count == 0 {
        return keys;
    }
    if count >= n {
        return vec![true; n];
    }
    keys[0] = true;
    if count == 1 {
        return keys;
    }
    keys[n - 1] = true;
    let signals: Vec<_> = images
        .iter()
        .map(|im| {
            let valid = im.error.is_none() && im.luma.is_finite() && im.luma > 0.0;
            [
                valid.then(|| im.luma.max(0.0001).log2()),
                im.camera_ev.filter(|ev| ev.is_finite()),
                valid.then(|| im.wb_proxy()).filter(|wb| wb.is_finite()),
            ]
        })
        .collect();
    // Suppress isolated flashes and single-frame white balance errors.
    let mut smooth = signals.clone();
    for (i, triple) in signals.windows(3).enumerate() {
        for channel in 0..3 {
            if let [Some(a), Some(b), Some(c)] =
                [triple[0][channel], triple[1][channel], triple[2][channel]]
            {
                smooth[i + 1][channel] = Some(b.clamp(a.min(c), a.max(c)));
            }
        }
    }
    let mut intervals = BinaryHeap::new();
    let candidate = |left: usize, right: usize| {
        let span = right - left;
        if span < 2 {
            return None;
        }
        let mut best = (0, left + span / 2);
        for i in left + 1..right {
            let t = (i - left) as f32 / span as f32;
            let mut deviation = 0.0;
            let mut change = 0.0;
            for (channel, weight) in [1.0, 0.7, 0.01].into_iter().enumerate() {
                if let (Some(before), Some(now)) = (smooth[i - 1][channel], smooth[i][channel]) {
                    change += (now - before).abs() * weight;
                }
                if let (Some(a), Some(b), Some(value)) = (
                    smooth[left][channel],
                    smooth[right][channel],
                    smooth[i][channel],
                ) {
                    deviation += (value - (a + (b - a) * t)).abs() * weight;
                }
            }
            let spacing = 4.0 * t * (1.0 - t);
            let priority = spacing * (0.3 + deviation.min(4.0)) + change.min(4.0);
            let score = (priority * span as f32 * 1000.0) as u64;
            if score > best.0 {
                best = (score, i);
            }
        }
        Some((best.0, span, left, best.1))
    };
    intervals.extend(candidate(0, n - 1));
    for _ in 2..count {
        let Some((_, span, left, index)) = intervals.pop() else {
            break;
        };
        keys[index] = true;
        intervals.extend(candidate(left, index));
        intervals.extend(candidate(index, left + span));
    }
    keys
}

fn ease(u: f32, mode: TransitionMode) -> f32 {
    match mode {
        TransitionMode::Linear => u,
        TransitionMode::Smooth => u * u * (3.0 - 2.0 * u),
    }
}

/// Interpolate one column. `values` is modified in place; keyframe values are
/// preserved exactly.
pub fn interpolate(values: &mut [f32], keyframes: &[bool], mode: TransitionMode) {
    let n = values.len().min(keyframes.len());
    if n == 0 {
        return;
    }
    let keys: Vec<usize> = (0..n).filter(|&i| keyframes[i]).collect();
    if keys.is_empty() {
        return;
    }
    if keys.len() == 1 {
        let v = values[keys[0]];
        values[..n].fill(v);
        return;
    }
    let first = keys[0];
    let last = *keys.last().unwrap();
    let first_val = values[first];
    values[..first].fill(first_val);
    let last_val = values[last];
    values[last + 1..n].fill(last_val);

    for pair in keys.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let va = values[a];
        let vb = values[b];
        let span = (b - a) as f32;
        for i in a + 1..b {
            let u = (i - a) as f32 / span;
            values[i] = va + (vb - va) * ease(u, mode);
        }
    }
}

/// Interpolate every creative adjustment column between keyframes. Deflicker
/// corrections are left untouched because they are per-frame measurements.
pub fn interpolate_adjustments(
    images: &mut [ImageEntry],
    keyframes: &[bool],
    mode: TransitionMode,
) {
    for &col in AdjustColumn::ALL {
        let mut values: Vec<f32> = images.iter().map(|im| col.get(&im.adj)).collect();
        if matches!(
            col,
            AdjustColumn::ShadowHue | AdjustColumn::MidHue | AdjustColumn::LightHue
        ) {
            let mut previous: Option<f32> = None;
            for (value, &key) in values.iter_mut().zip(keyframes) {
                if key {
                    if let Some(p) = previous {
                        *value = p + (*value - p + 180.0).rem_euclid(360.0) - 180.0;
                    }
                    previous = Some(*value);
                }
            }
            interpolate(&mut values, keyframes, mode);
            for value in &mut values {
                *value = value.rem_euclid(360.0);
            }
        } else {
            interpolate(&mut values, keyframes, mode);
        }
        for (im, v) in images.iter_mut().zip(values) {
            col.set(&mut im.adj, v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_keys_follow_a_change_in_light_but_ignore_a_single_flash() {
        let mut frames = vec![
            ImageEntry {
                luma: 0.1,
                ..Default::default()
            };
            21
        ];
        frames[3].luma = 1.0;
        assert!(choose_keyframes(&frames, 3)[10]);
        for image in &mut frames[6..] {
            image.luma = 0.8;
        }
        let keys = choose_keyframes(&frames, 3);
        assert!(keys[0] && keys[6] && keys[20]);
        for count in 2..=frames.len() {
            assert_eq!(
                choose_keyframes(&frames, count)
                    .iter()
                    .filter(|&&key| key)
                    .count(),
                count
            );
        }
    }

    #[test]
    fn holds_outside_keyframes() {
        let mut v = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
        let k = vec![false, true, false, false, true, false];
        interpolate(&mut v, &k, TransitionMode::Linear);
        assert_eq!(v, vec![1.0, 1.0, 2.0, 3.0, 4.0, 4.0]);
    }

    #[test]
    fn smooth_mode_hits_keyframes() {
        let mut v = vec![0.0; 11];
        v[0] = 0.0;
        v[10] = 10.0;
        let mut k = vec![false; 11];
        k[0] = true;
        k[10] = true;
        interpolate(&mut v, &k, TransitionMode::Smooth);
        assert_eq!(v[0], 0.0);
        assert_eq!(v[10], 10.0);
        assert!((v[5] - 5.0).abs() < 1e-5);
        assert!(v[2] < 2.0, "smoothstep eases in");
    }
}
