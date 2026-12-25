//! Sends results as OpenTelemetry metrics, over OTLP/HTTP with JSON encoding.
//! See <https://opentelemetry.io/docs/specs/otlp/> and, for the environment
//! variables, <https://opentelemetry.io/docs/specs/otel/protocol/exporter/>.

use std::time::Duration;

use serde_json::{json, Value};

use crate::run::{Options, Outcome};
use crate::util;

const DEFAULT_ENDPOINT: &str = "http://localhost:4318";
const METRICS_PATH: &str = "v1/metrics";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Where to send metrics, and with which headers.
pub struct Exporter {
    url: String,
    /// May hold access keys: never print these.
    headers: Vec<(String, String)>,
    resource: Vec<(String, String)>,
}

impl Exporter {
    /// `endpoint` is the value of `--otlp`; empty means the environment decides.
    pub fn new(endpoint: &str) -> Self {
        Self::from_lookup(endpoint, |name| {
            std::env::var(name).ok().filter(|v| !v.is_empty())
        })
    }

    fn from_lookup(endpoint: &str, env: impl Fn(&str) -> Option<String>) -> Self {
        let url = if !endpoint.is_empty() {
            metrics_url(endpoint)
        } else if let Some(url) = env("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT") {
            // The specification says to use this one exactly as given.
            url
        } else {
            let base = env("OTEL_EXPORTER_OTLP_ENDPOINT");
            metrics_url(base.as_deref().unwrap_or(DEFAULT_ENDPOINT))
        };
        let headers = env("OTEL_EXPORTER_OTLP_METRICS_HEADERS")
            .or_else(|| env("OTEL_EXPORTER_OTLP_HEADERS"))
            .unwrap_or_default();

        let mut resource = pairs(&env("OTEL_RESOURCE_ATTRIBUTES").unwrap_or_default());
        let mut set = |key: &str, value: String| {
            resource.retain(|(k, _)| k != key);
            resource.push((key.to_string(), value));
        };
        set("service.version", env!("CARGO_PKG_VERSION").to_string());
        if let Some(name) = env("OTEL_SERVICE_NAME") {
            set("service.name", name);
        }
        if !resource.iter().any(|(k, _)| k == "service.name") {
            resource.push(("service.name".to_string(), "tracerate".to_string()));
        }
        Self {
            url,
            headers: pairs(&headers),
            resource,
        }
    }

    /// Sends one result. The error is ready to show and holds no header.
    pub async fn send(&self, opts: &Options, outcome: &Outcome) -> Result<(), String> {
        self.post(&self.payload(opts, outcome)).await
    }

    async fn post(&self, payload: &Value) -> Result<(), String> {
        let failed = |why: String| {
            let why = self.without_secrets(why);
            format!("cannot send metrics to {}: {why}", public_url(&self.url))
        };
        // Not the client of the speed tests: that one is bound to the address
        // family under test. Redirects could carry the keys to another host.
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| failed(e.to_string()))?;
        let mut request = client.post(&self.url).json(payload);
        for (key, value) in &self.headers {
            request = request.header(key, value);
        }
        let response = request
            .send()
            .await
            .map_err(|e| failed(root_cause(&e.without_url())))?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(format!("the server answered {status}")));
        }
        // Accepted, but perhaps not all of it. An empty or non-JSON answer, which
        // some collectors give, reports no rejection.
        let body = response
            .bytes()
            .await
            .map_err(|e| failed(root_cause(&e.without_url())))?;
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let partial = &body["partialSuccess"];
        let rejected = match &partial["rejectedDataPoints"] {
            Value::String(n) => n.parse().unwrap_or(0),
            n => n.as_u64().unwrap_or(0),
        };
        if rejected > 0 {
            let why = partial["errorMessage"]
                .as_str()
                .unwrap_or("no reason given");
            return Err(failed(format!("{rejected} values rejected: {why}")));
        }
        Ok(())
    }

    /// Hides header values that a server repeats in its error message.
    fn without_secrets(&self, text: String) -> String {
        self.headers
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .fold(text, |text, (_, value)| text.replace(value, "***"))
    }

    fn payload(&self, opts: &Options, outcome: &Outcome) -> Value {
        let nanos = outcome.started.timestamp_nanos_opt().unwrap_or(0);
        // 64-bit integers are strings in this encoding.
        let time = nanos.to_string();
        let info = &outcome.info;
        let common: Vec<(&str, &str)> = [
            ("tracerate.mode", Some(opts.mode())),
            ("server.address", Some(opts.server_host.as_str())),
            ("network.isp", info.isp.as_deref()),
            ("network.asn", info.asn.as_deref()),
            ("cloudflare.colo", info.colo.as_deref()),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect();
        let gauge = |name: &str, unit: &str, points: Vec<Value>| json!({ "name": name, "unit": unit, "gauge": { "dataPoints": points } });
        let point = |value: f64, extra: &[(&str, &str)]| {
            json!({
                "timeUnixNano": time,
                "asDouble": value,
                "attributes": attributes(common.iter().chain(extra).copied()),
            })
        };

        let number = |key: &str| outcome.result[key].as_f64();
        // 0 Mbps means the test failed, which tracerate.up reports.
        let speed = |key: &str| number(key).filter(|mbps| *mbps > 0.0).map(|m| m * 1e6);
        // Here 0 is a finding: the transfer kept stopping.
        let floor = |key: &str| number(key).map(|m| m * 1e6);
        let bloat = outcome.bufferbloat.as_ref();
        let router = outcome.router.as_ref();
        let up = if speed("download_mbps").is_some() {
            1.0
        } else {
            0.0
        };
        let mut metrics: Vec<Value> = [
            ("tracerate.up", "1", Some(up)),
            ("tracerate.download.speed", "bit/s", speed("download_mbps")),
            (
                "tracerate.download.floor",
                "bit/s",
                floor("download_floor_mbps"),
            ),
            ("tracerate.upload.speed", "bit/s", speed("upload_mbps")),
            (
                "tracerate.upload.floor",
                "bit/s",
                floor("upload_floor_mbps"),
            ),
            ("tracerate.ping.latency", "ms", number("ping_ms")),
            ("tracerate.ping.jitter", "ms", number("jitter_ms")),
            ("tracerate.ping.loss", "%", number("packet_loss")),
            ("tracerate.loaded.latency", "ms", bloat.map(|b| b.loaded_ms)),
            (
                "tracerate.loaded.added_latency",
                "ms",
                bloat.map(|b| b.delta_ms),
            ),
            (
                "tracerate.loaded.jitter",
                "ms",
                bloat.map(|b| b.loaded_jitter_ms),
            ),
            (
                "tracerate.loaded.stalled",
                "%",
                bloat.map(|b| b.stalled_pct),
            ),
            ("tracerate.router.latency", "ms", router.map(|r| r.idle_ms)),
            ("tracerate.dns.latency", "ms", outcome.dns.system_ms),
            (
                "tracerate.data.used",
                "By",
                Some(outcome.total_bytes as f64),
            ),
        ]
        .into_iter()
        .filter_map(|(name, unit, value)| Some(gauge(name, unit, vec![point(value?, &[])])))
        .collect();

        let regions: Vec<Value> = outcome
            .regions
            .iter()
            .flatten()
            .filter_map(|r| {
                let place = [
                    ("region.city", r.city.as_str()),
                    ("region.country", r.code.as_str()),
                ];
                r.ms.map(|ms| point(ms, &place))
            })
            .collect();
        if !regions.is_empty() {
            metrics.push(gauge("tracerate.region.latency", "ms", regions));
        }

        let resource = self.resource.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        json!({
            "resourceMetrics": [{
                "resource": { "attributes": attributes(resource) },
                "scopeMetrics": [{
                    "scope": { "name": "tracerate", "version": env!("CARGO_PKG_VERSION") },
                    "metrics": metrics,
                }],
            }],
        })
    }
}

fn attributes<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<Value> {
    pairs
        .map(|(key, value)| json!({ "key": key, "value": { "stringValue": value } }))
        .collect()
}

/// Appends the metrics path to a base URL, unless it is already there.
fn metrics_url(base: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(base) else {
        // Sending will fail and say why.
        return base.to_string();
    };
    let path = url.path().trim_end_matches('/');
    if !path.ends_with(METRICS_PATH) {
        let path = format!("{path}/{METRICS_PATH}");
        url.set_path(&path);
    }
    url.to_string()
}

/// The URL for messages, without a login or a query that may hold a key.
fn public_url(url: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(url) else {
        return "an invalid URL".to_string();
    };
    // These fail only for URLs that cannot have a login.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

/// Parses `key1=value1,key2=value2`, with percent-encoded values.
fn pairs(list: &str) -> Vec<(String, String)> {
    list.split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), util::percent_decode(v.trim())))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// The innermost error: "connection refused" instead of "error sending request".
fn root_cause(error: &dyn std::error::Error) -> String {
    let mut cause = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn exporter(endpoint: &str, env: &[(&str, &str)]) -> Exporter {
        Exporter::from_lookup(endpoint, |name| {
            let found = env.iter().find(|(k, _)| *k == name)?;
            Some(found.1.to_string())
        })
    }

    #[test]
    fn endpoint_follows_the_specification() {
        let base = ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://a.example/otlp/");
        let exact = (
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
            "https://b.example/in",
        );
        let url = |flag, env: &[_]| exporter(flag, env).url;
        assert_eq!(url("", &[]), "http://localhost:4318/v1/metrics");
        assert_eq!(url("", &[base]), "https://a.example/otlp/v1/metrics");
        assert_eq!(url("", &[base, exact]), "https://b.example/in");
        assert_eq!(
            url("http://c:4318", &[base, exact]),
            "http://c:4318/v1/metrics"
        );
        assert_eq!(url("http://c/v1/metrics", &[]), "http://c/v1/metrics");
        assert_eq!(
            url("http://c/in?t=home", &[]),
            "http://c/in/v1/metrics?t=home"
        );
    }

    #[test]
    fn headers_and_resource_come_from_the_environment() {
        let e = exporter(
            "",
            &[
                ("OTEL_EXPORTER_OTLP_HEADERS", "x-key=a%20b%3D, y = z,broken"),
                (
                    "OTEL_RESOURCE_ATTRIBUTES",
                    "host.name=attic,service.name=net",
                ),
            ],
        );
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(e.headers, [pair("x-key", "a b="), pair("y", "z")]);
        assert!(e.resource.contains(&pair("host.name", "attic")));
        assert!(e.resource.contains(&pair("service.name", "net")));

        let named = exporter("", &[("OTEL_SERVICE_NAME", "mine")]);
        assert!(named.resource.contains(&pair("service.name", "mine")));
        let plain = exporter("", &[]);
        assert!(plain.resource.contains(&pair("service.name", "tracerate")));
    }

    /// Whether `seen` holds the headers and the whole body of a request.
    fn is_complete(seen: &[u8]) -> bool {
        let text = String::from_utf8_lossy(seen);
        let Some((head, _)) = text.split_once("\r\n\r\n") else {
            return false;
        };
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |n| n.parse().unwrap());
        seen.len() >= head.len() + 4 + length
    }

    /// Answers one request with `status` and `body`, and returns what was received.
    pub async fn serve(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            while !is_complete(&seen) {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "closed early");
                seen.extend(&buf[..n]);
            }
            let length = body.len();
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(seen).unwrap()
        });
        (url, served)
    }

    #[tokio::test]
    async fn posts_json_with_headers() {
        let (url, served) = serve("200 OK", "{}").await;
        let e = exporter(&url, &[("OTEL_EXPORTER_OTLP_HEADERS", "x-key=secret")]);
        e.post(&json!({ "probe": 1 })).await.unwrap();
        let seen = served.await.unwrap();
        assert!(seen.starts_with("POST /v1/metrics HTTP/1.1"), "{seen}");
        assert!(seen.contains("content-type: application/json"), "{seen}");
        assert!(seen.contains("x-key: secret"), "{seen}");
        assert!(seen.ends_with("{\"probe\":1}"), "{seen}");
    }

    #[tokio::test]
    async fn failures_are_explained_without_the_key() {
        let key = [("OTEL_EXPORTER_OTLP_HEADERS", "x-key=secret")];
        let (url, _served) = serve("401 Unauthorized", "").await;
        let url = url.replace("http://", "http://me:hunter2@") + "/?token=t0ken";
        let error = exporter(&url, &key).post(&json!({ "probe": 1 })).await;
        let error = error.unwrap_err();
        assert!(error.contains("401"), "{error}");
        for private in ["secret", "hunter2", "me", "t0ken"] {
            assert!(!error.replace("metrics", "").contains(private), "{error}");
        }

        let (url, _served) = serve(
            "200 OK",
            r#"{"partialSuccess":{"rejectedDataPoints":"3","errorMessage":"too old for secret"}}"#,
        )
        .await;
        let error = exporter(&url, &key).post(&json!({ "probe": 1 })).await;
        assert!(error
            .unwrap_err()
            .contains("3 values rejected: too old for ***"));
    }
}
