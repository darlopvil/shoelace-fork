use crate::{common::config::Limits, Error};
use actix_web::{dev::Payload, FromRequest, HttpRequest};
use std::{
    collections::HashMap,
    convert::Infallible,
    future::{ready, Ready},
    net::{IpAddr, Ipv6Addr},
    sync::{Mutex, PoisonError},
    time::Instant,
};

// Most clients to remember at once
const MAX_CLIENTS: usize = 10_000;

// Who sends a request, which is nobody when it comes from the local network, since that's not limited
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Client(Option<IpAddr>);

impl FromRequest for Client {
    type Error = Infallible;
    type Future = Ready<Result<Self, Self::Error>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        ready(Ok(Self::new(req)))
    }
}

impl Client {
    fn new(req: &HttpRequest) -> Self {
        let Some(peer) = req.peer_addr().map(|addr| addr.ip().to_canonical()) else {
            return Self(None);
        };
        let header = |name| req.headers().get(name)?.to_str().ok();

        // Anyone can send these headers, so they only count when they come from a reverse proxy. The
        // last address is the one that the proxy has added
        let forwarded = header("X-Real-IP")
            .or_else(|| header("X-Forwarded-For")?.rsplit(',').next())
            .and_then(|ip| ip.trim().parse::<IpAddr>().ok())
            .filter(|_| is_local(peer))
            .map(|ip| ip.to_canonical());

        match forwarded {
            Some(ip) if is_local(ip) => Self(None),
            Some(ip) => Self(Some(network(ip))),
            None => Self(Some(network(peer))),
        }
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

// Homes get a whole /64 of IPv6 addresses, so all of them count as one
fn network(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64).into(),
    }
}

// Gives each client an allowance, which is refilled little by little
#[derive(Debug)]
pub(crate) struct Limiter {
    allowance: f64,
    per_second: f64,
    clients: Mutex<HashMap<IpAddr, (f64, Instant)>>,
}

impl Limiter {
    // An allowance of zero turns it off
    pub(crate) fn new(allowance: u32, per_second: f64) -> Self {
        Self {
            allowance: allowance.into(),
            per_second,
            clients: Mutex::new(HashMap::new()),
        }
    }

    // Spends part of the allowance. If there isn't enough, returns the seconds until there is
    pub(crate) fn spend(&self, client: Client, cost: u32) -> Result<(), u64> {
        self.spend_at(client, cost, Instant::now())
    }

    fn spend_at(&self, client: Client, cost: u32, now: Instant) -> Result<(), u64> {
        let Some(ip) = client.0.filter(|_| self.allowance > 0.0) else {
            return Ok(());
        };
        let cost = f64::from(cost).min(self.allowance);
        let refill = |(left, since): (f64, Instant)| {
            let refilled = now.saturating_duration_since(since).as_secs_f64() * self.per_second;
            (left + refilled).min(self.allowance)
        };

        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);

        if clients.len() >= MAX_CLIENTS && !clients.contains_key(&ip) {
            clients.retain(|_, client| refill(*client) < self.allowance);
            if clients.len() >= MAX_CLIENTS {
                let oldest = clients.iter().min_by_key(|(_, (_, since))| *since);
                if let Some(ip) = oldest.map(|(ip, _)| *ip) {
                    clients.remove(&ip);
                }
            }
        }

        let left = clients.get(&ip).map_or(self.allowance, |c| refill(*c));
        let (left, result) = if left >= cost {
            (left - cost, Ok(()))
        } else {
            let seconds = ((cost - left) / self.per_second).ceil();
            (left, Err((seconds as u64).max(1)))
        };
        clients.insert(ip, (left, now));

        result
    }
}

// Limits the requests to Threads, which only sees this instance and not who is behind
#[derive(Debug)]
pub(crate) struct Queries {
    each: Limiter,
    // Crawlers can have thousands of addresses, and each of them would have its own allowance
    all: Limiter,
}

impl Queries {
    pub(crate) fn new(limits: &Limits) -> Self {
        let limiter = |allowance, per_hour| Limiter::new(allowance, f64::from(per_hour) / 3600.0);

        Self {
            each: limiter(limits.queries, limits.queries_per_hour),
            all: limiter(limits.all_queries, limits.all_queries_per_hour),
        }
    }

    pub(crate) fn spend(&self, client: Client, cost: u32) -> Result<(), Error> {
        // In this order, so that a visitor who insists doesn't spend what the rest can use
        (self.each.spend(client, cost)).map_err(Error::TooManyRequests)?;

        let everyone = Client(Some(Ipv6Addr::UNSPECIFIED.into()));
        match self.all.spend(everyone, cost) {
            // Threads also sees the requests of the local network, but that one is never refused
            Err(seconds) if client != Client(None) => Err(Error::TooManyVisitors(seconds)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::test::TestRequest;
    use std::time::Duration;

    fn client(peer: &str, headers: &[(&'static str, &str)]) -> Client {
        let mut req = TestRequest::get().peer_addr((peer.parse::<IpAddr>().unwrap(), 1).into());
        for header in headers {
            req = req.insert_header(*header);
        }

        Client::new(&req.to_http_request())
    }

    fn from(ip: &str) -> Client {
        Client(Some(ip.parse().unwrap()))
    }

    #[test]
    fn finds_the_client() {
        for (peer, headers, expected) in [
            // Through a reverse proxy
            (
                "172.18.0.2",
                &[("X-Real-IP", "203.0.113.5")][..],
                "203.0.113.5",
            ),
            (
                "::ffff:172.18.0.2",
                &[("X-Forwarded-For", "9.9.9.9, 203.0.113.5")],
                "203.0.113.5",
            ),
            (
                "fd00::2",
                &[("X-Real-IP", "2001:db8:1:2:3:4:5:6")],
                "2001:db8:1:2::",
            ),
            // The rest can't choose who they are
            (
                "198.51.100.7",
                &[("X-Real-IP", "203.0.113.5")],
                "198.51.100.7",
            ),
            (
                "198.51.100.7",
                &[("X-Real-IP", "192.168.1.5")],
                "198.51.100.7",
            ),
            // The proxy doesn't say, so everyone shares the same allowance
            ("172.18.0.2", &[], "172.18.0.2"),
            ("172.18.0.2", &[("X-Real-IP", "nobody")], "172.18.0.2"),
        ] {
            assert_eq!(client(peer, headers), from(expected), "{peer} {headers:?}");
        }

        let local = client("172.18.0.2", &[("X-Real-IP", "192.168.1.5")]);
        assert_eq!(local, Client(None));
    }

    #[test]
    fn spends_and_refills() {
        let limiter = Limiter::new(6, 0.5);
        let start = Instant::now();
        let spend =
            |ip, cost, after| limiter.spend_at(from(ip), cost, start + Duration::from_secs(after));

        assert_eq!(spend("203.0.113.5", 3, 0), Ok(()));
        assert_eq!(spend("203.0.113.5", 3, 0), Ok(()));
        assert_eq!(spend("203.0.113.5", 3, 0), Err(6));
        assert_eq!(spend("203.0.113.9", 3, 0), Ok(()));

        // Being rejected doesn't make the wait longer
        assert_eq!(spend("203.0.113.5", 3, 4), Err(2));
        assert_eq!(spend("203.0.113.5", 3, 6), Ok(()));

        // It never holds more than the allowance
        assert_eq!(spend("203.0.113.5", 6, 9999), Ok(()));
        assert_eq!(spend("203.0.113.5", 1, 9999), Err(2));

        for _ in 0..100 {
            assert_eq!(limiter.spend(Client(None), 6), Ok(()));
            assert_eq!(Limiter::new(0, 0.0).spend(from("203.0.113.5"), 6), Ok(()));
        }
    }

    #[test]
    fn visitors_share_a_limit_too() {
        let queries = |all_queries| {
            Queries::new(&Limits {
                queries: 4,
                queries_per_hour: 1,
                all_queries,
                all_queries_per_hour: 3600,
                files: 0,
                files_per_minute: 0,
            })
        };
        let limited = queries(10);
        let spend = |client| limited.spend(client, 2);

        // Insisting only affects who does it
        for _ in 0..2 {
            assert!(spend(from("203.0.113.5")).is_ok());
        }
        for _ in 0..20 {
            let refused = spend(from("203.0.113.5"));
            assert!(matches!(refused, Err(Error::TooManyRequests(_))));
        }

        // The local network counts, but it's always welcome
        assert!(spend(Client(None)).is_ok());
        for ip in ["203.0.113.6", "203.0.113.7"] {
            assert!(spend(from(ip)).is_ok());
        }
        let refused = spend(from("203.0.113.8"));
        assert!(matches!(refused, Err(Error::TooManyVisitors(1 | 2))));
        assert!(spend(Client(None)).is_ok());

        // It can be turned off
        let free = queries(0);
        for ip in 0..100 {
            assert!(free.spend(Client(Some(IpAddr::V4(ip.into()))), 2).is_ok());
        }
    }

    #[test]
    fn remembers_a_limited_number_of_clients() {
        let limiter = Limiter::new(2, 0.001);
        let now = Instant::now();

        for ip in 0..(MAX_CLIENTS as u32 + 500) {
            let client = Client(Some(IpAddr::V4(ip.into())));
            let time = now + Duration::from_millis(ip.into());
            assert_eq!(limiter.spend_at(client, 2, time), Ok(()));
        }

        assert_eq!(limiter.clients.lock().unwrap().len(), MAX_CLIENTS);
    }
}
