//! Past runs, one JSON object per line in a file under the user's state directory.

use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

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
    /// True when both runs measured the same thing over the same network.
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
    let mut line = serde_json::to_string(run)?;
    line.push('\n');
    // One write in append mode, so runs ending together do not mix lines.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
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
            .write_all(b"{\"at\": \"cut sh\n\xff\xfe\n")
            .unwrap();
        append(&file, &b).unwrap();
        let loaded = load(&file).unwrap();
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
    fn age_units() {
        use chrono::TimeDelta;
        assert_eq!(age(TimeDelta::seconds(-5)), "moments ago");
        assert_eq!(age(TimeDelta::minutes(59)), "59m ago");
        assert_eq!(age(TimeDelta::hours(23)), "23h ago");
        assert_eq!(age(TimeDelta::days(3)), "3d ago");
    }
}
