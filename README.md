# tracerate

[![Build and Lint](https://github.com/crazyuploader/tracerate/actions/workflows/build-and-lint.yml/badge.svg)](https://github.com/crazyuploader/tracerate/actions/workflows/build-and-lint.yml)
[![Release](https://github.com/crazyuploader/tracerate/actions/workflows/release.yml/badge.svg)](https://github.com/crazyuploader/tracerate/actions/workflows/release.yml)
[![DeepSource](https://app.deepsource.com/gh/crazyuploader/tracerate.svg/?label=active+issues&show_trend=true)](https://app.deepsource.com/gh/crazyuploader/tracerate/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

A no-nonsense CLI internet speed tester, written in Rust. Ported from [tracerate](https://github.com/rushil-b-patel/tracerate) by rushil-b-patel.

```text
  tracerate 1.6.0

  Example Telecom · AS64500
  Bengaluru, IN → Cloudflare BLR (Bangalore) · 203.0.113.7

  ↓ Download                           ↑ Upload
  353.1 Mbps                           510.8 Mbps
  ▂▂▇▇▃▃▅▃▃▆▆▅▅▆▆▆▅▅▂▂█▆▆▅▅▅▅▆▅▅▃▃▅        ██   ▄▄▂▂▂▂▂▃▃   ▂▂  ▁▁   ▂▂
  █████████████████████████████████    ██▅▅██▇▆▆███████████▇██████▄▇▇██▄
  252.6 MB · 6.0s                      365.4 MB · 6.0s

  Ping            9.8 ms   jitter 1.6 ms · 0% conn. fail · DNS 14.0 ms
  Under load     93.1 ms   +85.0 ms vs idle · ↓ 83.2 ms · ↑ 93.1 ms
  Bufferbloat          C   noticeable lag under load

  ⚠ Works well when idle, expect lag when the connection is busy.
    Bufferbloat grade: C
```

The report updates in place while the tests run, then stays in your scrollback. The live view is drawn on stderr and the final report goes to stdout, so `tracerate > report.txt` saves plain text.

## What it measures

- Download / upload speed (Mbps, auto-scales to Gbps)
- Ping, jitter, and connection-failure rate
- Bufferbloat grade (A+ to F), set by the worse of download and upload
- Stalled connections under load: new connections whose first packet is dropped
- DNS resolution time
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
| `tracerate --download-url URL` | Custom download URL (must contain `{bytes}`); also sets the ping, DNS and latency-under-load host            |
| `tracerate --upload-url URL`   | Custom upload (POST) URL                                                                                     |
| `tracerate --no-color`         | Disable colored output (`NO_COLOR` is also respected)                                                        |
| `tracerate --no-save`          | Leave this run out of the history                                                                            |
| `tracerate history`            | List past runs (`-n 50` for more, `--json` for machine-readable)                                             |
| `tracerate completions SHELL`  | Print a completion script for `bash`, `zsh`, `fish`, `elvish` or `powershell`                                |

Each speed test stops early, after 5 seconds or more, once the speed is stable or 200 MB have moved. On a fast link a full test still uses several hundred MB; use `--max-data` or `--quick` to use less.

Exit codes: `0` on success, `1` if the download measured nothing, `2` on invalid arguments, `3` if the test finished but found a problem (packet loss, severe bufferbloat, high latency or jitter; weaker issues still exit `0`), `130` on Ctrl-C.

### History

Each run is added to `~/.local/state/tracerate/history.jsonl` (`$XDG_STATE_HOME` is respected; `%LOCALAPPDATA%` on Windows), and the report shows the change since the last run of the same kind on the same network. Your public IP address is not saved. Use `--no-save` to skip a run, or delete the file to clear the history.

## Install

### Homebrew (macOS / Linux)

```sh
brew tap crazyuploader/tools
brew install --cask tracerate
```

### Prebuilt binaries

Download archives for Linux (AMD64/ARM64), macOS (Intel/ARM64), and Windows (AMD64) from the [releases page](https://github.com/crazyuploader/tracerate/releases).

### Shell completions

```sh
tracerate completions zsh > "${fpath[1]}/_tracerate"                                # zsh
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
