# tracerate

[![Build and Lint](https://github.com/crazyuploader/tracerate/actions/workflows/build-and-lint.yml/badge.svg)](https://github.com/crazyuploader/tracerate/actions/workflows/build-and-lint.yml)
[![Release](https://github.com/crazyuploader/tracerate/actions/workflows/release.yml/badge.svg)](https://github.com/crazyuploader/tracerate/actions/workflows/release.yml)
[![DeepSource](https://app.deepsource.com/gh/crazyuploader/tracerate.svg/?label=active+issues&show_trend=true)](https://app.deepsource.com/gh/crazyuploader/tracerate/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

A no-nonsense CLI internet speed tester, written in Rust. Ported from [tracerate](https://github.com/rushil-b-patel/tracerate) by rushil-b-patel.

```text
  tracerate 1.7.1

  Example Telecom · AS64500
  Bengaluru, IN → Cloudflare BLR (Bangalore) · 203.0.113.7

  ↓ Download                           ↑ Upload
  319.6 Mbps                           457.3 Mbps
  ▃▃▃▃▃▁▁▅▅▅▃▃▄▄▅▅▅▅▅▅▆▆▅▅▇▆▆▅▅█▇▇▅    ▇▇▇▆▆  ▆▆▂▂▆▆▅▅▄▄▇▇▇▇▄▄██▅▅▆▆▆▆▄▄
  █████████████████████████████████    █████████████████████████████████
  222.0 MB · 6.1s                      265.0 MB · 5.0s
  80% of the time above 302.3 Mbps     80% of the time above 366.2 Mbps

  Ping            8.4 ms   jitter 1.0 ms · 0% loss
  IPv6            8.4 ms   IPv4 8.5 ms
  Router          3.0 ms   +101.5 ms under load · most lag is here
  DNS            16.3 ms   Cloudflare 8.9 ms · Google 39.3 ms
  Under load    127.0 ms   +118.6 ms vs idle · ↓ 78.0 ms · ↑ 127.0 ms
                           jitter 12.4 ms
  Bufferbloat          C   noticeable lag under load

  Good for     ✔ 4K streaming · ✔ Video calls · ⚠ Gaming (lag under load)

  ⚠ Works well when idle, expect lag when the connection is busy.
    Bufferbloat grade: C · Most of the lag is in your home network
```

The report updates in place while the tests run, then stays in your scrollback. The live view is drawn on stderr and the final report goes to stdout, so `tracerate > report.txt` saves plain text.

## What it measures

- Download / upload speed (Mbps, auto-scales to Gbps), without the first 2 seconds while the connection ramps up, and the speed held 80% of the time
- Ping, jitter and packet loss, from 30 TCP connects
- Latency and jitter under load, with a bufferbloat grade (A+ to F) set by the worse of download and upload
- Where the lag starts: in your home network or past your router
- Stalled connections under load: new connections whose first packet is dropped, on the way to two unrelated hosts
- IPv4 against IPv6, and IPv6 that is broken or slow
- DNS response time of your resolver, next to Cloudflare and Google
- What the connection is good for: 4K streaming, video calls, gaming
- ISP and location detection
- Regional latency to 18 global servers

## Usage

| Command                        | Description                                                                                                  |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| `tracerate`                    | Full test (download, upload, latency under load, regional latency)                                           |
| `tracerate --quick`            | Fast test (10s download at most, skips upload and regional latency)                                          |
| `tracerate --combined`         | Run download and upload simultaneously instead of one after the other                                        |
| `tracerate --duration 30`      | Max download/upload duration in seconds, 1-300 (default: 15, or 10 with `--quick` or `--combined`)           |
| `tracerate --streams 8`        | Parallel streams for download/upload, 1-32 (default: 16)                                                     |
| `tracerate --json`             | Machine-readable JSON output (same as `--output json`)                                                       |
| `tracerate --verbose`          | Also show the test server, streams and ping range                                                            |
| `tracerate --fixed-duration`   | Always run the full --duration; never stop early                                                             |
| `tracerate --max-data 50`      | Stop speed tests after about 50 MB, for metered connections (uses at most 4 streams)                         |
| `tracerate -4` / `-6`          | Use IPv4 only / IPv6 only                                                                                    |
| `tracerate --download-url URL` | Custom download URL (must contain `{bytes}`); its host is also pinged, idle and under load                   |
| `tracerate --upload-url URL`   | Custom upload (POST) URL                                                                                     |
| `tracerate --no-color`         | Disable colored output (`NO_COLOR` is also respected)                                                        |
| `tracerate --no-save`          | Leave this run out of the history                                                                            |
| `tracerate --otlp`             | Send the result as OpenTelemetry metrics (see below)                                                         |
| `tracerate watch`              | Repeat a light test every 30 minutes (`--every 2h`, `--count 10`, `--upload`, `--json`, `--otlp`)            |
| `tracerate history`            | List past runs (`-n 50` for more, `--json` for machine-readable)                                             |
| `tracerate completions SHELL`  | Print a completion script for `bash`, `zsh`, `fish`, `elvish` or `powershell`                                |

Each speed test stops early, after 5 seconds or more, once the speed is stable or 200 MB have moved. On a fast link a full test still uses several hundred MB; use `--max-data` or `--quick` to use less.

Exit codes: `0` on success, `1` if the download measured nothing, `2` on invalid arguments, `3` if the test finished but found a problem (packet loss, severe bufferbloat, high latency or jitter; weaker issues still exit `0`), `4` if `--otlp` could not send the metrics or the server rejected some of them (replaces `0` and `3`; `tracerate watch` only warns), `130` on Ctrl-C.

### History

Each run is added to `~/.local/state/tracerate/history.jsonl` (`$XDG_STATE_HOME` is respected; `%LOCALAPPDATA%` on Windows), and the report shows the change since the last run of the same kind through the same provider. Your public IP address is not saved. Use `--no-save` to skip a run, or delete the file to clear the history.

`tracerate history` lists past runs with a speed graph and medians. With enough runs across the day, it also names your slowest hours.

### Watching a connection

`tracerate watch` prints one line per test and warns when the download speed falls more than 30% below your usual, the median of your last 20 runs of that kind. It tests download only unless you add `--upload`. After the first test it tells you how much data a day it will use.

### OpenTelemetry

`--otlp` sends each result as metrics (`tracerate.download.speed`, `tracerate.ping.latency` and so on) over OTLP/HTTP. It works with any OpenTelemetry backend and reads the standard variables:

```sh
# SigNoz Cloud, for example
export OTEL_EXPORTER_OTLP_ENDPOINT="https://ingest.<region>.signoz.cloud:443"
export OTEL_EXPORTER_OTLP_HEADERS="signoz-ingestion-key=<key>"
export OTEL_RESOURCE_ATTRIBUTES="host.name=home-server"
tracerate watch --every 1h --otlp
```

Use `--otlp=URL` to name the endpoint directly. Without either, metrics go to `http://localhost:4318`. Metrics include your ISP and Cloudflare location, but not your public IP address.

### Reading the results

- A busy router can be slow to answer for itself while it forwards traffic without delay. When it answers much later than hosts behind it, the report says `too busy to judge`.
- Latency and loss are measured with TCP connects, not ICMP or UDP.
- Besides Cloudflare, a test contacts `ipinfo.io` for your ISP, `1.1.1.1` and `8.8.8.8` for the DNS and stall checks, your router, and the regional servers.

## Install

### Homebrew (macOS / Linux)

```sh
brew tap crazyuploader/tools
brew install --cask tracerate
```

### Prebuilt binaries

Download archives for Linux (AMD64/ARM64), macOS (Intel/ARM64), and Windows (AMD64) from the [releases page](https://github.com/crazyuploader/tracerate/releases).

### Container image

Images for Linux AMD64 and ARM64 are on GitHub Container Registry, tagged with the version and `latest`:

```sh
docker run --rm --read-only ghcr.io/crazyuploader/tracerate --no-save
```

The image runs as user `65534` and needs no writable files. The history would be lost with the container, so use `--no-save`.

### Shell completions

```sh
tracerate completions zsh > "${fpath[1]}/_tracerate"                                # zsh
mkdir -p ~/.local/share/bash-completion/completions ~/.config/fish/completions
tracerate completions bash > ~/.local/share/bash-completion/completions/tracerate   # bash
tracerate completions fish > ~/.config/fish/completions/tracerate.fish              # fish
```

## Build from source

```sh
git clone <repo>
cd tracerate
cargo build --release
./target/release/tracerate
```
