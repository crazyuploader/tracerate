use futures::StreamExt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tokio::net::TcpStream;
use tokio::task;

use crate::util;

pub struct Server {
    pub name: &'static str,
    pub download_url: &'static str,
    pub upload_url: &'static str,
    pub host: &'static str,
    pub port: u16,
}

pub const SERVER: Server = Server {
    name: "Cloudflare",
    download_url: "https://speed.cloudflare.com/__down?bytes={bytes}",
    upload_url: "https://speed.cloudflare.com/__up",
    host: "speed.cloudflare.com",
    port: 443,
};

const REQUEST_HEADERS: [(&str, &str); 3] = [
    ("User-Agent", "Mozilla/5.0"),
    ("Accept", "*/*"),
    ("Referer", "https://speed.cloudflare.com/"),
];

const UPLOAD_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Size of the pieces a POST body is streamed in. Bytes are counted per piece
/// so throughput shows up while a request is still in flight, not only when a
/// whole chunk finishes.
const UPLOAD_PIECE_BYTES: usize = 64 * 1024;

/// Unspecified address of the IP family forced by `-4`/`-6`. Every HTTP client
/// binds to it and every ping picks a matching address. Global because clients
/// are built in several modules that would otherwise all need a new parameter.
pub static IP_FAMILY: OnceLock<IpAddr> = OnceLock::new();

/// True when `addr` matches the forced IP family, or no family is forced.
pub fn family_ok(addr: &SocketAddr) -> bool {
    IP_FAMILY
        .get()
        .is_none_or(|f| f.is_ipv4() == addr.is_ipv4())
}

/// Builds a `reqwest::Client` configured with the given request timeout.
///
/// `timeout_secs` is the per-request timeout in seconds.
///
/// Panics if the client cannot be constructed.
///
/// # Examples
///
/// ```
/// let client = build_client(30);
/// // use `client` to make requests...
/// ```
pub fn build_client(timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .local_address(IP_FAMILY.get().copied())
        .build()
        .expect("failed to build HTTP client")
}

/// Builds an HTTP client preconfigured with standard request headers and a request timeout.
///
/// The client's default headers are populated from `REQUEST_HEADERS`. If any static header
/// value is invalid or the client builder fails, the function will panic.
///
/// # Examples
///
/// ```
/// let client = build_speed_client(30);
/// // use `client` to make requests...
/// ```
pub fn build_speed_client(timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .local_address(IP_FAMILY.get().copied())
        .default_headers({
            let mut h = reqwest::header::HeaderMap::new();
            for (k, v) in REQUEST_HEADERS {
                h.insert(k, v.parse().expect("invalid static header value"));
            }
            h
        })
        .build()
        .expect("failed to build HTTP client")
}

/// Measures idle latency, jitter and loss with `attempts` TCP connects.
///
/// Connects start on a fixed schedule, so a slow one does not hold up the
/// rest. One warm-up connect is discarded, so cold-path costs do not show up
/// as latency or jitter.
///
/// Returns a [`Ping`]; the latency fields are `None` when every attempt failed.
pub async fn ping(addr: SocketAddr, attempts: usize) -> Ping {
    let _ = connect(addr).await;
    let series = connect_series(addr, attempts).await;
    let answered: Vec<f64> = series.iter().filter_map(Connect::open_ms).collect();
    Ping {
        timed_out: series.contains(&Connect::TimedOut),
        ..Ping::from_samples(addr.ip(), &answered, attempts)
    }
}

/// `attempts` connects started `PING_INTERVAL` apart, in the order sent.
pub async fn connect_series(addr: SocketAddr, attempts: usize) -> Vec<Connect> {
    let probes = (0..attempts).map(|i| async move {
        tokio::time::sleep(PING_INTERVAL * i as u32).await;
        connect(addr).await
    });
    futures::future::join_all(probes).await
}

impl Ping {
    /// The result when there was no address to ping.
    pub fn failed() -> Self {
        Self {
            ip: None,
            avg_ms: None,
            loss_pct: 100.0,
            jitter_ms: None,
            low_ms: None,
            high_ms: None,
            timed_out: false,
        }
    }

    /// `answered` holds the connects that got through, in the order sent.
    fn from_samples(ip: IpAddr, answered: &[f64], attempts: usize) -> Self {
        let (valid, _) = split_stalls(answered);
        if valid.is_empty() {
            return Self {
                ip: Some(ip),
                ..Self::failed()
            };
        }
        // A connect that needed its first packet resent is a lost packet too.
        let loss = (attempts - valid.len()) as f64 / attempts as f64 * 100.0;
        let avg = valid.iter().sum::<f64>() / valid.len() as f64;
        Self {
            ip: Some(ip),
            avg_ms: Some(util::round2(avg)),
            loss_pct: util::round1(loss),
            jitter_ms: Some(util::round2(jitter(&valid))),
            low_ms: Some(util::round2(valid.iter().copied().fold(f64::MAX, f64::min))),
            high_ms: Some(util::round2(valid.iter().copied().fold(0.0, f64::max))),
            timed_out: false,
        }
    }
}

/// The kernel resends a lost SYN after 1 s, so a dropped first packet shows up
/// as a connect that takes at least this long.
const SYN_RETRY_MS: f64 = 1000.0;

/// Splits connect times into real latencies, order kept, and the number whose
/// first packet was dropped. A connect past `SYN_RETRY_MS` is a drop only while
/// the typical one is far quicker; when most are that slow, the queue itself is.
pub fn split_stalls(samples: &[f64]) -> (Vec<f64>, usize) {
    let quick = util::percentile(samples, 50.0) < SYN_RETRY_MS / 2.0;
    let kept: Vec<f64> = samples
        .iter()
        .copied()
        .filter(|ms| !quick || *ms < SYN_RETRY_MS)
        .collect();
    let stalled = samples.len() - kept.len();
    (kept, stalled)
}

/// Result of [`ping`]. Times are milliseconds rounded to two decimals.
#[derive(Clone)]
pub struct Ping {
    /// Address the host resolved to and was pinged at.
    pub ip: Option<std::net::IpAddr>,
    pub avg_ms: Option<f64>,
    /// Share of connects that failed or lost their first packet, 0.0–100.0.
    pub loss_pct: f64,
    /// Mean absolute difference between consecutive successful samples.
    pub jitter_ms: Option<f64>,
    pub low_ms: Option<f64>,
    pub high_ms: Option<f64>,
    /// At least one connect got no answer at all, rather than an error.
    pub timed_out: bool,
}

/// Mean absolute difference between consecutive samples (the usual jitter
/// definition). A single outlier moves it far less than max − min does.
/// Returns 0.0 for fewer than two samples.
pub fn jitter(samples: &[f64]) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let total: f64 = samples.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
    total / (samples.len() - 1) as f64
}

/// Addresses of `host` in the forced IP family (any family when none is
/// forced), in the system's order of preference. Empty when the lookup fails.
pub async fn resolve_all(host: &str, port: u16) -> Vec<SocketAddr> {
    match tokio::net::lookup_host((host, port)).await {
        Ok(addrs) => addrs.filter(family_ok).collect(),
        Err(_) => Vec::new(),
    }
}

/// The preferred one of [`resolve_all`]. `None` also when no address matches,
/// so a dead host is skipped the same way.
pub async fn resolve_family(host: &str, port: u16) -> Option<SocketAddr> {
    resolve_all(host, port).await.first().copied()
}

/// What came of one TCP connect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Connect {
    /// Connected, in milliseconds.
    Open(f64),
    /// Turned away, which still took one round trip, in milliseconds.
    Refused(f64),
    /// No answer within `CONNECT_TIMEOUT`.
    TimedOut,
    /// Failed locally, for example because there is no route.
    Unreachable,
}

impl Connect {
    /// Time to connect, if it did.
    pub fn open_ms(&self) -> Option<f64> {
        match *self {
            Self::Open(ms) => Some(ms),
            _ => None,
        }
    }

    /// Time until any answer came, a refusal included.
    pub fn round_trip_ms(&self) -> Option<f64> {
        match *self {
            Self::Open(ms) | Self::Refused(ms) => Some(ms),
            _ => None,
        }
    }
}

/// Times one TCP connect to `addr`.
pub async fn connect(addr: SocketAddr) -> Connect {
    let start = Instant::now();
    let result = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(Ok(_)) => Connect::Open(ms),
        Ok(Err(e)) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => Connect::Refused(ms),
            std::io::ErrorKind::TimedOut => Connect::TimedOut,
            _ => Connect::Unreachable,
        },
        Err(_) => Connect::TimedOut,
    }
}

/// Time of one successful TCP connect to `addr`.
pub async fn tcp_connect_ms(addr: SocketAddr) -> Option<f64> {
    connect(addr).await.open_ms()
}

/// Where a running speed test stands.
#[derive(Clone, Copy, Default)]
pub struct Progress {
    pub bytes: u64,
    pub elapsed_s: f64,
    /// Speed so far, without the ramp-up.
    pub mbps: f64,
}

pub type ProgressCallback = Box<dyn Fn(Progress) + Send + Sync>;

/// Result of a download or upload measurement.
#[derive(Default)]
pub struct Transfer {
    /// Speed once ramped up, rounded to two decimals.
    pub mbps: f64,
    /// Speed reached or beaten 80% of the time; `None` for windows too short to tell.
    pub floor_mbps: Option<f64>,
    /// Bytes moved inside the measurement window.
    pub bytes: u64,
    /// Bytes moved during the warm-up before the window; not part of `mbps`.
    pub warmup_bytes: u64,
    /// Length of the measurement window in seconds; shorter than requested after a stable stop.
    pub elapsed_s: f64,
    /// Latency samples taken during the window.
    pub loaded: Loaded,
}

/// Addresses pinged every `PROBE_INTERVAL` while a speed test loads the link.
#[derive(Clone, Copy, Default)]
pub struct Targets {
    pub server: Option<SocketAddr>,
    /// A host outside the test server's network. A drop that only the server
    /// shows is the server's doing, not the link's.
    pub control: Option<SocketAddr>,
    pub router: Option<SocketAddr>,
}

/// TCP connect times in milliseconds to each of the [`Targets`], in the order
/// sent. A connect without an answer counts with the time waited for it.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub server: Vec<f64>,
    pub control: Vec<f64>,
    pub router: Vec<f64>,
}

/// A host unrelated to the test server, reached the same way as `server`.
pub fn control_address(server: SocketAddr) -> SocketAddr {
    let ip: IpAddr = if server.is_ipv4() {
        "8.8.8.8"
    } else {
        "2001:4860:4860::8888"
    }
    .parse()
    .expect("valid control address");
    SocketAddr::new(ip, 443)
}

/// How a download or upload measurement runs.
pub struct Window {
    /// Longest the measurement may run, in seconds.
    pub duration_s: f64,
    /// End early once the speed settles or enough data has moved.
    pub stable_stop: bool,
    /// End once warm-up plus measured bytes reach this many bytes.
    pub max_bytes: Option<u64>,
    pub targets: Targets,
}

/// Time between idle pings.
const PING_INTERVAL: std::time::Duration = std::time::Duration::from_millis(75);

/// Time between latency probes under load.
const PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// How long one TCP connect may take.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Below this many seconds, a window is too short to give a speed on its own.
const MIN_WINDOW_S: f64 = 0.1;

/// Share of `max_bytes` the warm-up may use; the rest is left for measuring.
const CAP_WARMUP_SHARE: f64 = 0.25;

/// An early stop never ends a measurement before this many seconds.
const STABLE_MIN_S: f64 = 5.0;
/// Past `STABLE_MIN_S`, this much data settles the speed by itself. Without it
/// a fast link that never holds steady would move gigabytes.
const ENOUGH_BYTES: u64 = 200 * 1024 * 1024;
/// Number of one-second samples of the speed that must agree.
const STABLE_SAMPLES: usize = 4;
/// Largest spread between those samples, as a fraction of the highest one.
const STABLE_SPREAD: f64 = 0.02;

/// Seconds at the start that do not count towards the speed. TCP is still
/// ramping up then: in traced uploads, counting them read up to 10% low.
const RAMP_S: f64 = 2.0;
/// Largest share of a short window that may be left out as ramp-up.
const RAMP_SHARE: f64 = 0.4;
/// Seconds between points of the speed curve.
const MARK_S: f64 = 0.25;

/// Speed at `(elapsed, bytes)` without the ramp-up. `marks` is the curve so far.
fn steady_mbps(marks: &[(f64, u64)], elapsed: f64, bytes: u64) -> f64 {
    let skip = RAMP_S.min(elapsed * RAMP_SHARE);
    let (t0, b0) = marks
        .iter()
        .copied()
        .take_while(|(t, _)| *t <= skip)
        .last()
        .unwrap_or((0.0, 0));
    // saturating: a failed upload request takes its bytes back.
    util::bytes_to_mbps(bytes.saturating_sub(b0), elapsed - t0)
}

/// Fewest half-second speeds that say anything about consistency.
const MIN_FLOOR_SPEEDS: usize = 4;

/// The speed reached or beaten in 80% of the half seconds after the ramp-up.
fn floor_mbps(marks: &[(f64, u64)]) -> Option<f64> {
    let steady: Vec<_> = marks.iter().filter(|(t, _)| *t >= RAMP_S).collect();
    let speeds: Vec<f64> = steady
        .iter()
        .step_by(2)
        .zip(steady.iter().skip(2).step_by(2))
        .map(|((t0, b0), (t1, b1))| util::bytes_to_mbps(b1.saturating_sub(*b0), t1 - t0))
        .collect();
    (speeds.len() >= MIN_FLOOR_SPEEDS).then(|| util::round2(util::percentile(&speeds, 20.0)))
}

/// One latency probe. `ms` is `None` until it is answered.
#[derive(Clone, Copy)]
struct Probe {
    which: usize,
    sent: Instant,
    ms: Option<f64>,
}

type Probes = Arc<Mutex<Vec<Option<Probe>>>>;

/// Pings every target until dropped. Probes start on schedule, not after the
/// last one returns: waiting out each stall would skip the very moments that
/// are slow. Dropping the set aborts the probes in it.
async fn sample_latency(targets: Targets, probes: Probes) {
    let addresses = [targets.server, targets.control, targets.router];
    let mut running = task::JoinSet::new();
    loop {
        for (which, addr) in addresses.iter().enumerate() {
            let Some(addr) = *addr else { continue };
            let list = probes.clone();
            let index = {
                let mut list = list.lock().unwrap_or_else(|e| e.into_inner());
                list.push(Some(Probe {
                    which,
                    sent: Instant::now(),
                    ms: None,
                }));
                list.len() - 1
            };
            running.spawn(async move {
                let ms = match connect(addr).await {
                    Connect::Open(ms) => Some(ms),
                    Connect::TimedOut => Some(CONNECT_TIMEOUT.as_secs_f64() * 1000.0),
                    // Only the router may be on a port that refuses.
                    Connect::Refused(ms) if which == 2 => Some(ms),
                    Connect::Refused(_) | Connect::Unreachable => None,
                };
                let mut list = list.lock().unwrap_or_else(|e| e.into_inner());
                // `get_mut`: the list is taken away when the window ends.
                if let Some(probe) = list.get_mut(index) {
                    *probe = ms.and_then(|ms| probe.map(|p| Probe { ms: Some(ms), ..p }));
                }
            });
        }
        while running.try_join_next().is_some() {}
        tokio::time::sleep(PROBE_INTERVAL).await;
    }
}

/// The latencies of target `which`, in the order sent, for a window that ended
/// at `end`.
///
/// Near the end, quick probes are back and slow ones are not, so counting only
/// answers would hide stalls. Probes sent in the last `SYN_RETRY_MS` are
/// therefore left out, whatever became of them, and an older one still waiting
/// counts with its age. Windows too short for that keep every answer; they are
/// not graded.
fn latencies(probes: &[Option<Probe>], which: usize, end: Instant, window_s: f64) -> Vec<f64> {
    let settled = window_s * 1000.0 >= 2.0 * SYN_RETRY_MS;
    probes
        .iter()
        .flatten()
        .filter(|p| p.which == which)
        .filter_map(|p| {
            let age = end.saturating_duration_since(p.sent).as_secs_f64() * 1000.0;
            match settled {
                true => (age >= SYN_RETRY_MS).then(|| p.ms.unwrap_or(age)),
                false => p.ms,
            }
        })
        .collect()
}

/// True when the last `STABLE_SAMPLES` speed samples sit within `STABLE_SPREAD` of each other.
fn is_stable(avgs: &[f64]) -> bool {
    if avgs.len() < STABLE_SAMPLES {
        return false;
    }
    let tail = &avgs[avgs.len() - STABLE_SAMPLES..];
    let hi = tail.iter().copied().fold(0.0, f64::max);
    let lo = tail.iter().copied().fold(f64::MAX, f64::min);
    hi > 0.0 && (hi - lo) / hi <= STABLE_SPREAD
}

/// Runs the warm-up and measurement window shared by download and upload,
/// then signals `stop`. The window ends at `w.duration_s`, or earlier on a
/// stable stop or when `w.max_bytes` is used up.
async fn measure_window(
    total_bytes: &AtomicU64,
    warmup_bytes: &AtomicU64,
    measure_start: &AtomicU64,
    stop: &AtomicBool,
    w: &Window,
    on_progress: Option<ProgressCallback>,
) -> Transfer {
    // With a cap, poll every 10 ms: at gigabit speeds 100 ms moves tens of MB.
    let tick = std::time::Duration::from_millis(if w.max_bytes.is_some() { 10 } else { 100 });

    // Warm-up, cut short once it has used its share of the cap. A fixed 1.5 s
    // moved ~450 MB on a 2.4 Gbps link, far past small caps.
    let warmup_start = Instant::now();
    let warmup_end = warmup_start + std::time::Duration::from_secs_f64(1.5);
    let warmup_cap = w.max_bytes.map(|m| (m as f64 * CAP_WARMUP_SHARE) as u64);
    while Instant::now() < warmup_end
        && warmup_cap.is_none_or(|c| warmup_bytes.load(Ordering::Relaxed) < c)
    {
        tokio::time::sleep(tick).await;
    }

    total_bytes.store(0, Ordering::Relaxed);
    let start_instant = Instant::now();
    measure_start.store(1, Ordering::Relaxed);

    // Latency under load: ping while the transfer saturates the link.
    let probes = Probes::default();
    let sampler = task::spawn(sample_latency(w.targets, probes.clone()));

    let end_at = start_instant + std::time::Duration::from_secs_f64(w.duration_s);
    let mut speeds = Vec::new();
    let mut marks: Vec<(f64, u64)> = Vec::new();

    while Instant::now() < end_at {
        let bytes = total_bytes.load(Ordering::Relaxed);
        let elapsed = start_instant.elapsed().as_secs_f64();
        if elapsed >= (marks.len() + 1) as f64 * MARK_S {
            marks.push((elapsed, bytes));
        }
        let mbps = steady_mbps(&marks, elapsed, bytes);
        if let Some(ref cb) = on_progress {
            cb(Progress {
                bytes,
                elapsed_s: elapsed,
                mbps,
            });
        }
        if let Some(max) = w.max_bytes {
            if bytes + warmup_bytes.load(Ordering::Relaxed) >= max {
                break;
            }
        }
        if w.stable_stop && elapsed >= (speeds.len() + 1) as f64 {
            speeds.push(mbps);
            if elapsed >= STABLE_MIN_S && (bytes >= ENOUGH_BYTES || is_stable(&speeds)) {
                break;
            }
        }
        tokio::time::sleep(tick).await;
    }

    stop.store(true, Ordering::Relaxed);
    // Abort rather than await: a connect stuck under load could hold us 3s.
    sampler.abort();

    let elapsed = start_instant.elapsed().as_secs_f64();
    let bytes = total_bytes.load(Ordering::Relaxed);
    let warmup_bytes = warmup_bytes.load(Ordering::Relaxed);
    let probes = std::mem::take(&mut *probes.lock().unwrap_or_else(|e| e.into_inner()));
    let ended = Instant::now();
    let series = |which| latencies(&probes, which, ended, elapsed);
    let loaded = Loaded {
        server: series(0),
        control: series(1),
        router: series(2),
    };

    if elapsed <= 0.0 || bytes == 0 {
        return Transfer {
            mbps: 0.0,
            floor_mbps: None,
            bytes: 0,
            warmup_bytes,
            elapsed_s: elapsed,
            loaded,
        };
    }

    // A cap can end the window within milliseconds on a fast link, and a speed
    // over so short a span is noise (6338 Mbps on a 2.4 Gbps link). Measure
    // from the start of warm-up instead: slow start makes it low, never absurd.
    let mbps = if elapsed < MIN_WINDOW_S {
        util::bytes_to_mbps(bytes + warmup_bytes, warmup_start.elapsed().as_secs_f64())
    } else {
        steady_mbps(&marks, elapsed, bytes)
    };

    Transfer {
        mbps: util::round2(mbps),
        floor_mbps: floor_mbps(&marks),
        bytes,
        warmup_bytes,
        elapsed_s: elapsed,
        loaded,
    }
}

/// Measures download throughput by concurrently fetching a URL template across multiple streams for a fixed duration.
///
/// The `url_template` must contain the substring `"{bytes}"` which will be replaced with a large value to trigger a full-range download. The function spawns `streams` concurrent workers that read response bodies and accumulate received bytes; if `on_progress` is provided it will be invoked periodically with the current total bytes and elapsed seconds.
///
/// # Parameters
///
/// - `url_template`: URL template containing `"{bytes}"` to be substituted before requests.
/// - `streams`: Number of concurrent download streams to run.
/// - `w`: duration, stable stop, data cap, and latency targets.
/// - `on_progress`: Optional callback invoked periodically with a [`Progress`].
///
/// # Returns
///
/// A [`Transfer`]. The window can end before `w.duration_s`; see [`Window`].
///
/// # Examples
///
/// ```
/// # use tester::{download};
/// # use std::time::Duration;
/// # use tokio;
/// type ProgressCallback = fn(u64, f64);
///
/// #[tokio::test]
/// async fn example_download() {
///     // Use Cloudflare speed test template as an example.
///     let template = "https://speed.cloudflare.com/__down?bytes={bytes}";
///     let w = Window { duration_s: 1.0, stable_stop: false, max_bytes: None, targets: Default::default() };
///     let t = download(template, 1, &w, None).await;
///     assert!(t.mbps >= 0.0);
/// }
/// ```
pub async fn download(
    url_template: &str,
    streams: usize,
    w: &Window,
    on_progress: Option<ProgressCallback>,
) -> Transfer {
    let url = url_template.replace("{bytes}", "1000000000");
    // The client timeout covers the whole response body, so it must outlast
    // the warmup plus the measurement window. A fixed 30s killed every stream
    // mid-test for --duration above ~28s.
    let client = build_speed_client(w.duration_s.ceil() as u64 + 10);

    let stop = Arc::new(AtomicBool::new(false));
    let total_bytes = Arc::new(AtomicU64::new(0));
    let warmup_bytes = Arc::new(AtomicU64::new(0));
    let measure_start = Arc::new(AtomicU64::new(0));

    let mut handles = Vec::new();

    for _ in 0..streams {
        let client = client.clone();
        let url = url.clone();
        let stop = stop.clone();
        let total_bytes = total_bytes.clone();
        let warmup_bytes = warmup_bytes.clone();
        let measure_start = measure_start.clone();

        let handle = task::spawn(async move {
            // Reopen the request if the server finishes the body early (the
            // 1 GB request can end within the window on very fast links).
            while !stop.load(Ordering::Relaxed) {
                let response = match client.get(&url).send().await {
                    Ok(r) if r.status().is_success() => r,
                    // An error status would otherwise end the body at once and
                    // send the loop straight into another request.
                    _ => return,
                };

                let mut stream = response.bytes_stream();
                let mut got_data = false;

                while let Some(chunk) = stream.next().await {
                    got_data = true;
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }

                    let chunk = match chunk {
                        Ok(c) => c,
                        Err(_) => return,
                    };

                    let counter = if measure_start.load(Ordering::Relaxed) == 0 {
                        &warmup_bytes
                    } else {
                        &total_bytes
                    };
                    counter.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                }

                // An empty body would spin the loop without measuring anything.
                if !got_data {
                    return;
                }
            }
        });

        handles.push(handle);
    }

    let result = measure_window(
        &total_bytes,
        &warmup_bytes,
        &measure_start,
        &stop,
        w,
        on_progress,
    )
    .await;

    for handle in handles {
        let _ = handle.await;
    }

    result
}

/// Performs concurrent HTTP POST uploads of random data to the given `url` for approximately `duration_s`, using `streams` parallel workers and optionally reporting progress via `on_progress`.
///
/// The function spawns `streams` tasks that repeatedly POST 4 MiB chunks to `url`, measures bytes transferred during the measurement window, and returns the measured upload speed and total bytes.
///
/// # Parameters
/// - `url`: destination upload endpoint.
/// - `duration_s`: measurement duration in seconds.
/// - `streams`: number of concurrent upload tasks.
/// - `on_progress`: optional callback invoked periodically with a [`Progress`].
///
/// # Returns
/// A [`Transfer`]. The window can end before `w.duration_s`; see [`Window`].
///
/// # Examples
///
/// ```
/// # use std::sync::Arc;
/// # use tokio;
/// # async fn _run() {
/// let w = crate::tester::Window { duration_s: 1.0, stable_stop: false, max_bytes: None, targets: Default::default() };
/// let t = crate::tester::upload("https://speed.cloudflare.com/__up", 2, &w, None).await;
/// assert!(t.mbps >= 0.0);
/// # }
/// ```
pub async fn upload(
    url: &str,
    streams: usize,
    w: &Window,
    on_progress: Option<ProgressCallback>,
) -> Transfer {
    let data: Arc<Vec<u8>> = Arc::new(
        (0..UPLOAD_CHUNK_BYTES)
            .map(|_| rand::random::<u8>())
            .collect(),
    );

    let client = build_speed_client(60);

    // A server that rejects uploads only answers after the body is sent, so the
    // bytes still in flight when the window ends would read as real speed.
    // One small POST up front catches a bad --upload-url.
    match client.post(url).body(vec![0u8; 1024]).send().await {
        Ok(r) if r.status().is_success() => {}
        _ => {
            return Transfer::default();
        }
    }

    let stop = Arc::new(AtomicBool::new(false));
    let total_bytes = Arc::new(AtomicU64::new(0));
    let warmup_bytes = Arc::new(AtomicU64::new(0));
    let measure_start = Arc::new(AtomicU64::new(0));

    let mut handles = Vec::new();

    for _ in 0..streams {
        let client = client.clone();
        let url = url.to_string();
        let stop = stop.clone();
        let total_bytes = total_bytes.clone();
        let warmup_bytes = warmup_bytes.clone();
        let measure_start = measure_start.clone();
        let data = data.clone();

        let handle = task::spawn(async move {
            loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }

                let len = data.len() as u64;
                // Bytes this request added to `total_bytes`, so a failed
                // request can take back what it never delivered.
                let sent = Arc::new(AtomicU64::new(0));

                // Stream the body in small pieces and count each one as it is
                // handed to the socket. Counting only after the response
                // arrives left the speed at 0 until the first full chunk
                // finished, which takes seconds on a slow uplink.
                let body_stream = futures::stream::unfold(0usize, {
                    let data = data.clone();
                    let stop = stop.clone();
                    let total_bytes = total_bytes.clone();
                    let warmup_bytes = warmup_bytes.clone();
                    let measure_start = measure_start.clone();
                    let sent = sent.clone();
                    move |offset| {
                        let data = data.clone();
                        let stop = stop.clone();
                        let total_bytes = total_bytes.clone();
                        let warmup_bytes = warmup_bytes.clone();
                        let measure_start = measure_start.clone();
                        let sent = sent.clone();
                        async move {
                            if offset >= data.len() || stop.load(Ordering::Relaxed) {
                                return None;
                            }
                            let end = (offset + UPLOAD_PIECE_BYTES).min(data.len());
                            let piece = data[offset..end].to_vec();
                            if measure_start.load(Ordering::Relaxed) != 0 {
                                total_bytes.fetch_add(piece.len() as u64, Ordering::Relaxed);
                                sent.fetch_add(piece.len() as u64, Ordering::Relaxed);
                            } else {
                                warmup_bytes.fetch_add(piece.len() as u64, Ordering::Relaxed);
                            }
                            Some((Ok::<_, std::io::Error>(piece), end))
                        }
                    }
                });

                let result = client
                    .post(&url)
                    .header(reqwest::header::CONTENT_LENGTH, len)
                    .body(reqwest::Body::wrap_stream(body_stream))
                    .send()
                    .await;

                // Requests cut short by `stop` fail by design; keep their bytes.
                if stop.load(Ordering::Relaxed) {
                    break;
                }

                match result {
                    Ok(r) if r.status().is_success() => {}
                    // Failed or rejected: uncount the bytes and end this stream
                    // instead of retrying in a tight loop.
                    _ => {
                        total_bytes.fetch_sub(sent.load(Ordering::Relaxed), Ordering::Relaxed);
                        return;
                    }
                }
            }
        });

        handles.push(handle);
    }

    let result = measure_window(
        &total_bytes,
        &warmup_bytes,
        &measure_start,
        &stop,
        w,
        on_progress,
    )
    .await;

    for handle in handles {
        let _ = handle.await;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- jitter ---

    #[test]
    fn jitter_fewer_than_two_samples_is_zero() {
        assert_eq!(jitter(&[]), 0.0);
        assert_eq!(jitter(&[5.0]), 0.0);
    }

    #[test]
    fn jitter_steady_samples_is_zero() {
        assert_eq!(jitter(&[4.0, 4.0, 4.0]), 0.0);
    }

    #[test]
    fn jitter_is_mean_consecutive_difference() {
        // |6-4| + |3-6| + |7-3| = 9, over 3 gaps
        assert_eq!(jitter(&[4.0, 6.0, 3.0, 7.0]), 3.0);
    }

    #[test]
    fn jitter_single_outlier_is_damped() {
        // max - min would report 40 ms here.
        let j = jitter(&[44.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0]);
        assert!((j - 40.0 / 9.0).abs() < 1e-9);
    }

    // --- steady_mbps ---

    #[test]
    fn steady_speed_leaves_out_the_ramp() {
        // 1 MB/s for two seconds, then 10 MB/s.
        let at = |t: f64| (t, (t.min(2.0) * 1e6 + (t - 2.0).max(0.0) * 10e6) as u64);
        let marks: Vec<_> = (1..=20).map(|i| at(i as f64 * 0.25)).collect();
        assert_eq!(steady_mbps(&marks, 5.0, at(5.0).1), 80.0);
        // Early on, at most 40% is left out, so there is always a speed.
        assert!(steady_mbps(&marks[..4], 1.0, at(1.0).1) > 0.0);
        assert_eq!(steady_mbps(&[], 0.0, 0), 0.0);
        // Bytes taken back after a failed upload must not underflow.
        assert_eq!(steady_mbps(&marks, 5.0, 0), 0.0);
    }

    #[test]
    fn floor_is_what_the_link_holds_most_of_the_time() {
        // 80 Mbps from 2 s on, except for one half second at 8 Mbps.
        let mut bytes = 0;
        let marks: Vec<_> = (0..=40)
            .map(|i| {
                let t = i as f64 * 0.25;
                bytes += if t > 4.0 && t <= 4.5 {
                    250_000
                } else {
                    2_500_000
                };
                (t, bytes)
            })
            .collect();
        assert_eq!(floor_mbps(&marks), Some(80.0));
        assert_eq!(floor_mbps(&marks[..12]), None);
    }

    // --- latencies ---

    #[test]
    fn stalls_at_the_end_of_a_window_are_not_lost() {
        let start = Instant::now();
        let at = |s: f64| start + std::time::Duration::from_secs_f64(s);
        // Ten a second for five seconds; from 3.5 s on nothing comes back.
        let probes: Vec<_> = (0..50)
            .map(|i| {
                let sent = i as f64 * 0.1;
                let ms = (sent < 3.45).then_some(20.0);
                Some(Probe {
                    which: 0,
                    sent: at(sent),
                    ms,
                })
            })
            .collect();
        let seen = latencies(&probes, 0, at(5.0), 5.0);
        let waiting = seen.iter().filter(|ms| **ms >= SYN_RETRY_MS).count();
        assert_eq!(seen.len() - waiting, 35);
        assert!((5..=6).contains(&waiting), "{waiting}");
        assert_eq!(split_stalls(&seen).1, waiting);
        // Other targets are kept apart, and short windows keep their answers.
        assert!(latencies(&probes, 1, at(5.0), 5.0).is_empty());
        assert_eq!(latencies(&probes[..5], 0, at(0.5), 0.5), [20.0; 5]);
    }

    // --- Ping::from_samples ---

    #[test]
    fn a_resent_first_packet_is_loss_not_latency() {
        let mut samples = vec![10.0; 28];
        samples.insert(5, 1010.0);
        let p = Ping::from_samples([127, 0, 0, 1].into(), &samples, 30);
        assert_eq!(p.avg_ms, Some(10.0));
        assert_eq!(p.high_ms, Some(10.0));
        // One resent and one that never came back, of 30.
        assert_eq!(p.loss_pct, 6.7);
    }

    #[test]
    fn one_lost_ping_is_not_a_problem() {
        let p = Ping::from_samples([127, 0, 0, 1].into(), &[10.0; 29], 30);
        assert!(p.loss_pct < 5.0);
    }

    // --- is_stable ---

    #[test]
    fn is_stable_needs_enough_samples() {
        assert!(!is_stable(&[50.0, 50.0, 50.0]));
    }

    #[test]
    fn is_stable_flat_tail_is_stable() {
        assert!(is_stable(&[10.0, 40.0, 50.0, 50.5, 50.2, 49.8]));
    }

    #[test]
    fn is_stable_rising_or_zero_is_not() {
        assert!(!is_stable(&[40.0, 44.0, 48.0, 52.0]));
        assert!(!is_stable(&[0.0, 0.0, 0.0, 0.0]));
    }

    // --- build_client ---

    #[test]
    fn build_client_does_not_panic_with_small_timeout() {
        let _client = build_client(1);
    }

    #[test]
    fn build_client_does_not_panic_with_large_timeout() {
        let _client = build_client(300);
    }

    #[test]
    fn build_client_zero_timeout_does_not_panic() {
        let _client = build_client(0);
    }

    // --- build_speed_client ---

    #[test]
    fn build_speed_client_does_not_panic() {
        let _client = build_speed_client(30);
    }

    #[test]
    fn build_speed_client_with_short_timeout() {
        let _client = build_speed_client(5);
    }

    #[test]
    fn build_speed_client_with_long_timeout() {
        let _client = build_speed_client(120);
    }

    // Regression: multiple clients can be constructed independently
    #[test]
    fn build_multiple_clients_succeed() {
        let _c1 = build_speed_client(10);
        let _c2 = build_speed_client(20);
        let _c3 = build_client(10);
    }

    // --- SERVER constant ---

    #[test]
    fn server_constant_name_is_cloudflare() {
        assert_eq!(SERVER.name, "Cloudflare");
    }

    #[test]
    fn server_constant_download_url_contains_placeholder() {
        assert!(SERVER.download_url.contains("{bytes}"));
    }

    #[test]
    fn server_constant_upload_url_is_nonempty() {
        assert!(!SERVER.upload_url.is_empty());
    }

    #[test]
    fn server_constant_host_is_nonempty() {
        assert!(!SERVER.host.is_empty());
    }
}
