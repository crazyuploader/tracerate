//! `tracerate watch`: light tests at a fixed interval, one line each.

use std::time::Duration;

use crate::history;
use crate::live::Live;
use crate::otlp::Exporter;
use crate::output;
use crate::run::{self, Options};
use crate::util;

/// Longest sleep between looks at the clock.
const CLOCK_CHECK: Duration = Duration::from_secs(15);
/// Being this late means the computer was asleep.
const OVERSLEPT: chrono::TimeDelta = chrono::TimeDelta::seconds(60);

/// Waits by the wall clock. Timers stop while a laptop sleeps, so one long
/// sleep would end late by as much.
async fn wait_until(next: chrono::DateTime<chrono::Local>) {
    loop {
        let left = next - chrono::Local::now();
        let Some(left) = left.to_std().ok().filter(|d| !d.is_zero()) else {
            if left < -OVERSLEPT {
                // Just woken up: give the network time to come back.
                tokio::time::sleep(CLOCK_CHECK).await;
            }
            return;
        };
        tokio::time::sleep(left.min(CLOCK_CHECK)).await;
    }
}

/// Tests until `count` is reached, or forever. Returns the last exit code.
pub async fn watch(
    opts: &Options,
    every: Duration,
    count: Option<u32>,
    json: bool,
    exporter: Option<Exporter>,
) -> i32 {
    let color = console::colors_enabled();
    let path = history::path();
    let mut done = 0;
    loop {
        let next = chrono::Local::now() + every;
        let live = Live::start(opts.view(), false);
        let outcome = run::run(opts, &live).await;
        let run = outcome.to_history(opts);

        let past = path
            .as_deref()
            .and_then(|p| history::load(p).ok())
            .unwrap_or_default();
        let usual = history::usual_download(&past, &run);
        let failed = run.download_mbps <= 0.0;
        let drop = history::drop_pct(usual, run.download_mbps).filter(|_| !failed);
        if let (Some(path), false) = (&path, failed) {
            if let Err(e) = history::append(path, &run) {
                eprintln!("warning: cannot save to {}: {e}", path.display());
            }
        }

        if let Some(exporter) = &exporter {
            if let Err(e) = exporter.send(opts, &outcome).await {
                eprintln!("warning: {e}");
            }
        }

        if json {
            let mut line = outcome.to_json();
            line["usual_download_mbps"] = usual.into();
            line["below_usual_pct"] = drop.into();
            println!("{line}");
        } else {
            println!("{}", output::watch_line(&run, usual.zip(drop), color));
        }

        done += 1;
        if count.is_some_and(|n| done >= n) {
            return outcome.exit_code();
        }
        if done == 1 {
            // On stderr, so a redirected log holds only results.
            let gb_a_day =
                util::bytes_to_mb(outcome.total_bytes) / 1024.0 * 86400.0 / every.as_secs_f64();
            eprintln!("At this rate the tests use about {gb_a_day:.1} GB a day. Ctrl-C stops.");
        }
        wait_until(next).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn waits_for_the_network_only_after_oversleeping() {
        let waited = |ago_s: i64| async move {
            let start = tokio::time::Instant::now();
            wait_until(chrono::Local::now() - chrono::TimeDelta::seconds(ago_s)).await;
            start.elapsed()
        };
        // Late because the last test took long: go on at once.
        assert_eq!(waited(5).await, Duration::ZERO);
        // Late by hours because the laptop slept.
        assert!(waited(7200).await >= CLOCK_CHECK);
    }
}
