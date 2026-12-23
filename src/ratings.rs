//! What the connection is good for, judged from the measurements.

/// Ordered from best to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Good,
    Fair,
    Poor,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Rating {
    pub activity: &'static str,
    pub level: Level,
    /// What keeps it from being good.
    pub limited_by: Option<&'static str>,
}

/// Measurements that decide the ratings; `None` when not taken.
#[derive(Clone, Copy, Default)]
pub struct Facts {
    pub download_mbps: f64,
    pub upload_mbps: Option<f64>,
    pub ping_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub loss_pct: f64,
    pub loaded_ms: Option<f64>,
    pub loaded_jitter_ms: Option<f64>,
}

type Check = (&'static str, Level);

/// `good` and `fair` are the lowest speeds for those levels.
fn at_least(what: &'static str, value: Option<f64>, good: f64, fair: f64) -> Check {
    let level = match value {
        Some(v) if v < fair => Level::Poor,
        Some(v) if v < good => Level::Fair,
        _ => Level::Good,
    };
    (what, level)
}

/// `good` and `fair` are the highest times or losses for those levels.
fn at_most(what: &'static str, value: Option<f64>, good: f64, fair: f64) -> Check {
    at_least(what, value.map(|v| -v), -good, -fair)
}

fn rating(activity: &'static str, checks: &[Check]) -> Rating {
    let mut worst = ("", Level::Good);
    for check in checks {
        if check.1 > worst.1 {
            worst = *check;
        }
    }
    Rating {
        activity,
        level: worst.1,
        limited_by: (worst.1 != Level::Good).then_some(worst.0),
    }
}

/// Streaming needs speed, calls need steady latency in both directions while
/// others use the link, and games need all latencies low. One lost ping of 30
/// (3.3%) is still good; two are not.
pub fn rate(f: &Facts) -> Vec<Rating> {
    if f.download_mbps <= 0.0 {
        return Vec::new();
    }
    let down = Some(f.download_mbps);
    let loss = at_most("packet loss", Some(f.loss_pct), 4.0, 8.0);
    vec![
        rating(
            "4K streaming",
            &[at_least("download speed", down, 25.0, 10.0)],
        ),
        rating(
            "Video calls",
            &[
                at_least("download speed", down, 5.0, 2.0),
                at_least("upload speed", f.upload_mbps, 5.0, 2.0),
                loss,
                at_most("ping", f.ping_ms, 150.0, 300.0),
                at_most("lag under load", f.loaded_ms, 150.0, 300.0),
                at_most("jitter", f.loaded_jitter_ms.or(f.jitter_ms), 30.0, 60.0),
            ],
        ),
        rating(
            "Gaming",
            &[
                loss,
                at_most("ping", f.ping_ms, 50.0, 100.0),
                at_most("lag under load", f.loaded_ms, 80.0, 180.0),
                at_most("jitter", f.jitter_ms, 15.0, 30.0),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Facts = Facts {
        download_mbps: 300.0,
        upload_mbps: Some(100.0),
        ping_ms: Some(10.0),
        jitter_ms: Some(2.0),
        loss_pct: 0.0,
        loaded_ms: Some(30.0),
        loaded_jitter_ms: Some(5.0),
    };

    fn levels(f: Facts) -> Vec<(Level, Option<&'static str>)> {
        rate(&f).iter().map(|r| (r.level, r.limited_by)).collect()
    }

    #[test]
    fn a_fast_link_is_good_for_everything() {
        assert_eq!(levels(FAST), [(Level::Good, None); 3]);
    }

    #[test]
    fn the_worst_check_decides_and_is_named() {
        let lag = Facts {
            loaded_ms: Some(170.0),
            ..FAST
        };
        assert_eq!(
            levels(lag),
            [
                (Level::Good, None),
                (Level::Fair, Some("lag under load")),
                (Level::Fair, Some("lag under load"))
            ]
        );
        let slow = Facts {
            download_mbps: 3.0,
            upload_mbps: Some(0.5),
            ..FAST
        };
        assert_eq!(
            levels(slow)[..2],
            [
                (Level::Poor, Some("download speed")),
                (Level::Poor, Some("upload speed"))
            ]
        );
    }

    #[test]
    fn what_was_not_measured_does_not_count_against_it() {
        let quick = Facts {
            upload_mbps: None,
            loaded_ms: None,
            loaded_jitter_ms: None,
            ..FAST
        };
        assert_eq!(levels(quick), [(Level::Good, None); 3]);
        assert!(rate(&Facts::default()).is_empty());
    }

    #[test]
    fn one_lost_ping_is_forgiven_and_two_are_not() {
        let loss = |loss_pct| levels(Facts { loss_pct, ..FAST })[2].0;
        assert_eq!(loss(3.3), Level::Good);
        assert_eq!(loss(6.7), Level::Fair);
    }
}
