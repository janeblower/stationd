//! Measures of a signal.

/// The level of silence, for want of minus infinity.
const SILENCE_DB: f32 = -120.0;

pub fn db(power: f32) -> f32 {
    if power > 0.0 {
        (10.0 * power.log10()).max(SILENCE_DB)
    } else {
        SILENCE_DB
    }
}

pub fn percentile(v: &[f32], p: f32) -> f32 {
    let mut sorted = v.to_vec();
    sorted.sort_by(f32::total_cmp);
    let i = ((sorted.len().saturating_sub(1)) as f32 * p).round() as usize;
    sorted.get(i).copied().unwrap_or(SILENCE_DB)
}
