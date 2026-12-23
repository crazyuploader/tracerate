use crate::util;

#[derive(Clone, serde::Serialize)]
pub struct BufferbloatResult {
    pub idle_ms: f64,
    /// p90 latency under load in the worse direction.
    pub loaded_ms: f64,
    pub delta_ms: f64,
    pub grade: String,
    /// p90 latency while downloading; `None` when no sample was taken.
    pub download_loaded_ms: Option<f64>,
    /// p90 latency while uploading; `None` when upload was skipped or no sample was taken.
    pub upload_loaded_ms: Option<f64>,
    /// Share of connects under load whose first packet was dropped, in the
    /// worse direction, 0.0-100.0. Not part of the latencies above.
    pub stalled_pct: f64,
    /// Loaded-latency samples behind the grade; below `MIN_GRADED_SAMPLES` the grade is "?".
    pub samples: usize,
}

/// Fewest samples in one direction that get a grade (about 2 s of testing at one ping per 100 ms).
pub const MIN_GRADED_SAMPLES: usize = 20;

/// Added latency from which bufferbloat counts as severe (grade D or worse).
pub const SEVERE_DELTA_MS: f64 = 200.0;

/// The kernel resends a lost SYN after 1 s, so a dropped first packet shows up
/// as a connect that takes at least this long.
const SYN_RETRY_MS: f64 = 1000.0;

/// Latency under load in one direction.
struct Direction {
    p90_ms: f64,
    samples: usize,
    stalled_pct: f64,
}

impl Direction {
    /// Splits dropped first packets from queueing delay. A connect past
    /// `SYN_RETRY_MS` is a drop only while the typical one is far quicker;
    /// when most are that slow, the queue itself is.
    fn from_samples(samples: &[f64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let quick = percentile(samples, 50.0) < SYN_RETRY_MS / 2.0;
        let queued: Vec<f64> = samples
            .iter()
            .copied()
            .filter(|ms| !quick || *ms < SYN_RETRY_MS)
            .collect();
        let stalled = samples.len() - queued.len();
        Some(Self {
            p90_ms: percentile(&queued, 90.0),
            samples: queued.len(),
            stalled_pct: stalled as f64 / samples.len() as f64 * 100.0,
        })
    }
}

/// Nearest-rank percentile of a sample list. `pct` is clamped to [0, 100]:
/// p0 returns the min, p100 the max. Returns 0.0 for an empty list so
/// callers can treat "no samples" as a neutral zero.
fn percentile(samples: &[f64], pct: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut ordered = samples.to_vec();
    ordered.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = ordered.len();
    if pct <= 0.0 {
        return ordered[0];
    }
    if pct >= 100.0 {
        return ordered[n - 1];
    }
    // Nearest-rank: rank = ceil(pct/100 * n), then index = rank - 1.
    let rank = ((pct / 100.0) * n as f64).ceil() as usize;
    ordered[rank.clamp(1, n) - 1]
}

fn grade(delta: f64) -> &'static str {
    if delta < 5.0 {
        "A+"
    } else if delta < 30.0 {
        "A"
    } else if delta < 60.0 {
        "B"
    } else if delta < SEVERE_DELTA_MS {
        "C"
    } else if delta < 400.0 {
        "D"
    } else {
        "F"
    }
}

/// Grades bufferbloat from latency samples taken during the speed tests.
///
/// `idle_ms` is the best idle RTT (the minimum, so queueing noise stays out of
/// the baseline). Loaded latency is the p90 of a direction's samples: robust to
/// a couple of lucky connects, still the latency a user feels under load. The
/// worse direction sets the grade; pooling both would let a good one hide it.
/// Returns `None` without an idle baseline or any loaded sample.
pub fn from_samples(
    idle_ms: Option<f64>,
    download: &[f64],
    upload: &[f64],
) -> Option<BufferbloatResult> {
    let idle = idle_ms?;
    let down = Direction::from_samples(download);
    let up = Direction::from_samples(upload);
    let both = || [&down, &up].into_iter().flatten();

    // With few samples, p90 is the worst one. Report such numbers, but do not
    // grade them, and prefer a direction that can be graded.
    let worse = both().max_by(|a, b| {
        let graded = |d: &Direction| d.samples >= MIN_GRADED_SAMPLES;
        (graded(a).cmp(&graded(b))).then(a.p90_ms.total_cmp(&b.p90_ms))
    })?;
    let delta = (worse.p90_ms - idle).max(0.0);
    let grade = if worse.samples < MIN_GRADED_SAMPLES {
        "?"
    } else {
        grade(delta)
    };
    let stalled = both().map(|d| d.stalled_pct).fold(0.0, f64::max);
    Some(BufferbloatResult {
        idle_ms: util::round2(idle),
        loaded_ms: util::round2(worse.p90_ms),
        delta_ms: util::round2(delta),
        grade: grade.to_string(),
        samples: worse.samples,
        stalled_pct: util::round1(stalled),
        download_loaded_ms: down.as_ref().map(|d| util::round2(d.p90_ms)),
        upload_loaded_ms: up.as_ref().map(|d| util::round2(d.p90_ms)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- percentile ---

    #[test]
    fn percentile_empty_returns_zero() {
        assert_eq!(percentile(&[], 90.0), 0.0);
    }

    #[test]
    fn percentile_single_sample() {
        assert_eq!(percentile(&[42.0], 90.0), 42.0);
    }

    #[test]
    fn percentile_p0_returns_min() {
        assert_eq!(percentile(&[3.0, 1.0, 2.0], 0.0), 1.0);
    }

    #[test]
    fn percentile_p100_returns_max() {
        assert_eq!(percentile(&[3.0, 1.0, 2.0], 100.0), 3.0);
    }

    #[test]
    fn percentile_p50_of_four_is_second() {
        // nearest-rank: ceil(0.5 * 4) = 2 → index 1 of sorted [1,2,3,4]
        assert_eq!(percentile(&[4.0, 2.0, 1.0, 3.0], 50.0), 2.0);
    }

    #[test]
    fn percentile_p90_of_ten_is_ninth() {
        let samples: Vec<f64> = (1..=10).map(|v| v as f64).collect();
        // ceil(0.9 * 10) = 9 → index 8 → 9.0
        assert_eq!(percentile(&samples, 90.0), 9.0);
    }

    #[test]
    fn percentile_unsorted_input_not_mutated() {
        let samples = [5.0, 1.0, 3.0];
        percentile(&samples, 50.0);
        assert_eq!(samples, [5.0, 1.0, 3.0]);
    }

    // --- from_samples ---

    #[test]
    fn from_samples_needs_idle_and_loaded() {
        assert!(from_samples(None, &[50.0], &[]).is_none());
        assert!(from_samples(Some(20.0), &[], &[]).is_none());
    }

    #[test]
    fn from_samples_grades_delta_and_splits_directions() {
        let r = from_samples(Some(20.0), &[60.0; 20], &[]).unwrap();
        assert_eq!(r.loaded_ms, 60.0);
        assert_eq!(r.delta_ms, 40.0);
        assert_eq!(r.grade, "B");
        assert_eq!(r.download_loaded_ms, Some(60.0));
        assert_eq!(r.upload_loaded_ms, None);
    }

    #[test]
    fn from_samples_too_few_is_ungraded() {
        let r = from_samples(Some(75.0), &[80.0; 12], &[]).unwrap();
        assert_eq!(r.grade, "?");
        assert_eq!(r.samples, 12);
    }

    #[test]
    fn worse_direction_sets_the_grade() {
        // Pooled, the p90 of these would be 30 ms and an A.
        let r = from_samples(Some(10.0), &[30.0; 300], &[450.0; 30]).unwrap();
        assert_eq!(r.loaded_ms, 450.0);
        assert_eq!(r.grade, "F");
        assert_eq!(r.samples, 30);
    }

    #[test]
    fn a_few_slow_samples_do_not_replace_a_gradable_direction() {
        let r = from_samples(Some(10.0), &[30.0; 50], &[900.0; 3]).unwrap();
        assert_eq!(r.grade, "A");
        assert_eq!(r.upload_loaded_ms, Some(900.0));
    }

    #[test]
    fn dropped_first_packets_are_stalls_not_queueing() {
        // Measured on a real uplink: 85 ms of queueing, 1 in 7 SYNs dropped.
        let mut up = vec![85.0; 102];
        up.extend([1035.0; 16]);
        let r = from_samples(Some(10.0), &[80.0; 118], &up).unwrap();
        assert_eq!(r.upload_loaded_ms, Some(85.0));
        assert_eq!(r.grade, "C");
        assert_eq!(r.stalled_pct, 13.6);
    }

    #[test]
    fn a_slow_queue_is_not_mistaken_for_stalls() {
        let r = from_samples(Some(10.0), &[1500.0; 40], &[]).unwrap();
        assert_eq!(r.grade, "F");
        assert_eq!(r.stalled_pct, 0.0);
    }

    // --- grade boundaries ---

    #[test]
    fn grade_boundaries() {
        assert_eq!(grade(0.0), "A+");
        assert_eq!(grade(4.99), "A+");
        assert_eq!(grade(5.0), "A");
        assert_eq!(grade(29.99), "A");
        assert_eq!(grade(30.0), "B");
        assert_eq!(grade(59.99), "B");
        assert_eq!(grade(60.0), "C");
        assert_eq!(grade(199.99), "C");
        assert_eq!(grade(200.0), "D");
        assert_eq!(grade(399.99), "D");
        assert_eq!(grade(400.0), "F");
        assert_eq!(grade(10_000.0), "F");
    }
}
