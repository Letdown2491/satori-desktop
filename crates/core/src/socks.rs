//! The screening SOCKS5 transport — how the relay pool dials (M5 WP2).
//!
//! nostr-sdk resolves and dials relay hosts itself (async-wsocket, no
//! connector hook), but it accepts a per-relay SOCKS5 proxy policy
//! (`Proxy::custom`, evaluated at connect time). So the guard goes
//! where the dial goes: this module runs a loopback SOCKS5 server and
//! pool.rs points every relay at it. The server never sees a
//! hostname it hasn't screened:
//!
//! - IP-literal targets: [`net_guard::is_public_unicast_ip`] or refused.
//! - Domain targets: [`net_guard::resolve_pinned_public`] — fail closed
//!   on any non-public answer (a public/private mix poisons the name).
//! - User-entered relays skip the screen: they're in the exemption set,
//!   which remote data can never join (net_guard.rs, "the user-relay
//!   exemption"). Only relay connections get that ([`Use`]); server
//!   fetches have their own listener and are always screened.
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
/// How long one address gets before the next is tried beside it.
const NEXT_ADDRESS: Duration = Duration::from_millis(300);
/// The most addresses tried for one connection: the answer to a lookup is
/// the other side's to write.
const MAX_ADDRESSES: usize = 8;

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

/// What a transport server carries. Only relay connections keep the
/// user's exemption from the screen (net_guard's ledger): a fetch's
/// address comes from other people's posts, so allowing a relay on your
/// own network must not let a post reach that host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Relay,
    Fetch,
}

/// Bind `127.0.0.1:0` and serve until dropped. Bind failure is the
/// caller's problem (no loopback listener = no screened transport =
/// pool.rs refuses to build the client unpinned; fail closed, not
/// fall back).
pub async fn spawn(use_: Use) -> std::io::Result<ScreeningSocks> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        loop {
            let (stream, peer) = accept(&listener).await;
            // Only the process itself may use the guard: a
            // loopback listener is reachable by every local
            // user, and this server dials ARBITRARY hosts.
            if !peer.ip().is_loopback() {
                continue;
            }
            tokio::spawn(serve_conn(stream, use_));
        }
    });
    Ok(ScreeningSocks { addr, task })
}

/// The next connection. A failed accept is not the end of the listener:
/// the usual cause is running out of open files for a moment, and giving
/// up there left nothing able to connect until a restart (#147).
pub(crate) async fn accept(
    listener: &tokio::net::TcpListener,
) -> (tokio::net::TcpStream, SocketAddr) {
    loop {
        match listener.accept().await {
            Ok(conn) => return conn,
            Err(e) => {
                crate::dlog!("transport: a connection wasn't taken ({})", e.kind());
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn serve_conn(stream: tokio::net::TcpStream, use_: Use) {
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
    let (outbound, via_tor) = match dial(&target, use_).await {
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
    let (live, closed) = Live::register(target.host(), target.port(), via_tor);
    tokio::select! {
        _ = pipe(rd.reunite(wr).expect("two halves of one stream"), outbound) => {}
        // Its route changed, or it's being replaced: hang up, and the
        // client dials again.
        _ = closed => {}
    }
    drop(live);
}

/// How long one direction may go on after the other has ended.
const LINGER: Duration = Duration::from_secs(5);

/// Carry bytes both ways, and pass on each side's goodbye: when one hangs
/// up, the other hears it. Waiting for both to end kept a connection the
/// relay had closed looking alive until the next ping failed, and one to a
/// dead relay open for good (#147).
async fn pipe(near: tokio::net::TcpStream, far: tokio::net::TcpStream) {
    let (mut near_in, mut near_out) = near.into_split();
    let (mut far_in, mut far_out) = far.into_split();
    let up = async {
        let sent = tokio::io::copy(&mut near_in, &mut far_out).await;
        let _ = far_out.shutdown().await;
        sent.is_ok()
    };
    let down = async {
        let got = tokio::io::copy(&mut far_in, &mut near_out).await;
        let _ = near_out.shutdown().await;
        got.is_ok()
    };
    tokio::pin!(up, down);
    // A clean end lets the other direction finish; an error ends both.
    tokio::select! {
        clean = &mut up => if clean {
            let _ = tokio::time::timeout(LINGER, down).await;
        },
        clean = &mut down => if clean {
            let _ = tokio::time::timeout(LINGER, up).await;
        },
    }
}

/// Notice a dead connection in well under a minute. After sleep, or when
/// the network changes, nothing closes it: bytes go out and no answer
/// comes. Best effort, the connection works without.
fn notice_when_dead(stream: &tokio::net::TcpStream) {
    let sock = socket2::SockRef::from(stream);
    let probes = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10));
    let _ = sock.set_tcp_keepalive(&probes);
    // The same for bytes sent and never acknowledged, which probes skip.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let _ = sock.set_tcp_user_timeout(Some(UNANSWERED));
}

/// How long sent bytes may go unacknowledged.
#[cfg(any(target_os = "linux", target_os = "android"))]
const UNANSWERED: Duration = Duration::from_secs(20);

/// The connections the transport carries, with the way each was dialed.
static LIVE: parking_lot::Mutex<Vec<LiveConn>> = parking_lot::Mutex::new(Vec::new());
static NEXT_LIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct LiveConn {
    id: u64,
    host: String,
    port: u16,
    via_tor: bool,
    close: Option<tokio::sync::oneshot::Sender<()>>,
}

/// One connection's place in [`LIVE`], given up when it ends.
struct Live(u64);

impl Live {
    fn register(
        host: String,
        port: u16,
        via_tor: bool,
    ) -> (Live, tokio::sync::oneshot::Receiver<()>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = NEXT_LIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        LIVE.lock().push(LiveConn {
            id,
            host,
            port,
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

/// Close connections that can't be trusted any more: all of them after
/// sleep or a network change, or those to `only` (relay addresses) when
/// they stopped answering. A dead one still says it's connected, so
/// asking it proves nothing. Clients dial again on their own.
pub fn hang_up(only: Option<&[String]>) -> usize {
    let only: Option<Vec<(String, u16)>> =
        only.map(|urls| urls.iter().filter_map(|u| far_end(u)).collect());
    let mut closed = 0;
    for c in LIVE.lock().iter_mut() {
        let meant = only
            .as_ref()
            .is_none_or(|o| o.iter().any(|(h, p)| *h == c.host && *p == c.port));
        if meant && let Some(tx) = c.close.take() {
            let _ = tx.send(());
            closed += 1;
        }
    }
    closed
}

/// The host and port a relay address is dialed at.
fn far_end(url: &str) -> Option<(String, u16)> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let host = host.trim_end_matches('.').to_string();
    Some((host, url.port_or_known_default()?))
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
async fn dial(target: &Target, use_: Use) -> Result<(tokio::net::TcpStream, bool), Refusal> {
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
    let direct = || async { direct(target, use_).await.map(|s| (s, false)) };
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

/// A direct connection. THE GUARD: anything but a connection to one of
/// the user's own relays is screened to public addresses first.
async fn direct(target: &Target, use_: Use) -> Result<tokio::net::TcpStream, Refusal> {
    // The user's own relays (and the house indexers) keep their exemption
    // from the screen: they may live on your own network.
    if use_ == Use::Relay && crate::net_guard::user_chosen_host(&target.host()) {
        let addrs = match target {
            Target::Ip(ip, port) => vec![SocketAddr::new(*ip, *port)],
            Target::Domain(_, port) => tokio::net::lookup_host((target.host(), *port))
                .await
                .map_err(|_| Refusal::Unreachable)?
                .collect(),
        };
        return connect_any(addrs).await;
    }
    connect_any(screen(target).await.map_err(|_| Refusal::NotAllowed)?).await
}

/// Connect to the first of a name's addresses that answers. One may be
/// dead (broken IPv6 is the usual case), so the families take turns and
/// the next address starts after [`NEXT_ADDRESS`], or at once when one
/// fails. [`CONNECT_TIMEOUT`] covers them all.
async fn connect_any(addrs: Vec<SocketAddr>) -> Result<tokio::net::TcpStream, Refusal> {
    use futures_util::StreamExt;
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (first, second): (Vec<_>, Vec<_>) =
        addrs.into_iter().partition(|a| a.is_ipv6() == first_is_v6);
    let mut second = second.into_iter();
    let mut order = Vec::new();
    for addr in first {
        order.push(addr);
        order.extend(second.next());
    }
    order.extend(second);
    order.truncate(MAX_ADDRESSES);
    let mut waiting = order.into_iter();

    let race = async {
        let mut tries = futures_util::stream::FuturesUnordered::new();
        loop {
            if let Some(addr) = waiting.next() {
                tries.push(tokio::net::TcpStream::connect(addr));
            }
            tokio::select! {
                tried = tries.next() => match tried {
                    Some(Ok(stream)) => {
                        notice_when_dead(&stream);
                        return Ok(stream);
                    }
                    Some(Err(_)) => {}
                    None => return Err(Refusal::Unreachable),
                },
                _ = tokio::time::sleep(NEXT_ADDRESS), if waiting.len() > 0 => {}
            }
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, race)
        .await
        .unwrap_or(Err(Refusal::Unreachable))
}

/// The process-wide transport, on its own thread, for what connects
/// outside a relay pool: one server for relays (the bunker's, the
/// wallet's), one for server fetches, which get no exemption ([`Use`]).
/// `None` if loopback won't bind, and then nothing is fetched.
pub fn shared(use_: Use) -> Option<SocketAddr> {
    static SHARED: std::sync::OnceLock<Option<(SocketAddr, SocketAddr)>> =
        std::sync::OnceLock::new();
    let (relays, fetches) = (*SHARED.get_or_init(|| {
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
                    match (spawn(Use::Relay).await, spawn(Use::Fetch).await) {
                        (Ok(relays), Ok(fetches)) => {
                            let _ = tx.send(Some((relays.addr(), fetches.addr())));
                            // Serve for the life of the process.
                            std::future::pending::<()>().await;
                            drop((relays, fetches));
                        }
                        _ => {
                            let _ = tx.send(None);
                        }
                    }
                });
            })
            .ok()?;
        rx.recv().ok().flatten()
    }))?;
    Some(match use_ {
        Use::Relay => relays,
        Use::Fetch => fetches,
    })
}

/// An HTTP client's proxy, for `reqwest::Proxy::custom`: always the shared
/// transport, which screens direct connections as the client's resolver
/// would, takes Tor's when the mode says so (Tor resolves the name), and
/// can close a kept-alive connection when the mode changes.
pub fn http_proxy(_url: &url::Url) -> Option<String> {
    // Without the transport nothing is fetched: a closed port fails.
    Some(match shared(Use::Fetch) {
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

    fn port(&self) -> u16 {
        match self {
            Target::Ip(_, port) | Target::Domain(_, port) => *port,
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
pub(crate) async fn screen(target: &Target) -> Result<Vec<SocketAddr>, ()> {
    match target {
        Target::Ip(ip, port) => {
            if crate::net_guard::is_public_ip(ip) {
                Ok(vec![SocketAddr::new(*ip, *port)])
            } else {
                Err(())
            }
        }
        Target::Domain(host, port) => {
            let host = host.trim_end_matches('.');
            crate::net_guard::resolve_pinned_public(host, *port)
                .await
                .map_err(|_| ())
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
            assert_eq!(
                screen(&t).await.unwrap(),
                vec!["8.8.8.8:53".parse::<SocketAddr>().unwrap()]
            );
        });
    }

    #[tokio::test]
    async fn handshake_refuses_internal_connect() {
        // The full server path: greet, request 127.0.0.1:9, expect the
        // ruleset refusal (reply code 0x02) — no byte dials anywhere.
        let server = spawn(Use::Relay).await.expect("bind loopback");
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
        let server = spawn(Use::Relay).await.expect("bind loopback");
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
            let (mut s, via_tor) = dial(&Target::Domain(host.into(), 443), Use::Relay)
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
            dial(&Target::Domain("relay.example".into(), 443), Use::Relay)
                .await
                .err(),
            Some(Refusal::Unreachable)
        );
        // No Tor at all: an .onion can't be reached, and isn't tried.
        *crate::tor::TEST_SETUP.lock() = Some((None, Off));
        assert_eq!(
            dial(&Target::Domain("abcdef.onion".into(), 80), Use::Relay)
                .await
                .err(),
            Some(Refusal::NotAllowed)
        );
        *crate::tor::TEST_SETUP.lock() = None;
    }

    #[tokio::test]
    async fn a_mode_change_closes_the_connections_that_went_the_old_way() {
        let _one = TOR_TESTS.lock().await;
        use crate::privacy::PrivacyMode::*;
        *crate::tor::TEST_SETUP.lock() = Some((Some("127.0.0.1:9050"), Off));
        let (direct, mut direct_closed) = Live::register("relay.example".into(), 443, false);
        let (onion, mut onion_closed) = Live::register("abcdef.onion".into(), 443, true);
        let (home, mut home_closed) = Live::register("192.168.1.4".into(), 443, false);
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

    /// A connection through the transport to a local far end, and that
    /// far end's side of it.
    async fn piped() -> (tokio::net::TcpStream, tokio::net::TcpStream) {
        let far = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let out = tokio::net::TcpStream::connect(far.local_addr().unwrap())
            .await
            .unwrap();
        let (far_side, _) = far.accept().await.unwrap();
        let near = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let client = tokio::net::TcpStream::connect(near.local_addr().unwrap())
            .await
            .unwrap();
        let (inner, _) = near.accept().await.unwrap();
        tokio::spawn(pipe(inner, out));
        (client, far_side)
    }

    /// #147: a relay that hangs up must not look connected. The pipe used
    /// to wait for both directions to end, so the client never heard.
    #[tokio::test]
    async fn a_far_end_hanging_up_reaches_the_client() {
        let (mut client, mut far) = piped().await;
        far.write_all(b"bye").await.unwrap();
        drop(far);
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut got))
            .await
            .expect("the client hears the hang-up")
            .unwrap();
        assert_eq!(got, b"bye", "and what was sent before it");
    }

    /// #147: a connection the client gave up must not stay open because
    /// the far end is dead and never answers.
    #[tokio::test]
    async fn a_client_leaving_frees_the_connection() {
        let (client, mut far) = piped().await;
        drop(client);
        let mut buf = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(2), far.read(&mut buf)).await;
        assert_eq!(read.expect("the far end hears it").unwrap(), 0);
        // It never hangs up itself, and is let go all the same.
        let gone = tokio::time::timeout(LINGER + Duration::from_secs(3), async {
            while far.write_all(b"x").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        gone.await.expect("the far socket is closed");
    }

    /// #147: running out of open files ended the accept loop, and then
    /// nothing connected until a restart. In its own process, because the
    /// limit is the whole process's.
    #[test]
    fn running_out_of_files_does_not_end_the_transport() {
        const CHILD: &str = "SATORI_TEST_FILE_LIMIT";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("socks::tests::running_out_of_files_does_not_end_the_transport")
                .env(CHILD, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{said}");
            return;
        }
        let limit = libc::rlimit {
            rlim_cur: 64,
            rlim_max: 64,
        };
        // SAFETY: a valid rlimit.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let server = spawn(Use::Relay).await.unwrap();
            let early = tokio::net::TcpSocket::new_v4().unwrap();
            let mut full = Vec::new();
            while let Ok(f) = std::fs::File::open("/dev/null") {
                full.push(f);
            }
            let mut c = early.connect(server.addr()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(full);
            c.write_all(&[5, 1, 0]).await.unwrap();
            let mut reply = [0u8; 2];
            tokio::time::timeout(Duration::from_secs(3), c.read_exact(&mut reply))
                .await
                .expect("it still answers")
                .expect("it still answers");
            assert_eq!(reply, [5, 0]);
        });
    }

    /// Only the relays named, by host and port, however they're spelled.
    #[test]
    fn hanging_up_closes_only_the_relays_named() {
        let (_a, mut a) = Live::register("hang-a.example".into(), 443, false);
        let (_b, mut b) = Live::register("hang-b.example".into(), 443, false);
        let (_c, mut c) = Live::register("hang-a.example".into(), 7777, false);
        let named = ["wss://Hang-A.example/".to_string(), "junk".into()];
        assert_eq!(hang_up(Some(&named)), 1);
        assert!(a.try_recv().is_ok());
        assert!(b.try_recv().is_err() && c.try_recv().is_err());
        assert_eq!(hang_up(Some(&named)), 0, "once each");
        assert_eq!(
            far_end("ws://[::1]:7777"),
            Some(("::1".to_string(), 7777)),
            "spelled as it's dialed"
        );
    }

    /// A name's first address may be dead (broken IPv6 is the usual case):
    /// the next one is tried without waiting the dead one out.
    #[tokio::test]
    async fn a_dead_first_address_falls_back_to_the_next() {
        let live = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let live = live.local_addr().unwrap();
        // Port 9 refuses at once; 192.0.2.1 (TEST-NET) never answers.
        for dead in ["127.0.0.1:9", "192.0.2.1:443"] {
            let started = std::time::Instant::now();
            let s = connect_any(vec![dead.parse().unwrap(), live])
                .await
                .expect("the live address answers");
            assert_eq!(s.peer_addr().unwrap(), live);
            assert!(started.elapsed() < Duration::from_secs(5), "{dead}");
        }
        assert_eq!(
            connect_any(vec!["127.0.0.1:9".parse().unwrap()])
                .await
                .err(),
            Some(Refusal::Unreachable)
        );
        assert_eq!(connect_any(vec![]).await.err(), Some(Refusal::Unreachable));
    }

    /// Allowing a relay on your own network allows the relay, not a
    /// picture that someone else's post loads from the same host.
    #[test]
    fn the_relay_exemption_does_not_reach_fetches() {
        let _env = crate::test_env::EnvGuard::new("socks-exempt");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let _one = TOR_TESTS.lock().await;
            *crate::tor::TEST_SETUP.lock() = Some((None, crate::privacy::PrivacyMode::Off));
            let home = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = home.local_addr().unwrap().port();
            let host = "localhost";
            crate::net_guard::allow_direct_relay(host);
            crate::net_guard::allow_direct_relay("127.0.0.77");
            for target in [
                Target::Domain(host.into(), port),
                Target::Ip("127.0.0.77".parse().unwrap(), port),
            ] {
                assert_eq!(
                    dial(&target, Use::Fetch).await.err(),
                    Some(Refusal::NotAllowed),
                    "a fetch is screened"
                );
                assert_ne!(
                    dial(&target, Use::Relay).await.err(),
                    Some(Refusal::NotAllowed),
                    "a relay keeps its exemption"
                );
            }
            // HTTP clients get the screened server, not the relays' one.
            let url = url::Url::parse("https://example.com").unwrap();
            let fetches = shared(Use::Fetch).unwrap();
            assert_eq!(http_proxy(&url), Some(format!("socks5h://{fetches}")));
            assert_ne!(shared(Use::Relay), Some(fetches));
            crate::net_guard::disallow_direct_relay(host);
            crate::net_guard::disallow_direct_relay("127.0.0.77");
            *crate::tor::TEST_SETUP.lock() = None;
        });
    }
}
