//! Notices sleep and network changes, so connections that died with them
//! are replaced (#147). It asks only the kernel: no NetworkManager, no
//! D-Bus and no traffic, so it works the same inside the Flatpak.

use std::net::{IpAddr, UdpSocket};
use std::time::{Duration, Instant};

/// How often to look.
pub const LOOK_EVERY: Duration = Duration::from_secs(5);
/// A shorter sleep leaves connections alive.
const SLEPT: Duration = Duration::from_secs(25);
/// The least time between replacements. A flapping network must not keep
/// Satori dialing (satori-android#62).
const SETTLED: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Slept,
    NetworkChanged,
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Why::Slept => "the computer slept",
            Why::NetworkChanged => "the network changed",
        })
    }
}

/// What one look saw.
#[derive(Debug, Clone, Copy)]
struct Seen {
    awake: Instant,
    /// Time asleep since some fixed point.
    asleep: Duration,
    /// This computer's address on the way out. `None` is offline.
    addr: Option<IpAddr>,
}

pub struct Watch {
    last: Seen,
    /// A change not acted on yet.
    due: Option<Why>,
    acted: Option<Instant>,
}

impl Watch {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self::from(now())
    }

    fn from(first: Seen) -> Self {
        Self {
            last: first,
            due: None,
            acted: None,
        }
    }

    /// Why the connections should be replaced now, if they should.
    pub fn look(&mut self) -> Option<Why> {
        self.see(now())
    }

    fn see(&mut self, seen: Seen) -> Option<Why> {
        let last = std::mem::replace(&mut self.last, seen);
        if seen.asleep.saturating_sub(last.asleep) >= SLEPT {
            self.due = Some(Why::Slept);
        } else if seen.addr != last.addr {
            // Going offline counts: the network that comes back can give
            // out the same address and still be another one.
            self.due.get_or_insert(Why::NetworkChanged);
        }
        // Wait for a network, and for it to look the same twice.
        if seen.addr.is_none() || seen.addr != last.addr {
            return None;
        }
        if self
            .acted
            .is_some_and(|at| seen.awake.duration_since(at) < SETTLED)
        {
            return None;
        }
        let why = self.due.take()?;
        self.acted = Some(seen.awake);
        Some(why)
    }
}

fn now() -> Seen {
    Seen {
        awake: Instant::now(),
        asleep: asleep(),
        addr: local_addr(),
    }
}

/// Connecting a UDP socket sends nothing: it only picks a route. These
/// addresses are reserved for documentation, so nobody has them. IPv6 is
/// asked only without IPv4, since its private addresses change daily while
/// connections on the old one go on working.
fn local_addr() -> Option<IpAddr> {
    let toward = |bind: &str, to: &str| {
        let sock = UdpSocket::bind(bind).ok()?;
        sock.connect(to).ok()?;
        Some(sock.local_addr().ok()?.ip())
    };
    toward("0.0.0.0:0", "192.0.2.1:9").or_else(|| toward("[::]:0", "[2001:db8::1]:9"))
}

/// How long the computer has slept since it started: the clock that counts
/// sleep, less the one that doesn't. Setting the time moves neither.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn asleep() -> Duration {
    let read = |clock| {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `t` is a valid timespec for the call to fill.
        unsafe { libc::clock_gettime(clock, &mut t) };
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    let awake = read(libc::CLOCK_MONOTONIC);
    read(libc::CLOCK_BOOTTIME).saturating_sub(awake)
}

/// Elsewhere only network changes are noticed.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn asleep() -> Duration {
    Duration::ZERO
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks every 5 s at (seconds slept so far, address).
    fn run(looks: &[(u64, Option<&str>)]) -> Vec<Option<Why>> {
        let start = Instant::now();
        let seen = |(i, (slept, addr)): (usize, &(u64, Option<&str>))| Seen {
            awake: start + LOOK_EVERY * i as u32,
            asleep: Duration::from_secs(*slept),
            addr: addr.map(|a| a.parse().unwrap()),
        };
        let mut looks = looks.iter().enumerate().map(seen);
        let mut watch = Watch::from(looks.next().unwrap());
        looks.map(|s| watch.see(s)).collect()
    }

    const HOME: Option<&str> = Some("192.168.1.5");
    const VPN: Option<&str> = Some("10.8.0.2");

    #[test]
    fn sleep_is_noticed_once_and_a_short_one_not_at_all() {
        assert_eq!(
            run(&[(0, HOME), (3600, HOME), (3600, HOME), (3610, HOME)]),
            vec![Some(Why::Slept), None, None]
        );
    }

    #[test]
    fn waking_without_a_network_waits_for_one() {
        assert_eq!(
            run(&[
                (0, HOME),
                (3600, None),
                (3600, None),
                (3600, HOME),
                (3600, HOME)
            ]),
            vec![None, None, None, Some(Why::Slept)]
        );
    }

    #[test]
    fn a_new_address_or_a_dropped_network_is_a_change() {
        assert_eq!(
            run(&[(0, HOME), (0, VPN), (0, VPN), (0, VPN)]),
            vec![None, Some(Why::NetworkChanged), None]
        );
        assert_eq!(
            run(&[(0, HOME), (0, None), (0, HOME), (0, HOME)]),
            vec![None, None, Some(Why::NetworkChanged)]
        );
    }

    /// A flapping network gets one replacement, and one more once it has
    /// settled.
    #[test]
    fn changes_close_together_do_not_each_count() {
        let mut looks = vec![(0, HOME)];
        for _ in 0..3 {
            looks.extend([(0, VPN), (0, VPN), (0, HOME), (0, HOME)]);
        }
        looks.extend([(0, HOME); 8]);
        let acted = run(&looks).into_iter().flatten().count();
        assert!((2..=3).contains(&acted), "{acted}");
    }

    #[test]
    fn looking_changes_nothing() {
        let mut watch = Watch::new();
        assert_eq!(watch.look(), None);
    }
}
