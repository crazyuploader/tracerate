//! Finds the router and tells whether lag starts before or after it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use crate::bufferbloat::BufferbloatResult;
use crate::tester::{self, Connect, Transfer};
use crate::util;

/// Ports a home router usually has open. A refusal is as good as an answer:
/// either takes one round trip.
const PORTS: [u16; 3] = [53, 80, 443];
const IDLE_PINGS: usize = 10;
const FIND_TIMEOUT: Duration = Duration::from_millis(500);

/// Share of the lag from which it counts as being mostly at home, and below
/// which it is mostly past the router.
const MOSTLY: f64 = 0.6;
const HARDLY: f64 = 0.3;
/// Past this, the router answers far later than hosts behind it. Then it is slow
/// to answer for itself, which says nothing about the traffic it forwards.
const TOO_BUSY: f64 = 1.25;

/// Round trips to the router, which cover only the home network.
#[derive(Clone, Debug, serde::Serialize)]
pub struct RouterResult {
    pub ip: IpAddr,
    pub idle_ms: f64,
    /// p90 while the link was loaded, in the direction that set the bufferbloat grade.
    pub loaded_ms: Option<f64>,
    /// Latency added at the router as a share of all added latency. Above 1 when
    /// the router itself is slow to answer.
    pub lag_share: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LagSource {
    Home,
    Both,
    Beyond,
    /// The router was too busy to answer in time.
    Unclear,
}

impl RouterResult {
    /// Adds what the speed tests saw.
    pub fn add_loaded(
        &mut self,
        bloat: Option<&BufferbloatResult>,
        download: &Transfer,
        upload: Option<&Transfer>,
    ) {
        let Some(bloat) = bloat else { return };
        let worse = match upload {
            Some(up) if bloat.upload_is_worse() => up,
            _ => download,
        };
        let samples = &worse.loaded.router;
        if samples.is_empty() {
            return;
        }
        let loaded = util::percentile(samples, 90.0);
        self.loaded_ms = Some(util::round2(loaded));
        if bloat.is_noticeable() {
            let share = (loaded - self.idle_ms) / bloat.delta_ms;
            self.lag_share = Some(util::round2(share.max(0.0)));
        }
    }

    /// Where the lag is; `None` when there is none worth placing.
    pub fn lag_source(&self) -> Option<LagSource> {
        Some(match self.lag_share? {
            s if s > TOO_BUSY => LagSource::Unclear,
            s if s >= MOSTLY => LagSource::Home,
            s if s <= HARDLY => LagSource::Beyond,
            _ => LagSource::Both,
        })
    }

    pub fn issue(&self) -> Option<String> {
        (self.lag_source() == Some(LagSource::Home))
            .then(|| "Most of the lag is in your home network".to_string())
    }
}

/// The router's address with a port that answers, and its idle latency.
/// `None` with `-6`, without a private default gateway (servers, some VPNs), or
/// when it answers on no port.
pub async fn find() -> Option<(SocketAddr, RouterResult)> {
    // Only IPv4 gateways can be found, and -6 must not touch IPv4.
    if tester::IP_FAMILY.get().is_some_and(IpAddr::is_ipv6) {
        return None;
    }
    let ip = IpAddr::V4(gateway().await?);
    let tries = PORTS.map(|port| async move {
        let addr = SocketAddr::new(ip, port);
        let answer = tokio::time::timeout(FIND_TIMEOUT, tester::connect(addr)).await;
        answer.ok()?.round_trip_ms().map(|ms| (addr, ms))
    });
    let (addr, _) = futures::future::join_all(tries)
        .await
        .into_iter()
        .flatten()
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let idle_ms = tester::connect_series(addr, IDLE_PINGS)
        .await
        .iter()
        .filter_map(Connect::round_trip_ms)
        .min_by(f64::total_cmp)?;
    let result = RouterResult {
        ip,
        idle_ms: util::round2(idle_ms),
        loaded_ms: None,
        lag_share: None,
    };
    Some((addr, result))
}

async fn gateway() -> Option<Ipv4Addr> {
    let run = |program: &'static str, args: &'static [&'static str]| async move {
        let output = tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .ok()?;
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let ip = if cfg!(target_os = "linux") {
        from_proc(&std::fs::read_to_string("/proc/net/route").ok()?)
    } else if cfg!(windows) {
        from_route_print(&run("route", &["print", "-4", "0.0.0.0"]).await?)
    } else {
        from_route_get(&run("route", &["-n", "get", "default"]).await?)
    }?;
    // Anything else is the provider's equipment, not a home router.
    (ip.is_private() || ip.is_link_local()).then_some(ip)
}

/// `/proc/net/route` on Linux: addresses are hex in host byte order.
fn from_proc(table: &str) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let (destination, gateway) = (fields.next()?, fields.next()?);
        let gateway = u32::from_str_radix(gateway, 16).ok()?;
        (destination == "00000000" && gateway != 0).then(|| Ipv4Addr::from(gateway.to_ne_bytes()))
    })
}

/// `route -n get default` on macOS and the BSDs.
fn from_route_get(output: &str) -> Option<Ipv4Addr> {
    let line = output
        .lines()
        .find_map(|l| l.trim().strip_prefix("gateway:"))?;
    line.trim().parse().ok()
}

/// `route print` on Windows: destination, mask, gateway. Words around the
/// table are translated, the numbers are not.
fn from_route_print(output: &str) -> Option<Ipv4Addr> {
    output.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields[..] {
            ["0.0.0.0", "0.0.0.0", gateway, ..] => gateway.parse().ok(),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bufferbloat;
    use crate::tester::Loaded;

    const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);

    #[test]
    fn gateway_from_each_system() {
        let hex = format!("{:08X}", u32::from_ne_bytes(ROUTER.octets()));
        let proc = format!(
            "Iface\tDestination\tGateway\tFlags\neth0\t0001A8C0\t00000000\t0001\neth0\t00000000\t{hex}\t0003\n"
        );
        assert_eq!(from_proc(&proc), Some(ROUTER));

        let mac = "   route to: default\ndestination: default\n    gateway: 192.168.1.1\n  interface: en0\n";
        assert_eq!(from_route_get(mac), Some(ROUTER));
        // A VPN's default route has an interface but no gateway.
        assert_eq!(
            from_route_get("destination: default\ninterface: utun4\n"),
            None
        );

        let windows =
            "Active Routes:\n  0.0.0.0          0.0.0.0      192.168.1.1    192.168.1.20     25\n";
        assert_eq!(from_route_print(windows), Some(ROUTER));
        assert_eq!(
            from_route_print("  0.0.0.0  0.0.0.0  On-link  10.0.0.2  5\n"),
            None
        );
    }

    fn after_load(router: f64, server: f64) -> RouterResult {
        let download = Transfer {
            loaded: Loaded {
                server: vec![server; 30],
                router: vec![router; 30],
                ..Default::default()
            },
            ..Default::default()
        };
        let bloat = bufferbloat::from_samples(Some(10.0), &download.loaded, None);
        let mut r = RouterResult {
            ip: ROUTER.into(),
            idle_ms: 2.0,
            loaded_ms: None,
            lag_share: None,
        };
        r.add_loaded(bloat.as_ref(), &download, None);
        r
    }

    #[test]
    fn lag_is_placed_before_or_after_the_router() {
        assert_eq!(after_load(92.0, 110.0).lag_source(), Some(LagSource::Home));
        assert!(after_load(92.0, 110.0).issue().is_some());
        assert_eq!(after_load(5.0, 110.0).lag_source(), Some(LagSource::Beyond));
        assert_eq!(after_load(47.0, 110.0).lag_source(), Some(LagSource::Both));
        // Later than the hosts behind it: the router is busy, the path may not be.
        let busy = after_load(300.0, 110.0);
        assert_eq!(busy.lag_source(), Some(LagSource::Unclear));
        assert_eq!(busy.issue(), None);
    }

    #[test]
    fn without_lag_there_is_nothing_to_place() {
        let r = after_load(8.0, 20.0);
        assert_eq!(r.loaded_ms, Some(8.0));
        assert_eq!(r.lag_source(), None);
    }
}
