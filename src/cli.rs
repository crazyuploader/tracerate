//! Command-line arguments.

use clap::builder::styling::{AnsiColor, Style, Styles};
use clap::Parser;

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
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Download only, 10 seconds, no regional latency
    #[arg(long, help_heading = "Test")]
    pub quick: bool,

    /// Run download and upload at the same time
    #[arg(long, conflicts_with = "quick", help_heading = "Test")]
    pub combined: bool,

    /// Longest each speed test may run, 1-300 [default: 15, or 10 with --quick or --combined]
    #[arg(
        long,
        value_name = "SECS",
        value_parser = parse_duration,
        allow_negative_numbers = true,
        help_heading = "Test"
    )]
    pub duration: Option<f64>,

    /// Run the full --duration; never stop early
    #[arg(long, help_heading = "Test")]
    pub fixed_duration: bool,

    /// Parallel streams, 1-32
    #[arg(
        long,
        value_name = "N",
        default_value_t = 16,
        value_parser = parse_streams,
        allow_negative_numbers = true,
        help_heading = "Test"
    )]
    pub streams: usize,

    /// Stop after about this much data (uses at most 4 streams)
    #[arg(
        long,
        value_name = "MB",
        value_parser = parse_max_data,
        allow_negative_numbers = true,
        help_heading = "Test"
    )]
    pub max_data: Option<f64>,

    /// Use IPv4 only
    #[arg(short = '4', long, conflicts_with = "ipv6", help_heading = "Network")]
    pub ipv4: bool,

    /// Use IPv6 only
    #[arg(short = '6', long, help_heading = "Network")]
    pub ipv6: bool,

    /// Download URL with a {bytes} placeholder; its host is also used for ping and DNS
    #[arg(
        long,
        value_name = "URL",
        default_value = crate::tester::SERVER.download_url,
        value_parser = parse_download_url,
        help_heading = "Network"
    )]
    pub download_url: String,

    /// Upload URL, sent POST requests
    #[arg(
        long,
        value_name = "URL",
        default_value = crate::tester::SERVER.upload_url,
        value_parser = parse_http_url,
        help_heading = "Network"
    )]
    pub upload_url: String,

    /// Output format
    #[arg(
        long,
        value_name = "FORMAT",
        default_value = "pretty",
        value_parser = ["pretty", "json"],
        help_heading = "Output"
    )]
    pub output: String,

    /// Same as --output json
    #[arg(long, conflicts_with = "output", help_heading = "Output")]
    pub json: bool,

    /// Also show the test server, streams and ping range
    #[arg(short, long, help_heading = "Output")]
    pub verbose: bool,

    /// Disable colored output
    #[arg(long, global = true, help_heading = "Output")]
    pub no_color: bool,

    /// Send the result as OpenTelemetry metrics [default URL: $OTEL_EXPORTER_OTLP_ENDPOINT]
    #[arg(
        long,
        value_name = "URL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        value_parser = parse_otlp_url,
        help_heading = "Output"
    )]
    pub otlp: Option<String>,

    /// Leave this run out of the history
    #[arg(long, help_heading = "Output")]
    pub no_save: bool,
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// List past runs
    History {
        /// How many runs to list
        #[arg(short = 'n', long, value_name = "N", default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,

        /// Print the runs as JSON
        #[arg(long)]
        json: bool,
    },

    /// Test again and again, and warn when the speed drops
    Watch {
        /// Time from one test to the next, such as 90s, 30m or 2h
        #[arg(long, value_name = "TIME", default_value = "30m", value_parser = parse_every)]
        every: std::time::Duration,

        /// Stop after this many tests
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        count: Option<u32>,

        /// Also test upload
        #[arg(long)]
        upload: bool,

        /// Print one JSON object per test and line
        #[arg(long)]
        json: bool,

        /// Send each result as OpenTelemetry metrics [default URL: $OTEL_EXPORTER_OTLP_ENDPOINT]
        #[arg(
            long,
            value_name = "URL",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "",
            value_parser = parse_otlp_url
        )]
        otlp: Option<String>,
    },

    /// Print a shell completion script
    Completions { shell: clap_complete::Shell },
}

/// A time such as "90s", "30m" or "2h", at least one minute.
fn parse_every(s: &str) -> Result<std::time::Duration, String> {
    let wrong = || "must be a time such as 90s, 30m or 2h".to_string();
    let unit = s.chars().last().ok_or_else(wrong)?;
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return Err(wrong()),
    };
    let number: u32 = s[..s.len() - 1].parse().map_err(|_| wrong())?;
    match u64::from(number) * seconds {
        60.. => Ok(std::time::Duration::from_secs(u64::from(number) * seconds)),
        _ => Err("must be at least 60s".to_string()),
    }
}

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

/// Empty for a bare `--otlp`: the environment names the endpoint then.
fn parse_otlp_url(s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Ok(String::default());
    }
    parse_http_url(s)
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
    fn parse_every_units_and_bounds() {
        let secs = |s| parse_every(s).map(|d| d.as_secs());
        assert_eq!(secs("90s"), Ok(90));
        assert_eq!(secs("30m"), Ok(1800));
        assert_eq!(secs("2h"), Ok(7200));
        for bad in [
            "",
            "30",
            "m",
            "-5m",
            "1.5h",
            "59s",
            "0m",
            "5µ",
            "99999999999h",
        ] {
            assert!(parse_every(bad).is_err(), "{bad}");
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
        assert_eq!(parse(&["--otlp"]).unwrap().otlp.unwrap(), "");
        assert_eq!(
            parse(&["--otlp=http://h:1"]).unwrap().otlp.unwrap(),
            "http://h:1"
        );
        assert!(parse(&["--otlp=h:1"]).is_err());
        assert!(parse(&["watch", "--every", "1h", "--otlp"]).is_ok());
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
