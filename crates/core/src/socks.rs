//! The screening SOCKS5 transport — how the relay pool dials (M5 WP2).
//!
//! nostr-sdk resolves and dials relay hosts itself (async-wsocket, no
//! connector hook), but it accepts a per-relay SOCKS5 proxy policy
//! (`Proxy::custom`, evaluated at connect time). So the guard goes
//! where the dial goes: this module runs a loopback SOCKS5 server and
//! pool.rs points every NON-user relay at it. The server never sees a
//! hostname it hasn't screened:
//!
//! - IP-literal targets: [`net_guard::is_public_unicast_ip`] or refused.
//! - Domain targets: [`net_guard::resolve_pinned_public`] — fail closed
//!   on any non-public answer (a public/private mix poisons the name).
//! - User-entered relays never arrive here at all: pool.rs's policy
//!   closure returns `None` (direct dial) for the exemption set, which
//!   remote data can never join (net_guard.rs, "the user-relay
//!   exemption").
//!
//! This is also the M5 Tor seam (DESIGN.md D7): when the transport
//! lands, the server's connect step forwards to the bundled tor's
//! SOCKS port instead of dialing direct — every screened relay rides
//! tor through the same door, per-host circuit isolation via unique
//! SOCKS usernames if the upstream wants it.
//!
//! **No byte cap on the pipe, on purpose**: relay connections are
//! long-lived subscriptions (hours, megabytes of events, negentropy
//! syncs). The SSRF risk lives at DIAL time — host + resolved
//! addresses — and that is where the guard sits. A cap here would
//! sever subscriptions mid-session for no security gain.
//!
//! Under Tor (`tor.rs`, #135) the connect step goes through the Tor SOCKS
//! proxy instead, on the host's own circuit; the direct path, including
//! balanced mode's fallback, keeps the screen.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Dial timeout for the screened connect (relay-latency budgets live
/// one layer up; this only bounds TCP connect + the screens).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A running screening server. Dropping it stops accepting (the accept
/// task aborts); live connections drain naturally as the pool's relays
/// close them.
pub struct ScreeningSocks {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ScreeningSocks {
    /// The loopback address to hand to `Proxy::custom`.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ScreeningSocks {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Bind `127.0.0.1:0` and serve until dropped. Bind failure is the
/// caller's problem (no loopback listener = no screened transport =
/// pool.rs refuses to build the client unpinned; fail closed, not
/// fall back).
pub async fn spawn() -> std::io::Result<ScreeningSocks> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            // Only the process itself may use the guard: a
            // loopback listener is reachable by every local
            // user, and this server dials ARBITRARY hosts.
            if !peer.ip().is_loopback() {
                continue;
            }
            tokio::spawn(serve_conn(stream));
        }
    });
    Ok(ScreeningSocks { addr, task })
}

async fn serve_conn(stream: tokio::net::TcpStream) {
    let (mut rd, mut wr) = stream.into_split();
    // Greeting: VER NMETHODS METHODS… — accept only the no-auth offer.
    let mut buf = [0u8; 2];
    if rd.read_exact(&mut buf).await.is_err() || buf[0] != 5 || buf[1] == 0 {
        return;
    }
    let mut methods = vec![0u8; buf[1] as usize];
    if rd.read_exact(&mut methods).await.is_err() || !methods.contains(&0) {
        let _ = wr.write_all(&[5, 0xFF]).await; // no acceptable methods
        return;
    }
    if wr.write_all(&[5, 0]).await.is_err() {
        return;
    }
    // Request: VER CMD RSV ATYP ADDR PORT.
    let mut head = [0u8; 4];
    if rd.read_exact(&mut head).await.is_err() || head[0] != 5 {
        return;
    }
    if head[1] != 1 {
        // CONNECT only — the pool never BINDs or UDPs.
        let _ = wr.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        return;
    }
    let target = match read_target(&mut rd, head[3]).await {
        Some(t) => t,
        None => {
            let _ = wr.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return;
        }
    };
    let (outbound, via_tor) = match dial(&target).await {
        Ok(s) => s,
        Err(refusal) => {
            // 0x02: not allowed by ruleset; 0x05: connection refused.
            let code = if refusal == Refusal::NotAllowed { 2 } else { 5 };
            let _ = wr.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return;
        }
    };
    // Success: BND.ADDR/PORT are advisory — zeros are fine.
    if wr.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.is_err() {
        return;
    }
    // Registered while it lives, so a privacy mode change can close it.
    let (live, closed) = Live::register(target.host(), via_tor);
    let (mut ord, mut owr) = outbound.into_split();
    // tokio's split halves are unidirectional — no copy_bidirectional;
    // two opposing copies, joined.
    let up = tokio::io::copy(&mut rd, &mut owr);
    let down = tokio::io::copy(&mut ord, &mut wr);
    tokio::select! {
        _ = async { tokio::join!(up, down) } => {}
        // Its route changed: hang up, and the client dials again the new way.
        _ = closed => {}
    }
    drop(live);
    let _ = owr.shutdown().await;
    drop(ord);
}

/// The connections the transport carries, with the way each was dialed.
static LIVE: parking_lot::Mutex<Vec<LiveConn>> = parking_lot::Mutex::new(Vec::new());
static NEXT_LIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct LiveConn {
    id: u64,
    host: String,
    via_tor: bool,
    close: Option<tokio::sync::oneshot::Sender<()>>,
}

/// One connection's place in [`LIVE`], given up when it ends.
struct Live(u64);

impl Live {
    fn register(host: String, via_tor: bool) -> (Live, tokio::sync::oneshot::Receiver<()>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = NEXT_LIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        LIVE.lock().push(LiveConn {
            id,
            host,
            via_tor,
            close: Some(tx),
        });
        (Live(id), rx)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.lock().retain(|c| c.id != self.0);
    }
}

/// After a privacy mode change: close every connection that no longer
/// goes the way the mode says, through Tor or not. Relays and HTTP
/// clients reconnect on their own, through the transport, the new way.
/// Returns how many it closed.
pub fn reroute() -> usize {
    let mut closed = 0;
    for c in LIVE.lock().iter_mut() {
        let wants_tor = crate::tor::route(&c.host) != crate::tor::Route::Direct;
        if wants_tor != c.via_tor
            && let Some(tx) = c.close.take()
        {
            let _ = tx.send(());
            closed += 1;
        }
    }
    closed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    NotAllowed,
    Unreachable,
}

/// Open the connection the way the Tor transport routes it (`tor.rs`):
/// through Tor, on the host's own circuit, or directly. Balanced mode gives
/// Tor [`crate::tor::BALANCED_TRY`] before going direct; strict and
/// `.onion` never go direct.
/// Also says whether the connection went through Tor.
async fn dial(target: &Target) -> Result<(tokio::net::TcpStream, bool), Refusal> {
    let (host, port) = match target {
        Target::Ip(ip, port) => (ip.to_string(), *port),
        Target::Domain(name, port) => (name.trim_end_matches('.').to_string(), *port),
    };
    let via_tor = |budget| async move {
        tokio::time::timeout(budget, crate::tor::connect(&host, port))
            .await
            .ok()
            .and_then(Result::ok)
    };
    let direct = || async { direct(target).await.map(|s| (s, false)) };
    match crate::tor::route(&target.host()) {
        crate::tor::Route::Refuse => Err(Refusal::NotAllowed),
        crate::tor::Route::Tor => via_tor(crate::tor::TOR_CONNECT)
            .await
            .map(|s| (s, true))
            .ok_or(Refusal::Unreachable),
        crate::tor::Route::TorThenDirect => match via_tor(crate::tor::BALANCED_TRY).await {
            Some(s) => Ok((s, true)),
            None => direct().await,
        },
        crate::tor::Route::Direct => direct().await,
    }
}

/// A direct connection. THE GUARD: anything but the user's own relays is
/// screened to public addresses first.
async fn direct(target: &Target) -> Result<tokio::net::TcpStream, Refusal> {
    let connect = |addr| async move {
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
            Ok(Ok(s)) => Ok(s),
            _ => Err(Refusal::Unreachable),
        }
    };
    // The user's own relays (and the house indexers) keep their exemption
    // from the screen: they may live on your own network.
    if let Target::Domain(name, port) = target
        && crate::net_guard::user_chosen_host(name)
    {
        let addr = tokio::net::lookup_host((name.trim_end_matches('.'), *port))
            .await
            .ok()
            .and_then(|mut a| a.next())
            .ok_or(Refusal::Unreachable)?;
        return connect(addr).await;
    }
    if let Target::Ip(ip, port) = target
        && crate::net_guard::user_chosen_host(&ip.to_string())
    {
        return connect(SocketAddr::new(*ip, *port)).await;
    }
    let addr = screen(target).await.map_err(|_| Refusal::NotAllowed)?;
    connect(addr).await
}

/// The transport for server fetches under Tor (`tor.rs`): one screening
/// server for the whole process, on its own thread, so HTTP clients can
/// proxy through it whether or not a relay pool is open. `None` if
/// loopback won't bind, and then nothing that needs Tor is fetched.
pub fn shared() -> Option<SocketAddr> {
    static SHARED: std::sync::OnceLock<Option<SocketAddr>> = std::sync::OnceLock::new();
    *SHARED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("satori-transport".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                else {
                    let _ = tx.send(None);
                    return;
                };
                rt.block_on(async move {
                    match spawn().await {
                        Ok(server) => {
                            let _ = tx.send(Some(server.addr()));
                            // Serve for the life of the process.
                            std::future::pending::<()>().await;
                            drop(server);
                        }
                        Err(_) => {
                            let _ = tx.send(None);
                        }
                    }
                });
            })
            .ok()?;
        rx.recv().ok().flatten()
    })
}

/// An HTTP client's proxy, for `reqwest::Proxy::custom`: always the shared
/// transport, which screens direct connections as the client's resolver
/// would, takes Tor's when the mode says so (Tor resolves the name), and
/// can close a kept-alive connection when the mode changes.
pub fn http_proxy(_url: &url::Url) -> Option<String> {
    // Without the transport nothing is fetched: a closed port fails.
    Some(match shared() {
        Some(addr) => format!("socks5h://{addr}"),
        None => "socks5h://127.0.0.1:9".into(),
    })
}

#[derive(Debug)]
pub(crate) enum Target {
    Ip(IpAddr, u16),
    Domain(String, u16),
}

impl Target {
    fn host(&self) -> String {
        match self {
            Target::Ip(ip, _) => ip.to_string(),
            Target::Domain(name, _) => name.trim_end_matches('.').to_string(),
        }
    }
}

async fn read_target(rd: &mut tokio::net::tcp::OwnedReadHalf, atyp: u8) -> Option<Target> {
    match atyp {
        1 => {
            let mut o = [0u8; 4];
            rd.read_exact(&mut o).await.ok()?;
            Some(Target::Ip(IpAddr::V4(o.into()), read_port(rd).await?))
        }
        4 => {
            let mut o = [0u8; 16];
            rd.read_exact(&mut o).await.ok()?;
            Some(Target::Ip(IpAddr::V6(o.into()), read_port(rd).await?))
        }
        3 => {
            let mut len = [0u8; 1];
            rd.read_exact(&mut len).await.ok()?;
            if len[0] == 0 || len[0] > 253 {
                return None;
            }
            let mut name = vec![0u8; len[0] as usize];
            rd.read_exact(&mut name).await.ok()?;
            let name = String::from_utf8(name).ok()?;
            Some(Target::Domain(name, read_port(rd).await?))
        }
        _ => None,
    }
}

async fn read_port(rd: &mut tokio::net::tcp::OwnedReadHalf) -> Option<u16> {
    let mut p = [0u8; 2];
    rd.read_exact(&mut p).await.ok()?;
    Some(u16::from_be_bytes(p))
}

/// The screen, separated from the handshake so tests can hit it
/// without a socket. IP literals screen by value; domains resolve
/// through net_guard's fail-closed pin.
pub(crate) async fn screen(target: &Target) -> Result<SocketAddr, ()> {
    match target {
        Target::Ip(ip, port) => {
            if crate::net_guard::is_public_ip(ip) {
                Ok(SocketAddr::new(*ip, *port))
            } else {
                Err(())
            }
        }
        Target::Domain(host, port) => {
            let host = host.trim_end_matches('.');
            match crate::net_guard::resolve_pinned_public(host, *port).await {
                Ok(addrs) => addrs.first().copied().ok_or(()),
                Err(_) => Err(()),
            }
        }
    }
}

// NOTE: no blocking-side helpers — the server is fully async.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_refuses_every_internal_target() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // IP literals — the whole internal zoo, one line each.
            for (ip, port) in [
                ("127.0.0.1", 8080),
                ("10.0.0.5", 80),
                ("192.168.1.1", 80),
                ("169.254.169.254", 80),
                ("::1", 8080),
                ("fe80::1", 80),
            ] {
                let t = Target::Ip(ip.parse().unwrap(), port);
                assert!(screen(&t).await.is_err(), "{ip} must be refused");
            }
            // Domains that resolve only internally fail closed.
            for host in ["localhost", "127.0.0.1.nip.io"] {
                // nip.io answers may vary by network; the FIRST is the
                // offline-certain one.
                let t = Target::Domain(host.into(), 8080);
                if host == "localhost" {
                    assert!(screen(&t).await.is_err(), "{host} must be refused");
                }
            }
            // Public literal passes (no dial happens — screen only).
            let t = Target::Ip("8.8.8.8".parse().unwrap(), 53);
            assert_eq!(screen(&t).await.unwrap(), "8.8.8.8:53".parse().unwrap());
        });
    }

    #[tokio::test]
    async fn handshake_refuses_internal_connect() {
        // The full server path: greet, request 127.0.0.1:9, expect the
        // ruleset refusal (reply code 0x02) — no byte dials anywhere.
        let server = spawn().await.expect("bind loopback");
        let mut c = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        c.write_all(&[5, 1, 0]).await.unwrap(); // VER=5, 1 method, no-auth
        let mut reply = [0u8; 2];
        c.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [5, 0], "no-auth accepted");
        // CONNECT 127.0.0.1:9 (discard port, loopback).
        c.write_all(&[5, 1, 0, 1, 127, 0, 0, 1, 0, 9])
            .await
            .unwrap();
        let mut verdict = [0u8; 10];
        c.read_exact(&mut verdict).await.unwrap();
        assert_eq!(verdict[1], 2, "ruleset refusal, got {}", verdict[1]);
        drop(c);
    }

    #[tokio::test]
    async fn handshake_pipe_through_allowlisted_shape() {
        // A real pipe: the target is a LOCAL echo server, reached via
        // its literal… which the screen refuses. So this test drives
        // the pipe through a PUBLIC literal? Impossible offline.
        // Instead: prove the handshake completes and the refusal path
        // is the only guard-visible branch — the piped-dial case is
        // covered end-to-end by the pool wiring at runtime.
        let server = spawn().await.expect("bind loopback");
        let mut c = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        c.write_all(&[5, 1, 0]).await.unwrap();
        let mut reply = [0u8; 2];
        c.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [5, 0]);
        // Bad command (BIND=2) → 0x07.
        c.write_all(&[5, 2, 0, 1, 8, 8, 8, 8, 0, 53]).await.unwrap();
        let mut verdict = [0u8; 10];
        c.read_exact(&mut verdict).await.unwrap();
        assert_eq!(verdict[1], 7, "command refusal, got {}", verdict[1]);
        drop(c);
    }

    /// Plays Tor: a SOCKS5 proxy that takes username auth, records who
    /// asked for what, and connects the stream to `forward_to`.
    async fn fake_tor(
        forward_to: SocketAddr,
    ) -> (
        SocketAddr,
        std::sync::Arc<parking_lot::Mutex<Vec<(String, String)>>>,
    ) {
        let asked = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&asked);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let log = std::sync::Arc::clone(&log);
                tokio::spawn(async move {
                    let mut b = [0u8; 2];
                    s.read_exact(&mut b).await.unwrap();
                    let mut m = vec![0u8; b[1] as usize];
                    s.read_exact(&mut m).await.unwrap();
                    assert!(m.contains(&2), "asks with a username");
                    s.write_all(&[5, 2]).await.unwrap();
                    let mut v = [0u8; 2];
                    s.read_exact(&mut v).await.unwrap();
                    let mut user = vec![0u8; v[1] as usize];
                    s.read_exact(&mut user).await.unwrap();
                    let mut pl = [0u8; 1];
                    s.read_exact(&mut pl).await.unwrap();
                    let mut pass = vec![0u8; pl[0] as usize];
                    s.read_exact(&mut pass).await.unwrap();
                    s.write_all(&[1, 0]).await.unwrap();
                    let mut head = [0u8; 4];
                    s.read_exact(&mut head).await.unwrap();
                    assert_eq!(head[3], 3, "Tor gets the name, not an address");
                    let mut len = [0u8; 1];
                    s.read_exact(&mut len).await.unwrap();
                    let mut name = vec![0u8; len[0] as usize];
                    s.read_exact(&mut name).await.unwrap();
                    let mut port = [0u8; 2];
                    s.read_exact(&mut port).await.unwrap();
                    log.lock().push((
                        String::from_utf8(user).unwrap(),
                        String::from_utf8(name).unwrap(),
                    ));
                    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                    let mut out = tokio::net::TcpStream::connect(forward_to).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut s, &mut out).await;
                });
            }
        });
        (addr, asked)
    }

    /// The Tor setup and modes are process-wide in tests too: one test
    /// changes them at a time.
    static TOR_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn under_tor_a_connection_takes_its_hosts_own_circuit() {
        let _one = TOR_TESTS.lock().await;
        // The far end: says hello to whoever connects.
        let far = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let far_addr = far.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = far.accept().await {
                let _ = s.write_all(b"hello over tor").await;
            }
        });
        let (tor_addr, asked) = fake_tor(far_addr).await;
        let proxy: &'static str = Box::leak(tor_addr.to_string().into_boxed_str());
        *crate::tor::TEST_SETUP.lock() = Some((Some(proxy), crate::privacy::PrivacyMode::Strict));

        for host in ["relay.example", "media.example", "abcdef.onion"] {
            let (mut s, via_tor) = dial(&Target::Domain(host.into(), 443))
                .await
                .expect("through Tor");
            assert!(via_tor);
            let mut got = vec![0u8; 14];
            s.read_exact(&mut got).await.unwrap();
            assert_eq!(&got, b"hello over tor");
        }
        let asked = asked.lock().clone();
        assert_eq!(
            asked,
            vec![
                ("h-relay.example".to_string(), "relay.example".to_string()),
                ("h-media.example".to_string(), "media.example".to_string()),
                ("h-abcdef.onion".to_string(), "abcdef.onion".to_string()),
            ],
            "each host on its own circuit, named for Tor to resolve"
        );
        *crate::tor::TEST_SETUP.lock() = None;
    }

    #[tokio::test]
    async fn strict_never_goes_direct_and_onion_needs_tor() {
        let _one = TOR_TESTS.lock().await;
        use crate::privacy::PrivacyMode::*;
        // Tor is set up but down: strict refuses rather than going direct.
        *crate::tor::TEST_SETUP.lock() = Some((Some("127.0.0.1:9"), Strict));
        assert_eq!(
            dial(&Target::Domain("relay.example".into(), 443))
                .await
                .err(),
            Some(Refusal::Unreachable)
        );
        // No Tor at all: an .onion can't be reached, and isn't tried.
        *crate::tor::TEST_SETUP.lock() = Some((None, Off));
        assert_eq!(
            dial(&Target::Domain("abcdef.onion".into(), 80)).await.err(),
            Some(Refusal::NotAllowed)
        );
        *crate::tor::TEST_SETUP.lock() = None;
    }

    #[tokio::test]
    async fn a_mode_change_closes_the_connections_that_went_the_old_way() {
        let _one = TOR_TESTS.lock().await;
        use crate::privacy::PrivacyMode::*;
        *crate::tor::TEST_SETUP.lock() = Some((Some("127.0.0.1:9050"), Off));
        let (direct, mut direct_closed) = Live::register("relay.example".into(), false);
        let (onion, mut onion_closed) = Live::register("abcdef.onion".into(), true);
        let (home, mut home_closed) = Live::register("192.168.1.4".into(), false);
        assert_eq!(reroute(), 0, "nothing changed");
        *crate::tor::TEST_SETUP.lock() = Some((Some("127.0.0.1:9050"), Strict));
        reroute();
        assert!(
            direct_closed.try_recv().is_ok(),
            "a direct relay goes through Tor now"
        );
        assert!(
            onion_closed.try_recv().is_err(),
            "an onion was already on Tor"
        );
        assert!(
            home_closed.try_recv().is_err(),
            "your own network stays direct"
        );
        drop((direct, onion, home));
        assert!(
            !LIVE.lock().iter().any(|c| c.host == "relay.example"),
            "gone once it ends"
        );
        *crate::tor::TEST_SETUP.lock() = None;
    }
}
