//! One complete test, from the first ping to the verdict.

use std::sync::Arc;

use crate::bufferbloat::{self, BufferbloatResult};
use crate::dns::{self, DnsResult};
use crate::families::{self, Families};
use crate::history;
use crate::info::{self, InfoResult};
use crate::live::Live;
use crate::output::{Lane, Phase, View};
use crate::ratings::{self, Facts, Rating};
use crate::regional::{self, RegionResult};
use crate::router::{self, RouterResult};
use crate::tester::{self, Ping, Targets};
use crate::util;
use crate::verdict::{self, VerdictResult};

/// Exit code when the run finished but the verdict found a problem. Not 2:
/// clap already exits 2 on bad arguments.
const EXIT_PROBLEM: i32 = 3;

/// Exit code when `--otlp` could not deliver all metrics of a finished run.
const EXIT_NOT_SENT: i32 = 4;

/// Idle pings: enough that a single lost one stays under the 5% the verdict
/// calls packet loss.
const IDLE_PINGS: usize = 30;

/// What to test and how.
pub struct Options {
    /// Skip the upload.
    pub quick: bool,
    pub regions: bool,
    pub combined: bool,
    pub duration_s: f64,
    pub fixed_duration: bool,
    pub streams: usize,
    pub max_data_mb: Option<f64>,
    pub ip_family: Option<&'static str>,
    pub download_url: String,
    pub upload_url: String,
    /// Host and port of `download_url`, also pinged.
    pub server_host: String,
    pub server_port: u16,
    pub verbose: bool,
}

/// Everything one test measured.
pub struct Outcome {
    pub started: chrono::DateTime<chrono::Local>,
    pub duration_s: u64,
    pub total_bytes: u64,
    pub info: InfoResult,
    pub dns: DnsResult,
    /// `None` when `-4` or `-6` picks one, or the host has no address.
    pub families: Option<Families>,
    pub router: Option<RouterResult>,
    pub ratings: Vec<Rating>,
    pub bufferbloat: Option<BufferbloatResult>,
    pub regions: Option<Vec<RegionResult>>,
    /// The `result` object of the JSON output.
    pub result: serde_json::Value,
    pub summary: VerdictResult,
}

impl Options {
    /// The empty report this test will fill in.
    pub fn view(&self) -> View {
        View {
            download: Lane::new(self.duration_s),
            upload: (!self.quick).then(|| Lane::new(self.duration_s)),
            combined: self.combined,
            status: "Measuring latency",
            verbose: self.verbose,
            ..Default::default()
        }
    }

    /// Kind of test, for the history: only runs of one kind compare.
    pub fn mode(&self) -> &'static str {
        match (self.quick, self.combined) {
            (true, _) => "quick",
            (_, true) => "combined",
            _ => "sequential",
        }
    }
}

impl Outcome {
    fn number(&self, key: &str) -> Option<f64> {
        self.result[key].as_f64()
    }

    /// Exit 1: no download data at all. Exit 3: finished, but the verdict found a problem.
    pub fn exit_code(&self) -> i32 {
        if self.number("download_mbps").unwrap_or(0.0) <= 0.0 {
            1
        } else if self.summary.status == "problem" {
            EXIT_PROBLEM
        } else {
            0
        }
    }

    /// The exit code when the metrics did not all arrive. Exit 1 stays: having
    /// measured nothing is the bigger failure.
    pub fn exit_code_not_sent(&self) -> i32 {
        match self.exit_code() {
            1 => 1,
            _ => EXIT_NOT_SENT,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "info": self.info,
            "dns_ms": self.dns.system_ms,
            "dns": self.dns,
            "ip_versions": self.families,
            "router": self.router,
            "ratings": self.ratings,
            "started_at": self.started_at(),
            "duration_s": self.duration_s,
            "result": self.result,
            "bufferbloat": self.bufferbloat,
            "regions": self.regions,
            "summary": self.summary,
        })
    }

    fn started_at(&self) -> String {
        self.started.format("%Y-%m-%d %H:%M:%S").to_string()
    }

    pub fn to_history(&self, opts: &Options) -> history::Run {
        let bb = self.bufferbloat.as_ref();
        history::Run {
            at: self.started.to_rfc3339(),
            mode: opts.mode().to_string(),
            server: opts.server_host.clone(),
            ip_family: opts.ip_family.map(String::from),
            max_data_mb: opts.max_data_mb,
            asn: self.info.asn.clone(),
            isp: self.info.isp.clone(),
            download_mbps: self.number("download_mbps").unwrap_or(0.0),
            upload_mbps: self.number("upload_mbps"),
            ping_ms: self.number("ping_ms"),
            loaded_ms: bb.map(|bb| bb.loaded_ms),
            grade: bb.map(|bb| bb.grade.clone()),
        }
    }

    /// Completes the report the live view was drawing.
    pub fn finish_view(&self, view: &mut View) {
        view.started_at = self.started_at();
        view.duration_s = self.duration_s;
        view.total_bytes = self.total_bytes;
        view.ratings.clone_from(&self.ratings);
        view.regions.clone_from(&self.regions);
        view.summary = Some(self.summary.clone());
    }
}

/// Sends a speed test's progress to one lane of the live view.
fn lane_progress(
    live: &Arc<Live>,
    lane: fn(&mut View) -> Option<&mut Lane>,
) -> Option<tester::ProgressCallback> {
    let live = live.clone();
    Some(Box::new(move |progress| {
        live.update(|v| {
            if let Some(lane) = lane(v) {
                lane.progress(progress);
            }
        })
    }))
}

fn download_lane(v: &mut View) -> Option<&mut Lane> {
    Some(&mut v.download)
}

fn upload_lane(v: &mut View) -> Option<&mut Lane> {
    v.upload.as_mut()
}

/// Runs the whole test, showing progress in `live`.
pub async fn run(opts: &Options, live: &Arc<Live>) -> Outcome {
    let (server_host, server_port) = (&opts.server_host, opts.server_port);
    let (streams, duration_s) = (opts.streams, opts.duration_s);
    let test_upload = !opts.quick;

    let test_start = chrono::Local::now();
    let test_start_instant = std::time::Instant::now();

    // ISP lookup, DNS timing, and the ping baseline are independent — run
    // them concurrently.
    let addresses = tester::resolve_all(server_host, server_port).await;
    let (info, dns, router, (server, ping, families)) =
        tokio::join!(info::get_ip_info(), dns::measure(), router::find(), async {
            let Some(first) = addresses.first() else {
                return (None, Ping::failed(), None);
            };
            let (addr, ping, families) = families::compare(*first, &addresses, IDLE_PINGS).await;
            let both = opts.ip_family.is_none().then_some(families);
            (Some(addr), ping, both)
        });
    let (router_addr, mut router) = router.unzip();

    live.update(|v| {
        v.info = Some(info.clone());
        v.ping = Some(ping.clone());
        v.dns = Some(dns.clone());
        v.families.clone_from(&families);
        v.router.clone_from(&router);
        // The server is always Cloudflare unless a custom URL says otherwise.
        if opts.verbose || server_host != tester::SERVER.host {
            let ip = ping.ip.map_or("unresolved".into(), |ip| ip.to_string());
            v.server = vec![server_host.clone(), ip, format!("{streams} streams")];
        }
    });

    // Data cap in bytes, shared between the speed tests (bytes_to_mb uses MiB).
    let max_bytes = opts.max_data_mb.map(|mb| (mb * 1_048_576.0) as u64);
    let window = |stable_stop: bool, max_bytes: Option<u64>| tester::Window {
        duration_s,
        stable_stop: stable_stop && !opts.fixed_duration,
        max_bytes,
        targets: Targets {
            server,
            control: server.map(tester::control_address),
            router: router_addr,
        },
    };

    // Stable stop is off for --combined: one direction ending early would
    // leave the other measured without the load the mode exists for.
    let (download, upload) = if opts.combined {
        let w = window(false, max_bytes.map(|m| m / 2));
        live.update(|v| {
            v.status = "Testing download and upload together";
            v.download.phase = Phase::WarmUp;
            if let Some(lane) = upload_lane(v) {
                lane.phase = Phase::WarmUp;
            }
        });
        let (dl, ul) = tokio::join!(
            tester::download(
                &opts.download_url,
                streams,
                &w,
                lane_progress(live, download_lane),
            ),
            tester::upload(
                &opts.upload_url,
                streams,
                &w,
                lane_progress(live, upload_lane),
            ),
        );
        (dl, Some(ul))
    } else {
        live.update(|v| {
            v.status = "Testing download";
            v.download.phase = Phase::WarmUp;
        });
        // Half the cap for download when upload follows; upload gets what is left.
        let dl_cap = if test_upload {
            max_bytes.map(|m| m / 2)
        } else {
            max_bytes
        };
        let dl = tester::download(
            &opts.download_url,
            streams,
            &window(true, dl_cap),
            lane_progress(live, download_lane),
        )
        .await;

        let ul = if test_upload {
            live.update(|v| {
                v.status = "Testing upload";
                v.download.finish(&dl);
                if let Some(lane) = upload_lane(v) {
                    lane.phase = Phase::WarmUp;
                }
            });
            let ul_cap = max_bytes.map(|m| m.saturating_sub(dl.bytes + dl.warmup_bytes));
            let ul = tester::upload(
                &opts.upload_url,
                streams,
                &window(true, ul_cap),
                lane_progress(live, upload_lane),
            )
            .await;
            Some(ul)
        } else {
            None
        };
        (dl, ul)
    };
    let download_mbps = download.mbps;
    let speed_bytes = download.bytes
        + download.warmup_bytes
        + upload.as_ref().map_or(0, |u| u.bytes + u.warmup_bytes);

    // Graded from pings taken during the speed tests; no extra data used.
    let bufferbloat = bufferbloat::from_samples(
        ping.low_ms,
        &download.loaded,
        upload.as_ref().map(|u| &u.loaded),
    );

    if let Some(router) = &mut router {
        router.add_loaded(bufferbloat.as_ref(), &download, upload.as_ref());
    }

    live.update(|v| {
        v.router.clone_from(&router);
        v.download.finish(&download);
        if let (Some(lane), Some(ul)) = (upload_lane(v), &upload) {
            lane.finish(ul);
        }
        v.bufferbloat.clone_from(&bufferbloat);
        v.status = "Pinging regions around the world";
    });

    let regions = if opts.regions {
        Some(regional::ping_regions().await)
    } else {
        None
    };

    let upload_mbps = upload.as_ref().map(|u| u.mbps);
    let combined_bytes = opts
        .combined
        .then(|| download.bytes + upload.as_ref().map_or(0, |u| u.bytes));
    let total_data_mb = util::bytes_to_mb(speed_bytes);

    let result = serde_json::json!({
        "name": tester::SERVER.name,
        "mode": if opts.combined { "combined" } else { "sequential" },
        "server_host": server_host,
        "server_ip": ping.ip.map(|ip| ip.to_string()),
        "streams": streams,
        "ping_ms": ping.avg_ms,
        "ping_low_ms": ping.low_ms,
        "ping_high_ms": ping.high_ms,
        "packet_loss": ping.loss_pct,
        "jitter_ms": ping.jitter_ms,
        "download_mbps": download_mbps,
        "download_floor_mbps": download.floor_mbps,
        "download_bytes": download.bytes,
        "download_duration_s": util::round1(download.elapsed_s),
        "upload_mbps": upload_mbps,
        "upload_floor_mbps": upload.as_ref().and_then(|u| u.floor_mbps),
        "upload_bytes": upload.as_ref().map_or(0, |u| u.bytes),
        "upload_duration_s": upload.as_ref().map(|u| util::round1(u.elapsed_s)),
        "combined_download_mbps": combined_bytes.map(|_| download_mbps),
        "combined_upload_mbps": combined_bytes.and(upload_mbps),
        "combined_bytes": combined_bytes,
        "warmup_bytes": download.warmup_bytes + upload.as_ref().map_or(0, |u| u.warmup_bytes),
        "total_data_mb": util::round1(total_data_mb),
        "max_data_mb": opts.max_data_mb,
        "ip_family": opts.ip_family,
        "error": null,
    });

    let graded = bufferbloat.as_ref().filter(|bb| bb.is_graded());
    let ratings = ratings::rate(&Facts {
        download_mbps,
        upload_mbps,
        ping_ms: ping.avg_ms,
        jitter_ms: ping.jitter_ms,
        loss_pct: ping.loss_pct,
        loaded_ms: graded.map(|bb| bb.loaded_ms),
        loaded_jitter_ms: graded.map(|bb| bb.loaded_jitter_ms),
    });

    let issues: Vec<String> = [
        router.as_ref().and_then(RouterResult::issue),
        dns.issue(),
        families.as_ref().and_then(Families::issue),
    ]
    .into_iter()
    .flatten()
    .collect();
    let summary = verdict::analyze(&result, bufferbloat.as_ref(), issues);

    Outcome {
        started: test_start,
        duration_s: test_start_instant.elapsed().as_secs_f64().round() as u64,
        total_bytes: speed_bytes,
        info,
        dns,
        families,
        router,
        ratings,
        bufferbloat,
        regions,
        result,
        summary,
    }
}
