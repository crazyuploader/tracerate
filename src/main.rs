mod bufferbloat;
mod cli;
mod dns;
mod families;
mod history;
mod info;
mod live;
mod otlp;
mod output;
mod ratings;
mod regional;
mod router;
mod run;
mod tester;
mod util;
mod verdict;
mod watch;

use std::sync::Arc;

use clap::Parser;

use cli::{Cli, Command};
use live::Live;
use run::{Options, Outcome};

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
    let trend = history::trend(&runs);
    let color = console::colors_enabled();
    for line in output::history_lines(latest, runs.len(), trend.as_ref(), &path, color, width) {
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

/// Restores the terminal on Ctrl-C and exits 130, leaving partial results readable.
fn exit_on_ctrl_c(live: Arc<Live>) {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            live.cancel();
            std::process::exit(130);
        }
    });
}

/// Turns the arguments into a test, and fixes the IP family for the process.
fn options(cli: &Cli) -> Options {
    // Validated by clap, so these cannot fail.
    let url = reqwest::Url::parse(&cli.download_url.replace("{bytes}", "1"))
        .expect("download_url validated by clap");
    let server = &tester::SERVER;

    // Before any client is built: every client and ping reads this.
    let ip_family = match (cli.ipv4, cli.ipv6) {
        (true, _) => Some(("ipv4", std::net::Ipv4Addr::UNSPECIFIED.into())),
        (_, true) => Some(("ipv6", std::net::Ipv6Addr::UNSPECIFIED.into())),
        _ => None,
    };
    if let Some((_, address)) = ip_family {
        let _ = tester::IP_FAMILY.set(address);
    }

    // --combined always runs its full time, so it gets the shorter default too.
    let default_s = if cli.quick || cli.combined {
        10.0
    } else {
        15.0
    };
    Options {
        quick: cli.quick,
        regions: !cli.quick,
        combined: cli.combined,
        duration_s: cli.duration.unwrap_or(default_s),
        fixed_duration: cli.fixed_duration,
        // Under a cap, fewer streams: each stream's buffers and in-flight data
        // add to the overshoot past the cap.
        streams: cli.streams.min(if cli.max_data.is_some() { 4 } else { 32 }),
        max_data_mb: cli.max_data,
        ip_family: ip_family.map(|(name, _)| name),
        download_url: cli.download_url.clone(),
        upload_url: cli.upload_url.clone(),
        server_host: url.host_str().unwrap_or(server.host).to_string(),
        server_port: url.port_or_known_default().unwrap_or(server.port),
        verbose: cli.verbose,
    }
}

/// Sends the result as metrics and returns the exit code of the run.
async fn export(exporter: &otlp::Exporter, opts: &Options, outcome: &Outcome) -> i32 {
    match exporter.send(opts, outcome).await {
        Ok(()) => outcome.exit_code(),
        Err(e) => {
            eprintln!("error: {e}");
            outcome.exit_code_not_sent()
        }
    }
}

/// Runs one test, prints the result and returns the exit code.
async fn test_once(cli: &Cli) -> i32 {
    let opts = options(cli);
    let json = cli.json || cli.output == "json";
    // Redrawing needs a real terminal; the report itself goes to stdout.
    let can_redraw = std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("TERM").is_none_or(|t| t != "dumb");
    let live = Live::start(opts.view(), !json && can_redraw);
    exit_on_ctrl_c(live.clone());

    let outcome = run::run(&opts, &live).await;
    let exit_code = outcome.exit_code();

    // The live frame must be gone before save_run can print a warning.
    let mut view = live.finish();
    // A run that measured nothing would only spoil later comparisons.
    if !cli.no_save && exit_code != 1 {
        view.changes = save_run(&outcome.to_history(&opts));
    }

    if json {
        match serde_json::to_string_pretty(&outcome.to_json()) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("error: failed to serialize output: {e}");
                return 1;
            }
        }
    } else {
        outcome.finish_view(&mut view);
        let width = console::Term::stdout().size().1 as usize;
        for line in view.frame(console::colors_enabled(), width, None) {
            println!("{line}");
        }
    }

    // After the report: a slow collector must not hold it back.
    match &cli.otlp {
        Some(endpoint) => export(&otlp::Exporter::new(endpoint), &opts, &outcome).await,
        None => exit_code,
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if cli.no_color {
        console::set_colors_enabled(false);
        console::set_colors_enabled_stderr(false);
    }
    std::process::exit(match &cli.command {
        None => test_once(&cli).await,
        Some(Command::History { limit, json }) => show_history(*limit as usize, *json),
        Some(Command::Watch {
            every,
            count,
            upload,
            json,
            otlp,
        }) => {
            // The test flags cannot be combined with a subcommand, so these are
            // the defaults apart from what makes the tests light.
            let opts = Options {
                quick: !upload,
                regions: false,
                duration_s: 10.0,
                ..options(&cli)
            };
            let exporter = otlp.as_deref().map(otlp::Exporter::new);
            watch::watch(&opts, *every, *count, *json, exporter).await
        }
        Some(Command::Completions { shell }) => {
            let mut cmd = <Cli as clap::CommandFactory>::command();
            clap_complete::generate(*shell, &mut cmd, "tracerate", &mut std::io::stdout());
            0
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finished test with this download speed and verdict.
    fn outcome(download_mbps: f64, status: &str) -> Outcome {
        Outcome {
            started: chrono::Local::now(),
            duration_s: 10,
            total_bytes: 0,
            info: info::InfoResult {
                ip: None,
                isp: None,
                city: None,
                country: None,
                asn: None,
                colo: None,
                colo_city: None,
            },
            dns: dns::DnsResult {
                system_ms: None,
                public: Vec::new(),
            },
            families: None,
            router: None,
            ratings: Vec::new(),
            bufferbloat: None,
            regions: None,
            result: serde_json::json!({ "download_mbps": download_mbps }),
            summary: verdict::VerdictResult {
                summary: String::default(),
                status: status.to_string(),
                issues: Vec::new(),
            },
        }
    }

    /// Exit codes of a good run, one with a problem and one without a download,
    /// each sent to a server that gives `answer`, or to an address without one.
    async fn exit_codes(answer: Result<(&'static str, &'static str), &str>) -> [i32; 3] {
        let opts = options(&Cli::parse_from(["tracerate"]));
        let mut codes = [0; 3];
        let runs = [(100.0, "healthy"), (100.0, "problem"), (0.0, "problem")];
        for (code, (download_mbps, status)) in codes.iter_mut().zip(runs) {
            let url = match answer {
                Ok((status, body)) => otlp::tests::serve(status, body).await.0,
                Err(endpoint) => endpoint.to_string(),
            };
            let exporter = otlp::Exporter::new(&url);
            *code = export(&exporter, &opts, &outcome(download_mbps, status)).await;
        }
        codes
    }

    #[tokio::test]
    async fn delivered_metrics_keep_the_exit_code() {
        assert_eq!(exit_codes(Ok(("200 OK", "{}"))).await, [0, 3, 1]);
        // A warning without rejected values is not a failure.
        let warned = r#"{"partialSuccess":{"rejectedDataPoints":"0","errorMessage":"slow down"}}"#;
        assert_eq!(exit_codes(Ok(("200 OK", warned))).await, [0, 3, 1]);
    }

    #[tokio::test]
    async fn unsent_metrics_exit_4_unless_nothing_was_measured() {
        let refused = ("503 Service Unavailable", "");
        assert_eq!(exit_codes(Ok(refused)).await, [4, 4, 1]);
        let partial = r#"{"partialSuccess":{"rejectedDataPoints":"2","errorMessage":"too old"}}"#;
        assert_eq!(exit_codes(Ok(("200 OK", partial))).await, [4, 4, 1]);
        // Port 0 never accepts a connection.
        assert_eq!(exit_codes(Err("http://127.0.0.1:0")).await, [4, 4, 1]);
    }
}
