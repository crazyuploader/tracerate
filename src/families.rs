//! IPv4 against IPv6 to the same server.

use std::net::SocketAddr;

use crate::tester::{self, Ping};

/// The slower family is worth a mention past both of these.
const SLOWER_BY_MS: f64 = 20.0;
const SLOWER_BY_RATIO: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reach {
    Ok {
        ms: f64,
    },
    /// There is a route, but nothing comes back.
    Broken,
    /// No address or no route: this network does not offer the family.
    Unavailable,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Families {
    pub ipv4: Reach,
    pub ipv6: Reach,
}

impl Reach {
    fn from_ping(ping: Option<&Ping>) -> Self {
        match ping {
            Some(p) => match p.avg_ms {
                Some(ms) => Self::Ok { ms },
                None if p.timed_out => Self::Broken,
                None => Self::Unavailable,
            },
            None => Self::Unavailable,
        }
    }

    pub fn ms(self) -> Option<f64> {
        match self {
            Self::Ok { ms } => Some(ms),
            _ => None,
        }
    }
}

impl Families {
    pub fn ipv6_is_slow(&self) -> bool {
        match (self.ipv4.ms(), self.ipv6.ms()) {
            (Some(v4), Some(v6)) => v6 > v4 + SLOWER_BY_MS && v6 > v4 * SLOWER_BY_RATIO,
            _ => false,
        }
    }

    pub fn issue(&self) -> Option<String> {
        // Without IPv4 to fall back on, the main ping already reports failure.
        let v4 = self.ipv4.ms()?;
        match self.ipv6 {
            Reach::Broken => Some("IPv6 is broken: connections time out".to_string()),
            Reach::Ok { ms } if self.ipv6_is_slow() => Some(format!(
                "IPv6 is slower than IPv4: {ms:.0} ms, not {v4:.0} ms"
            )),
            _ => None,
        }
    }
}

/// Pings `first`, the address the system prefers, and the first of `others` in
/// the other family. Returns the address and ping to use for the server, and
/// the comparison.
pub async fn compare(
    first: SocketAddr,
    others: &[SocketAddr],
    attempts: usize,
) -> (SocketAddr, Ping, Families) {
    let second = others.iter().find(|a| a.is_ipv4() != first.is_ipv4());
    let (main, other) = tokio::join!(tester::ping(first, attempts), async {
        match second {
            Some(addr) => Some((*addr, tester::ping(*addr, attempts / 3).await)),
            None => None,
        }
    });
    let other_ping = other.as_ref().map(|(_, ping)| ping);
    let (v4, v6) = if first.is_ipv4() {
        (Some(&main), other_ping)
    } else {
        (other_ping, Some(&main))
    };
    let families = Families {
        ipv4: Reach::from_ping(v4),
        ipv6: Reach::from_ping(v6),
    };
    // HTTP falls back to the family that works, so measure that one too.
    match other {
        Some((addr, ping)) if main.avg_ms.is_none() && ping.avg_ms.is_some() => {
            (addr, ping, families)
        }
        _ => (first, main, families),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(ipv4: Reach, ipv6: Reach) -> Option<String> {
        Families { ipv4, ipv6 }.issue()
    }

    #[test]
    fn only_harmful_ipv6_is_an_issue() {
        let ok = |ms| Reach::Ok { ms };
        assert!(issue(ok(10.0), Reach::Broken).unwrap().contains("broken"));
        assert!(issue(ok(10.0), ok(60.0)).unwrap().contains("slower"));
        assert_eq!(issue(ok(10.0), ok(25.0)), None);
        assert_eq!(issue(ok(200.0), ok(230.0)), None);
        assert_eq!(issue(ok(10.0), Reach::Unavailable), None);
        assert_eq!(issue(Reach::Unavailable, ok(10.0)), None);
    }

    #[tokio::test]
    async fn a_dead_preferred_family_gives_way_to_the_other() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let v4 = listener.local_addr().unwrap();
        // Nothing listens on port 1, so this fails at once.
        let v6: SocketAddr = "[::1]:1".parse().unwrap();
        let (used, ping, families) = compare(v6, &[v6, v4], 3).await;
        assert_eq!(used, v4);
        assert!(ping.avg_ms.is_some());
        assert!(families.ipv4.ms().is_some());
        assert_eq!(families.ipv6.ms(), None);
    }
}
