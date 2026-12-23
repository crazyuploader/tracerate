use crate::tester::{jitter, split_stalls, Loaded};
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
    /// Jitter under load in the direction where it is worse.
    pub loaded_jitter_ms: f64,
    /// Share of connects under load whose first packet was dropped, in the
    /// worse direction, 0.0-100.0. Not part of the latencies above.
    pub stalled_pct: f64,
    /// The same towards the test server alone, which may also drop packets itself.
    pub server_stalled_pct: f64,
    /// Which direction the grade and `loaded_ms` come from.
    #[serde(skip)]
    pub upload_is_worse: bool,
    /// Loaded-latency samples behind the grade; below `MIN_GRADED_SAMPLES` the grade is "?".
    pub samples: usize,
}

impl BufferbloatResult {
    pub fn is_graded(&self) -> bool {
        self.grade != "?"
    }

    /// Grade C or worse.
    pub fn is_noticeable(&self) -> bool {
        matches!(self.grade.as_str(), "C" | "D" | "F")
    }

    /// True when the upload set the grade.
    pub fn upload_is_worse(&self) -> bool {
        self.upload_is_worse
    }
}

/// Fewest samples in one direction that get a grade (about 2 s of testing at one ping per 100 ms).
pub const MIN_GRADED_SAMPLES: usize = 20;

/// Added latency from which bufferbloat counts as severe (grade D or worse).
pub const SEVERE_DELTA_MS: f64 = 200.0;

/// Latency under load in one direction.
struct Direction {
    p90_ms: f64,
    jitter_ms: f64,
    samples: usize,
    stalled_pct: f64,
    server_stalled_pct: f64,
}

impl Direction {
    fn from_samples(loaded: &Loaded) -> Option<Self> {
        if loaded.server.is_empty() {
            return None;
        }
        let share = |stalled: usize, of: usize| stalled as f64 / of as f64 * 100.0;
        let (queued, stalled) = split_stalls(&loaded.server);
        let server_stalled_pct = share(stalled, loaded.server.len());
        // The link drops packets to everyone. What only the server shows is its
        // own rate limiting, so the smaller share is the link's. Without a control
        // host that answers in time, nothing is held against the link.
        let (_, stalled) = split_stalls(&loaded.control);
        let control = (!loaded.control.is_empty()
            && util::percentile(&loaded.control, 50.0) < 1000.0)
            .then(|| share(stalled, loaded.control.len()));
        Some(Self {
            p90_ms: util::percentile(&queued, 90.0),
            jitter_ms: jitter(&queued),
            samples: queued.len(),
            stalled_pct: control.map_or(0.0, |c| c.min(server_stalled_pct)),
            server_stalled_pct,
        })
    }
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
    download: &Loaded,
    upload: Option<&Loaded>,
) -> Option<BufferbloatResult> {
    let idle = idle_ms?;
    let down = Direction::from_samples(download);
    let up = upload.and_then(Direction::from_samples);
    let both = || [&down, &up].into_iter().flatten();

    // With few samples, p90 is the worst one. Report such numbers, but do not
    // grade them, and prefer a direction that can be graded.
    let worse = both().max_by(|a, b| {
        let graded = |d: &Direction| d.samples >= MIN_GRADED_SAMPLES;
        (graded(a).cmp(&graded(b))).then(a.p90_ms.total_cmp(&b.p90_ms))
    })?;
    let upload_is_worse = up.as_ref().is_some_and(|up| std::ptr::eq(up, worse));
    let delta = (worse.p90_ms - idle).max(0.0);
    let grade = if worse.samples < MIN_GRADED_SAMPLES {
        "?"
    } else {
        grade(delta)
    };
    let worst = |pct: fn(&Direction) -> f64| both().map(pct).fold(0.0, f64::max);
    Some(BufferbloatResult {
        idle_ms: util::round2(idle),
        loaded_ms: util::round2(worse.p90_ms),
        delta_ms: util::round2(delta),
        grade: grade.to_string(),
        upload_is_worse,
        samples: worse.samples,
        loaded_jitter_ms: util::round2(worst(|d| d.jitter_ms)),
        stalled_pct: util::round1(worst(|d| d.stalled_pct)),
        server_stalled_pct: util::round1(worst(|d| d.server_stalled_pct)),
        download_loaded_ms: down.as_ref().map(|d| util::round2(d.p90_ms)),
        upload_loaded_ms: up.as_ref().map(|d| util::round2(d.p90_ms)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(server: &[f64]) -> Loaded {
        Loaded {
            server: server.to_vec(),
            ..Default::default()
        }
    }

    // --- from_samples ---

    #[test]
    fn from_samples_needs_idle_and_loaded() {
        assert!(from_samples(None, &on(&[50.0]), None).is_none());
        assert!(from_samples(Some(20.0), &on(&[]), None).is_none());
    }

    #[test]
    fn from_samples_grades_delta_and_splits_directions() {
        let r = from_samples(Some(20.0), &on(&[60.0; 20]), None).unwrap();
        assert_eq!(r.loaded_ms, 60.0);
        assert_eq!(r.delta_ms, 40.0);
        assert_eq!(r.grade, "B");
        assert_eq!(r.download_loaded_ms, Some(60.0));
        assert_eq!(r.upload_loaded_ms, None);
    }

    #[test]
    fn from_samples_too_few_is_ungraded() {
        let r = from_samples(Some(75.0), &on(&[80.0; 12]), None).unwrap();
        assert_eq!(r.grade, "?");
        assert_eq!(r.samples, 12);
    }

    #[test]
    fn worse_direction_sets_the_grade() {
        // Pooled, the p90 of these would be 30 ms and an A.
        let r = from_samples(Some(10.0), &on(&[30.0; 300]), Some(&on(&[450.0; 30]))).unwrap();
        assert_eq!(r.loaded_ms, 450.0);
        assert_eq!(r.grade, "F");
        assert_eq!(r.samples, 30);
    }

    #[test]
    fn a_few_slow_samples_do_not_replace_a_gradable_direction() {
        let r = from_samples(Some(10.0), &on(&[30.0; 50]), Some(&on(&[900.0; 3]))).unwrap();
        assert_eq!(r.grade, "A");
        assert_eq!(r.upload_loaded_ms, Some(900.0));
    }

    #[test]
    fn dropped_first_packets_are_stalls_not_queueing() {
        // Measured on a real uplink: 85 ms of queueing, 1 in 7 SYNs dropped.
        let mut up = vec![85.0; 102];
        up.extend([1035.0; 16]);
        let r = from_samples(Some(10.0), &on(&[80.0; 118]), Some(&on(&up))).unwrap();
        assert_eq!(r.upload_loaded_ms, Some(85.0));
        assert_eq!(r.grade, "C");
        assert_eq!(r.server_stalled_pct, 13.6);
    }

    #[test]
    fn drops_only_the_server_shows_are_not_the_links() {
        let mut load = on(&[80.0; 97]);
        load.server.extend([1080.0; 3]);
        load.control = vec![90.0; 100];
        let r = from_samples(Some(10.0), &load, None).unwrap();
        assert_eq!((r.stalled_pct, r.server_stalled_pct), (0.0, 3.0));

        // A blocked control host confirms nothing.
        load.control = vec![3000.0; 100];
        let r = from_samples(Some(10.0), &load, None).unwrap();
        assert_eq!((r.stalled_pct, r.server_stalled_pct), (0.0, 3.0));
    }

    #[test]
    fn stalls_both_hosts_show_are_the_links() {
        let mut load = on(&[80.0; 90]);
        load.server.extend([1080.0; 10]);
        load.control = [vec![90.0; 95], vec![1090.0; 5]].concat();
        let r = from_samples(Some(10.0), &load, None).unwrap();
        assert_eq!((r.stalled_pct, r.server_stalled_pct), (5.0, 10.0));
    }

    #[test]
    fn the_graded_direction_survives_rounding() {
        // Both show as 100.00 ms, but the download is the worse one.
        let r = from_samples(Some(10.0), &on(&[100.004; 30]), Some(&on(&[100.001; 30])));
        assert!(!r.unwrap().upload_is_worse());
        let r = from_samples(Some(10.0), &on(&[100.001; 30]), Some(&on(&[100.004; 30])));
        assert!(r.unwrap().upload_is_worse());
    }

    #[test]
    fn a_slow_queue_is_not_mistaken_for_stalls() {
        let r = from_samples(Some(10.0), &on(&[1500.0; 40]), None).unwrap();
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
