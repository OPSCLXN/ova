//! Protection against abuse: how often things may happen.
//!
//! - [`Buckets`]: token buckets for legitimate actions that must not be done too
//!   fast (messages, searches, registrations, e-mails). What is refused beyond that, or
//!   made to wait, depends on whether anyone could get there by hand.
//! - [`Lockouts`]: growing delays after failures (wrong passwords, wrong codes).
//!
//! Everything is in memory and bounded: forgetting it all on restart is harmless,
//! and an attacker cycling through addresses cannot exhaust it.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Keys remembered per limiter before the stalest half is forgotten.
const MAX_KEYS: usize = 50_000;

/// What identifies "the same place" on the network: an IPv4 address, or an IPv6
/// /64 (a single subscriber controls all 2^64 addresses of one).
#[must_use]
pub fn network_of(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

/// Token buckets, one per key: up to `burst` actions at once, then one per
/// `refill`.
#[derive(Debug)]
pub struct Buckets<K> {
    burst: f64,
    refill: Duration,
    state: Mutex<HashMap<K, (f64, Instant)>>,
}

impl<K: Hash + Eq + Clone> Buckets<K> {
    /// Allow `burst` actions at once, then one every `refill`.
    #[must_use]
    pub fn new(burst: u32, refill: Duration) -> Self {
        Self {
            burst: f64::from(burst),
            refill,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Spend one action of `key`, or say how long until the next is allowed.
    ///
    /// # Errors
    /// The time to wait, if the key has none left.
    pub fn take(&self, key: &K) -> Result<(), Duration> {
        self.take_at(key, Instant::now())
    }

    /// Spend one action of `key`, waiting for it if there are none left.
    pub async fn wait(&self, key: &K) {
        while let Err(left) = self.take(key) {
            tokio::time::sleep(left).await;
        }
    }

    fn take_at(&self, key: &K, now: Instant) -> Result<(), Duration> {
        let mut g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        make_room(&mut g, |(_, last)| *last);
        let (tokens, last) = g.entry(key.clone()).or_insert((self.burst, now));
        let regained =
            now.saturating_duration_since(*last).as_secs_f64() / self.refill.as_secs_f64();
        *tokens = (*tokens + regained).min(self.burst);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(self.refill.mul_f64(1.0 - *tokens))
        }
    }
}

/// Growing delays after failures, one count per key: `free` failures cost
/// nothing, then each doubles the wait, from `first` up to `longest`. A success
/// clears the count, and so does a quiet period of twice `longest`.
#[derive(Debug)]
pub struct Lockouts<K> {
    free: u32,
    first: Duration,
    longest: Duration,
    state: Mutex<HashMap<K, (u32, Instant)>>,
}

impl<K: Hash + Eq + Clone> Lockouts<K> {
    /// See the type's documentation.
    #[must_use]
    pub fn new(free: u32, first: Duration, longest: Duration) -> Self {
        Self {
            free,
            first,
            longest,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `key` may try now.
    ///
    /// # Errors
    /// The time left to wait, if not.
    pub fn check(&self, key: &K) -> Result<(), Duration> {
        self.check_at(key, Instant::now())
    }

    /// Count a failure.
    pub fn fail(&self, key: &K) {
        self.fail_at(key, Instant::now());
    }

    /// Forget past failures.
    pub fn succeed(&self, key: &K) {
        let mut g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        g.remove(key);
    }

    fn check_at(&self, key: &K, now: Instant) -> Result<(), Duration> {
        let g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some((fails, last)) = g.get(key) else {
            return Ok(());
        };
        let until = *last + self.penalty(*fails);
        match until.checked_duration_since(now) {
            Some(left) if !left.is_zero() => Err(left),
            _ => Ok(()),
        }
    }

    fn fail_at(&self, key: &K, now: Instant) {
        let mut g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        make_room(&mut g, |(_, last)| *last);
        let (fails, last) = g.entry(key.clone()).or_insert((0, now));
        if now.saturating_duration_since(*last) > self.longest * 2 {
            *fails = 0;
        }
        *fails = fails.saturating_add(1);
        *last = now;
    }

    fn penalty(&self, fails: u32) -> Duration {
        match fails.checked_sub(self.free) {
            None | Some(0) => Duration::ZERO,
            Some(n) => self
                .first
                .saturating_mul(1 << (n - 1).min(20))
                .min(self.longest),
        }
    }
}

/// A bounded set of things seen recently.
#[derive(Debug)]
pub struct Recent<K> {
    state: Mutex<HashMap<K, Instant>>,
}

impl<K> Default for Recent<K> {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
        }
    }
}

impl<K: Hash + Eq + Clone> Recent<K> {
    /// Remember `key`.
    pub fn add(&self, key: K) {
        let mut g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        make_room(&mut g, |last| *last);
        g.insert(key, Instant::now());
    }

    /// Whether `key` was seen recently.
    pub fn contains(&self, key: &K) -> bool {
        let g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        g.contains_key(key)
    }
}

/// When a map is full, forget the half that has been quiet the longest.
fn make_room<K: Hash + Eq + Clone, V>(map: &mut HashMap<K, V>, last: impl Fn(&V) -> Instant) {
    if map.len() < MAX_KEYS {
        return;
    }
    let mut times: Vec<Instant> = map.values().map(&last).collect();
    let mid = times.len() / 2;
    let (_, median, _) = times.select_nth_unstable(mid);
    let median = *median;
    map.retain(|_, v| last(v) > median);
}

/// A waiting time in words, for error messages.
#[must_use]
pub fn in_words(wait: Duration) -> String {
    let secs = wait.as_secs() + 1;
    match secs {
        1 => "1 seconde".into(),
        2..=90 => format!("{secs} secondes"),
        _ => format!("{} minutes", secs.div_ceil(60)),
    }
}

/// Every limit the service enforces.
#[derive(Debug)]
pub struct Limits {
    /// Password attempts, per account and network.
    pub login: Lockouts<(String, IpAddr)>,
    /// Password attempts per account, all networks together: stops an attack
    /// spread over many addresses.
    pub login_account: Lockouts<String>,
    /// Where each user connected from. Those networks are exempt from
    /// `login_account`, so that an attack cannot lock the owner out.
    pub known_networks: Recent<(u64, IpAddr)>,
    /// Password attempts per network, all accounts together.
    pub login_network: Lockouts<IpAddr>,
    /// Second-factor and password confirmations, per user.
    pub confirm: Lockouts<u64>,
    /// Account creations, per network.
    pub register: Buckets<IpAddr>,
    /// Mails sent, per address.
    pub mail_address: Buckets<String>,
    /// Mails triggered, per network.
    pub mail_network: Buckets<IpAddr>,
    /// Messages sent, per user.
    pub messages: Buckets<u64>,
    /// People looked up, per user.
    pub searches: Buckets<u64>,
    /// Invite codes tried, per user.
    pub invites: Buckets<u64>,
    /// Servers and groups created, per user.
    pub creations: Buckets<u64>,
    /// Attachments offered, per user.
    pub uploads: Buckets<u64>,
    /// Calls joined, per user: each may ring at someone's.
    pub calls: Buckets<u64>,
    /// Everything else that others are told of at once, per user: typing, muting,
    /// renaming, managing a server… It waits rather than being refused.
    pub signals: Buckets<u64>,
    /// Descriptions, lists and pages of history asked for, per user. The same.
    pub readings: Buckets<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        let secs = Duration::from_secs;
        Self {
            login: Lockouts::new(5, secs(15), secs(3600)),
            login_account: Lockouts::new(50, secs(60), secs(3600)),
            known_networks: Recent::default(),
            login_network: Lockouts::new(30, secs(30), secs(3600)),
            confirm: Lockouts::new(5, secs(15), secs(3600)),
            register: Buckets::new(5, secs(600)),
            mail_address: Buckets::new(3, secs(900)),
            mail_network: Buckets::new(10, secs(300)),
            messages: Buckets::new(15, Duration::from_millis(350)),
            searches: Buckets::new(20, secs(3)),
            invites: Buckets::new(10, secs(30)),
            creations: Buckets::new(10, secs(120)),
            uploads: Buckets::new(40, secs(3)),
            calls: Buckets::new(20, secs(3)),
            signals: Buckets::new(60, Duration::from_millis(250)),
            readings: Buckets::new(300, Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn whoever_asks_for_too_much_waits() {
        let b = Buckets::new(2, Duration::from_millis(30));
        let begun = Instant::now();
        for _ in 0..4 {
            b.wait(&"a").await;
        }
        assert!(begun.elapsed() >= Duration::from_millis(58));
    }

    #[test]
    fn a_bucket_allows_a_burst_then_a_steady_pace() {
        let b = Buckets::new(3, Duration::from_secs(10));
        let t = Instant::now();
        for _ in 0..3 {
            assert!(b.take_at(&"a", t).is_ok());
        }
        let wait = b.take_at(&"a", t).unwrap_err();
        assert!(wait <= Duration::from_secs(10) && wait > Duration::from_secs(9));
        assert!(b.take_at(&"b", t).is_ok(), "keys are independent");
        assert!(b.take_at(&"a", t + Duration::from_secs(11)).is_ok());
        assert!(b.take_at(&"a", t + Duration::from_secs(12)).is_err());
        // A long rest never gives more than the burst.
        let later = t + Duration::from_secs(10_000);
        let ok = (0..10).filter(|_| b.take_at(&"a", later).is_ok()).count();
        assert_eq!(ok, 3);
    }

    #[test]
    fn lockouts_grow_with_each_failure_and_stop_at_the_longest() {
        let l = Lockouts::new(2, Duration::from_secs(10), Duration::from_secs(60));
        let mut t = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..7 {
            l.fail_at(&"a", t);
            let wait = l.check_at(&"a", t).err().unwrap_or_default();
            waits.push(wait.as_secs());
            t += wait;
        }
        assert_eq!(waits, [0, 0, 10, 20, 40, 60, 60]);
        assert!(l.check_at(&"a", t).is_ok(), "waiting it out is enough");
        assert!(l.check_at(&"b", t).is_ok());
        l.succeed(&"a");
        l.fail_at(&"a", t);
        assert!(l.check_at(&"a", t).is_ok(), "a success wipes the slate");
    }

    #[test]
    fn old_failures_are_forgiven() {
        let l = Lockouts::new(1, Duration::from_secs(10), Duration::from_secs(60));
        let t = Instant::now();
        for _ in 0..5 {
            l.fail_at(&1, t);
        }
        let later = t + Duration::from_secs(121);
        l.fail_at(&1, later);
        assert!(l.check_at(&1, later).is_ok());
    }

    #[test]
    fn memory_stays_bounded_and_keeps_the_recent_half() {
        let b = Buckets::new(1, Duration::from_secs(1000));
        let t = Instant::now();
        for i in 0..(MAX_KEYS + 10) {
            let _ = b.take_at(&i, t + Duration::from_micros(i as u64));
        }
        assert!(b.state.lock().unwrap().len() <= MAX_KEYS);
        let end = t + Duration::from_micros(MAX_KEYS as u64 + 10);
        assert!(
            b.take_at(&(MAX_KEYS + 5), end).is_err(),
            "recent keys are still limited"
        );
    }

    #[test]
    fn one_subscriber_is_one_network() {
        let net = |s: &str| network_of(s.parse().unwrap());
        assert_eq!(net("2001:db8:1:2:aaaa::1"), net("2001:db8:1:2:bbbb::9"));
        assert_ne!(net("2001:db8:1:2::1"), net("2001:db8:1:3::1"));
        assert_eq!(net("::ffff:10.0.0.1"), net("10.0.0.1"));
        assert_ne!(net("10.0.0.1"), net("10.0.0.2"));
    }

    #[test]
    fn waits_read_naturally() {
        assert_eq!(in_words(Duration::ZERO), "1 seconde");
        assert_eq!(in_words(Duration::from_secs(30)), "31 secondes");
        assert_eq!(in_words(Duration::from_secs(600)), "11 minutes");
    }
}
