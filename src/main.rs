pub mod bufferbloat;
pub mod history;
pub mod info;
pub mod live;
pub mod output;
pub mod regional;
pub mod tester;
pub mod util;
pub mod verdict;

use clap::builder::styling::{AnsiColor, Style, Styles};
use clap::Parser;

use live::Live;
use output::{Lane, Phase, View};

const HELP_STYLES: Styles = Styles::styled()
    .header(Style::new().bold())
    .usage(Style::new().bold())
    .literal(AnsiColor::Cyan.on_default())
    .placeholder(Style::new().dimmed());

#[derive(Parser)]
#[command(
    name = "tracerate",
    version,
    about = "A no-nonsense CLI internet speed tester",
    styles = HELP_STYLES,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Download only, 10 seconds, no regional latency
    #[arg(long, help_heading = "Test")]
    quick: bool,

    /// Run download and upload at the same time
    #[arg(long, conflicts_with = "quick", help_heading = "Test")]
    combined: bool,

    /// Longest each speed test may run, 1-300 [default: 15, or 10 with --quick or --combined]
    #[arg(
        long,
        value_name = "SECS",
        value_parser = parse_duration,
        allow_negative_numbers = true,
        help_heading = "Test"
    )]
    duration: Option<f64>,

    /// Run the full --duration; never stop early
    #[arg(long, help_heading = "Test")]
    fixed_duration: bool,

    /// Parallel streams, 1-32
    #[arg(
        long,
        value_name = "N",
        default_value_t = 16,
        value_parser = parse_streams,
        allow_negative_numbers = true,
        help_heading = "Test"
    )]
    streams: usize,

    /// Stop after about this much data (uses at most 4 streams)
    #[arg(
        long,
        value_name = "MB",
        value_parser = parse_max_data,
        allow_negative_numbers = true,
        help_heading = "Test"
    )]
    max_data: Option<f64>,

    /// Use IPv4 only
    #[arg(short = '4', long, conflicts_with = "ipv6", help_heading = "Network")]
    ipv4: bool,

    /// Use IPv6 only
    #[arg(short = '6', long, help_heading = "Network")]
    ipv6: bool,

    /// Download URL with a {bytes} placeholder; its host is also used for ping and DNS
    #[arg(
        long,
        value_name = "URL",
        default_value = tester::SERVER.download_url,
        value_parser = parse_download_url,
        help_heading = "Network"
    )]
    download_url: String,

    /// Upload URL, sent POST requests
    #[arg(
        long,
        value_name = "URL",
        default_value = tester::SERVER.upload_url,
        value_parser = parse_http_url,
        help_heading = "Network"
    )]
    upload_url: String,

    /// Output format
    #[arg(
        long,
        value_name = "FORMAT",
        default_value = "pretty",
        value_parser = ["pretty", "json"],
        help_heading = "Output"
    )]
    output: String,

    /// Same as --output json
    #[arg(long, conflicts_with = "output", help_heading = "Output")]
    json: bool,

    /// Also show the test server, streams and ping range
    #[arg(short, long, help_heading = "Output")]
    verbose: bool,

    /// Disable colored output
    #[arg(long, global = true, help_heading = "Output")]
    no_color: bool,

    /// Leave this run out of the history
    #[arg(long, help_heading = "Output")]
    no_save: bool,
}

#[derive(clap::Subcommand)]
enum Command {
    /// List past runs
    History {
        /// How many runs to list
        #[arg(short = 'n', long, value_name = "N", default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,

        /// Print the runs as JSON
        #[arg(long)]
        json: bool,
    },

    /// Print a shell completion script
    Completions { shell: clap_complete::Shell },
}

/// Runs `tracerate history` and returns the exit code.
fn show_history(limit: usize, json: bool) -> i32 {
    let Some(path) = history::path() else {
        eprintln!("error: no home directory to read the history from");
        return 1;
    };
    let runs = match history::load(&path) {
        Ok(runs) => runs,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", path.display());
            return 1;
        }
    };
    let latest = &runs[runs.len().saturating_sub(limit)..];
    if json {
        match serde_json::to_string_pretty(latest) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("error: failed to serialize output: {e}");
                return 1;
            }
        }
        return 0;
    }
    let width = console::Term::stdout().size().1 as usize;
    let path = path.display().to_string();
    for line in output::history_lines(latest, runs.len(), &path, console::colors_enabled(), width) {
        println!("{line}");
    }
    0
}

/// Saves this run and returns how it differs from the last comparable one.
/// Problems are reported but never fail the test.
fn save_run(run: &history::Run) -> Vec<String> {
    let Some(path) = history::path() else {
        return Vec::new();
    };
    let changes = history::load(&path).map(|past| history::changes(&past, run));
    if let Err(e) = history::append(&path, run) {
        eprintln!("warning: cannot save to {}: {e}", path.display());
    }
    changes.unwrap_or_default()
}

/// Exit code when the run finished but the verdict found a problem. Not 2:
/// clap already exits 2 on bad arguments.
const EXIT_PROBLEM: i32 = 3;

fn parse_max_data(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v >= 1.0 && v.is_finite() => Ok(v),
        _ => Err("must be a number of MB, at least 1".into()),
    }
}

fn parse_duration(s: &str) -> Result<f64, String> {
    let v: f64 = s.parse().map_err(|_| format!("`{s}` is not a number"))?;
    if (1.0..=300.0).contains(&v) {
        Ok(v)
    } else {
        Err("must be between 1 and 300 seconds".into())
    }
}

fn parse_http_url(s: &str) -> Result<String, String> {
    let u = reqwest::Url::parse(s).map_err(|e| e.to_string())?;
    match (u.scheme(), u.host_str()) {
        ("http" | "https", Some(_)) => Ok(s.to_string()),
        _ => Err("must be an http(s) URL with a host".into()),
    }
}

fn parse_download_url(s: &str) -> Result<String, String> {
    if !s.contains("{bytes}") {
        return Err("must contain {bytes}".into());
    }
    parse_http_url(&s.replace("{bytes}", "1"))?;
    Ok(s.to_string())
}

fn parse_streams(s: &str) -> Result<usize, String> {
    match s.parse::<usize>() {
        Ok(v) if (1..=32).contains(&v) => Ok(v),
        _ => Err("must be an integer between 1 and 32".into()),
    }
}

/// Sends a speed test's progress to one lane of the live view.
fn lane_progress(
    live: &std::sync::Arc<Live>,
    lane: fn(&mut View) -> Option<&mut Lane>,
) -> Option<Box<dyn Fn(u64, f64) + Send + Sync>> {
    let live = live.clone();
    Some(Box::new(move |bytes, elapsed| {
        live.update(|v| {
            if let Some(lane) = lane(v) {
                lane.progress(bytes, elapsed);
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

/// CLI entrypoint that runs the tracerate measurement flow and prints the results.
///
/// This function parses command-line arguments, performs latency, download, upload,
/// optional combined, bufferbloat, and regional tests according to the CLI flags,
/// assembles a JSON result and a human-friendly summary, and outputs either pretty
/// formatted text or a JSON object depending on the `--output` option.
///
/// # Examples
///
/// ```no_run
/// // Run the compiled binary from a shell to execute the full measurement flow:
/// // $ tracerate --quick --output json
/// ```
#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    if cli.no_color {
        console::set_colors_enabled(false);
        console::set_colors_enabled_stderr(false);
    }

    if let Some(command) = cli.command {
        std::process::exit(match command {
            Command::History { limit, json } => show_history(limit as usize, json),
            Command::Completions { shell } => {
                let mut cmd = <Cli as clap::CommandFactory>::command();
                clap_complete::generate(shell, &mut cmd, "tracerate", &mut std::io::stdout());
                0
            }
        });
    }

    // Validated by the clap parsers above, so these cannot fail.
    let server_url = reqwest::Url::parse(&cli.download_url.replace("{bytes}", "1"))
        .expect("download_url validated by clap");
    let server_host = server_url
        .host_str()
        .unwrap_or(tester::SERVER.host)
        .to_string();
    let server_port = server_url
        .port_or_known_default()
        .unwrap_or(tester::SERVER.port);

    // Before any client is built: every client and ping reads this.
    if cli.ipv4 || cli.ipv6 {
        let family = if cli.ipv4 {
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
        } else {
            std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
        };
        let _ = tester::IP_FAMILY.set(family);
    }

    // --combined always runs its full time, so it gets the shorter default too.
    let short = cli.quick || cli.combined;
    let duration_s = cli.duration.unwrap_or(if short { 10.0 } else { 15.0 });
    let test_upload = !cli.quick;
    let test_regions = !cli.quick;
    let test_combined = cli.combined;
    let json = cli.json || cli.output == "json";

    // Under a cap, fewer streams: each stream's buffers and in-flight data
    // add to the overshoot past the cap.
    let streams = if cli.max_data.is_some() {
        cli.streams.min(4)
    } else {
        cli.streams
    };

    let view = View {
        download: Lane::new(duration_s),
        upload: test_upload.then(|| Lane::new(duration_s)),
        combined: test_combined,
        status: "Measuring latency",
        verbose: cli.verbose,
        ..Default::default()
    };
    // Redrawing needs a real terminal; the report itself goes to stdout.
    let can_redraw = std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("TERM").is_none_or(|t| t != "dumb");
    let live = Live::start(view, !json && can_redraw);

    // Leave the partial results readable and the cursor visible, then exit 130.
    tokio::spawn({
        let live = live.clone();
        async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                live.cancel();
                std::process::exit(130);
            }
        }
    });

    let test_start = chrono::Local::now();
    let test_start_instant = std::time::Instant::now();

    // ISP lookup, DNS timing, and the ping baseline are independent — run
    // them concurrently.
    let (info, dns_ms, ping) = tokio::join!(
        info::get_ip_info(),
        info::measure_dns(&server_host),
        tester::ping(&server_host, server_port, 10),
    );

    live.update(|v| {
        v.info = Some(info.clone());
        v.ping = Some(ping.clone());
        v.dns_ms = Some(dns_ms);
        // The server is always Cloudflare unless a custom URL says otherwise.
        if cli.verbose || server_host != tester::SERVER.host {
            let ip = ping.ip.map_or("unresolved".into(), |ip| ip.to_string());
            v.server = vec![server_host.clone(), ip, format!("{streams} streams")];
        }
    });

    // Data cap in bytes, shared between the speed tests (bytes_to_mb uses MiB).
    let max_bytes = cli.max_data.map(|mb| (mb * 1_048_576.0) as u64);
    let window = |stable_stop: bool, max_bytes: Option<u64>| tester::Window {
        duration_s,
        stable_stop: stable_stop && !cli.fixed_duration,
        max_bytes,
        probe: ping.ip.map(|ip| std::net::SocketAddr::new(ip, server_port)),
    };

    // Stable stop is off for --combined: one direction ending early would
    // leave the other measured without the load the mode exists for.
    let (download, upload) = if test_combined {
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
                &cli.download_url,
                streams,
                &w,
                lane_progress(&live, download_lane),
            ),
            tester::upload(
                &cli.upload_url,
                streams,
                &w,
                lane_progress(&live, upload_lane),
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
            &cli.download_url,
            streams,
            &window(true, dl_cap),
            lane_progress(&live, download_lane),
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
                &cli.upload_url,
                streams,
                &window(true, ul_cap),
                lane_progress(&live, upload_lane),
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
        &download.loaded_ms,
        upload.as_ref().map_or(&[][..], |u| &u.loaded_ms),
    );

    live.update(|v| {
        v.download.finish(&download);
        if let (Some(lane), Some(ul)) = (upload_lane(v), &upload) {
            lane.finish(ul);
        }
        v.bufferbloat = bufferbloat.clone();
        v.status = "Pinging regions around the world";
    });

    let regions = if test_regions {
        Some(regional::ping_regions().await)
    } else {
        None
    };

    let upload_mbps = upload.as_ref().map(|u| u.mbps);
    let combined_bytes =
        test_combined.then(|| download.bytes + upload.as_ref().map_or(0, |u| u.bytes));
    let total_data_mb = util::bytes_to_mb(speed_bytes);

    let result = serde_json::json!({
        "name": tester::SERVER.name,
        "mode": if test_combined { "combined" } else { "sequential" },
        "server_host": server_host,
        "server_ip": ping.ip.map(|ip| ip.to_string()),
        "streams": streams,
        "ping_ms": ping.avg_ms,
        "ping_low_ms": ping.low_ms,
        "ping_high_ms": ping.high_ms,
        "packet_loss": ping.loss_pct,
        "jitter_ms": ping.jitter_ms,
        "download_mbps": download_mbps,
        "download_bytes": download.bytes,
        "download_duration_s": util::round1(download.elapsed_s),
        "upload_mbps": upload_mbps,
        "upload_bytes": upload.as_ref().map_or(0, |u| u.bytes),
        "upload_duration_s": upload.as_ref().map(|u| util::round1(u.elapsed_s)),
        "combined_download_mbps": combined_bytes.map(|_| download_mbps),
        "combined_upload_mbps": combined_bytes.and(upload_mbps),
        "combined_bytes": combined_bytes,
        "warmup_bytes": download.warmup_bytes + upload.as_ref().map_or(0, |u| u.warmup_bytes),
        "total_data_mb": util::round1(total_data_mb),
        "max_data_mb": cli.max_data,
        "ip_family": if cli.ipv4 { Some("ipv4") } else if cli.ipv6 { Some("ipv6") } else { None },
        "error": null,
    });

    let summary = verdict::analyze(&result, bufferbloat.as_ref());

    let started_at = test_start.format("%Y-%m-%d %H:%M:%S").to_string();
    let test_duration = test_start_instant.elapsed().as_secs_f64().round() as u64;

    // Exit 1: no download data at all. Exit 3: finished, but the verdict found a problem.
    let exit_code = if download_mbps <= 0.0 {
        1
    } else if summary.status == "problem" {
        EXIT_PROBLEM
    } else {
        0
    };

    let past_run = history::Run {
        at: test_start.to_rfc3339(),
        mode: match (cli.quick, cli.combined) {
            (true, _) => "quick",
            (_, true) => "combined",
            _ => "sequential",
        }
        .to_string(),
        server: server_host.clone(),
        ip_family: result["ip_family"].as_str().map(String::from),
        max_data_mb: cli.max_data,
        asn: info.asn.clone(),
        isp: info.isp.clone(),
        download_mbps,
        upload_mbps,
        ping_ms: ping.avg_ms,
        loaded_ms: bufferbloat.as_ref().map(|bb| bb.loaded_ms),
        grade: bufferbloat.as_ref().map(|bb| bb.grade.clone()),
    };
    // The live frame must be gone before save_run can print a warning.
    let mut view = live.finish();
    // A run that measured nothing would only spoil later comparisons.
    if !cli.no_save && download_mbps > 0.0 {
        view.changes = save_run(&past_run);
    }

    if json {
        let output = serde_json::json!({
            "info": info,
            "dns_ms": dns_ms,
            "started_at": started_at,
            "duration_s": test_duration,
            "result": result,
            "bufferbloat": bufferbloat,
            "regions": regions,
            "summary": summary,
        });
        match serde_json::to_string_pretty(&output) {
            Ok(s) => println!("{}", s),
            Err(e) => {
                eprintln!("error: failed to serialize output: {}", e);
                std::process::exit(1);
            }
        }
        std::process::exit(exit_code);
    }

    view.regions = regions;
    view.summary = Some(summary);
    view.started_at = started_at;
    view.duration_s = test_duration;
    view.total_bytes = speed_bytes;
    let width = console::Term::stdout().size().1 as usize;
    for line in view.frame(console::colors_enabled(), width, None) {
        println!("{line}");
    }

    std::process::exit(exit_code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_bounds() {
        for ok in ["1", "15", "300", "2.5"] {
            assert!(parse_duration(ok).is_ok(), "{ok}");
        }
        for bad in ["0", "-1", "301", "NaN", "inf", "abc"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn url_parsers() {
        assert!(parse_download_url("https://h.example/d?b={bytes}").is_ok());
        assert!(parse_download_url("https://h.example/d").is_err());
        assert!(parse_download_url("ftp://h.example/{bytes}").is_err());
        assert!(parse_http_url("https://h.example/up").is_ok());
        assert!(parse_http_url("nope").is_err());
    }

    #[test]
    fn parse_streams_bounds() {
        assert_eq!(parse_streams("1"), Ok(1));
        assert_eq!(parse_streams("32"), Ok(32));
        for bad in ["0", "33", "-1", "x"] {
            assert!(parse_streams(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn json_shorthand_and_subcommands_parse() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["tracerate"], args].concat());
        assert!(parse(&["--json"]).unwrap().json);
        assert!(parse(&["--json", "--output", "pretty"]).is_err());
        assert!(parse(&["history", "-n", "5", "--json"]).is_ok());
        assert!(parse(&["history", "-n", "0"]).is_err());
        assert!(parse(&["completions", "zsh"]).is_ok());
        assert!(parse(&["completions", "nope"]).is_err());
        // A test flag before a subcommand would be silently ignored.
        assert!(parse(&["--quick", "history"]).is_err());
    }

    #[test]
    fn combined_conflicts_with_quick() {
        let err = Cli::try_parse_from(["tracerate", "--quick", "--combined"])
            .err()
            .expect("must be rejected");
        // The documented exit code for invalid arguments.
        assert_eq!(err.exit_code(), 2);
    }
}
