//! Past runs, one JSON object per line in a file under the user's state directory.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Timelike};
use serde::{Deserialize, Serialize};

use crate::util;

/// What is kept from one run. The public IP is left out on purpose.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// Start time, RFC 3339.
    pub at: String,
    /// "quick", "sequential" or "combined".
    pub mode: String,
    pub server: String,
    pub ip_family: Option<String>,
    pub max_data_mb: Option<f64>,
    pub asn: Option<String>,
    pub isp: Option<String>,
    pub download_mbps: f64,
    pub upload_mbps: Option<f64>,
    pub ping_ms: Option<f64>,
    pub loaded_ms: Option<f64>,
    pub grade: Option<String>,
}

impl Run {
    /// True when both runs measured the same thing through the same provider.
    fn comparable(&self, other: &Self) -> bool {
        let key = |r: &Self| {
            (
                r.mode.clone(),
                r.server.clone(),
                r.ip_family.clone(),
                r.max_data_mb,
                r.asn.clone(),
            )
        };
        key(self) == key(other)
    }

    pub fn local_time(&self) -> Option<DateTime<Local>> {
        let at = DateTime::parse_from_rfc3339(&self.at).ok()?;
        Some(at.with_timezone(&Local))
    }
}

/// `$XDG_STATE_HOME`, else `%LOCALAPPDATA%` on Windows and `~/.local/state`
/// elsewhere. `None` when the environment names no home.
pub fn path() -> Option<PathBuf> {
    let dir = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let state = dir("XDG_STATE_HOME").or_else(|| {
        if cfg!(windows) {
            dir("LOCALAPPDATA")
        } else {
            dir("HOME").map(|home| home.join(".local/state"))
        }
    })?;
    Some(state.join("tracerate").join("history.jsonl"))
}

/// Saved runs, oldest first. A missing file is an empty history, and a line
/// that does not parse is skipped rather than losing the rest.
pub fn load(path: &Path) -> std::io::Result<Vec<Run>> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

pub fn append(path: &Path, run: &Run) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).append(true);
    // When and where someone is online is nobody else's business.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;

    // A write cut short leaves no newline. Without one, this run would join the
    // damaged line and be lost with it.
    let mut last = *b"\n";
    if file.seek(SeekFrom::End(0))? > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }
    let start = if last == *b"\n" { "" } else { "\n" };
    // One write in append mode, so runs ending together do not mix lines.
    file.write_all(format!("{start}{}\n", serde_json::to_string(run)?).as_bytes())
}

/// Runs behind "usual", and the fewest that make one.
const USUAL_RUNS: usize = 20;
const MIN_USUAL_RUNS: usize = 5;
/// Below this share of the usual speed, a run stands out from normal variation.
const DROP_RATIO: f64 = 0.7;

/// Usual download speed: the median of the latest runs comparable to `now`.
pub fn usual_download(past: &[Run], now: &Run) -> Option<f64> {
    let speeds: Vec<f64> = past
        .iter()
        .rev()
        .filter(|r| r.comparable(now))
        .take(USUAL_RUNS)
        .map(|r| r.download_mbps)
        .collect();
    (speeds.len() >= MIN_USUAL_RUNS).then(|| util::percentile(&speeds, 50.0))
}

/// How far `now` is below the usual speed, in percent, if that far stands out.
pub fn drop_pct(usual: Option<f64>, now: f64) -> Option<u32> {
    let ratio = now / usual.filter(|u| *u > 0.0)?;
    (ratio < DROP_RATIO).then(|| ((1.0 - ratio) * 100.0).round() as u32)
}

/// Fewest runs that make a trend.
const MIN_TREND_RUNS: usize = 3;
/// Length of the blocks of the day that are compared, in hours.
const BLOCK_HOURS: u32 = 3;
/// Fewest runs in a block, and fewest such blocks, to compare them.
const MIN_BLOCK_RUNS: usize = 3;
const MIN_BLOCKS: usize = 3;
/// A block this far below the median is worth naming.
const SLOW_BLOCK_RATIO: f64 = 0.85;

/// How the runs of one kind, through one provider, developed.
#[derive(Debug, PartialEq)]
pub struct Trend {
    /// Download speeds, oldest first.
    pub speeds: Vec<f64>,
    pub download: f64,
    pub upload: Option<f64>,
    pub ping: Option<f64>,
    /// Slowest hours of the day, from and to, and how far below the median.
    pub slowest: Option<(u32, u32, u32)>,
}

fn median(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| util::percentile(values, 50.0))
}

/// The trend of all runs comparable to the latest one.
pub fn trend(runs: &[Run]) -> Option<Trend> {
    let latest = runs.last()?;
    let same: Vec<&Run> = runs.iter().filter(|r| r.comparable(latest)).collect();
    if same.len() < MIN_TREND_RUNS {
        return None;
    }
    let speeds: Vec<f64> = same.iter().map(|r| r.download_mbps).collect();
    let download = median(&speeds)?;

    let mut blocks = std::collections::BTreeMap::<u32, Vec<f64>>::new();
    for run in &same {
        if let Some(at) = run.local_time() {
            let block = at.hour() / BLOCK_HOURS * BLOCK_HOURS;
            blocks.entry(block).or_default().push(run.download_mbps);
        }
    }
    blocks.retain(|_, speeds| speeds.len() >= MIN_BLOCK_RUNS);
    let enough = blocks.len() >= MIN_BLOCKS;
    let slowest = blocks
        .iter()
        .filter_map(|(from, speeds)| Some((*from, median(speeds)?)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .filter(|(_, speed)| enough && *speed < download * SLOW_BLOCK_RATIO)
        .map(|(from, speed)| {
            let below = ((1.0 - speed / download) * 100.0).round() as u32;
            (from, from + BLOCK_HOURS, below)
        });

    let all = |value: fn(&Run) -> Option<f64>| -> Vec<f64> {
        same.iter().filter_map(|r| value(r)).collect()
    };
    Some(Trend {
        download,
        upload: median(&all(|r| r.upload_mbps)),
        ping: median(&all(|r| r.ping_ms)),
        slowest,
        speeds,
    })
}

fn age(since: chrono::TimeDelta) -> String {
    match (since.num_minutes(), since.num_hours(), since.num_days()) {
        (..=0, _, _) => "moments ago".to_string(),
        (m, 0, _) => format!("{m}m ago"),
        (_, h, 0) => format!("{h}h ago"),
        (_, _, d) => format!("{d}d ago"),
    }
}

/// How `now` differs from the latest comparable run, for display. Empty when
/// there is none.
pub fn changes(past: &[Run], now: &Run) -> Vec<String> {
    let Some(before) = past.iter().rev().find(|r| r.comparable(now)) else {
        return Vec::new();
    };
    let percent = |arrow: &str, was: f64, is: f64| {
        (was > 0.0 && is > 0.0)
            .then(|| format!("{arrow} {:+}%", ((is / was - 1.0) * 100.0).round() as i64))
    };
    let mut parts = vec![match (before.local_time(), now.local_time()) {
        (Some(a), Some(b)) => format!("vs {}", age(b - a)),
        _ => "vs last run".to_string(),
    }];
    parts.extend(percent("↓", before.download_mbps, now.download_mbps));
    if let (Some(was), Some(is)) = (before.upload_mbps, now.upload_mbps) {
        parts.extend(percent("↑", was, is));
    }
    if let (Some(was), Some(is)) = (before.ping_ms, now.ping_ms) {
        parts.push(format!("ping {:+.1} ms", is - was));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(at: &str, down: f64) -> Run {
        Run {
            at: at.into(),
            mode: "sequential".into(),
            server: "speed.cloudflare.com".into(),
            ip_family: None,
            max_data_mb: None,
            asn: Some("AS64500".into()),
            isp: Some("Example Telecom".into()),
            download_mbps: down,
            upload_mbps: Some(50.0),
            ping_ms: Some(10.0),
            loaded_ms: Some(30.0),
            grade: Some("A".into()),
        }
    }

    #[test]
    fn append_then_load_skips_damaged_lines() {
        let dir = std::env::temp_dir().join(format!("tracerate-test-{}", std::process::id()));
        let file = dir.join("nested").join("history.jsonl");
        assert!(load(&file).unwrap().is_empty());

        let (a, b) = (
            run("2026-12-20T10:00:00+05:30", 100.0),
            run("2026-12-21T10:00:00+05:30", 90.0),
        );
        append(&file, &a).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"\xff\xfe\n{\"at\": \"cut sh")
            .unwrap();
        append(&file, &b).unwrap();
        let loaded = load(&file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(loaded, [a, b]);
    }

    #[test]
    fn changes_use_the_latest_comparable_run() {
        let now = run("2026-12-23T12:00:00+05:30", 110.0);
        let mut other_network = run("2026-12-23T11:00:00+05:30", 5.0);
        other_network.asn = Some("AS64501".into());
        let mut quick = run("2026-12-23T11:30:00+05:30", 5.0);
        quick.mode = "quick".into();
        let past = [
            run("2026-12-01T12:00:00+05:30", 1.0),
            run("2026-12-23T10:00:00+05:30", 100.0),
            other_network,
            quick,
        ];
        assert_eq!(
            changes(&past, &now),
            ["vs 2h ago", "↓ +10%", "↑ +0%", "ping +0.0 ms"]
        );
        assert!(changes(&past[2..], &now).is_empty());
    }

    #[test]
    fn changes_skip_what_was_not_measured() {
        let mut before = run("2026-12-23T11:59:40+05:30", 100.0);
        before.upload_mbps = Some(0.0);
        before.ping_ms = None;
        let now = run("2026-12-23T12:00:00+05:30", 50.0);
        assert_eq!(changes(&[before], &now), ["vs moments ago", "↓ -50%"]);
    }

    #[test]
    fn usual_speed_needs_enough_comparable_runs() {
        let now = run("2026-12-23T12:00:00+05:30", 60.0);
        let past: Vec<Run> = [90.0, 100.0, 110.0, 100.0]
            .map(|mbps| run("2026-12-22T12:00:00+05:30", mbps))
            .into();
        assert_eq!(usual_download(&past, &now), None);
        let more = [past.clone(), past].concat();
        assert_eq!(usual_download(&more, &now), Some(100.0));
        assert_eq!(drop_pct(Some(100.0), 60.0), Some(40));
        assert_eq!(drop_pct(Some(100.0), 75.0), None);
        assert_eq!(drop_pct(None, 1.0), None);
    }

    /// Three runs in each of these local hours, with the speed of that hour.
    fn day(hours: &[(u32, f64)]) -> Vec<Run> {
        use chrono::TimeZone;
        let mut runs = Vec::new();
        for (hour, mbps) in hours {
            for d in 1..=3 {
                let at = Local.with_ymd_and_hms(2026, 6, d, *hour, 30, 0).unwrap();
                runs.push(run(&at.to_rfc3339(), *mbps));
            }
        }
        runs
    }

    #[test]
    fn trend_names_the_slowest_hours() {
        let t = trend(&day(&[(4, 100.0), (10, 100.0), (19, 60.0)])).unwrap();
        assert_eq!(t.speeds.len(), 9);
        assert_eq!(
            (t.download, t.upload, t.ping),
            (100.0, Some(50.0), Some(10.0))
        );
        assert_eq!(t.slowest, Some((18, 21, 40)));
    }

    #[test]
    fn trend_stays_quiet_without_enough_to_go_on() {
        assert_eq!(trend(&[]), None);
        assert_eq!(trend(&day(&[(4, 100.0)])[..2]), None);
        // Two times of day are not enough to call one of them slow.
        assert_eq!(
            trend(&day(&[(4, 100.0), (19, 60.0)])).unwrap().slowest,
            None
        );
        // Ordinary variation is not worth naming.
        let steady = day(&[(4, 100.0), (10, 100.0), (19, 90.0)]);
        assert_eq!(trend(&steady).unwrap().slowest, None);
    }

    #[test]
    fn age_units() {
        use chrono::TimeDelta;
        assert_eq!(age(TimeDelta::seconds(-5)), "moments ago");
        assert_eq!(age(TimeDelta::minutes(59)), "59m ago");
        assert_eq!(age(TimeDelta::hours(23)), "23h ago");
        assert_eq!(age(TimeDelta::days(3)), "3d ago");
    }
}
