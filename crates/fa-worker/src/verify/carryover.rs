//! A descriptive check on the two unchanged runs. It cannot change a verdict.
use fa_stats::median;

/// Return the shortest window in which original runs following the candidate
/// are consistently slower. Use chronological runs, including round boundaries.
/// A fixed order, a single regime change or an isolated slow run is insufficient.
pub(super) fn slower_after_candidate(history: &[(bool, f64)]) -> Option<u8> {
    if history.len() < 7 * 3 || !history.len().is_multiple_of(3) {
        return None;
    }
    for window in [1u8, 2] {
        let mut near = Vec::new();
        let mut far = Vec::new();
        let mut previous = None;
        let mut transitions = [0; 2];
        for (i, &(candidate, time)) in history.iter().enumerate() {
            if candidate {
                continue;
            }
            if !time.is_finite() || time <= 0.0 {
                return None;
            }
            let start = i.saturating_sub(usize::from(window));
            let exposed = history[start..i].iter().any(|&(trial, _)| trial);
            if previous.is_some_and(|last| last != exposed) {
                transitions[usize::from(exposed)] += 1;
            }
            previous = Some(exposed);
            if exposed {
                near.push(time);
            } else {
                far.push(time);
            }
        }
        if near.len() < 3 || far.len() < 3 || transitions.into_iter().any(|n| n < 2) {
            continue;
        }
        let fastest_near = near.iter().copied().fold(f64::INFINITY, f64::min);
        let slowest_far = far.iter().copied().fold(0.0, f64::max);
        if fastest_near > slowest_far && median(&near) >= 1.08 * median(&far) {
            return Some(window);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::slower_after_candidate;

    fn runs(slots: &[usize], window: usize, factor: f64) -> Vec<(bool, f64)> {
        let mut history = Vec::new();
        let mut remaining = 0;
        for &slot in slots {
            for i in 0..3 {
                if i == slot {
                    history.push((true, 0.5));
                    remaining = window;
                } else {
                    history.push((false, if remaining > 0 { factor } else { 1.0 }));
                    remaining = remaining.saturating_sub(1);
                }
            }
        }
        history
    }

    #[test]
    fn short_effects_cross_round_boundaries() {
        let slots = [0, 2, 0, 2, 0, 2, 0];
        let one = runs(&slots, 1, 1.08);
        let two = runs(&slots, 2, 1.20);
        assert_eq!(slower_after_candidate(&one), Some(1));
        assert_eq!(slower_after_candidate(&two), Some(2));
        assert_eq!(slower_after_candidate(&two[..18]), None);
        assert_eq!(slower_after_candidate(&two[..20]), None);
        assert_eq!(slower_after_candidate(&runs(&slots, 1, 1.079)), None);
        assert_eq!(slower_after_candidate(&runs(&slots, 2, 1.0)), None);
        let mut overlap = two;
        overlap[1].1 = 1.0;
        assert_eq!(slower_after_candidate(&overlap), None);
        overlap[1].1 = f64::NAN;
        assert_eq!(slower_after_candidate(&overlap), None);
    }

    #[test]
    fn too_few_unexposed_controls_and_a_slow_second_half_are_silent() {
        assert_eq!(slower_after_candidate(&runs(&[0; 21], 2, 1.2)), None);
        let mut history = runs(&[0, 2, 0, 2, 0, 2, 0], 0, 1.0);
        for (_, time) in &mut history[9..] {
            *time *= 1.5;
        }
        assert_eq!(slower_after_candidate(&history), None);
    }
}
