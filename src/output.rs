//! The report. One frame serves both the live view and the final output, so
//! the layout does not jump when a test ends.
//!
//! Color carries two meanings only: which direction a number belongs to, and
//! whether something is wrong. Everything else is bold, plain or dim.

use console::Style;

use crate::bufferbloat::BufferbloatResult;
use crate::dns::DnsResult;
use crate::families::{Families, Reach};
use crate::history::{Run, Trend};
use crate::info::InfoResult;
use crate::ratings::{Level, Rating};
use crate::regional::RegionResult;
use crate::router::{LagSource, RouterResult};
use crate::tester::{Ping, Progress, Transfer};
use crate::util;
use crate::verdict::VerdictResult;

/// Widest the report gets, without its margin. Wider lines are hard to scan.
const MAX_WIDTH: usize = 70;
const MARGIN: &str = "  ";
/// Space between side-by-side columns.
const GAP: usize = 4;
/// Below this width, details go under their label instead of beside it.
const NARROW: usize = 52;
const LABEL_WIDTH: usize = 13;
const VALUE_WIDTH: usize = 9;
/// Fits "Johannesburg", the longest city.
const CITY_WIDTH: usize = 12;
/// Seconds of transfer behind each point of the speed graph.
const SAMPLE_S: f64 = 0.25;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Everything on screen. Fields fill in as the tests finish.
#[derive(Default)]
pub struct View {
    pub download: Lane,
    /// `None` when upload is not tested.
    pub upload: Option<Lane>,
    /// Both directions run at once.
    pub combined: bool,
    pub info: Option<InfoResult>,
    pub ping: Option<Ping>,
    pub dns: Option<DnsResult>,
    pub families: Option<Families>,
    pub router: Option<RouterResult>,
    pub ratings: Vec<Rating>,
    pub bufferbloat: Option<BufferbloatResult>,
    pub regions: Option<Vec<RegionResult>>,
    pub summary: Option<VerdictResult>,
    /// What is running now; replaced by the verdict at the end.
    pub status: &'static str,
    /// Test server, its address and streams; empty when not worth showing.
    pub server: Vec<String>,
    pub verbose: bool,
    /// Difference from the last comparable run; empty when there is none.
    pub changes: Vec<String>,
    pub started_at: String,
    pub duration_s: u64,
    pub total_bytes: u64,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Phase {
    #[default]
    Waiting,
    WarmUp,
    Running,
    Done,
}

/// One direction of the speed test.
#[derive(Default)]
pub struct Lane {
    pub phase: Phase,
    /// Longest the test may run; the graph fills up over this time.
    pub window_s: f64,
    mbps: f64,
    floor_mbps: Option<f64>,
    bytes: u64,
    elapsed_s: f64,
    /// Speed in each `SAMPLE_S` slice, for the graph.
    samples: Vec<f64>,
    /// Time and byte count at the last sample.
    last: (f64, u64),
}

impl Lane {
    pub fn new(window_s: f64) -> Self {
        Self {
            window_s,
            ..Default::default()
        }
    }

    pub fn progress(&mut self, now: Progress) {
        let Progress {
            bytes,
            elapsed_s,
            mbps,
        } = now;
        self.phase = Phase::Running;
        self.bytes = bytes;
        self.elapsed_s = elapsed_s;
        self.mbps = mbps;
        let (t0, b0) = self.last;
        if elapsed_s - t0 >= SAMPLE_S {
            // saturating: a failed upload request takes its bytes back.
            let moved = bytes.saturating_sub(b0);
            self.samples
                .push(util::bytes_to_mbps(moved, elapsed_s - t0));
            self.last = (elapsed_s, bytes);
        }
    }

    pub fn finish(&mut self, t: &Transfer) {
        self.phase = Phase::Done;
        self.mbps = t.mbps;
        self.floor_mbps = t.floor_mbps;
        self.bytes = t.bytes;
        self.elapsed_s = t.elapsed_s;
    }

    /// Heading, speed, two graph rows, data used and consistency, each `width`
    /// columns wide.
    fn lines(&self, p: Paint, title: &str, hue: &Style, width: usize) -> [String; 6] {
        let idle = self.phase == Phase::Waiting;
        let heading = if idle {
            p.dim(title)
        } else {
            p.with(&hue.clone().bold(), title)
        };
        let speed = match self.phase {
            Phase::Waiting => p.dim("—"),
            Phase::WarmUp => p.dim("warming up"),
            // The testers return exactly 0 only when nothing got through.
            Phase::Done if self.mbps <= 0.0 => p.bad("failed"),
            _ => {
                let (value, unit) = split_speed(self.mbps);
                format!("{} {}", p.bold(&value), p.dim(unit))
            }
        };
        let filled = match self.phase {
            Phase::Waiting | Phase::WarmUp => 0,
            Phase::Running => {
                let done = (self.elapsed_s / self.window_s.max(SAMPLE_S)).min(1.0);
                (done * width as f64).round() as usize
            }
            Phase::Done => width,
        };
        let (top, bottom) = graph(&self.samples, filled);
        let track = "▁".repeat(width - bottom.chars().count());
        let used = if self.bytes > 0 {
            p.dim(&format!(
                "{} · {:.1}s",
                fmt_data(self.bytes),
                self.elapsed_s
            ))
        } else {
            String::new()
        };
        let floor = match self.floor_mbps {
            Some(mbps) => {
                let (value, unit) = split_speed(mbps);
                let long = format!("80% of the time above {value} {unit}");
                let short = format!("80% above {value} {unit}");
                [long, short]
                    .into_iter()
                    .find(|s| s.chars().count() <= width)
                    .map_or(String::new(), |s| p.dim(&s))
            }
            None => String::new(),
        };
        [
            heading,
            speed,
            p.with(hue, &top),
            format!("{}{}", p.with(hue, &bottom), p.dim(&track)),
            used,
            floor,
        ]
        .map(|line| pad(&line, width))
    }
}

/// Applies styles, or leaves text alone when color is off.
#[derive(Clone, Copy)]
struct Paint {
    color: bool,
}

impl Paint {
    fn with(self, style: &Style, s: &str) -> String {
        if s.is_empty() {
            return String::new();
        }
        style
            .clone()
            .force_styling(self.color)
            .apply_to(s)
            .to_string()
    }
    fn dim(self, s: &str) -> String {
        self.with(&Style::new().dim(), s)
    }
    fn bold(self, s: &str) -> String {
        self.with(&Style::new().bold(), s)
    }
    fn good(self, s: &str) -> String {
        self.with(&Style::new().green().bold(), s)
    }
    fn warn(self, s: &str) -> String {
        self.with(&Style::new().yellow().bold(), s)
    }
    fn bad(self, s: &str) -> String {
        self.with(&Style::new().red().bold(), s)
    }
}

fn pad(s: &str, width: usize) -> String {
    console::pad_str(s, width, console::Alignment::Left, None).into_owned()
}

/// Speed and its unit, switching to Gbps at 1000 Mbps.
fn split_speed(mbps: f64) -> (String, &'static str) {
    if mbps >= 1000.0 {
        (format!("{:.2}", mbps / 1000.0), "Gbps")
    } else if mbps >= 10.0 {
        (format!("{mbps:.1}"), "Mbps")
    } else {
        (format!("{mbps:.2}"), "Mbps")
    }
}

fn fmt_data(bytes: u64) -> String {
    let mb = util::bytes_to_mb(bytes);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

fn fmt_ms(ms: f64) -> String {
    format!("{ms:.1} ms")
}

/// Fits `samples` to `width` points: averages neighbors when there are too
/// many, repeats them when there are too few.
fn resample(samples: &[f64], width: usize) -> Vec<f64> {
    if samples.is_empty() {
        return Vec::new();
    }
    let n = samples.len();
    (0..width)
        .map(|i| {
            let start = i * n / width;
            let end = ((i + 1) * n / width).max(start + 1);
            let slice = &samples[start..end];
            slice.iter().sum::<f64>() / slice.len() as f64
        })
        .collect()
}

/// Top and bottom rows of a two-row area graph, scaled to its own peak.
/// Both rows are empty when there is nothing to draw.
fn graph(samples: &[f64], width: usize) -> (String, String) {
    let points = resample(samples, width);
    let peak = points.iter().copied().fold(0.0, f64::max);
    if peak <= 0.0 {
        return (String::new(), String::new());
    }
    points
        .iter()
        .map(|v| {
            // At least one step, so a stall still reads as part of the graph.
            let level = ((v / peak * 16.0).round() as usize).clamp(1, 16);
            (BLOCKS[level.saturating_sub(8)], BLOCKS[level.min(8)])
        })
        .unzip()
}

/// Joins `parts` with dots, breaking onto a new line where the next part would
/// pass `width`.
fn wrap(p: Paint, parts: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for part in parts {
        let len = console::measure_text_width(part);
        match lines.last_mut() {
            Some(line) if console::measure_text_width(line) + 3 + len <= width => {
                line.push_str(&p.dim(" · "));
                line.push_str(part);
            }
            _ => lines.push(part.clone()),
        }
    }
    lines
}

/// A label, a right-aligned value, and details that wrap beside them, or below
/// them on a narrow terminal.
fn row(p: Paint, label: &str, value: &str, details: &[String], width: usize) -> Vec<String> {
    let value = console::pad_str(value, VALUE_WIDTH, console::Alignment::Right, None);
    let head = format!("{}{value}", p.dim(&pad(label, LABEL_WIDTH)));
    let below = |indent: usize, lines: Vec<String>| {
        lines
            .into_iter()
            .map(move |l| format!("{}{l}", " ".repeat(indent)))
    };
    let mut lines = vec![head];
    if width < NARROW {
        lines.extend(below(2, wrap(p, details, width.saturating_sub(2))));
        return lines;
    }
    let indent = LABEL_WIDTH + VALUE_WIDTH + 3;
    let mut wrapped = wrap(p, details, width - indent);
    if !wrapped.is_empty() {
        let first = wrapped.remove(0);
        lines[0].push_str(&format!("   {first}"));
    }
    lines.extend(below(indent, wrapped));
    lines
}

impl View {
    /// The report as lines of text. `tick` advances the spinner; it is `None`
    /// once nothing is running.
    pub fn frame(&self, color: bool, term_width: usize, tick: Option<usize>) -> Vec<String> {
        let p = Paint { color };
        let width = term_width.saturating_sub(4).min(MAX_WIDTH);
        let done = self.summary.is_some();

        let mut blocks = vec![
            vec![format!(
                "{} {}",
                p.bold("tracerate"),
                p.dim(env!("CARGO_PKG_VERSION"))
            )],
            self.connection(p, width),
            self.speed(p, width),
            self.latency(p, width, done),
        ];
        if done && !self.ratings.is_empty() {
            blocks.push(rating_lines(p, &self.ratings, width));
        }
        if let Some(regions) = &self.regions {
            blocks.push(region_lines(p, regions, width));
        }
        match &self.summary {
            Some(v) => {
                blocks.push(verdict_lines(p, v, width));
                let run = [
                    self.started_at.clone(),
                    format!("{}s", self.duration_s),
                    format!("{} used", fmt_data(self.total_bytes)),
                ]
                .map(|s| p.dim(&s));
                let changes: Vec<String> = self.changes.iter().map(|s| p.dim(s)).collect();
                let mut footer = wrap(p, &changes, width);
                footer.extend(wrap(p, &run, width));
                blocks.push(footer);
            }
            None => {
                let mark = match tick {
                    Some(t) => p.with(&Style::new().cyan(), SPINNER[t % SPINNER.len()]),
                    None => p.warn("✘"),
                };
                blocks.push(vec![format!("{mark} {}", p.dim(self.status))]);
            }
        }

        let mut out = vec![String::new()];
        for block in blocks {
            for line in block {
                out.push(format!("{MARGIN}{line}").trim_end().to_string());
            }
            out.push(String::new());
        }
        out
    }

    fn connection(&self, p: Paint, width: usize) -> Vec<String> {
        let mut lines = match &self.info {
            // Two lines either way, so the frame keeps its height.
            None => vec![p.dim("Looking up your connection"), String::new()],
            Some(i) => {
                let isp = p.bold(i.isp.as_deref().unwrap_or("Unknown ISP"));
                let mut name = vec![isp];
                name.extend(i.asn.as_deref().map(|asn| p.dim(asn)));
                let place = [i.city.as_deref(), i.country.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(", ");
                let edge = i.colo.as_deref().map(|colo| match &i.colo_city {
                    Some(city) => format!("→ Cloudflare {colo} ({city})"),
                    None => format!("→ Cloudflare {colo}"),
                });
                let mut parts: Vec<String> = [(!place.is_empty()).then_some(place), edge]
                    .into_iter()
                    .flatten()
                    .collect();
                let route = parts.join(" ");
                // Too narrow for one line: let place and edge wrap separately.
                if !route.is_empty() && console::measure_text_width(&route) <= width {
                    parts = vec![route];
                }
                parts.extend(i.ip.clone());
                let parts: Vec<String> = parts.iter().map(|s| p.dim(s)).collect();
                let mut lines = wrap(p, &name, width);
                lines.extend(wrap(p, &parts, width));
                lines
            }
        };
        let server: Vec<String> = self.server.iter().map(|s| p.dim(s)).collect();
        lines.extend(wrap(p, &server, width));
        lines
    }

    fn speed(&self, p: Paint, width: usize) -> Vec<String> {
        let (cyan, magenta) = (Style::new().cyan(), Style::new().magenta());
        let Some(upload) = &self.upload else {
            return self.download.lines(p, "↓ Download", &cyan, width).to_vec();
        };
        let lane = width.saturating_sub(GAP) / 2;
        let down = self.download.lines(p, "↓ Download", &cyan, lane);
        let up = upload.lines(p, "↑ Upload", &magenta, lane);
        let mut lines: Vec<String> = down
            .iter()
            .zip(&up)
            .map(|(d, u)| format!("{d}{}{u}", " ".repeat(GAP)))
            .collect();
        if self.combined {
            let (value, unit) = split_speed(self.download.mbps + upload.mbps);
            lines.push(String::new());
            lines.push(format!(
                "{} {} {}",
                p.dim("Both at once"),
                p.bold(&value),
                p.dim(unit)
            ));
        }
        lines
    }

    fn latency(&self, p: Paint, width: usize, done: bool) -> Vec<String> {
        let pending = |label| row(p, label, &p.dim("—"), &[], width);

        let mut lines = match &self.ping {
            None => pending("Ping"),
            Some(ping) => {
                // None when every ping failed: "failed", not a misleading 0 ms.
                let value = match ping.avg_ms {
                    Some(ms) if ms > 80.0 => p.warn(&fmt_ms(ms)),
                    Some(ms) => p.bold(&fmt_ms(ms)),
                    None => p.bad("failed"),
                };
                let mut details = Vec::new();
                if let Some(ms) = ping.jitter_ms {
                    let text = format!("jitter {}", fmt_ms(ms));
                    details.push(if ms > 20.0 {
                        p.warn(&text)
                    } else {
                        p.dim(&text)
                    });
                }
                let text = format!("{}% loss", ping.loss_pct);
                details.push(if ping.loss_pct > 0.0 {
                    p.bad(&text)
                } else {
                    p.dim(&text)
                });
                if let (true, Some(lo), Some(hi)) = (self.verbose, ping.low_ms, ping.high_ms) {
                    details.push(p.dim(&format!("low {lo:.1}, high {}", fmt_ms(hi))));
                }
                row(p, "Ping", &value, &details, width)
            }
        };

        // Rows that may not apply hold their place until that is known.
        if self.ping.is_none() {
            lines.extend(pending("IPv6"));
            lines.extend(pending("Router"));
        }
        if let Some(f) = &self.families {
            let (value, note) = match f.ipv6 {
                Reach::Ok { ms } if f.ipv6_is_slow() => (p.warn(&fmt_ms(ms)), None),
                Reach::Ok { ms } => (p.bold(&fmt_ms(ms)), None),
                Reach::Broken => (p.bad("broken"), None),
                Reach::Unavailable => (p.dim("none"), Some("not offered by this network")),
            };
            let v4 = match f.ipv4 {
                Reach::Ok { ms } => format!("IPv4 {}", fmt_ms(ms)),
                Reach::Broken => "IPv4 broken".to_string(),
                Reach::Unavailable => "no IPv4".to_string(),
            };
            let details: Vec<String> = note.into_iter().map(String::from).chain([v4]).collect();
            let details: Vec<String> = details.iter().map(|s| p.dim(s)).collect();
            lines.extend(row(p, "IPv6", &value, &details, width));
        }

        if let Some(r) = &self.router {
            let mut details = Vec::new();
            if let Some(ms) = r.loaded_ms {
                let added = fmt_ms((ms - r.idle_ms).max(0.0));
                details.push(p.dim(&format!("+{added} under load")));
            }
            details.extend(r.lag_source().map(|source| match source {
                LagSource::Home => p.warn("most lag is here"),
                LagSource::Both => p.dim("some lag is here"),
                LagSource::Beyond => p.dim("lag is past it"),
                LagSource::Unclear => p.dim("too busy to judge"),
            }));
            lines.extend(row(
                p,
                "Router",
                &p.bold(&fmt_ms(r.idle_ms)),
                &details,
                width,
            ));
        }

        lines.extend(match &self.dns {
            None => pending("DNS"),
            Some(dns) => {
                let value = match dns.system_ms {
                    Some(ms) if dns.issue().is_some() => p.warn(&fmt_ms(ms)),
                    Some(ms) => p.bold(&fmt_ms(ms)),
                    None => p.bad("failed"),
                };
                let others: Vec<String> = dns
                    .public
                    .iter()
                    .filter_map(|r| Some(p.dim(&format!("{} {}", r.name, fmt_ms(r.ms?)))))
                    .collect();
                row(p, "DNS", &value, &others, width)
            }
        });

        match &self.bufferbloat {
            Some(bb) => {
                let mut details = vec![p.dim(&format!("+{} vs idle", fmt_ms(bb.delta_ms)))];
                // Per-direction p90 under load, like Ookla's per-stage loaded latency.
                for (arrow, ms) in [("↓", bb.download_loaded_ms), ("↑", bb.upload_loaded_ms)] {
                    if let Some(ms) = ms {
                        details.push(p.dim(&format!("{arrow} {}", fmt_ms(ms))));
                    }
                }
                details.push(p.dim(&format!("jitter {}", fmt_ms(bb.loaded_jitter_ms))));
                if bb.stalled_pct > 0.0 {
                    details.push(p.warn(&format!("{}% stalled", bb.stalled_pct)));
                }
                let value = p.bold(&fmt_ms(bb.loaded_ms));
                lines.extend(row(p, "Under load", &value, &details, width));

                let (grade, meaning) = grade_text(p, bb);
                lines.extend(row(p, "Bufferbloat", &grade, &[p.dim(&meaning)], width));
            }
            // Finished without samples: nothing to show, so no empty rows.
            None if done => {}
            None => {
                lines.extend(pending("Under load"));
                // Its details take two lines.
                lines.push(String::new());
                lines.extend(pending("Bufferbloat"));
            }
        }
        lines
    }
}

/// One line of activities, each marked and, if held back, with the reason.
fn rating_lines(p: Paint, ratings: &[Rating], width: usize) -> Vec<String> {
    let parts: Vec<String> = ratings
        .iter()
        .map(|r| {
            let mark = match r.level {
                Level::Good => p.good("✔"),
                Level::Fair => p.warn("⚠"),
                Level::Poor => p.bad("✘"),
            };
            let reason = match r.limited_by {
                Some(reason) => p.dim(&format!(" ({reason})")),
                None => String::new(),
            };
            format!("{mark} {}{reason}", r.activity)
        })
        .collect();
    let label = p.dim(&pad("Good for", LABEL_WIDTH));
    if width < NARROW {
        let mut lines = vec![label];
        lines.extend(parts.iter().map(|part| format!("  {part}")));
        return lines;
    }
    let indent = " ".repeat(LABEL_WIDTH);
    wrap(p, &parts, width - LABEL_WIDTH)
        .into_iter()
        .enumerate()
        .map(|(i, l)| format!("{}{l}", if i == 0 { &label } else { &indent }))
        .collect()
}

/// The colored grade and what it means in practice.
fn grade_text(p: Paint, bb: &BufferbloatResult) -> (String, String) {
    let g = bb.grade.as_str();
    let (grade, meaning) = match g {
        "A+" | "A" => (p.good(g), "stays responsive under load"),
        "B" => (p.good(g), "slight lag under load"),
        "C" => (p.warn(g), "noticeable lag under load"),
        "D" => (p.warn(g), "heavy lag under load"),
        "F" => (p.bad(g), "severe lag under load"),
        _ => {
            let s = if bb.samples == 1 { "" } else { "s" };
            let why = format!("too short to grade ({} sample{s})", bb.samples);
            return (p.dim(g), why);
        }
    };
    (grade, meaning.to_string())
}

/// Regions sorted fastest first, read down the columns.
fn region_lines(p: Paint, regions: &[RegionResult], width: usize) -> Vec<String> {
    let mut lines = vec![format!("{} {}", p.bold("Regions"), p.dim("fastest first"))];

    let mut ordered: Vec<&RegionResult> = regions.iter().collect();
    ordered.sort_by(|a, b| {
        a.ms.unwrap_or(f64::INFINITY)
            .total_cmp(&b.ms.unwrap_or(f64::INFINITY))
    });
    // Capped, so one stalled region does not flatten every other bar.
    let slowest = regions.iter().filter_map(|r| r.ms).fold(0.0, f64::max);
    let scale = slowest.clamp(200.0, 400.0);

    let column = (MAX_WIDTH - GAP) / 2;
    let columns = if width >= MAX_WIDTH { 2 } else { 1 };
    let cells: Vec<String> = ordered
        .iter()
        .map(|r| region_cell(p, r, scale, column.min(width)))
        .collect();
    let per_column = cells.len().div_ceil(columns);
    for i in 0..per_column {
        let across: Vec<&str> = (0..columns)
            .filter_map(|c| cells.get(c * per_column + i))
            .map(String::as_str)
            .collect();
        lines.push(across.join(&" ".repeat(GAP)));
    }

    // Only -4/-6 drops regions: their host has no address of that family.
    let skipped = crate::regional::REGIONS.len() - regions.len();
    if skipped > 0 {
        lines.push(p.dim(&format!("{skipped} skipped (IP version unsupported)")));
    }
    lines
}

fn region_cell(p: Paint, r: &RegionResult, scale: f64, width: usize) -> String {
    // "City (Region)": the country code already places it.
    let city = r.city.split(" (").next().unwrap_or(&r.city);
    let name = format!("{} {}", p.dim(&r.code), pad(city, CITY_WIDTH));
    let bar_width = width.saturating_sub(2 + 1 + CITY_WIDTH + 1 + 1 + 7);
    let (filled, value) = match r.ms {
        Some(ms) => {
            let n = (ms / scale * bar_width as f64).round() as usize;
            (n.clamp(1, bar_width.max(1)), format!("{ms:>4.0} ms"))
        }
        None => (0, "timeout".to_string()),
    };
    let bar = "━".repeat(filled.min(bar_width));
    let track = "─".repeat(bar_width - filled.min(bar_width));
    // Far away is not a fault, so distance never turns red.
    let (bar, value) = match r.ms {
        Some(ms) if ms < 80.0 => (p.with(&Style::new().cyan(), &bar), p.bold(&value)),
        Some(_) => (bar, value),
        None => (bar, p.warn(&value)),
    };
    format!("{name} {bar}{} {value}", p.dim(&track))
}

/// Saved runs as a table, newest last. Columns that do not fit are left out.
pub fn history_lines(
    runs: &[Run],
    total: usize,
    trend: Option<&Trend>,
    path: &str,
    color: bool,
    term_width: usize,
) -> Vec<String> {
    let p = Paint { color };
    let mut out = vec![String::new()];
    if runs.is_empty() {
        out.push(format!("{MARGIN}No saved runs yet. Each test adds one."));
        out.push(String::new());
        return out;
    }

    let ms = |v: Option<f64>| v.map_or("—".to_string(), fmt_ms);
    let speed = |v: Option<f64>| match v {
        Some(v) if v > 0.0 => {
            let (value, unit) = split_speed(v);
            format!("{value} {unit}")
        }
        Some(_) => "failed".to_string(),
        None => "—".to_string(),
    };
    let mut rows = vec![
        ["", "↓ Download", "↑ Upload", "Ping", "Under load", "Grade"]
            .map(str::to_string)
            .to_vec(),
    ];
    rows.extend(runs.iter().map(|r| {
        vec![
            r.local_time()
                .map_or(r.at.clone(), |t| t.format("%Y-%m-%d %H:%M").to_string()),
            speed(Some(r.download_mbps)),
            speed(r.upload_mbps),
            ms(r.ping_ms),
            ms(r.loaded_ms),
            r.grade.clone().unwrap_or("—".into()),
        ]
    }));

    const WIDTHS: [usize; 6] = [16, 12, 12, 11, 12, 7];
    let room = term_width.saturating_sub(MARGIN.len());
    let shown = (1..=WIDTHS.len())
        .rev()
        .find(|n| WIDTHS[..*n].iter().sum::<usize>() <= room)
        .unwrap_or(1);

    out.push(format!(
        "{MARGIN}{} {}",
        p.bold("History"),
        p.dim(&format!("last {} of {total}", runs.len()))
    ));
    out.push(String::new());
    for (i, row) in rows.iter().enumerate() {
        let mut line = MARGIN.to_string();
        for (c, cell) in row.iter().take(shown).enumerate() {
            let align = if c == 0 {
                console::Alignment::Left
            } else {
                console::Alignment::Right
            };
            let cell = console::pad_str(cell, WIDTHS[c], align, None);
            let speed = c == 1 || c == 2;
            line.push_str(&match (i, c) {
                (0, 1) => p.with(&Style::new().cyan(), &cell),
                (0, 2) => p.with(&Style::new().magenta(), &cell),
                _ if i > 0 && speed => p.bold(&cell),
                _ if i > 0 && c > 0 => cell.into_owned(),
                _ => p.dim(&cell),
            });
        }
        out.push(line);
    }
    out.push(String::new());
    if let Some(trend) = trend {
        out.extend(trend_lines(p, trend, room.min(MAX_WIDTH)));
        out.push(String::new());
    }
    out.push(format!("{MARGIN}{}", p.dim(path)));
    out.push(String::new());
    out
}

/// Speed over time and what is typical, for runs like the latest one.
fn trend_lines(p: Paint, t: &Trend, width: usize) -> Vec<String> {
    let speed = |arrow: &str, mbps: f64| {
        let (value, unit) = split_speed(mbps);
        format!("{} {} {}", p.dim(arrow), p.bold(&value), p.dim(unit))
    };
    let mut parts = vec![speed("↓", t.download)];
    parts.extend(t.upload.map(|mbps| speed("↑", mbps)));
    parts.extend(t.ping.map(|ms| p.dim(&format!("ping {}", fmt_ms(ms)))));

    let points = t.speeds.len().min(width);
    let (top, bottom) = graph(&t.speeds, points);
    let cyan = Style::new().cyan();
    let mut lines = vec![
        format!(
            "{} {}",
            p.bold("Trend"),
            p.dim(&format!("{} runs like the latest", t.speeds.len()))
        ),
        p.with(&cyan, &top),
        p.with(&cyan, &bottom),
    ];
    let median = wrap(p, &parts, width.saturating_sub(LABEL_WIDTH));
    for (i, line) in median.into_iter().enumerate() {
        let label = if i == 0 { "Median" } else { "" };
        lines.push(format!("{}{line}", p.dim(&pad(label, LABEL_WIDTH))));
    }
    if let Some((from, to, below)) = t.slowest {
        lines.push(format!(
            "{}{} {}",
            p.dim(&pad("Slowest", LABEL_WIDTH)),
            p.warn(&format!("{from:02}:00-{to:02}:00")),
            p.dim(&format!("{below}% below median"))
        ));
    }
    lines.into_iter().map(|l| format!("{MARGIN}{l}")).collect()
}

/// One line per test for `tracerate watch`; `drop` is the usual speed and how
/// far below it this run is, in percent.
pub fn watch_line(run: &Run, drop: Option<(f64, u32)>, color: bool) -> String {
    let p = Paint { color };
    let speed = |arrow: &str, hue: Style, mbps: f64| {
        let (value, unit) = split_speed(mbps);
        format!("{} {} {}", p.with(&hue, arrow), p.bold(&value), p.dim(unit))
    };
    let time = run
        .local_time()
        .map_or(run.at.clone(), |t| t.format("%Y-%m-%d %H:%M").to_string());
    let mut parts = vec![p.dim(&time)];
    if run.download_mbps <= 0.0 {
        parts.push(p.bad("✘ download failed"));
        return parts.join("  ");
    }
    parts.push(speed("↓", Style::new().cyan(), run.download_mbps));
    parts.extend(
        run.upload_mbps
            .map(|mbps| speed("↑", Style::new().magenta(), mbps)),
    );
    parts.extend(run.ping_ms.map(|ms| p.dim(&format!("ping {}", fmt_ms(ms)))));
    parts.extend(
        run.loaded_ms
            .map(|ms| p.dim(&format!("under load {}", fmt_ms(ms)))),
    );
    if let Some((usual, pct)) = drop {
        let (value, unit) = split_speed(usual);
        parts.push(p.warn(&format!("⚠ {pct}% below usual ({value} {unit})")));
    }
    parts.join("  ")
}

/// The diagnosis, then the measurements behind it.
fn verdict_lines(p: Paint, v: &VerdictResult, width: usize) -> Vec<String> {
    let mark = match v.status.as_str() {
        "healthy" => p.good("✔"),
        "degraded" | "low_bandwidth" => p.warn("⚠"),
        _ => p.bad("✘"),
    };
    let mut lines = vec![format!("{mark} {}", p.bold(&v.summary))];
    let yellow = Style::new().yellow();
    let issues: Vec<String> = v.issues.iter().map(|i| p.with(&yellow, i)).collect();
    lines.extend(
        wrap(p, &issues, width.saturating_sub(2))
            .into_iter()
            .map(|l| format!("  {l}")),
    );
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::PublicResolver;
    use crate::tester::Loaded;

    fn at(bytes: u64, elapsed_s: f64) -> Progress {
        Progress {
            bytes,
            elapsed_s,
            mbps: util::bytes_to_mbps(bytes, elapsed_s),
        }
    }

    fn dns(system_ms: Option<f64>) -> DnsResult {
        DnsResult {
            system_ms,
            public: vec![PublicResolver {
                name: "Google",
                ms: Some(12.0),
            }],
        }
    }

    fn loaded(ms: f64) -> Loaded {
        Loaded {
            server: vec![ms; 20],
            ..Default::default()
        }
    }

    fn transfer(mbps: f64, bytes: u64) -> Transfer {
        Transfer {
            mbps,
            floor_mbps: Some(290.0),
            bytes,
            elapsed_s: 8.0,
            ..Default::default()
        }
    }

    fn lane(mbps: f64) -> Lane {
        let mut lane = Lane::new(8.0);
        for i in 1..=32u64 {
            lane.progress(at(i * 1_000_000, i as f64 * 0.25));
        }
        lane.finish(&transfer(mbps, 32_000_000));
        lane
    }

    fn full_view() -> View {
        View {
            download: lane(357.85),
            upload: Some(lane(1556.5)),
            info: Some(InfoResult {
                ip: Some("203.0.113.7".into()),
                isp: Some("Example Telecom".into()),
                city: Some("Bengaluru".into()),
                country: Some("IN".into()),
                asn: Some("AS64500".into()),
                colo: Some("BLR".into()),
                colo_city: Some("Bangalore".into()),
            }),
            ping: Some(Ping {
                ip: None,
                avg_ms: Some(9.84),
                loss_pct: 0.0,
                jitter_ms: Some(1.62),
                low_ms: Some(8.15),
                high_ms: Some(12.1),
                timed_out: false,
            }),
            dns: Some(dns(Some(21.73))),
            families: Some(Families {
                ipv4: Reach::Ok { ms: 9.9 },
                ipv6: Reach::Ok { ms: 99.9 },
            }),
            router: Some(RouterResult {
                ip: [192, 168, 1, 1].into(),
                idle_ms: 2.0,
                loaded_ms: Some(74.2),
                lag_share: Some(0.9),
            }),
            ratings: vec![
                Rating {
                    activity: "4K streaming",
                    level: Level::Good,
                    limited_by: None,
                },
                Rating {
                    activity: "Gaming",
                    level: Level::Fair,
                    limited_by: Some("lag under load"),
                },
            ],
            bufferbloat: crate::bufferbloat::from_samples(
                Some(8.15),
                &loaded(83.0),
                Some(&loaded(90.0)),
            ),
            regions: Some(
                (0..crate::regional::REGIONS.len())
                    .map(|i| RegionResult {
                        code: "ZA".into(),
                        city: "Johannesburg (Africa)".into(),
                        host: String::new(),
                        ms: (i > 0).then_some(i as f64 * 20.0),
                    })
                    .collect(),
            ),
            summary: Some(VerdictResult {
                summary: "Works well when idle.".into(),
                status: "degraded".into(),
                issues: vec!["Bufferbloat grade: C".into()],
            }),
            verbose: true,
            changes: vec!["vs 2h ago".into(), "↓ +12%".into()],
            started_at: "2026-12-23 13:21:24".into(),
            duration_s: 21,
            total_bytes: 64_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn report_shows_every_measurement() {
        let text = full_view().frame(false, 80, None).join("\n");
        for want in [
            "Example Telecom · AS64500",
            "Bengaluru, IN → Cloudflare BLR (Bangalore) · 203.0.113.7",
            "357.9 Mbps",
            "1.56 Gbps",
            "jitter 1.6 ms · 0% loss",
            "21.7 ms   Google 12.0 ms",
            "80% of the time above 290.0 Mbps",
            "99.9 ms   IPv4 9.9 ms",
            "+72.2 ms under load · most lag is here",
            "✔ 4K streaming · ⚠ Gaming (lag under load)",
            "low 8.2, high 12.1 ms",
            "noticeable lag under load",
            "timeout",
            "⚠ Works well when idle.",
            "Bufferbloat grade: C",
            "vs 2h ago · ↓ +12%",
            "13:21:24 · 21s · 61.0 MB used",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        assert!(!text.contains('\x1b'), "color codes with color off");
    }

    #[test]
    fn frame_fits_the_terminal() {
        let view = full_view();
        for width in [40, 50, 60, 73, 74, 80, 200] {
            for line in view.frame(true, width, None) {
                let len = console::measure_text_width(&line);
                assert!(len <= width, "{len} > {width}: {line}");
            }
        }
    }

    #[test]
    fn frame_survives_tiny_terminals() {
        for width in 0..40 {
            full_view().frame(true, width, None);
            View::default().frame(true, width, Some(0));
        }
    }

    #[test]
    fn color_does_not_change_the_text() {
        let view = full_view();
        let plain = view.frame(false, 80, None);
        let colored = view.frame(true, 80, None);
        let stripped: Vec<_> = colored
            .iter()
            .map(|l| console::strip_ansi_codes(l).trim_end().to_string())
            .collect();
        assert_eq!(plain, stripped);
    }

    #[test]
    fn live_frame_keeps_its_height() {
        let mut view = View {
            upload: Some(Lane::new(8.0)),
            status: "Testing download",
            ..Default::default()
        };
        let waiting = view.frame(false, 80, Some(0)).len();
        view.download = lane(100.0);
        let full = full_view();
        view.info = full.info;
        view.ping = full.ping;
        view.dns = full.dns;
        view.bufferbloat = full.bufferbloat;
        view.families = full.families;
        view.router = full.router;
        assert_eq!(view.frame(false, 80, Some(1)).len(), waiting);
    }

    #[test]
    fn failures_are_spelled_out() {
        let mut view = full_view();
        view.download.finish(&transfer(0.0, 0));
        view.ping = Some(Ping {
            ip: None,
            avg_ms: None,
            loss_pct: 100.0,
            jitter_ms: None,
            low_ms: None,
            high_ms: None,
            timed_out: false,
        });
        view.dns = Some(dns(None));
        view.bufferbloat = None;
        let text = view.frame(false, 80, None).join("\n");
        assert_eq!(text.matches("failed").count(), 3, "{text}");
        assert!(text.contains("100% loss"));
        assert!(!text.contains("Under load"));
    }

    #[test]
    fn lane_survives_shrinking_bytes() {
        let mut lane = Lane::new(10.0);
        lane.progress(at(5_000_000, 5.0));
        lane.progress(at(1_000_000, 6.0));
        assert_eq!(lane.samples, [8.0, 0.0]);
    }

    #[test]
    fn lane_graph_fills_with_time() {
        let mut lane = Lane::new(10.0);
        for i in 1..=20u64 {
            lane.progress(at(i * 1_000_000, i as f64 * 0.25));
        }
        let lines = lane.lines(Paint { color: false }, "x", &Style::new(), 20);
        // 5 of 10 seconds, steady speed: half graph, half track.
        assert_eq!(lines[3], format!("{}{}", "█".repeat(10), "▁".repeat(10)));
    }

    #[test]
    fn resample_averages_and_stretches() {
        assert_eq!(resample(&[1.0, 3.0, 5.0, 7.0], 2), [2.0, 6.0]);
        assert_eq!(resample(&[1.0, 2.0], 4), [1.0, 1.0, 2.0, 2.0]);
        assert!(resample(&[], 4).is_empty());
        assert!(resample(&[1.0], 0).is_empty());
    }

    #[test]
    fn graph_scales_to_peak() {
        let (top, bottom) = graph(&[0.0, 50.0, 100.0], 3);
        assert_eq!(top, "  █");
        assert_eq!(bottom, "▁██");
        assert_eq!(graph(&[0.0, 0.0], 2), (String::new(), String::new()));
    }

    #[test]
    fn history_table_drops_columns_that_do_not_fit() {
        let run = Run {
            at: "2026-12-23T12:00:00+05:30".into(),
            mode: "quick".into(),
            server: String::new(),
            ip_family: None,
            max_data_mb: None,
            asn: None,
            isp: None,
            download_mbps: 1234.0,
            upload_mbps: None,
            ping_ms: Some(9.8),
            loaded_ms: Some(88.3),
            grade: Some("C".into()),
        };
        let watched = watch_line(&run, Some((2000.0, 38)), false);
        assert!(watched.contains("↓ 1.23 Gbps  ping 9.8 ms  under load 88.3 ms"));
        assert!(watched.ends_with("⚠ 38% below usual (2.00 Gbps)"));
        let runs = [run];
        let trend = Trend {
            speeds: vec![100.0; 200],
            download: 100.0,
            upload: Some(50.0),
            ping: Some(10.0),
            slowest: Some((18, 21, 40)),
        };
        let wide = history_lines(&runs, 7, None, "/x", false, 80).join("\n");
        for want in ["last 1 of 7", "1.23 Gbps", "—", "88.3 ms", "Grade"] {
            assert!(wide.contains(want), "missing {want:?} in:\n{wide}");
        }
        let narrow = history_lines(&runs, 7, Some(&trend), "/x", true, 45);
        assert!(!narrow.join("").contains("Grade"));
        for line in narrow {
            assert!(console::measure_text_width(&line) <= 45, "{line}");
        }
    }

    #[test]
    fn one_stalled_region_does_not_flatten_the_rest() {
        let region = |ms| RegionResult {
            code: "ZA".into(),
            city: "Johannesburg (Africa)".into(),
            host: String::new(),
            ms: Some(ms),
        };
        let lines = region_lines(Paint { color: false }, &[region(200.0), region(2303.0)], 40);
        let filled = |line: &str| line.matches('━').count();
        assert_eq!((filled(&lines[1]), filled(&lines[2])), (5, 9));
    }

    #[test]
    fn speed_units() {
        assert_eq!(split_speed(5.234), ("5.23".to_string(), "Mbps"));
        assert_eq!(split_speed(357.85), ("357.9".to_string(), "Mbps"));
        assert_eq!(split_speed(1556.5), ("1.56".to_string(), "Gbps"));
    }
}
