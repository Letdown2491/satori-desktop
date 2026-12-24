//! Test-only NIP-01 relay mock: REQ/CLOSED/EOSE bookkeeping, EVENT
//! broadcast, stored-event replay, a server-side kick.
//!
//! A REQ replays the stored events that match its filters the way
//! NIP-01 says: an event matches if it matches ANY filter, every field
//! is checked (ids, authors, kinds, tags, since, until), and a filter's
//! `limit` keeps only its newest matches (ties: lowest id first). The
//! replay is sent newest first, then EOSE. Live `publish` still routes
//! by subscription id without matching, and the tests control what
//! publishes.

use crate::pool::Pool;
use futures_util::{SinkExt, StreamExt};
use nostr::prelude::*;
use nostr_sdk::client::ClientNotification;
use parking_lot::Mutex;
use std::sync::Arc;

/// Live connections: each socket's sender plus the REQ ids it holds.
type Conns = Arc<Mutex<Vec<(mpsc::UnboundedSender<Message>, Arc<Mutex<Vec<String>>>)>>>;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// How a mock treats requests.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Normal,
    /// REQs get no reply at all.
    Silent,
    /// REQs are refused with a CLOSED.
    Closes,
    /// The same, in words without a machine-readable prefix.
    ClosesPlainly,
    /// Reads work; events are refused.
    ReadOnly,
}

/// A loopback address nothing listens on, for a relay that is offline
/// now and may come back ([`MockRelay::spawn_at`]).
pub async fn offline_addr() -> std::net::SocketAddr {
    let held = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await;
    held.unwrap().local_addr().unwrap()
}

pub struct MockRelay {
    mode: Arc<Mutex<Mode>>,
    addr: std::net::SocketAddr,
    /// Every live connection: its broadcast sink + its open sub ids.
    conns: Conns,
    /// Published events, replayed to late REQs.
    events: Arc<Mutex<Vec<Event>>>,
    /// Total WS connections ever accepted (reconnect detection).
    conns_seen: Arc<std::sync::atomic::AtomicUsize>,
    /// Connections up to this one are dead ([`MockRelay::go_dead`]).
    dead_up_to: Arc<std::sync::atomic::AtomicUsize>,
    /// The filters of every REQ so far.
    asked: Arc<Mutex<Vec<Filter>>>,
    /// The most posts one answer holds, whatever the filter asks for.
    cap: Arc<std::sync::atomic::AtomicUsize>,
}

impl MockRelay {
    /// Every event of a kind held here, oldest arrival first.
    pub fn stored(&self, kind: Kind) -> Vec<Event> {
        let events = self.events.lock();
        events
            .iter()
            .filter(|ev| ev.kind == kind)
            .cloned()
            .collect()
    }

    /// Store events without broadcasting them, as if the relay already
    /// had them before anyone connected (history for REQ replay).
    pub fn seed(&self, events: impl IntoIterator<Item = Event>) {
        self.events.lock().extend(events);
    }

    pub async fn spawn() -> Self {
        Self::spawn_with_auth(false).await
    }

    /// A relay coming back at an address from [`offline_addr`].
    pub async fn spawn_at(addr: std::net::SocketAddr) -> Self {
        let listener = tokio::net::TcpListener::bind(addr).await.expect("rebind");
        Self::serve(listener, false)
    }

    /// Every connection open now goes dead without closing, as after
    /// sleep: nothing is read or answered, pings included. New ones work.
    pub fn go_dead(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        self.dead_up_to.store(self.conns_seen(), SeqCst);
    }

    /// Connections accepted so far.
    pub fn conns_seen(&self) -> usize {
        self.conns_seen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Answer with at most `n` posts, without saying so.
    pub fn set_cap(&self, n: usize) {
        self.cap.store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many REQs asked for posts of `kind` so far.
    pub fn asked_for(&self, kind: Kind) -> usize {
        let asked = self.asked.lock();
        asked
            .iter()
            .filter(|f| f.kinds.as_ref().is_some_and(|k| k.contains(&kind)))
            .count()
    }

    pub fn set_mode(&self, mode: Mode) {
        *self.mode.lock() = mode;
    }

    /// An auth-gated mock (the relay.nostr.build shape): every REQ
    /// before a valid NIP-42 auth gets an ["AUTH", challenge] frame and
    /// a `CLOSED ... auth-required` reply; the REQ is NOT registered.
    /// A signed kind-22242 event carrying the challenge (sig verified,
    /// relay tag checked) marks the connection authenticated, and a
    /// subsequent REQ is accepted.
    pub async fn spawn_auth_gated() -> Self {
        Self::spawn_with_auth(true).await
    }

    async fn spawn_with_auth(auth_required: bool) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind loopback mock relay");
        Self::serve(listener, auth_required)
    }

    fn serve(listener: tokio::net::TcpListener, auth_required: bool) -> Self {
        let mode = Arc::new(Mutex::new(Mode::default()));
        let mode_accept = mode.clone();
        let addr = listener.local_addr().unwrap();
        let conns: Conns = Arc::new(Mutex::new(Vec::new()));
        // Published events, replayed to late REQs (a REQ may land
        // after the test publishes — the relay still serves it).
        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let conns_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let conns_accept = conns.clone();
        let events_accept = events.clone();
        let seen_accept = conns_seen.clone();
        let dead_up_to = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dead_accept = dead_up_to.clone();
        let asked: Arc<Mutex<Vec<Filter>>> = Arc::default();
        let asked_accept = asked.clone();
        let cap = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let cap_accept = cap.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                let nth = seen_accept.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let dead_in = dead_accept.clone();
                let (asked_in, cap_in) = (asked_accept.clone(), cap_accept.clone());
                let (mut sink, mut peer) = ws.split();
                let subs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
                // Broadcast pump: frames the relay "sends" land here.
                let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
                conns_accept.lock().push((tx.clone(), subs.clone()));
                tokio::spawn(async move {
                    while let Some(frame) = rx.recv().await {
                        if sink.send(frame).await.is_err() {
                            break;
                        }
                    }
                });
                // Inbound pump: REQ/CLOSE bookkeeping, EOSE replies.
                let mode_in = mode_accept.clone();
                let (tx_in, subs_in, events_in) = (tx.clone(), subs.clone(), events_accept.clone());
                // Per-connection NIP-42 state (auth-gated mode): the
                // challenge this conn was issued + whether a valid auth
                // event landed.
                let authed = Arc::new(Mutex::new(false));
                let challenge = Arc::new(Mutex::new(String::new()));
                tokio::spawn(async move {
                    // Pings/Pongs/Binary frames must NOT end the pump
                    // (the SDK pings its relays) — skip, don't exit.
                    while let Some(msg) = peer.next().await {
                        if nth <= dead_in.load(std::sync::atomic::Ordering::SeqCst) {
                            std::future::pending::<()>().await;
                        }
                        let Ok(Message::Text(text)) = msg else {
                            continue;
                        };
                        let Ok(msg) = serde_json::from_str::<serde_json::Value>(&text) else {
                            continue;
                        };
                        let Some(arr) = msg.as_array() else {
                            continue;
                        };
                        let Some(kind) = arr.first().and_then(|v| v.as_str()) else {
                            continue;
                        };
                        if auth_required && kind == "AUTH" {
                            // ["AUTH", <event>]: the client's NIP-42
                            // answer. Verify kind, challenge, relay tag,
                            // and the signature itself.
                            let want_challenge = challenge.lock().clone();
                            let parsed = arr
                                .get(1)
                                .and_then(|v| serde_json::from_value::<Event>(v.clone()).ok());
                            let valid = parsed.as_ref().is_some_and(|ev| {
                                let tags_ok = ev.tags.iter().any(|t| {
                                    t.as_slice().first().map(String::as_str) == Some("challenge")
                                        && t.as_slice().get(1) == Some(&want_challenge)
                                }) && ev.tags.iter().any(|t| {
                                    t.as_slice().first().map(String::as_str) == Some("relay")
                                        && t.as_slice().get(1).map(String::as_str)
                                            == Some(format!("ws://{addr}").as_str())
                                });
                                u16::from(ev.kind) == 22242 && tags_ok && ev.verify().is_ok()
                            });
                            if valid {
                                *authed.lock() = true;
                                if let Some(ev) = parsed {
                                    let ok = Message::Text(
                                        serde_json::json!(["OK", ev.id.to_string(), true, ""])
                                            .to_string()
                                            .into(),
                                    );
                                    let _ = tx_in.send(ok);
                                }
                            } else {
                                let bad = Message::Text(
                                    serde_json::json!([
                                        "OK",
                                        parsed.map(|e| e.id.to_string()).unwrap_or_default(),
                                        false,
                                        "invalid auth event"
                                    ])
                                    .to_string()
                                    .into(),
                                );
                                let _ = tx_in.send(bad);
                            }
                            continue;
                        }
                        let mode = *mode_in.lock();
                        let id = || arr.get(1).cloned().unwrap_or_default();
                        let refusal = match (mode, kind) {
                            (Mode::Silent, "REQ") => continue,
                            (Mode::Closes, "REQ") => {
                                Some(serde_json::json!(["CLOSED", id(), "error: no"]))
                            }
                            (Mode::ClosesPlainly, "REQ") => Some(serde_json::json!([
                                "CLOSED",
                                id(),
                                "too many subscriptions"
                            ])),
                            (Mode::ReadOnly, "EVENT") => {
                                let id = id()["id"].clone();
                                Some(serde_json::json!(["OK", id, false, "blocked: no"]))
                            }
                            _ => None,
                        };
                        if let Some(frame) = refusal {
                            let _ = tx_in.send(Message::Text(frame.to_string().into()));
                            continue;
                        }
                        if kind == "EVENT" {
                            // ["EVENT", <event>]: a client publish. Kept
                            // for later REQs and acknowledged.
                            if let Some(ev) = arr
                                .get(1)
                                .and_then(|v| serde_json::from_value::<Event>(v.clone()).ok())
                            {
                                let ok = serde_json::json!(["OK", ev.id.to_string(), true, ""]);
                                events_in.lock().push(ev);
                                let _ = tx_in.send(Message::Text(ok.to_string().into()));
                            }
                            continue;
                        }
                        let Some(sub_id) = arr.get(1).and_then(|v| v.as_str()) else {
                            continue;
                        };
                        if auth_required && kind == "REQ" && !*authed.lock() {
                            // Unauthenticated REQ: issue the challenge
                            // (if not yet issued) and refuse the sub —
                            // the relay.nostr.build shape.
                            let issued = challenge.lock().clone();
                            let challenge_str = if issued.is_empty() {
                                let c = format!(
                                    "challenge-{}",
                                    std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_nanos())
                                        .unwrap_or(0)
                                );
                                *challenge.lock() = c.clone();
                                c
                            } else {
                                issued
                            };
                            let auth_frame = Message::Text(
                                serde_json::json!(["AUTH", challenge_str])
                                    .to_string()
                                    .into(),
                            );
                            let _ = tx_in.send(auth_frame);
                            let closed = Message::Text(
                                serde_json::json!([
                                    "CLOSED",
                                    sub_id,
                                    "auth-required: authenticate before subscribing"
                                ])
                                .to_string()
                                .into(),
                            );
                            let _ = tx_in.send(closed);
                            continue;
                        }
                        match kind {
                            "REQ" => {
                                let filters: Result<Vec<Filter>, _> = arr[2..]
                                    .iter()
                                    .map(|f| serde_json::from_value::<Filter>(f.clone()))
                                    .collect();
                                let Ok(filters) = filters else {
                                    let closed = Message::Text(
                                        serde_json::json!(["CLOSED", sub_id, "error: bad filter"])
                                            .to_string()
                                            .into(),
                                    );
                                    let _ = tx_in.send(closed);
                                    continue;
                                };
                                subs_in.lock().push(sub_id.to_string());
                                asked_in.lock().extend(filters.iter().cloned());
                                let cap = cap_in.load(std::sync::atomic::Ordering::SeqCst);
                                let store = events_in.lock().clone();
                                for ev in replay(&store, &filters).into_iter().take(cap) {
                                    let frame = Message::Text(
                                        serde_json::json!([
                                            "EVENT",
                                            sub_id,
                                            serde_json::to_value(&ev).expect("event serializes"),
                                        ])
                                        .to_string()
                                        .into(),
                                    );
                                    let _ = tx_in.send(frame);
                                }
                                let eose = Message::Text(
                                    serde_json::json!(["EOSE", sub_id]).to_string().into(),
                                );
                                let _ = tx_in.send(eose);
                            }
                            "CLOSE" => {
                                subs_in.lock().retain(|id| id != sub_id);
                            }
                            _ => {}
                        }
                    }
                });
            }
        });

        Self {
            mode,
            addr,
            conns,
            events,
            conns_seen,
            dead_up_to,
            asked,
            cap,
        }
    }

    /// The relay url (loopback, plain ws — pair with
    /// net_guard::allow_loopback_relays_for_test + allow_direct_url so
    /// the pool dials it direct and routes to it).
    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    /// Wait until at least `want` subscriptions are open across the
    /// relay (the client's REQs landed), bounded — else the test
    /// publishes before any sub exists and nothing can be delivered.
    pub async fn wait_open_subs(&self, want: usize) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let open: usize = self
                .conns
                .lock()
                .iter()
                .map(|(_, subs)| subs.lock().len())
                .sum();
            if open >= want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "mock never saw {want} open subscriptions (saw {open})"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Broadcast an event to every connection with an open
    /// subscription, framed under that connection's first sub id.
    pub fn publish(&self, event: &Event) {
        let mut conns = self.conns.lock();
        // Prune dead connections first (memory-lens audit): kick() +
        // reconnect used to leave every dead sender in the vec forever,
        // and publish/closed_sub iterated them on every call.
        conns.retain(|(tx, _)| !tx.is_closed());
        self.events.lock().push(event.clone());
        let wire = serde_json::to_value(event).expect("event serializes");
        for (tx, subs) in conns.iter() {
            let guard = subs.lock();
            let Some(sub_id) = guard.first() else {
                continue;
            };
            let frame = Message::Text(
                serde_json::json!(["EVENT", sub_id, wire])
                    .to_string()
                    .into(),
            );
            let _ = tx.send(frame);
        }
    }

    /// Relay answers CLOSED for the idx'th open subscription (a plain
    /// message — no machine-readable prefix — the SDK's Remove path).
    /// The socket STAYS OPEN: CLOSED is an in-band reply, and the
    /// relay simply stops serving that subscription.
    pub fn closed_sub(&self, idx: usize) {
        self.closed_sub_reason(idx, "no reason");
    }

    /// In-band CLOSED of the idx-th open subscription on every
    /// connection, with a reason string (machine-readable prefix tests:
    /// auth-required vs restricted vs bare).
    pub fn closed_sub_reason(&self, idx: usize, reason: &str) {
        for (tx, subs) in self.conns.lock().iter() {
            let Some(sub_id) = subs.lock().get(idx).cloned() else {
                continue;
            };
            let frame = Message::Text(
                serde_json::json!(["CLOSED", sub_id, reason])
                    .to_string()
                    .into(),
            );
            let _ = tx.send(frame);
        }
    }

    /// Server-side disconnect of every connection (kick the client;
    /// a healthy SDK reconnects and resubscribes).
    pub fn kick(&self) {
        for (tx, _) in self.conns.lock().iter() {
            let _ = tx.send(Message::Close(None));
        }
    }

    /// Wait until at least `want` connections have been accepted IN
    /// TOTAL (reconnect detection), bounded.
    pub async fn wait_conns_seen(&self, want: usize) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let seen = self.conns_seen.load(std::sync::atomic::Ordering::SeqCst);
            if seen >= want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "mock never saw {want} connections (saw {seen})"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

/// The stored events a REQ with `filters` gets back, newest first.
fn replay(store: &[Event], filters: &[Filter]) -> Vec<Event> {
    let mut newest_first: Vec<&Event> = store.iter().collect();
    newest_first.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    let mut out: Vec<Event> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for filter in filters {
        let matches = newest_first
            .iter()
            .filter(|ev| filter.match_event(ev, MatchEventOptions::new()))
            .take(filter.limit.unwrap_or(usize::MAX));
        for ev in matches {
            if seen.insert(ev.id) {
                out.push((*ev).clone());
            }
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    out
}

/// Did `want` land on the notification stream within 3s? (Silence or
/// stream end → false.)
pub async fn delivered(
    notifications: &mut std::pin::Pin<
        Box<dyn futures_util::Stream<Item = ClientNotification> + Send>,
    >,
    want: EventId,
) -> bool {
    loop {
        let n = tokio::time::timeout(std::time::Duration::from_secs(3), notifications.next()).await;
        match n {
            Ok(Some(ClientNotification::Event { event, .. })) => {
                if event.id == want {
                    return true;
                }
            }
            Ok(Some(_)) => continue,
            _ => return false,
        }
    }
}

/// The shared live-test preamble: isolated env, an exempted loopback
/// mock, a test pool dialing it direct. The guard retracts the
/// process-global direct-dial exemption on drop (net_guard's ledger is
/// global; other tests assert refusal of private dials and must not see
/// a leaked 127.0.0.1 exemption).
pub struct LiveGuard {
    _env: crate::test_env::EnvGuard,
    url: String,
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        crate::net_guard::disallow_direct_url(&self.url);
    }
}

pub async fn pool_with_mock(tag: &str) -> (LiveGuard, MockRelay, Pool, String) {
    let env = crate::test_env::EnvGuard::new(tag);
    let mock = MockRelay::spawn().await;
    let url = mock.url();
    crate::net_guard::allow_direct_url(&url);
    let pool = Pool::open_for_tests().await.expect("pool opens");
    pool.connect_reads(vec![url.clone()]).await.expect("reads");
    // On a busy machine the handshake can outlast a read's budget, and a
    // test that counts questions would see one asked twice.
    for _ in 0..1000 {
        if pool.is_connected(&url).await {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (
        LiveGuard {
            _env: env,
            url: url.clone(),
        },
        mock,
        pool,
        url,
    )
}

/// Same preamble against an AUTH-GATED mock (relay.nostr.build shape),
/// with a LOCAL signing identity attached before the connect so
/// PoolAuthenticator can answer challenges.
pub async fn pool_with_auth_mock(tag: &str) -> (LiveGuard, MockRelay, Pool, String) {
    let env = crate::test_env::EnvGuard::new(tag);
    let mock = MockRelay::spawn_auth_gated().await;
    let url = mock.url();
    crate::net_guard::allow_direct_url(&url);
    let pool = Pool::open_for_tests().await.expect("pool opens");
    pool.set_identity(crate::signer::Signer::Local(Keys::generate()));
    pool.set_own_relays([&url]);
    pool.connect_reads(vec![url.clone()]).await.expect("reads");
    (
        LiveGuard {
            _env: env,
            url: url.clone(),
        },
        mock,
        pool,
        url,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #108: a relay that was down when the computer woke must still
    /// connect when it's back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_down_at_wake_still_reconnects() {
        let (_guard, _mock, pool, _url) = pool_with_mock("wake-redial").await;
        let addr = offline_addr().await;
        let url = format!("ws://{addr}");
        crate::net_guard::allow_direct_url(&url);
        pool.connect_reads(vec![url.clone()]).await.unwrap();
        let relay = pool.client().relay(url.as_str()).await.unwrap().unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(!relay.status().is_connected());
        pool.redial().await;
        let _back = MockRelay::spawn_at(addr).await;
        relay
            .wait_for_connection(std::time::Duration::from_secs(40))
            .await;
        assert!(relay.status().is_connected(), "{}", relay.status());
    }

    /// #147: a post into a connection that died without closing still goes
    /// out, over a new one, and only once. The relay isn't blamed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_post_into_a_dead_connection_goes_out_on_a_new_one() {
        let (_guard, mock, pool, url) = pool_with_mock("dead-post").await;
        let k = Keys::generate();
        let to = [url.clone()];
        assert!(pool.publish(&note(&k, 100, vec![]), &to).await.accepted());
        mock.go_dead();
        let report = pool.publish(&note(&k, 200, vec![]), &to).await;
        assert!(report.accepted(), "{report:?}");
        assert_eq!(mock.stored(Kind::TextNote).len(), 2);

        // Dead again at once: no second replacement, and no blame.
        let before = mock.conns_seen();
        mock.go_dead();
        for at in 300..303 {
            let report = pool.publish(&note(&k, at, vec![]), &to).await;
            assert!(!report.accepted());
            report.remember();
        }
        assert_eq!(mock.conns_seen(), before, "not replaced over and over");
        assert!(!crate::relay_latency::is_write_dead(&url));
    }

    /// #147: a write relay that left the pool and came back as a read
    /// relay was refused by the SDK ("write actions are disabled") for the
    /// rest of the session.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_left_and_came_back_still_takes_posts() {
        let (_guard, _mock, pool, url) = pool_with_mock("write-back").await;
        let k = Keys::generate();
        let to = [url.clone()];
        assert!(pool.publish(&note(&k, 100, vec![]), &to).await.accepted());
        pool.set_reads(&[]).await;
        crate::net_guard::allow_direct_url(&url);
        let report = pool.publish(&note(&k, 150, vec![]), &to).await;
        assert!(report.accepted(), "still a write relay: {report:?}");
        pool.set_reads(&to).await;
        pool.set_reads(&[]).await;
        crate::net_guard::allow_direct_url(&url);
        pool.set_reads(&to).await;
        let report = pool.publish(&note(&k, 200, vec![]), &to).await;
        assert!(report.accepted(), "{report:?}");
    }

    /// #147: a read that no relay answers is asked again on new
    /// connections.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_from_dead_connections_is_asked_again() {
        let (_guard, one, pool, url) = pool_with_mock("dead-read").await;
        let two = MockRelay::spawn().await;
        crate::net_guard::allow_direct_url(&two.url());
        let both = vec![url, two.url()];
        pool.connect_reads(both.clone()).await.unwrap();
        one.wait_conns_seen(1).await;
        two.wait_conns_seen(1).await;
        let ev = note(&Keys::generate(), 100, vec![]);
        let wanted = Filter::new().id(ev.id);
        two.seed([ev.clone()]);
        assert!(pool.get_from(&both, &Filter::new().limit(1)).await.len() == 1);
        one.go_dead();
        two.go_dead();
        let got = pool.get_from(&both, &wanted).await;
        assert_eq!(got.iter().map(|e| e.id).collect::<Vec<_>>(), vec![ev.id]);
        // A relay that refuses has answered: nothing is replaced.
        let before = one.conns_seen() + two.conns_seen();
        one.set_mode(Mode::Closes);
        two.set_mode(Mode::Closes);
        assert!(pool.get_from(&both, &wanted).await.is_empty());
        assert_eq!(one.conns_seen() + two.conns_seen(), before);
    }

    /// #147: waking replaces connections that still say they're connected,
    /// and live subscriptions go on.
    #[tokio::test(flavor = "multi_thread")]
    async fn waking_replaces_a_dead_connection_and_keeps_its_subscriptions() {
        let (_guard, mock, pool, url) = pool_with_mock("dead-wake").await;
        let live = Filter::new().kind(Kind::TextNote);
        pool.client().subscribe(vec![live]).await.unwrap();
        mock.wait_open_subs(1).await;
        // The SDK tells a new connection from an old one by whole seconds.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        mock.go_dead();
        assert!(pool.is_connected(&url).await, "it still says so");
        let mut notifications = pool.client().notifications();
        pool.reconnect_all().await;
        mock.wait_conns_seen(2).await;
        mock.wait_open_subs(2).await;
        let ev = note(&Keys::generate(), 100, vec![]);
        mock.publish(&ev);
        assert!(delivered(&mut notifications, ev.id).await);
    }

    fn note(keys: &Keys, at: u64, tags: Vec<Tag>) -> Event {
        EventBuilder::new(Kind::TextNote, format!("at {at}"))
            .tags(tags)
            .custom_created_at(Timestamp::from(at))
            .finalize(keys)
            .expect("signs")
    }

    fn times(events: &[Event]) -> Vec<u64> {
        events.iter().map(|e| e.created_at.as_secs()).collect()
    }

    #[test]
    fn since_and_until_are_inclusive_bounds() {
        let k = Keys::generate();
        let store: Vec<Event> = (1..=5).map(|t| note(&k, t * 100, vec![])).collect();
        let f = Filter::new()
            .kind(Kind::TextNote)
            .since(Timestamp::from(200))
            .until(Timestamp::from(400));
        assert_eq!(times(&replay(&store, &[f])), vec![400, 300, 200]);
    }

    #[test]
    fn limit_keeps_the_newest_matches_with_lowest_id_on_ties() {
        let k = Keys::generate();
        let mut store: Vec<Event> = (1..=5).map(|t| note(&k, t * 100, vec![])).collect();
        let (a, b) = (note(&k, 600, vec![]), note(&Keys::generate(), 600, vec![]));
        let low = a.id.min(b.id);
        store.extend([a, b]);
        let got = replay(&store, &[Filter::new().limit(1)]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, low, "ties break on the lowest id");
        assert_eq!(
            times(&replay(&store, &[Filter::new().limit(3)])),
            vec![600, 600, 500]
        );
    }

    #[test]
    fn filters_are_ored_and_each_has_its_own_limit() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let mut store: Vec<Event> = (1..=3).map(|t| note(&alice, t * 100, vec![])).collect();
        store.extend((1..=3).map(|t| note(&bob, t * 100 + 50, vec![])));
        let got = replay(
            &store,
            &[
                Filter::new().author(alice.public_key()).limit(1),
                Filter::new().author(bob.public_key()).limit(2),
            ],
        );
        assert_eq!(times(&got), vec![350, 300, 250]);
        // An event matching both filters is sent once.
        let both = replay(
            &store,
            &[Filter::new(), Filter::new().author(bob.public_key())],
        );
        assert_eq!(both.len(), 6);
    }

    #[test]
    fn tags_kinds_and_ids_are_matched() {
        let k = Keys::generate();
        let tagged = note(&k, 100, vec![Tag::hashtag("satori")]);
        let plain = note(&k, 200, vec![]);
        let store = vec![tagged.clone(), plain.clone()];
        let by_tag = replay(&store, &[Filter::new().hashtag("satori")]);
        assert_eq!(
            by_tag.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![tagged.id]
        );
        assert!(replay(&store, &[Filter::new().kind(Kind::Reaction)]).is_empty());
        let by_id = replay(&store, &[Filter::new().id(plain.id)]);
        assert_eq!(
            by_id.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![plain.id]
        );
    }

    /// Over the wire: seeded history comes back filtered and newest
    /// first, then EOSE; a filter that does not parse gets CLOSED.
    #[tokio::test]
    async fn req_over_the_socket_replays_seeded_history() {
        let mock = MockRelay::spawn().await;
        let k = Keys::generate();
        mock.seed((1..=4).map(|t| note(&k, t * 100, vec![])));
        let (mut ws, _) = tokio_tungstenite::connect_async(mock.url())
            .await
            .expect("connects");
        let req = serde_json::json!(["REQ", "s1", {"kinds": [1], "since": 200, "limit": 2}]);
        ws.send(Message::Text(req.to_string().into()))
            .await
            .unwrap();
        let bad = serde_json::json!(["REQ", "s2", {"kinds": "not a list"}]);
        ws.send(Message::Text(bad.to_string().into()))
            .await
            .unwrap();

        let mut got = Vec::new();
        let mut closed = None;
        while closed.is_none() {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
                .await
                .expect("mock answers")
                .expect("socket open")
                .expect("frame");
            let Message::Text(text) = frame else { continue };
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            match v[0].as_str() {
                Some("EVENT") => got.push(v[2]["created_at"].as_u64().unwrap()),
                Some("EOSE") => assert_eq!(got, vec![400, 300], "s1 replay"),
                Some("CLOSED") => closed = Some(v[1].as_str().unwrap().to_string()),
                _ => {}
            }
        }
        assert_eq!(closed.as_deref(), Some("s2"));
    }
}
