//! DNS response times, asked of each resolver directly so that the operating
//! system's cache cannot answer instead.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::net::{lookup_host, UdpSocket};

use crate::tester;
use crate::util;

/// Popular names: any resolver has them at hand, so this times the resolver
/// and the way to it, as everyday browsing would.
const NAMES: [&str; 5] = [
    "www.google.com",
    "www.wikipedia.org",
    "github.com",
    "www.amazon.com",
    "www.cloudflare.com",
];

/// Public resolvers to compare with: name, IPv4 and IPv6 address.
const PUBLIC: [(&str, &str, &str); 2] = [
    ("Cloudflare", "1.1.1.1", "2606:4700:4700::1111"),
    ("Google", "8.8.8.8", "2001:4860:4860::8888"),
];

const TIMEOUT: Duration = Duration::from_secs(1);

/// The user's resolver is called slow from this time on, if a public one is
/// also at least `SLOW_RATIO` times faster.
const SLOW_MS: f64 = 50.0;
const SLOW_RATIO: f64 = 3.0;

/// Median response times in milliseconds; `None` when nothing came back.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DnsResult {
    pub system_ms: Option<f64>,
    pub public: Vec<PublicResolver>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct PublicResolver {
    pub name: &'static str,
    pub ms: Option<f64>,
}

impl DnsResult {
    /// A sentence for the verdict when switching resolvers would clearly help.
    pub fn issue(&self) -> Option<String> {
        let mine = self.system_ms.filter(|ms| *ms >= SLOW_MS)?;
        let (name, best) = self
            .public
            .iter()
            .filter_map(|r| Some((r.name, r.ms?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        (mine >= best * SLOW_RATIO)
            .then(|| format!("Slow DNS: {mine:.0} ms, {name} answers in {best:.0} ms"))
    }
}

pub async fn measure() -> DnsResult {
    let v6 = tester::IP_FAMILY.get().is_some_and(IpAddr::is_ipv6);
    let public = |(name, v4, v6_addr): (&'static str, &str, &str)| {
        let ip: IpAddr = if v6 { v6_addr } else { v4 }
            .parse()
            .expect("valid resolver address");
        async move {
            let ms = time_resolver(SocketAddr::new(ip, 53)).await;
            PublicResolver { name, ms }
        }
    };
    let (system_ms, first, second) =
        tokio::join!(time_system(), public(PUBLIC[0]), public(PUBLIC[1]));
    DnsResult {
        system_ms,
        public: vec![first, second],
    }
}

/// The configured resolver, or the system's own lookup where there is no
/// resolv.conf (Windows), its servers do not answer (some VPNs), or they are not
/// in the address family that `-4` or `-6` asks for.
async fn time_system() -> Option<f64> {
    let config = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    for server in nameservers(&config) {
        // lookup_host rather than a plain parse: it understands the
        // "%interface" that link-local addresses carry.
        let addr = lookup_host((server, 53))
            .await
            .ok()
            .and_then(|mut a| a.next());
        // -4 and -6 hold for DNS too.
        if let Some(addr) = addr.filter(tester::family_ok) {
            if let Some(ms) = time_resolver(addr).await {
                return Some(ms);
            }
        }
    }
    let mut times = Vec::new();
    for name in NAMES {
        let start = Instant::now();
        if lookup_host((name, 0)).await.is_ok() {
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    median(times)
}

fn nameservers(config: &str) -> impl Iterator<Item = &str> {
    config
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|rest| rest.split_whitespace().next())
}

async fn time_resolver(server: SocketAddr) -> Option<f64> {
    let mut times = Vec::new();
    for (asked, name) in NAMES.iter().enumerate() {
        match query(server, name).await {
            Some(ms) => times.push(ms),
            // Silent twice from the start: blocked, so do not wait for the rest.
            None if asked > 0 && times.is_empty() => return None,
            None => {}
        }
    }
    median(times)
}

fn median(mut times: Vec<f64>) -> Option<f64> {
    times.sort_by(f64::total_cmp);
    times.get(times.len() / 2).copied().map(util::round2)
}

/// Asks `server` for the IPv4 address of `name` and times the reply.
async fn query(server: SocketAddr, name: &str) -> Option<f64> {
    let local: SocketAddr = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    }
    .parse()
    .expect("valid local address");
    let socket = UdpSocket::bind(local).await.ok()?;
    socket.connect(server).await.ok()?;

    let id: u16 = rand::random();
    let start = Instant::now();
    socket.send(&question(id, name)).await.ok()?;
    let mut reply = [0u8; 512];
    let answered = tokio::time::timeout(TIMEOUT, async {
        loop {
            let len = socket.recv(&mut reply).await.ok()?;
            if is_answer(id, &reply[..len]) {
                return Some(());
            }
        }
    });
    answered.await.ok()??;
    Some(start.elapsed().as_secs_f64() * 1000.0)
}

/// A DNS query for the A record of `name` (RFC 1035, section 4).
fn question(id: u16, name: &str) -> Vec<u8> {
    let mut packet = id.to_be_bytes().to_vec();
    // Recursion desired; one question, no other records.
    packet.extend([0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        packet.push(label.len() as u8);
        packet.extend(label.as_bytes());
    }
    // End of name, type A, class IN.
    packet.extend([0, 0, 1, 0, 1]);
    packet
}

/// True for a successful response to query `id`.
fn is_answer(id: u16, reply: &[u8]) -> bool {
    reply.len() >= 12
        && reply[..2] == id.to_be_bytes()
        && reply[2] & 0x80 != 0
        && reply[3] & 0x0f == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_is_encoded_as_labels() {
        assert_eq!(
            question(0x1234, "a.bc"),
            [0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 2, b'b', b'c', 0, 0, 1, 0, 1]
        );
    }

    #[test]
    fn only_a_successful_matching_reply_counts() {
        let mut reply = question(7, "a.bc");
        assert!(!is_answer(7, &reply), "a query is not a reply");
        reply[2] |= 0x80;
        assert!(is_answer(7, &reply));
        assert!(!is_answer(8, &reply), "another query's reply");
        reply[3] |= 2;
        assert!(!is_answer(7, &reply), "server failure");
        assert!(!is_answer(7, &reply[..4]), "cut short");
    }

    #[test]
    fn nameservers_are_read_in_order() {
        let config = "# x\nsearch lan\nnameserver fe80::1%en0\n nameserver  192.168.1.1 # y\n";
        let found: Vec<_> = nameservers(config).collect();
        assert_eq!(found, ["fe80::1%en0", "192.168.1.1"]);
    }

    #[test]
    fn slow_dns_needs_a_clearly_faster_alternative() {
        let dns = |system_ms, ms| DnsResult {
            system_ms,
            public: vec![PublicResolver { name: "Google", ms }],
        };
        assert_eq!(
            dns(Some(90.0), Some(9.0)).issue().unwrap(),
            "Slow DNS: 90 ms, Google answers in 9 ms"
        );
        assert!(dns(Some(90.0), Some(60.0)).issue().is_none());
        assert!(dns(Some(40.0), Some(5.0)).issue().is_none());
        assert!(dns(Some(90.0), None).issue().is_none());
        assert!(dns(None, Some(5.0)).issue().is_none());
    }

    #[tokio::test]
    async fn query_times_a_local_resolver() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            while let Ok((len, from)) = server.recv_from(&mut buf).await {
                buf[2] |= 0x80;
                let _ = server.send_to(&buf[..len], from).await;
            }
        });
        assert!(time_resolver(addr).await.is_some());
    }
}
