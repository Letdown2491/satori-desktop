//! Relay pool — port of `src/data/pool.ts` + `src/nostr/nip65.ts` semantics,
//! v2 (slices 1+2): a nostr-sdk client over the LMDB store.
//!
//! - READ: outbox-routed (outbox.rs quality-weighted set-cover, ≥3/author
//!   where availability allows — WS1, D39), ONE relay per shard via manual
//!   `ReqTarget`s, each shard
//!   on its adaptive latency budget (relay_latency.rs: profiled-empty
//!   relays bail to the floor, rich-but-truncating ones earn the ceiling),
//!   read-dead relays skipped mid-session; indexers as the fallback set.
//!   Seen-on memory (seen.rs) folds learned relays into single-event
//!   fetches (`get_from`, the resolveEvent shape) and the `e`/`q` tag
//!   hints on write paths (actions.ts addTag).
//! - WRITE: own NIP-65 write relays, falling back to indexers. The
//!   publish door gates too (WS2, issue #4): NIP-40-expired events are
//!   refused (the outbox queue must not retry a corpse) and outgoing
//!   kind:5s record their pinned tombstones at the door; reads filter
//!   kind:5 + expired + author-deleted at consume_and_filter (D34).

use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nostr::prelude::*;
use nostr_sdk::authenticator::Authenticator;
use nostr_sdk::client::ReqTarget;
use nostr_sdk::error::Error as SdkError;
use nostr_sdk::prelude::*;
use nostr_sdk::proxy::Proxy;
use nostr_sdk::relay::EventSendStatus;

use crate::deletions;
use crate::hints;
use crate::nip40;
use crate::outbox::{self, RelayList, Route};
use crate::relay_latency;
use crate::seen;
use crate::seen_event;
use crate::signer::Signer;
use crate::store::Store;

/// Bootstrap indexer relays (nip65.ts:9-15). Liveness-probed Nov 2026:
/// relay.coracle.social has no DNS and nos.social 404s websocket upgrades —
/// the TS reference's indexer./relay. hosts are the live ones.
pub const INDEXERS: [&str; 5] = [
    "wss://relay.damus.io",
    "wss://relay.primal.net",
    "wss://indexer.coracle.social",
    "wss://relay.nos.social",
    "wss://purplepag.es",
];

/// The indexers that keep profiles and relay lists but not posts: finding
/// no posts there says nothing (#105).
const PROFILES_ONLY: &[&str] = &["wss://indexer.coracle.social", "wss://purplepag.es"];

/// Whether this relay would have an author's posts at all.
pub(crate) fn keeps_posts(url: &str) -> bool {
    let key = outbox::relay_key(url);
    !PROFILES_ONLY.iter().any(|r| outbox::relay_key(r) == key)
}

pub(crate) fn is_indexer(url: &str) -> bool {
    let key = outbox::relay_key(url);
    INDEXERS.iter().any(|r| outbox::relay_key(r) == key)
}

/// `INDEXERS`, owned.
pub(crate) fn indexers() -> Vec<String> {
    INDEXERS.iter().map(|s| s.to_string()).collect()
}

/// Per-query deadline (pool.ts 'page' budget): the DEFAULT (base) cap.
const READ_BUDGET: Duration = Duration::from_secs(4);
/// Longest `fetch_answered` waits for a connection before it gives up.
const CONNECT_WAIT: Duration = Duration::from_secs(10);
const NOT_CONNECTED: &str = "not connected";
/// The least time between replacing one relay's connection because it
/// didn't answer (#147). Every new connection costs a handshake and sends
/// its subscriptions again.
const REPLACE_EVERY: Duration = Duration::from_secs(60);
/// A read of this many relays is a feed's, worth a log line when empty.
const WIDE: usize = 10;
/// Between steps of replacing a connection.
const SETTLE: Duration = Duration::from_millis(50);
/// Longest a retry waits for its relays to connect again.
const BACK_WAIT: Duration = Duration::from_secs(5);
/// Adaptive-budget ends (pool.ts PAGE_MAX_WAIT / LIST_CEILING): a
/// profiled-empty relay bails fast to the floor; a rich-but-truncating
/// one gets rope toward the ceiling.
const PAGE_BUDGET: Duration = Duration::from_secs(2);
const CEILING_BUDGET: Duration = Duration::from_secs(8);

/// The pool chokepoint (pool.ts consumeAndFilter) — the one door every
/// network read walks through: kind:5s are RECORDED as tombstones
/// wherever they arrive (deletions.rs), then filtered — along with
/// expired copies (NIP-40) and author-deleted ones (NIP-09) — out of the
/// results. Two passes, so a deletion takes effect even on the result
/// set that carried it, regardless of arrival order within it.
fn consume_and_filter(events: impl IntoIterator<Item = Event>, relay: &str) -> BTreeSet<Event> {
    let all: Vec<Event> = events.into_iter().collect();
    for e in &all {
        if u16::from(e.kind) == 5 {
            deletions::record(e, false);
        }
        // WoT graph feed (issue #2 WS1): kind-3 contact lists flowing
        // through ANY read apply to the two-hop graph incrementally
        // (Amethyst applyKind3 discipline — wot.rs ignores non-follows).
        if u16::from(e.kind) == 3 {
            crate::wot::observe(e);
        }
        // Template ledger (D110): the same message from many outside
        // authors (the key-farm shape dedup's per-author count misses).
        crate::filter::observe(e);
    }
    all.into_iter()
        .filter(|e| {
            u16::from(e.kind) != 5
                && !nip40::is_expired(e)
                && !deletions::is_deleted(e)
                // Duplicate-content gate (issue #2 WS2, Amethyst
                // AntiSpamFilter.kt): 5+ duplicates → the author's
                // events stop coming through. Relay attribution rides
                // the shard the events arrived on ("" for client-level
                // fetches, where the relay is not single).
                && !crate::dedup::observe(e, relay)
        })
        .collect()
}

/// WS1 (issue #1): the no-kind-10002 fallback tier. An author who
/// publishes no relay list is routed on their learned author-keyed hints
/// (hints.rs — RelayHintStore.kt's provenance + tag-hint accumulation)
/// BEFORE falling to the indexers, whose mirrors may not carry them at
/// all. Hint relays were screened (routable, non-indexer) at record time,
/// exactly the discipline relay_lists' consumers apply to kind:10002
/// entries.
fn hint_seeded_lists(
    mut lists: HashMap<String, RelayList>,
    authors: &[PublicKey],
) -> HashMap<String, RelayList> {
    for pk in authors {
        let key = pk.to_string();
        if lists.get(&key).is_none_or(RelayList::is_empty) {
            let seeded = hints::for_pubkey(pk);
            if !seeded.is_empty() {
                lists.insert(
                    key,
                    RelayList {
                        write: seeded,
                        read: Vec::new(),
                    },
                );
            }
        }
    }
    lists
}

/// WS1 (issue #2): the extended-network fallback tier. An author with
/// NEITHER a kind:10002 NOR learned hints (D39) still routes somewhere
/// useful if they're in the qualified two-hop network: the greedy
/// relay cover of that network (wot.rs, dark-wisp computeRelaySetCover)
/// — the relays that collectively carry everyone your follows follow.
/// Precedence chain (unchanged for listed authors): kind:10002 →
/// D39 hints → extended-network cover (this tier) → indexers.
fn extended_cover_seeded(
    mut lists: HashMap<String, RelayList>,
    authors: &[PublicKey],
) -> HashMap<String, RelayList> {
    let cover = crate::wot::extended_relays();
    if cover.is_empty() {
        return lists;
    }
    for pk in authors {
        let key = pk.to_string();
        if lists.get(&key).is_none_or(RelayList::is_empty) && crate::wot::is_qualified(pk) {
            lists.insert(
                key,
                RelayList {
                    write: cover.clone(),
                    read: Vec::new(),
                },
            );
        }
    }
    lists
}

/// Routed-relay retention (audit Nov 2026: nothing ever removed a relay —
/// the client's set grew for the process lifetime, sockets/fds/timers and
/// all). Routed relays idle for over ROUTED_IDLE are evicted at the next
/// routed call, the set is capped at ROUTED_CAP (oldest use first), and
/// session teardown sweeps them all. A relay still hosting subscriptions
/// (the live bell) is re-stamped instead — evicting it would kill the
/// live sub silently.
const ROUTED_IDLE: Duration = Duration::from_secs(3600);
const ROUTED_CAP: usize = 60;

/// The session identity the pool answers NIP-42 AUTH challenges with.
///
/// NIP-78 (Sep 2026): relays SHOULD serve kinds 78/30078 only to the
/// authenticated owner, so a challenge must be answered AS THE OWNER's
/// key. A throwaway identity would authenticate and still gain nothing.
/// The identity is attached at session activation and cleared at logout;
/// a challenge arriving with no session fails, as it always has.
///
/// Only the user's own relays get an answer (D130): signing in tells a
/// relay who is asking, and anyone can name a relay in a poll or a
/// relay list. The match is by whole URL, not host.
#[derive(Clone)]
struct PoolIdentity(Arc<tokio::sync::watch::Sender<Identity>>);

#[derive(Default)]
struct Identity {
    signer: Option<Signer>,
    /// The account's NIP-65 relays.
    listed: HashSet<String>,
    /// Its private relays (NIP-37, kind 10013).
    private: HashSet<String>,
}

impl Default for PoolIdentity {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::Sender::new(
            Identity::default(),
        )))
    }
}

impl PoolIdentity {
    /// The relay lists are the last account's: they go with it.
    fn set(&self, signer: Signer) {
        self.0.send_replace(Identity {
            signer: Some(signer),
            ..Identity::default()
        });
    }

    fn clear(&self) {
        self.0.send_replace(Identity::default());
    }

    fn get(&self) -> Option<Signer> {
        self.0.borrow().signer.clone()
    }

    /// The signer, once `url` is one of the user's own relays. `None`
    /// when signed out. For any other relay this stays pending until the
    /// connection ends: an error would make the SDK drop every read
    /// running on that relay, even reads that need no sign-in.
    async fn signer_for(&self, url: &str) -> Option<Signer> {
        let url = outbox::relay_key(url);
        let mut identity = self.0.subscribe();
        let now = identity
            .wait_for(|i| i.signer.is_none() || i.listed.contains(&url) || i.private.contains(&url))
            .await
            .ok()?;
        now.signer.clone()
    }
}

/// The pool's NIP-42 authenticator over the live session identity. The
/// client captures the authenticator Arc at build time and hands the SAME
/// Arc to every relay added later, so the identity inside the lock can
/// change per session (or vanish) without touching the client.
struct PoolAuthenticator(PoolIdentity);

impl std::fmt::Debug for PoolAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The identity (keys) is not Debug by design; never print it.
        f.write_str("PoolAuthenticator")
    }
}

impl Authenticator for PoolAuthenticator {
    // The SDK's `BoxedFuture` alias is crate-private; this is the same
    // type spelled out (Pin<Box<dyn Future + Send>>).
    fn make_auth_event<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
        challenge: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Event, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(signer) = self.0.signer_for(relay_url.as_str()).await else {
                return Err(SdkError::other("no session; not answering AUTH challenge"));
            };
            // NIP-42: kind 22242, ["relay", url], ["challenge", challenge],
            // empty content, signed by the session key. A bunker signer
            // round-trips each challenge through the bunker app (the
            // owner-approved design); local keys sign in-process.
            let pk = signer
                .public_key()
                .await
                .map_err(|e| SdkError::other(e.to_string()))?;
            let unsigned =
                ClientAuthentication::new(challenge, relay_url.clone()).finalize_unsigned(pk);
            signer
                .sign_event(unsigned)
                .await
                .map_err(|e| SdkError::other(e.to_string()))
        })
    }
}

pub struct Pool {
    client: Client,
    /// The screening transport every non-user relay dials through
    /// (socks.rs). Held for the pool's lifetime; dropping it stops the
    /// listener. None only in tests that never connect.
    _screening: crate::socks::ScreeningSocks,
    #[cfg(test)]
    /// Test-only loopback exemption for the route screen (routable):
    /// lets the live-sub tests drive the real REQ plumbing against a
    /// local mock relay. Per-INSTANCE, so parallel screen tests that
    /// assert loopback refusal never observe it.
    allow_loopback: bool,
    pub store: Store,
    identity: PoolIdentity,
    /// When each relay's connection was last replaced, by `relay_key`
    /// (`REPLACE_EVERY`).
    replaced: Mutex<HashMap<String, Instant>>,
    /// Relays added for ROUTED reads (url -> last routed use), evicted when
    /// idle, capped, and swept at session teardown (ROUTED_IDLE/ROUTED_CAP).
    routed: Mutex<HashMap<String, Instant>>,
    /// The session's own read relays (indexers + the session's NIP-65), so
    /// set_reads/connect_reads retire reads the user dropped instead of
    /// draining them only on restart.
    reads: Mutex<BTreeSet<String>>,
    /// Relay urls already registered with WRITE capability (D36): the
    /// registration is an upsert-merge, so a relay that is also a read
    /// keeps both; tracked so publish doesn't re-add + re-connect per
    /// attempt. Targets always come from the caller's list, so a relay
    /// the user dropped simply stops being targeted.
    writes: Mutex<BTreeSet<String>>,
    /// Foreign relays currently holding an in-flight one-shot publish,
    /// per url (audit): the second publish to the same inbox reuses the
    /// socket; only the LAST publisher out force-removes it. Without
    /// the refcount, a concurrent publish's send was severed mid-OK.
    foreign_inflight: Mutex<HashMap<String, usize>>,
}

impl Pool {
    /// Direct client access for pool management (relay add/remove).
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub async fn open() -> Result<Self, SdkError> {
        Self::open_with(None).await
    }

    /// Open with a pre-opened store: the boot gate's swap hands its
    /// migrated/adopted env through (the heed path-cache rule — a
    /// reopen of a swapped path returns the renamed-away env). `None`
    /// opens the ordinary way; `open()` is this with `None`.
    pub async fn open_with(preopen: Option<Store>) -> Result<Self, SdkError> {
        // M5 WP2: the screening transport. Every relay NOT in the
        // user-chosen set dials through it — resolution pinned
        // fail-closed to public unicast. If loopback won't bind there
        // is NO unpinned fallback: the pool refuses to exist.
        let screening = crate::socks::spawn(crate::socks::Use::Relay)
            .await
            .map_err(|e| SdkError::other(format!("screening transport: {e}")))?;
        let socks_addr = screening.addr();
        let store = match preopen {
            Some(store) => store,
            None => Store::open().await?,
        };
        // No keys live in the client: NIP-42 AUTH challenges are answered
        // with the session identity (set_identity, below) — the owner's
        // key, the only one strict relays honor for kinds 78/30078
        // (NIP-78, Sep 2026). Signing never happens here; nothing else
        // reads the identity.
        let identity = PoolIdentity::default();
        let client = ClientBuilder::new()
            .database(store.database())
            .authenticator(PoolAuthenticator(identity.clone()))
            // Every relay rides the screening transport. It screens all but
            // the user's own relays (the exemption is BY NAME and remote
            // data can never join it — net_guard), decides Tor (tor.rs),
            // and closes what a privacy mode change reroutes.
            .proxy(Proxy::custom(move |_| Some(socks_addr)))
            .build();
        // The house indexers are constants the app chose — same trust
        // class as user entries; they dial direct, as they always have.
        for indexer in INDEXERS {
            crate::net_guard::allow_direct_url(indexer);
        }
        Ok(Self {
            client,
            store,
            identity,
            #[cfg(test)]
            allow_loopback: false,
            replaced: Mutex::new(HashMap::new()),
            routed: Mutex::new(HashMap::new()),
            reads: Mutex::new(BTreeSet::new()),
            writes: Mutex::new(BTreeSet::new()),
            foreign_inflight: Mutex::new(HashMap::new()),
            _screening: screening,
        })
    }

    /// Test-only pool wired for loopback mock relays: the route screen
    /// (routable) also passes ws://127.0.0.1 urls, so the real REQ/target
    /// plumbing can run against a local mock. Production pools are built
    /// exclusively through open(), where the exemption is false.
    #[cfg(test)]
    pub async fn open_for_tests() -> Result<Self, SdkError> {
        let mut pool = Self::open().await?;
        pool.allow_loopback = true;
        Ok(pool)
    }

    /// The route screen, through the pool: the real net_guard ruleset,
    /// plus the test instance's loopback exemption.
    pub(crate) fn routable(&self, url: &str) -> bool {
        #[cfg(test)]
        if self.allow_loopback
            // Host must BE 127.0.0.1, not merely start with it (the
            // security-lens audit: "ws://127.0.0.1.evil.com" is a DNS
            // name that passes a prefix test).
            && url::Url::parse(url).is_ok_and(|u| {
                u.host_str() == Some("127.0.0.1") && u.scheme() == "ws"
            })
        {
            return true;
        }
        outbox::routable_relay(url)
    }

    /// Attach the session identity: NIP-42 AUTH challenges are answered as
    /// this key. Replaces any previous identity (a session switch); a
    /// bunker identity round-trips each challenge through the bunker app.
    pub fn set_identity(&self, signer: Signer) {
        self.identity.set(signer);
    }

    /// Session gone: challenges stop being answered (never as a stale key).
    pub fn clear_identity(&self) {
        self.identity.clear();
    }

    /// The account's NIP-65 relays: ones we may sign in to. Set this
    /// before connecting to them. A challenge that came first waits.
    pub fn set_own_relays<'a>(&self, urls: impl IntoIterator<Item = &'a String>) {
        let urls = urls.into_iter().map(|u| outbox::relay_key(u)).collect();
        self.identity.0.send_modify(|i| i.listed = urls);
    }

    /// The account's private relays, also ones we may sign in to.
    pub fn set_private_relays(&self, urls: &[String]) {
        let urls = urls.iter().map(|u| outbox::relay_key(u)).collect();
        self.identity.0.send_modify(|i| i.private = urls);
    }

    /// Connect the read set. Write relays join at publish time.
    /// No read relays joined yet: the process's first bootstrap (D117's
    /// early dial runs only then; later surfaces find the pool live).
    pub fn reads_empty(&self) -> bool {
        self.reads.lock().is_empty()
    }

    pub async fn connect_reads(&self, read_relays: Vec<String>) -> Result<(), SdkError> {
        self.set_reads(&read_relays).await;
        self.client.connect().await;
        Ok(())
    }

    /// Joins read relays to the pool and RETIRES tracked reads absent from
    /// the list — previously removed reads drained only on restart, and the
    /// set grew across accounts for the process lifetime (audit Nov 2026).
    /// The indexers are permanent members of the read set, so callers pass
    /// only the session's own reads.
    pub async fn set_reads(&self, own_reads: &[String]) {
        // The session's OWN reads are user-chosen: they dial direct (M5
        // WP2's exemption is by name, and this is where the names come
        // from). Retired reads lose the exemption with the relay.
        let retired_reads: Vec<String>;
        {
            let urls: Vec<String> = indexers();
            let mut all = urls.clone();
            all.extend(own_reads.iter().cloned());
            let keep: HashSet<String> = all.into_iter().collect();
            let mut reads = self.reads.lock();
            retired_reads = reads
                .iter()
                .filter(|u| !keep.contains(*u))
                .cloned()
                .collect();
            for u in &retired_reads {
                reads.remove(u);
            }
        }
        for url in &retired_reads {
            // Only strip the exemption when NO surviving relay still
            // uses the host (audit): an own WRITE relay sharing it would
            // silently downgrade to the SOCKS transport, and publish
            // never re-allows an already-registered relay's host.
            let host_still_used = url::Url::parse(url).ok().and_then(|p| {
                p.host_str().map(|h| {
                    let reg = self.writes.lock();
                    let reads = self.reads.lock();
                    reg.iter()
                        .chain(reads.iter())
                        .filter_map(|u| url::Url::parse(u).ok())
                        .filter_map(|p| p.host_str().map(str::to_string))
                        .any(|uh| uh == h)
                })
            });
            if host_still_used != Some(true) {
                crate::net_guard::disallow_direct_url(url);
            }
            let _ = self.client.remove_relay(url).force().await;
        }
        let mut urls: Vec<String> = indexers();
        urls.extend(own_reads.iter().cloned());
        for url in own_reads {
            crate::net_guard::allow_direct_url(url);
        }
        for url in urls {
            self.reads.lock().insert(url.clone());
            // Read-scoped capability; bad relay = skip. and_connect: the
            // live relay-change path (manager.rs's set_reads caller) has
            // no client.connect() behind it — a relay added without it
            // joined the pool DISCONNECTED (add_relay defaults
            // connect: false) and every read to it failed fast (D85).
            // Idempotent for an already-connected relay.
            let _ = self
                .client
                .add_relay(url.clone())
                .capabilities(RelayCapabilities::READ)
                .and_connect()
                .await;
        }
    }

    /// One routed-read relay: add (read-scoped) and stamp use.
    async fn add_routed(&self, url: &str) {
        let _ = self
            .client
            .add_relay(url)
            .capabilities(RelayCapabilities::READ)
            // and_connect: add_relay defaults to NOT connecting — a cold
            // routed relay answered every REQ with not_ready, poisoning
            // its latency profile toward read-dead (D85, verified
            // empirically against the mock relay). connect() is a no-op
            // for a relay whose connection task already runs.
            .and_connect()
            .await;
        self.routed.lock().insert(url.to_string(), Instant::now());
    }

    /// Idle/cap eviction of routed relays — bounds sockets, fds and timers
    /// within a session (the teardown sweep bounds them across sessions).
    /// A relay still hosting subscriptions is IN USE (the live bell pins
    /// its outbox relays at arm time): it is re-stamped and spared —
    /// removing it would silently kill the live sub (no CLOSED, no
    /// reconnect, no re-arm).
    pub(crate) async fn trim_routed(&self) {
        let mut victims: Vec<String> = {
            let mut map = self.routed.lock();
            let now = Instant::now();
            let mut stale: Vec<String> = map
                .iter()
                .filter(|(_, at)| now.duration_since(**at) >= ROUTED_IDLE)
                .map(|(u, _)| u.clone())
                .collect();
            for u in &stale {
                map.remove(u);
            }
            let mut over: Vec<String> = Vec::new();
            if map.len() > ROUTED_CAP {
                let mut by_age: Vec<(String, Instant)> =
                    map.iter().map(|(u, t)| (u.clone(), *t)).collect();
                by_age.sort_by_key(|(_, t)| *t);
                over = by_age
                    .into_iter()
                    .take(map.len() - ROUTED_CAP)
                    .map(|(u, _)| u)
                    .collect();
                for u in &over {
                    map.remove(u);
                }
            }
            stale.extend(over);
            stale
        };
        // The user's own relays aren't temporary, even if a routed read
        // used one too (D134).
        {
            let (writes, reads) = (self.writes.lock(), self.reads.lock());
            victims.retain(|u| !writes.contains(u) && !reads.contains(u));
        }
        // One snapshot (perf-lens audit): the in-use check below used
        // to await `client.relay()` per victim, serially, ahead of
        // every routed call — the over-cap branch could span tens of
        // victims.
        let relays = self.client.relays().await;
        for url in victims.drain(..) {
            // In use? Re-stamp, don't evict.
            let relay = relays.iter().find(|(k, _)| k.as_str() == url);
            if let Some((_, relay)) = relay
                && !relay.subscriptions().await.is_empty()
            {
                self.routed.lock().insert(url.clone(), Instant::now());
                continue;
            }
            let res = self.client.remove_relay(&url).force().await;
            eprintln!("[core] routed: evicted {url} ({res:?})");
        }
    }

    /// Session teardown: every routed relay goes home, so the next login
    /// (any account) starts a clean route graph.
    pub async fn clear_routed(&self) {
        let urls: Vec<String> = {
            let mut map = self.routed.lock();
            map.drain().map(|(u, _)| u).collect()
        };
        for url in urls {
            let _ = self.client.remove_relay(&url).force().await;
        }
    }

    /// Deadline-not-completeness read (pool.ts 'page' mode).
    pub async fn get(&self, filter: Filter) -> Result<BTreeSet<Event>, SdkError> {
        self.client
            .fetch_events(filter)
            .timeout(READ_BUDGET)
            .await
            // Client-level fetch: no single relay to attribute to.
            .map(|events| consume_and_filter(events, ""))
    }

    /// Whether the pool holds a live connection to this relay now.
    pub async fn is_connected(&self, url: &str) -> bool {
        let url = self.own_read(url).unwrap_or_else(|| url.to_string());
        matches!(self.client.relay(url.as_str()).await, Ok(Some(r)) if r.status().is_connected())
    }

    /// A relay in the session's read set, as the pool spells it (the
    /// caller's spelling may differ: case, a trailing slash).
    pub fn own_read(&self, url: &str) -> Option<String> {
        let key = crate::outbox::relay_key(url);
        self.reads
            .lock()
            .iter()
            .find(|u| crate::outbox::relay_key(u) == key)
            .cloned()
    }

    /// Leave only `url` in the read set, so a test asks no real relay.
    #[cfg(test)]
    pub(crate) fn only_read(&self, url: &str) {
        self.reads.lock().retain(|r| r == url);
    }

    /// The session's connected read set (indexers + the NIP-65 reads).
    pub fn read_relays(&self) -> Vec<String> {
        self.reads.lock().iter().cloned().collect()
    }

    /// NIP-45 COUNT over the read set: one COUNT per live read relay,
    /// concurrently, each bounded (a relay without COUNT support just
    /// never answers — snort NOTICEs, damus sits silent). The answers
    /// merge per the NIP: register-wise HLL max and an estimate when two
    /// or more relays send registers, else the MAX plain count (the same
    /// events sit on every answering relay — a sum double-counts). Never
    /// fails: COUNT is decoration, its absence costs nothing.
    pub async fn count(&self, filter: Filter) -> (u64, bool) {
        const COUNT_BUDGET: Duration = Duration::from_secs(5);
        let urls: Vec<String> = self
            .read_relays()
            .into_iter()
            .filter(|url| !relay_latency::is_read_dead(url))
            .collect();
        let answers = futures_util::future::join_all(urls.iter().map(|url| {
            let filter = filter.clone();
            async move {
                let relay = self.client.relay(url).await.ok()??;
                let n = relay.count_events(filter, COUNT_BUDGET).await.ok()?;
                Some(u64::try_from(n).unwrap_or(u64::MAX))
            }
        }))
        .await;
        let results: Vec<crate::nip45::CountResult> = answers
            .into_iter()
            .flatten()
            .map(|n| crate::nip45::CountResult {
                count: n,
                approximate: false,
                hll: None,
            })
            .collect();
        crate::nip45::merge(&results)
    }

    /// Own contact list: fresh from relays, cached into the store.
    pub async fn follows(&self, me: PublicKey) -> Result<Vec<PublicKey>, SdkError> {
        // Fresh from relays (the SDK persists what it receives), then the
        // store's cached copy is parsed.
        let _ = self
            .get(Filter::new().kind(Kind::ContactList).author(me).limit(1))
            .await?;
        let cached = self.store.latest_by_kind(me, Kind::ContactList).await?;
        Ok(cached
            .map(|ev| ev.tags.public_keys().collect())
            .unwrap_or_default())
    }

    /// Own NIP-65 relay list, split into (read, write) — the shared parser.
    pub async fn nip65(&self, me: PublicKey) -> Result<(Vec<String>, Vec<String>), SdkError> {
        // Fresh from relays (the SDK persists what it receives), then the
        // store's cached copy is parsed.
        let _ = self
            .get(Filter::new().kind(Kind::RelayList).author(me).limit(1))
            .await?;
        let cached = self.store.latest_by_kind(me, Kind::RelayList).await?;
        let Some(ev) = cached else {
            return Ok((Vec::new(), Vec::new()));
        };
        let list = outbox::parse_relay_list(&ev);
        Ok((list.read, list.write))
    }

    // --- full outbox model (nip65.ts routeAuthorsToRelays + feeds.ts routeFor) ---

    /// Relay lists for a set of authors: store-first (the client's database
    /// is this store, so everything ever seen is cached), missing ones
    /// fetched from the indexers in one deadline-bounded, author-chunked
    /// query per 200 and saved. Authors with no list anywhere stay absent —
    /// routing sends them to the fallback. A present-but-stale list is
    /// served as-is for now (no background refresher yet — that lands with
    /// the seen-on memory slice).
    pub async fn relay_lists(&self, authors: &[PublicKey]) -> HashMap<String, RelayList> {
        // The session key, for the personal-endpoint screen (only OUR
        // filter endpoints answer to our auth; a follow's own firehose
        // is a wall for us). The bunker signer caches its key after the
        // handshake, so this is free after login.
        let me: Option<PublicKey> = match self.identity.get() {
            Some(signer) => signer.public_key().await.ok(),
            None => None,
        };
        let mut out: HashMap<String, RelayList> = HashMap::new();
        let mut missing: Vec<PublicKey> = Vec::new();
        // Store-side lookups batched: one query per 200 authors (the
        // per-author cursor limit(1) IS the newest list), not one
        // sequential LMDB round trip per follow.
        if let Ok(events) = self.store.relay_lists(authors).await {
            for ev in &events {
                let list = self.routed_list(ev, me);
                if !list.is_empty() {
                    out.insert(ev.pubkey.to_string(), list);
                }
            }
        }
        for pk in authors {
            if !out.contains_key(&pk.to_string()) {
                missing.push(*pk);
            }
        }
        for chunk in outbox::chunk(&missing, outbox::MAX_AUTHORS_PER_FILTER) {
            // Chunk is non-empty by construction: NIP-01, never send [].
            let filter = Filter::new()
                .kind(Kind::RelayList)
                .authors(chunk)
                .limit(crate::outbox::QUERY_LIMIT);
            if let Ok(events) = self.get(filter).await {
                for ev in &events {
                    // (no explicit save: the SDK persists what it receives)
                    let list = self.routed_list(ev, me);
                    if !list.is_empty() {
                        out.insert(ev.pubkey.to_string(), list);
                    }
                }
            }
        }
        out
    }

    /// A follow's parsed relay list, screened for ROUTED use (routable):
    /// wss only, public IP literals only, and personal endpoints (the
    /// filter.nostr.wine family) only when they are OURS. A list left
    /// empty by the screen reads as "no list" — the author rides the
    /// indexers with the listless, never a dialed private host.
    fn routed_list(&self, ev: &Event, me: Option<PublicKey>) -> RelayList {
        let ours =
            |u: &String| outbox::personal_endpoint_owner(u).is_none_or(|owner| Some(owner) == me);
        let mut list = outbox::parse_relay_list(ev);
        list.read.retain(|u| self.routable(u) && ours(u));
        list.write.retain(|u| self.routable(u) && ours(u));
        list
    }

    /// Fan a route out into per-relay, author-chunked deadline queries and
    /// merge (feeds.ts fetchRoutedPage: limit*2 per shard, read-dead relays
    /// skipped at query time, mergeNewest → the BTreeSet's newest-first
    /// ordering). Fetched events cache on arrival (client db = store).
    async fn fetch_route(
        &self,
        route: &Route,
        kinds: &[Kind],
        since: Option<Timestamp>,
        until: Option<Timestamp>,
        limit: usize,
    ) -> BTreeSet<Event> {
        let mut queries = Vec::new();
        self.trim_routed().await;
        for (url, author_set) in route {
            // Bad relay = skip; read-scoped capability (add_relay is
            // idempotent — the pool rejects un-added urls at REQ time).
            // The route itself is already screened (relay_lists), this is
            // the belt to that suspenders.
            if !self.routable(url.as_str()) {
                continue;
            }
            // The mid-session shard skip (feeds.ts fetchRoutedPage): a
            // relay we've LEARNED is read-dead gets none of this query's
            // budget.
            if relay_latency::is_read_dead(url.as_str()) {
                continue;
            }
            self.add_routed(url.as_str()).await;
            // Adaptive per-relay budget (relay-latency.ts relayBudget; the
            // knobs are pool.ts's caps): a profiled-empty relay bails fast
            // (floor), a rich-but-truncating one earns rope toward the
            // ceiling, unknown relays get the default.
            let budget =
                relay_latency::budget(url.as_str(), PAGE_BUDGET, READ_BUDGET, CEILING_BUDGET);
            let authors: Vec<String> = author_set.iter().cloned().collect();
            for shard in outbox::chunk(&authors, outbox::MAX_AUTHORS_PER_FILTER) {
                let pks: Vec<PublicKey> = shard
                    .iter()
                    .filter_map(|a| PublicKey::from_str(a).ok())
                    .collect();
                if pks.is_empty() {
                    continue;
                }
                let mut filter = Filter::new()
                    .kinds(kinds.to_vec())
                    .authors(pks)
                    .limit(limit * 2);
                if let Some(s) = since {
                    filter = filter.since(s);
                }
                if let Some(u) = until {
                    filter = filter.until(u);
                }
                queries.push((url.as_str().to_string(), budget, filter));
            }
        }
        self.ask(queries).await
    }

    /// Run `queries`, one relay each, and merge what comes back. If not one
    /// relay answered, our own connections are the likely problem: replace
    /// them and ask once more (#147).
    async fn ask(&self, queries: Vec<(String, Duration, Filter)>) -> BTreeSet<Event> {
        let asked = self.ask_each(&queries).await;
        self.take(asked, queries.len()).await
    }

    async fn ask_each(&self, queries: &[(String, Duration, Filter)]) -> Vec<Asked> {
        let mut asked = self.ask_once(queries).await;
        if queries.len() > 1 && !asked.iter().any(|a| a.reply == Reply::Answered) {
            let urls = asked.iter().filter(|a| !a.heard).map(|a| a.url.clone());
            let back = self.recover(&urls.collect::<Vec<_>>()).await;
            crate::dlog!("read: {}; reconnected: {back}", tally(&asked));
            if back {
                let again = self.ask_once(queries).await;
                crate::dlog!("read again: {}", tally(&again));
                // Keep anything the first round did deliver.
                asked.extend(again);
            }
        } else if queries.len() >= WIDE && asked.iter().all(|a| a.events.is_empty()) {
            crate::dlog!("read: nothing new; {}", tally(&asked));
        }
        asked
    }

    /// Learn from what `asked` relays sent, and merge it.
    async fn take(&self, asked: Vec<Asked>, queries: usize) -> BTreeSet<Event> {
        // When no relay answered, that says nothing about any one of them.
        let fair = asked.iter().any(|a| a.reply == Reply::Answered)
            || (queries == 1 && self.any_connected().await);
        let mut merged: BTreeSet<Event> = BTreeSet::new();
        for a in asked {
            let url = a.url.as_str();
            // The latency profile measures DELIVERY (the raw count, the
            // tombstone/expiry filtering below is not the relay's fault).
            // `truncated` = rode to the hard cap while (evidently) still
            // delivering — TS's finish()-on-timer flag, read off the clock
            // (nostr-sdk merges internally; the EOSE-quiet tail is not
            // observable, so ms is time-to-complete, a slightly LOOSER
            // measure than pool.ts's time-to-last-event).
            if fair || !a.events.is_empty() {
                relay_latency::record(
                    url,
                    a.elapsed.as_millis() as u64,
                    a.truncated,
                    a.events.len(),
                );
            }
            for ev in &a.events {
                seen::record(&ev.pubkey, &[url]);
                // Per-event provenance (the phase-2 sidecar): which relay
                // carried THIS event — the deletion sweep's targeted ask.
                seen_event::record(&ev.id, url);
                // Author-keyed relay hints (WS1, RelayHintStore.kt):
                // provenance + e/p-tag relay urls, feeding the
                // no-kind-10002 routing fallback (get_routed /
                // subscribe_routed seed their route from these).
                hints::observe(ev, url);
            }
            merged.extend(consume_and_filter(a.events, url));
        }
        merged
    }

    /// ONE relay per query, manually targeted — the fan-out's whole point.
    /// fetch_events(filter) without the target is a client-level req that
    /// went to EVERY read relay per shard (the routing was silently
    /// undone); manual targets also give per-shard attribution for the
    /// latency profile and seen-on memory.
    async fn ask_once(&self, queries: &[(String, Duration, Filter)]) -> Vec<Asked> {
        use futures_util::StreamExt as _;
        use futures_util::future::Either;
        let client = &self.client;
        futures_util::future::join_all(queries.iter().map(|(url, budget, filter)| async move {
            // An unoptimized build takes seconds to check a few hundred
            // signatures when the machine is busy.
            let budget = if cfg!(test) { *budget * 4 } else { *budget };
            let started = Instant::now();
            let before = self.received(url).await;
            let target = ReqTarget::manual(vec![(url.as_str(), vec![filter.clone()])]);
            let id = SubscriptionId::generate();
            // Whether the relay said it sent everything. The SDK reports
            // some refusals as a finished answer, so see for ourselves.
            let mut said = match client.relay(url.as_str()).await {
                Ok(Some(relay)) => relay.notifications(),
                _ => Box::pin(futures_util::stream::empty()),
            };
            let whole = std::pin::pin!(async {
                while let Some(heard) = said.next().await {
                    let RelayNotification::Message { message } = heard else {
                        continue;
                    };
                    match *message {
                        RelayMessage::EndOfStoredEvents(of) if *of == id => return true,
                        // It is asked again once we've signed in.
                        RelayMessage::Closed {
                            subscription_id,
                            message,
                        } if *subscription_id == id && !relay_latency::is_auth_wall(&message) => {
                            return false;
                        }
                        _ => {}
                    }
                }
                false
            });
            let read = std::pin::pin!(async {
                let mut events = BTreeSet::new();
                let asked = client.stream_events(target).with_id(id.clone());
                if let Ok(mut stream) = asked.timeout(budget).await {
                    while let Some((_, sent)) = stream.next().await {
                        events.extend(sent.ok());
                    }
                }
                events
            });
            let (events, whole) = match futures_util::future::select(read, whole).await {
                Either::Left((events, whole)) => {
                    // Its last word came before the read ended.
                    const HEARD: Duration = Duration::from_millis(50);
                    let whole = tokio::time::timeout(HEARD, whole).await;
                    (events, whole.unwrap_or(false))
                }
                Either::Right((whole, read)) => (read.await, whole),
            };
            let elapsed = started.elapsed();
            // A read that ran out of time ends like a finished one, so that
            // shows only in the clock and the connection.
            let connected = matches!(
                client.relay(url.as_str()).await,
                Ok(Some(relay)) if relay.status().is_connected()
            );
            let truncated = elapsed >= budget;
            Asked {
                url: url.clone(),
                elapsed,
                truncated,
                heard: connected && self.received(url).await > before,
                reply: match (connected, truncated) {
                    (false, _) => Reply::NotConnected,
                    (true, true) => Reply::Late,
                    (true, false) => Reply::Answered,
                },
                whole,
                events,
            }
        }))
        .await
    }

    /// Bytes received from a relay so far. If they grow, its connection is
    /// alive, however slow the relay is.
    async fn received(&self, url: &str) -> usize {
        match self.client.relay(url).await {
            Ok(Some(relay)) => relay.stats().bytes_received(),
            _ => 0,
        }
    }

    pub(crate) async fn any_connected(&self) -> bool {
        let relays = self.client.relays().all().await;
        relays.values().any(|r| r.status().is_connected())
    }

    /// The `pool.get(urls, filter, maxWait)` port (feeds.ts resolveEvent /
    /// fetchEventsByIds): a targeted race against EXPLICITLY listed relays
    /// — the single-event fetch path. Each listed relay runs its own
    /// query with its own adaptive budget, so latency attribution and
    /// seen-on recording stay exact (the fan-out discipline, one relay
    /// per query); read-dead relays are dropped from the list before
    /// spending a round trip on them. Read-dead here covers learned
    /// denials/blasters only; an unprofiled relay races normally.
    pub async fn get_from(&self, urls: &[String], filter: &Filter) -> BTreeSet<Event> {
        let mut queries = Vec::new();
        for url in urls {
            // Same screen + read-scoped add as fetch_route (an un-added
            // url is rejected at REQ time). The session's own reads were
            // chosen by the user and are already in the pool, so they
            // pass even where the routing screen wouldn't (a ws:// relay
            // on the user's own network).
            let own = self.own_read(url);
            if !(own.is_some() || self.routable(url)) || relay_latency::is_read_dead(url) {
                continue;
            }
            if own.is_none() {
                self.add_routed(url).await;
            }
            let url = own.as_ref().unwrap_or(url);
            let budget = relay_latency::budget(url, PAGE_BUDGET, READ_BUDGET, CEILING_BUDGET);
            queries.push((url.clone(), budget, filter.clone()));
        }
        self.ask(queries).await
    }

    /// Dial every relay that isn't connected now, instead of when its
    /// reconnect delay ends.
    pub async fn redial(&self) {
        self.dial(None).await;
    }

    /// Replace every connection, after sleep or a network change. A dead
    /// one still says it's connected, sometimes for minutes, so they all
    /// go (#147; D85 thought sleep always left them disconnected). Live
    /// subscriptions are sent again, and bring what was missed.
    pub async fn reconnect_all(&self) {
        let all = self.client.relays().all().await;
        let urls: Vec<String> = all.keys().map(|u| u.to_string()).collect();
        self.replace(&urls).await;
    }

    /// Replace the connections to `urls`, which have all gone silent.
    /// Skips those replaced less than [`REPLACE_EVERY`] ago. True once one
    /// of them is connected, so asking again makes sense.
    async fn recover(&self, urls: &[String]) -> bool {
        let due: Vec<String> = {
            let held = self.replaced.lock();
            urls.iter()
                .filter(|u| {
                    held.get(&outbox::relay_key(u))
                        .is_none_or(|at| at.elapsed() >= REPLACE_EVERY)
                })
                .cloned()
                .collect()
        };
        if due.is_empty() {
            return false;
        }
        self.replace(&due).await;
        let deadline = Instant::now() + BACK_WAIT;
        loop {
            for url in &due {
                if let Ok(Some(relay)) = self.client.relay(url.as_str()).await
                    && relay.status().is_connected()
                {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn replace(&self, urls: &[String]) {
        let keys: HashSet<String> = urls.iter().map(|u| outbox::relay_key(u)).collect();
        {
            let mut held = self.replaced.lock();
            held.retain(|_, at| at.elapsed() < REPLACE_EVERY);
            held.extend(keys.iter().map(|k| (k.clone(), Instant::now())));
        }
        // The transport hangs up first: the SDK then ends what was waiting
        // on the connection, instead of letting it run out its time.
        crate::socks::hang_up(Some(urls));
        tokio::time::sleep(SETTLE).await;
        self.dial(Some(&keys)).await;
    }

    /// Dial relays now: those not connected, or all of `fresh`, which lose
    /// the connection they have.
    async fn dial(&self, fresh: Option<&HashSet<String>>) {
        let all = self.client.relays().all().await;
        let all = all.into_iter().filter(|(url, _)| {
            fresh.is_none_or(|keys| keys.contains(&outbox::relay_key(&url.to_string())))
        });
        futures_util::future::join_all(all.map(|(_, relay)| async move {
            if fresh.is_some() && relay.status().is_connected() {
                relay.disconnect();
            }
            // `connect` does nothing while the old connection task is still
            // ending, and leaves the relay Pending with no task at all. So
            // give the task time to end, and check that a new one started.
            for _ in 0..20 {
                match relay.status() {
                    RelayStatus::Pending | RelayStatus::Connecting | RelayStatus::Disconnected => {
                        relay.disconnect();
                        tokio::time::sleep(SETTLE).await;
                    }
                    RelayStatus::Initialized | RelayStatus::Terminated | RelayStatus::Sleeping => {}
                    _ => return,
                }
                relay.connect();
                tokio::time::sleep(SETTLE).await;
                if relay.status() != RelayStatus::Pending {
                    return;
                }
            }
        }))
        .await;
    }

    /// Those of `urls` without a connection now. They join the pool if
    /// they aren't in it, so each keeps being dialed and a later call can
    /// find it back. (A publish removes relays only it was using.)
    pub async fn away(&self, urls: &[String]) -> Vec<String> {
        let mut away = Vec::new();
        for url in urls {
            if self.routable(url) {
                self.add_routed(url).await;
            }
            let relay = self.client.relay(url.as_str()).await;
            if !matches!(relay, Ok(Some(relay)) if relay.status().is_connected()) {
                away.push(url.clone());
            }
        }
        away
    }

    /// Ask each relay directly, and count the ones that gave a complete
    /// answer. The SDK returns `Ok` with partial results on a timeout, so
    /// an empty `get` proves nothing. A relay counts only if it finished
    /// inside the budget and is still connected. For reads where "none
    /// found" decides a write (D125). Unfiltered: own events only.
    ///
    /// Also says why each of the others didn't count. No URLs: one of
    /// these can be a private relay, and the reasons get logged.
    pub async fn fetch_answered(
        &self,
        urls: &[String],
        filter: Filter,
        budget: Duration,
    ) -> Answers {
        let answers = futures_util::future::join_all(urls.iter().map(|url| {
            let filter = filter.clone();
            async move {
                if self.routable(url) {
                    self.add_routed(url).await;
                }
                let Ok(Some(relay)) = self.client.relay(url.as_str()).await else {
                    return (BTreeSet::new(), Some("can't be used".to_string()));
                };
                relay.wait_for_connection(budget.min(CONNECT_WAIT)).await;
                let status = relay.status();
                if !status.is_connected() {
                    return (BTreeSet::new(), Some(format!("{NOT_CONNECTED}, {status}")));
                }
                let started = Instant::now();
                let missed = match relay.fetch_events(filter).timeout(budget).await {
                    Ok(events) if started.elapsed() >= budget => {
                        return (events, Some("connected, no full answer in time".into()));
                    }
                    Ok(events) if relay.status().is_connected() => return (events, None),
                    Ok(events) => return (events, Some("connection lost".into())),
                    // Often the relay's own words, which can name it.
                    Err(e) => match e.to_string() {
                        e if e.contains("authentication failed") => "sign-in failed",
                        _ => "refused or failed",
                    },
                };
                (BTreeSet::new(), Some(missed.to_string()))
            }
        }))
        .await;
        let mut out = Answers::default();
        for (url, (events, missed)) in urls.iter().zip(answers) {
            out.events.extend(events);
            match missed {
                Some(why) => {
                    if why.starts_with(NOT_CONNECTED) {
                        out.away.push(url.clone());
                    }
                    out.missed.push(why);
                    out.unanswered.push(url.clone());
                }
                None => out.answered += 1,
            }
        }
        out
    }

    /// One paged read over the OUTBOX: route authors to the relays THEY
    /// write to (set-cover at 70 relays, 2x redundancy per author, orphan
    /// recovery), then query each relay with its author shard.
    pub async fn get_routed(
        &self,
        kinds: Vec<Kind>,
        authors: &[PublicKey],
        since: Option<Timestamp>,
        until: Option<Timestamp>,
        limit: usize,
    ) -> BTreeSet<Event> {
        // NIP-01: an empty list can never match — and routing nobody is
        // nothing to do.
        if authors.is_empty() {
            return Default::default();
        }
        let route = self.route(authors).await;
        self.fetch_route(&route, &kinds, since, until, limit).await
    }

    /// Which relays `authors` are read from.
    pub async fn route(&self, authors: &[PublicKey]) -> Route {
        let keys: Vec<String> = authors.iter().map(|p| p.to_string()).collect();
        let lists = extended_cover_seeded(
            hint_seeded_lists(self.relay_lists(authors).await, authors),
            authors,
        );
        let fallback: Vec<String> = indexers();
        // relay_score = the learned quality profile (relay-latency.ts
        // relayQuality): known-empty relays deprioritized (0.15), never
        // picked over live ones, still there for orphans.
        outbox::route(&lists, &keys, &fallback, relay_latency::quality)
    }

    /// Ask each relay about its own period (#105), newest posts first and
    /// at most as many as given. One answer per ask, in order. The posts
    /// themselves are in the store.
    pub async fn read_periods(
        &self,
        kinds: &[Kind],
        asks: &[(crate::checked::Ask, usize)],
    ) -> Vec<Period> {
        self.trim_routed().await;
        let mut queries = Vec::new();
        let mut of = Vec::new();
        for (n, (ask, limit)) in asks.iter().enumerate() {
            let own = self.own_read(&ask.relay);
            if own.is_none() {
                if !self.routable(&ask.relay) {
                    continue;
                }
                self.add_routed(&ask.relay).await;
            }
            let url = own.unwrap_or_else(|| ask.relay.clone());
            let budget = relay_latency::budget(&url, PAGE_BUDGET, READ_BUDGET, CEILING_BUDGET);
            let filter = Filter::new()
                .kinds(kinds.to_vec())
                .authors(ask.authors.iter().copied())
                .since(Timestamp::from(ask.span.0))
                .until(Timestamp::from(ask.span.1))
                .limit(*limit);
            queries.push((url, budget, filter));
            of.push(n);
        }
        let asked = self.ask_each(&queries).await;
        let mut out = vec![Period::Unanswered; asks.len()];
        // A second round repeats the queries in the same order.
        for (i, a) in asked.iter().enumerate() {
            let answer = &mut out[of[i % queries.len()]];
            if a.reply == Reply::Answered && a.whole {
                let times = a.events.iter().map(|ev| ev.created_at.as_secs());
                *answer = Period::Answered(times.collect());
            } else if !a.events.is_empty() && *answer == Period::Unanswered {
                *answer = Period::CutShort;
            }
        }
        self.take(asked, queries.len()).await;
        out
    }

    /// Subscribe the live bell over the OUTBOX: the same routing as
    /// get_routed, one subscription id spanning every relay+shard pair.
    /// Events arrive through the client's shared notification stream,
    /// unchanged. The caller keeps using the main pool for its own
    /// me-scoped filters (mentions/deletions read from the inbox set).
    pub async fn subscribe_routed(
        &self,
        kinds: Vec<Kind>,
        authors: &[PublicKey],
        since: Option<Timestamp>,
    ) -> Result<Output<SubscriptionId>, SdkError> {
        if authors.is_empty() {
            return Err(SdkError::other("no authors to subscribe"));
        }
        let route = self.route(authors).await;
        let mut targets: Vec<(&str, Vec<Filter>)> = Vec::new();
        self.trim_routed().await;
        for (url, author_set) in &route {
            // Same screen as fetch_route (defense in depth); the
            // mid-session shard skip drops read-dead relays here too —
            // the live bell stops paying for dead sockets (feeds.ts).
            if !self.routable(url.as_str()) || relay_latency::is_read_dead(url.as_str()) {
                continue;
            }
            self.add_routed(url.as_str()).await;
            let authors: Vec<String> = author_set.iter().cloned().collect();
            for shard in outbox::chunk(&authors, outbox::MAX_AUTHORS_PER_FILTER) {
                let pks: Vec<PublicKey> = shard
                    .iter()
                    .filter_map(|a| PublicKey::from_str(a).ok())
                    .collect();
                if pks.is_empty() {
                    continue;
                }
                let mut filter = Filter::new().kinds(kinds.clone()).authors(pks);
                if let Some(s) = since {
                    filter = filter.since(s);
                }
                targets.push((url.as_str(), vec![filter]));
            }
        }
        self.client.subscribe(ReqTarget::manual(targets)).await
    }

    /// Subscribe the VIEWPORT engagement fan (WS2, viewport.rs): one
    /// subscription id spanning every `#e` filter shard, kinds fixed by
    /// viewport::ENGAGEMENT_KINDS. Engagement authors are ARBITRARY (anyone
    /// can react), so outbox author-routing doesn't apply — the filters ride
    /// the connected read set (the same targets the main bell's filters
    /// use). Events arrive through the client's shared notification stream;
    /// the manager's viewport task filters by the returned subscription id.
    /// Chunked at the D39 e-tag ceiling (viewport.rs chunks_for_ids).
    pub async fn subscribe_for_ids(
        &self,
        kinds: Vec<Kind>,
        ids: &[EventId],
        since: Option<Timestamp>,
    ) -> Result<Output<SubscriptionId>, SdkError> {
        if ids.is_empty() {
            return Err(SdkError::other("no ids to subscribe"));
        }
        let mut filters = Vec::new();
        for shard in crate::viewport::chunks_for_ids(ids) {
            let mut filter = Filter::new().kinds(kinds.clone()).events(shard);
            if let Some(s) = since {
                filter = filter.since(s);
            }
            filters.push(filter);
        }
        self.client.subscribe(filters).await
    }

    /// Publish to the write set (own write relays, fallback indexers) and
    /// report per-relay outcomes (D36): the SDK's per-relay Output is
    /// PRESERVED — the old `let _ = ...?; Ok(())` discarded it, which is
    /// how a total publish failure looked like success and notes died
    /// silently in the local store. Decision = ≥1 relay ACKed (OK true).
    pub async fn publish(&self, event: &Event, write_relays: &[String]) -> PublishReport {
        let targets: Vec<String> = if write_relays.is_empty() {
            indexers()
        } else {
            write_relays.to_vec()
        };
        // WS2 (issue #4): the publish chokepoint — the one door every
        // outgoing event walks through, the mirror of consume_and_filter.
        if let Some(report) = gate_publish_and_tombstone(event, &targets) {
            return report;
        }
        // D36: WRITE relays join at publish time — this was the documented
        // contract, but nothing registered them anymore and nostr-sdk 0.45
        // gates every send on per-relay capability ("write actions are
        // disabled", the silent killer that made every publish fail
        // after the Nov 3 re-lock). add_relay UPSELLS capabilities (merge,
        // not replace), so a relay that is also a read keeps both. Connect
        // only when something new joined; sends to already-connected
        // relays are unaffected.
        //
        // NIP-65 phase 2 socketing, with the audit's three-way split:
        // a KNOWN target (own write relays, own reads — user-chosen,
        // the exemption ledger is theirs) joins the pool as before. A
        // ROUTED target (a live routed-read socket from fetch_route /
        // get_from) is NOT foreign: it gets the WRITE capability upsell
        // for this send but is neither registered nor removed — the
        // routed idle trim owns that socket's lifecycle, and a one-shot
        // force-remove here would sever in-flight routed reads. A
        // FOREIGN target (a routing inbox from someone else's
        // kind-10002) is EPHEMERAL: added WRITE for this one send —
        // the one-shot shape, connect → publish → ack → remove, no
        // direct-dial exemption (a foreign relay is NOT user-chosen:
        // phase 1 granted it one, and each grant persisted into the
        // ledger uncapped) — then refcount-decremented, and only the
        // LAST concurrent publisher force-removes it, so a second
        // publish to the same inbox reuses the socket the first is
        // still draining instead of killing its in-flight OK. The
        // screens still ride: routing checked routable_relay, and the
        // pool's proxy screens everything not user-chosen through the
        // screening transport.
        let (known, routed_known, foreign): (Vec<String>, Vec<String>, Vec<String>) = {
            let reg = self.writes.lock();
            let reads = self.reads.lock();
            let routed = self.routed.lock();
            let mut k = Vec::new();
            let mut r = Vec::new();
            let mut f = Vec::new();
            for t in &targets {
                if reg.contains(t) || reads.contains(t) {
                    k.push(t.clone());
                } else if routed.contains_key(t) {
                    r.push(t.clone());
                } else {
                    f.push(t.clone());
                }
            }
            (k, r, f)
        };
        // Every time, not once per relay: one that left the pool and came
        // back as a read relay has lost the write capability, and refused
        // every post until a restart (#147). Connecting does nothing for
        // one that's already connected.
        for url in &known {
            if self.writes.lock().insert(url.clone()) {
                // Own write relays are user-chosen (NIP-65): dial direct.
                crate::net_guard::allow_direct_url(url);
            }
            let _ = self
                .client
                .add_relay(url.clone())
                .capabilities(RelayCapabilities::WRITE)
                .and_connect()
                .await;
        }
        for url in &routed_known {
            // Capability upsell only (add_relay merges): this socket
            // stays registered for its routed reads; publish neither
            // inserts a writes-reg entry nor removes it afterwards.
            let _ = self
                .client
                .add_relay(url.clone())
                .capabilities(RelayCapabilities::WRITE)
                .await;
        }
        for url in &foreign {
            // Claim an in-flight slot BEFORE the add (audit refcount):
            // a concurrent publish to the same inbox sees the count and
            // will not force-remove the socket under this send.
            *self.foreign_inflight.lock().entry(url.clone()).or_insert(0) += 1;
            let _ = self
                .client
                .add_relay(url.clone())
                .capabilities(RelayCapabilities::WRITE)
                .await;
        }
        if !routed_known.is_empty() || !foreign.is_empty() {
            self.client.connect().await;
        }
        let short = &event.id.to_string()[..8];
        let mut before = Vec::with_capacity(targets.len());
        for url in &targets {
            before.push(self.received(url).await);
        }
        let mut report = self.send_once(event, &targets).await;
        // Not one relay said anything, yes or no: the connections are the
        // likely problem. Replace them and send the same event once more.
        // Relays know it by its id, so it can't post twice (#147).
        if report.unheard() {
            let mut dead = Vec::new();
            for (url, before) in targets.iter().zip(before) {
                if self.received(url).await <= before {
                    dead.push(url.clone());
                }
            }
            let back = self.recover(&dead).await;
            crate::dlog!("publish: {}; reconnected: {back}", report.tally());
            if back {
                report = self.send_once(event, &targets).await;
                crate::dlog!("publish again: {}", report.tally());
            }
        } else if !report.accepted() {
            crate::dlog!("publish: {}", report.tally());
        }
        for r in &report.ok {
            eprintln!("[core] publish {short}: ok {r}");
        }
        for (r, m) in &report.failed {
            eprintln!("[core] publish {short}: fail {r} ({m})");
        }
        eprintln!(
            "[core] publish {short}: {} accepted, {} failed",
            report.ok.len(),
            report.failed.len()
        );
        // The one-shot's shutdown half: each foreign relay's in-flight
        // count drops by one; the LAST publisher out force-removes it
        // (their write registration was never recorded; a routed READ
        // socket to the same relay re-joins on next use — add_routed
        // re-adds unconditionally, and routed keys were never in
        // `foreign` to begin with). The lock is dropped before the
        // await: remove_relay is a pool-wide operation, not one to
        // hold a mutex across.
        let to_remove: Vec<String> = {
            let mut inflight = self.foreign_inflight.lock();
            let mut done = Vec::new();
            for url in &foreign {
                if let Some(count) = inflight.get_mut(url) {
                    *count -= 1;
                    if *count == 0 {
                        inflight.remove(url);
                        done.push(url.clone());
                    }
                }
            }
            done
        };
        for url in &to_remove {
            let _ = self.client.remove_relay(url).force().await;
        }
        report
    }

    async fn send_once(&self, event: &Event, targets: &[String]) -> PublishReport {
        let mut report = PublishReport::default();
        match self.client.send_event(event).to(targets.to_vec()).await {
            Ok(output) => {
                for (url, status) in output.success {
                    let u = url.to_string();
                    if matches!(status, EventSendStatus::Ack(_)) {
                        report.ok.push(u);
                    } else {
                        // `Sent` (no OK waited) never occurs under our
                        // default wait-for-OK; if it ever does, treat it
                        // as unaccepted.
                        report.failed.push((u, "sent, no OK".into()));
                    }
                }
                for (url, msg) in output.failed {
                    report.failed.push((url.to_string(), clean_reason(&msg)));
                }
            }
            // Top-level failure (no relay reported anything at all).
            Err(e) => {
                let reason = clean_reason(&e.to_string());
                for t in targets {
                    report.failed.push((t.clone(), reason.clone()));
                }
            }
        }
        report
    }
}

/// One relay's answer about a period ([`Pool::read_periods`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Period {
    /// It finished. When each post it sent is dated.
    Answered(Vec<u64>),
    /// It was sending posts when time ran out.
    CutShort,
    Unanswered,
}

/// What one relay did with a read.
struct Asked {
    url: String,
    elapsed: Duration,
    /// Ran out its time.
    truncated: bool,
    /// Sent something meanwhile, if only for another request.
    heard: bool,
    reply: Reply,
    /// It said it had sent everything.
    whole: bool,
    events: BTreeSet<Event>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Answered,
    /// Connected, but didn't finish in time.
    Late,
    NotConnected,
}

/// Counts for the log, never addresses.
fn tally(asked: &[Asked]) -> String {
    let count = |r| asked.iter().filter(|a| a.reply == r).count();
    format!(
        "{} asked, {} answered, {} late, {} not connected",
        asked.len(),
        count(Reply::Answered),
        count(Reply::Late),
        count(Reply::NotConnected)
    )
}

/// What [`Pool::fetch_answered`] got.
#[derive(Debug, Default)]
pub struct Answers {
    pub events: Vec<Event>,
    /// Relays that gave a complete answer.
    pub answered: usize,
    /// Why each of the others didn't.
    pub missed: Vec<String>,
    /// Which relays those were. For the screen, never the log.
    pub unanswered: Vec<String>,
    /// The ones among them that weren't connected.
    pub away: Vec<String>,
}

/// Per-relay publish report (D36): the SDK's `Output<EventId,
/// EventSendStatus, String>` preserved instead of discarded. `Ack` (the
/// relay's OK true) is the only acceptance signal; OK false, auth walls,
/// timeouts and dead sockets all land in `failed` with their reason.
#[derive(Debug, Clone, Default)]
pub struct PublishReport {
    /// Relays that returned OK true (EventSendStatus::Ack).
    pub ok: Vec<String>,
    /// (relay, reason) for every relay that did not accept. Reasons are
    /// relay-supplied hostile input: control chars stripped, length
    /// capped (clean_reason) before they reach our logs.
    pub failed: Vec<(String, String)>,
}

impl PublishReport {
    /// The publish decision: at least one relay accepted the event.
    pub fn accepted(&self) -> bool {
        !self.ok.is_empty()
    }

    /// No relay said yes or no: they were silent or not connected.
    pub fn unheard(&self) -> bool {
        !self.accepted() && !self.failed.is_empty() && self.failed.iter().all(|(_, m)| silent(m))
    }

    /// Counts for the log, never addresses or a relay's own words.
    fn tally(&self) -> String {
        let quiet = self.failed.iter().filter(|(_, m)| silent(m)).count();
        format!(
            "{} accepted, {} refused, {quiet} silent or not connected",
            self.ok.len(),
            self.failed.len() - quiet
        )
    }

    /// Remember how each relay did. If none accepted, the problem may well
    /// be ours, so that counts against nobody (#147).
    pub fn remember(&self) {
        for url in &self.ok {
            relay_latency::record_write_result(url, true);
        }
        if self.accepted() {
            for (url, _) in &self.failed {
                relay_latency::record_write_result(url, false);
            }
        }
    }
}

/// The SDK's own reasons for getting no answer, and ours. Anything else is
/// the relay's.
pub fn silent(reason: &str) -> bool {
    let is_unknown = reason.starts_with("relay '") && reason.ends_with("' not found");
    is_unknown
        || [
            "relay not found",
            "relay banned",
            "write actions are disabled",
            "shutdown",
            "sent, no OK",
            "timeout",
            "relay not connected",
            "relay is initialized but not ready",
            "premature exit",
            "can't send message to the transport dispatcher",
        ]
        .contains(&reason)
}

/// The publish gate (WS2, issue #4): the outgoing half of the chokepoint.
/// NIP-40: an expired event is REFUSED — the relays would reject it and
/// D36's outbox queue would otherwise retry a corpse forever; the report
/// marks every target failed. NIP-09: a kind:5 leaving through this door
/// records its tombstone HERE, pinned (we signed it), so every delete
/// path gets the gate for free (manager.rs's own pin stays: idempotent).
/// None = the event may fan out.
pub(crate) fn gate_publish_and_tombstone(
    event: &Event,
    targets: &[String],
) -> Option<PublishReport> {
    if nip40::is_expired(event) {
        return Some(PublishReport {
            ok: Vec::new(),
            failed: targets
                .iter()
                .map(|t| (t.clone(), "expired (NIP-40)".into()))
                .collect(),
        });
    }
    if u16::from(event.kind) == 5 {
        deletions::record(event, true);
    }
    None
}

/// Relay-supplied text is hostile input: strip control chars (a message
/// carrying `\n` could forge log lines) and cap the length. Public: the
/// app side's log lines over event-borne urls (video pipeline) sanitize
/// with the same one helper.
pub fn clean_reason(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(120).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Giving up on a zap erases its token, so only a relay's own words
    /// count as an answer.
    #[test]
    fn our_own_errors_are_not_a_relays_answer() {
        for ours in [
            "timeout",
            "sent, no OK",
            "relay 'wss://a.example' not found",
        ] {
            assert!(silent(ours), "{ours}");
        }
        assert!(!silent("blocked: not allowed"));
        assert!(!silent("invalid: event not found"));
    }

    /// Any 32-byte value; a throwaway test key, never an identity.
    const TEST_HEX: &str = "e1d4a5b33a9d2f0c8b7e6f5a4d3c2b1a0918273645f4e3d2c1b0a99887766554";

    /// WS2 (issue #4): the publish gate. An expired event is refused on
    /// every target (the outbox must not queue a corpse); a live one
    /// fans out; a kind:5 records its pinned tombstone at the door.
    #[test]
    fn gate_publish_and_tombstone_refuses_expired_and_records_own_deletions() {
        let keys = Keys::generate();
        let targets = vec!["wss://relay.example".to_string()];

        // A live note fans out.
        let note = EventBuilder::new(Kind::TextNote, "still fresh")
            .finalize(&keys)
            .unwrap();
        assert!(gate_publish_and_tombstone(&note, &targets).is_none());

        // An expired event is refused on every target.
        let past = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(60);
        let expired = EventBuilder::new(Kind::TextNote, "ghost")
            .tags([Tag::custom("expiration", [past.to_string()])])
            .finalize(&keys)
            .unwrap();
        let report = gate_publish_and_tombstone(&expired, &targets).unwrap();
        assert!(!report.accepted());
        assert_eq!(report.failed.len(), targets.len());

        // An outgoing kind:5 records a PINNED tombstone (ours, we signed
        // it) — the gate the delete flow's own record used to be alone in.
        let target = EventBuilder::new(Kind::TextNote, "to be deleted")
            .finalize(&keys)
            .unwrap();
        assert!(!deletions::is_deleted(&target));
        let del = EventBuilder::new(Kind::EventDeletion, "")
            .tags([Tag::event(target.id)])
            .finalize(&keys)
            .unwrap();
        assert!(gate_publish_and_tombstone(&del, &targets).is_none());
        assert!(deletions::is_deleted(&target));
    }

    fn auth() -> PoolAuthenticator {
        PoolAuthenticator(PoolIdentity::default())
    }

    /// With a session attached, a challenge yields a valid NIP-42 event:
    /// kind 22242, signed by the identity, relay + challenge tagged,
    /// empty content. Without one (and after clear), nothing is signed.
    #[tokio::test]
    async fn auth_event_follows_nip42_and_needs_an_identity() {
        let url: RelayUrl = "wss://relay.example".parse().unwrap();
        let a = auth();

        // No session: the challenge stays unanswered.
        assert!(a.make_auth_event(&url, "c1").await.is_err());

        let keys = crate::signer::parse_local_secret(TEST_HEX).unwrap();
        a.0.set(Signer::Local(keys.clone()));
        let own = HashSet::from(["wss://relay.example".to_string()]);
        a.0.0.send_modify(|i| i.listed = own);
        let ev = a.make_auth_event(&url, "c1").await.unwrap();
        assert_eq!(ev.kind, Kind::Authentication);
        assert_eq!(ev.pubkey, keys.public_key());
        assert_eq!(ev.content, "");
        let tags = ev.tags.clone().to_vec();
        let tag_val = |name: &str| {
            tags.iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some(name))
                .and_then(|t| t.as_slice().get(1).cloned())
        };
        assert_eq!(tag_val("relay").as_deref(), Some("wss://relay.example"));
        assert_eq!(tag_val("challenge").as_deref(), Some("c1"));

        // Logout: the identity is gone, challenges fail again.
        a.0.clear();
        assert!(a.make_auth_event(&url, "c2").await.is_err());
    }

    /// Live-network probe (run: cargo test -p satori-core -- --ignored --nocapture).
    /// Proves: indexers connect → kind:10002 discovery → store roundtrip →
    /// split parsing. The settings pane depends on exactly this chain.
    #[tokio::test]
    #[ignore = "network"]
    async fn nip65_discovery_end_to_end() {
        let pool = Pool::open().await.unwrap();
        pool.connect_reads(Vec::new()).await.ok();

        // Any relay list off the indexers proves discovery.
        let filter = Filter::new().kind(Kind::RelayList).limit(3);
        let events = pool.get(filter).await.expect("fetch");
        println!("discovered {} relay list(s)", events.len());
        assert!(!events.is_empty(), "indexers returned no kind:10002 events");

        let ev = events.iter().next().unwrap();
        let r_tags = ev
            .tags
            .iter()
            .filter(|t| t.as_slice().first().map(String::as_str) == Some("r"))
            .count();
        println!("author {} has {} r-tags", ev.pubkey, r_tags);
        assert!(r_tags > 0);

        // Store roundtrip: the exact query nip65() runs.
        pool.store.save(ev).await.unwrap();
        let cached = pool
            .store
            .latest_by_kind(ev.pubkey, Kind::RelayList)
            .await
            .unwrap();
        assert!(
            cached.is_some(),
            "latest_by_kind lost the stored relay list"
        );

        let (read, write) = pool.nip65(ev.pubkey).await.unwrap();
        println!("nip65 split: {} read, {} write", read.len(), write.len());
        assert!(!read.is_empty() || !write.is_empty());
    }

    /// The routed-eviction semantics, both halves (the "notifications
    /// stop after a while" investigation turned this up): a stale relay
    /// (idle > ROUTED_IDLE) with NO active subscriptions is evicted from
    /// the client for real (the audit's fd bound — this used to be a
    /// silent no-op: retain forgot the stamp but never removed the
    /// relay); a stale relay still hosting the live bell's subscriptions
    /// is IN USE — it is re-stamped and spared, because removing it
    /// would silently kill the live sub (no CLOSED, no reconnect, no
    /// re-arm).
    /// The routed fan-out never dials someone else's personal endpoint
    /// (the filter.nostr.wine family): the <npub> in the path is the
    /// CUSTOMER — only that key answers the NIP-42 challenge, so for us
    /// the endpoint is a wall (every REQ answered "auth-required"). The
    /// screen keeps our own (if we list one) and plain relays.
    #[tokio::test]
    async fn routed_list_skips_other_peoples_personal_endpoints() {
        use nostr::nips::nip19::ToBech32;
        // Its own data dir: without the guard it opened its store in
        // whichever test's dir was set, sometimes as it was deleted.
        let _env = crate::test_env::EnvGuard::new("routed-list");
        let pool = Pool::open_for_tests().await.expect("pool opens");
        let mine = Keys::generate();
        let theirs = Keys::generate();
        let their_url = format!(
            "wss://filter.nostr.wine/{}?broadcast=true",
            theirs.public_key().to_bech32().unwrap()
        );
        let my_url = format!(
            "wss://filter.nostr.wine/{}?broadcast=true",
            mine.public_key().to_bech32().unwrap()
        );
        let ev = EventBuilder::new(Kind::Custom(10002), "")
            .tag(Tag::custom("r", ["wss://relay.damus.io"]))
            .tag(Tag::custom("r", [their_url.as_str()]))
            .tag(Tag::custom("r", [my_url.as_str()]))
            .finalize(&theirs)
            .unwrap();

        // As the session key: plain relay + OUR endpoint survive; theirs
        // is screened out.
        let list = pool.routed_list(&ev, Some(mine.public_key()));
        assert!(list.read.contains(&"wss://relay.damus.io".to_string()));
        assert!(
            list.read.contains(&my_url),
            "our own personal endpoint was screened out"
        );
        assert!(
            !list.read.contains(&their_url),
            "a follow's personal firehose made it into the routed set — the auth-required wall"
        );
        assert!(!list.write.contains(&their_url));

        // With no session key, every personal endpoint screens out.
        let list = pool.routed_list(&ev, None);
        assert!(list.read.contains(&"wss://relay.damus.io".to_string()));
        assert!(!list.read.iter().any(|u| u.contains("filter.nostr.wine")));
    }

    /// The NIP-42 dance completes end-to-end: an auth-gated relay (the
    /// relay.nostr.build shape — "authenticate with AUTH before
    /// subscribing") challenges the first REQ, PoolAuthenticator signs
    /// with the session identity, the relay validates the kind-22242
    /// event (challenge, relay tag, SIGNATURE) and accepts — a publish
    /// then delivers. Proves the machinery behind "auth challenge"
    /// lines can succeed; such a line repeating forever means the
    /// SIGNER leg failed (e.g. a bunker that won't sign 22242).
    #[tokio::test]
    async fn auth_gated_relay_signs_and_delivers() {
        let (_guard, mock, pool, _url) =
            crate::test_relay::pool_with_auth_mock("pool-auth-dance").await;
        let alice = Keys::generate();

        let mut notifications = pool.client().notifications();
        let _sub = pool
            .client()
            .subscribe(vec![
                Filter::new()
                    .kind(Kind::TextNote)
                    .author(alice.public_key()),
            ])
            .await
            .expect("sub");

        // The sub registers only AFTER the dance completes: challenge →
        // signed AUTH → OK → resubscribe. This wait bounds the dance.
        mock.wait_open_subs(1).await;

        let n1 = EventBuilder::new(Kind::TextNote, "post-auth")
            .finalize(&alice)
            .unwrap();
        mock.publish(&n1);
        assert!(
            crate::test_relay::delivered(&mut notifications, n1.id).await,
            "auth-gated relay never delivered — the NIP-42 dance failed"
        );
    }

    /// A relay that isn't ours never learns who we are, and the waiting
    /// challenge is answered if it turns out to be ours. Another path on
    /// one of our hosts is a different relay, and signing out ends the
    /// wait without an answer.
    #[tokio::test]
    async fn only_our_own_relays_get_a_sign_in() {
        let (_guard, mock, pool, url) =
            crate::test_relay::pool_with_auth_mock("pool-auth-strangers").await;
        pool.set_own_relays(&[format!("{url}/someone-else")]);
        let _sub = pool
            .client()
            .subscribe(vec![Filter::new().kind(Kind::TextNote)])
            .await
            .expect("sub");
        let waited = tokio::time::timeout(Duration::from_millis(500), mock.wait_open_subs(1)).await;
        assert!(waited.is_err(), "signed in to a relay that isn't ours");

        pool.set_private_relays(std::slice::from_ref(&url));
        mock.wait_open_subs(1).await;

        let stranger = "wss://stranger.example";
        let identity = pool.identity.clone();
        let waiting = tokio::spawn(async move { identity.signer_for(stranger).await.is_some() });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        pool.clear_identity();
        assert!(!waiting.await.unwrap());
    }

    #[tokio::test]
    async fn trim_routed_evicts_idle_and_spares_subscribed() {
        let (_guard, mock, pool, url) = crate::test_relay::pool_with_mock("pool-trim-routed").await;
        // A second mock that will carry NO subscriptions.
        let mock2 = crate::test_relay::MockRelay::spawn().await;
        let url2 = mock2.url();
        crate::net_guard::allow_direct_url(&url2);

        let alice = Keys::generate();

        // The bell's two subs ride mock (as start_live arms them); mock2
        // joins the routed map only (added AFTER the subs, so it hosts
        // none).
        let _main = pool
            .client()
            .subscribe(vec![
                Filter::new()
                    .kind(Kind::TextNote)
                    .pubkey(alice.public_key()),
            ])
            .await
            .expect("main sub");
        pool.add_routed(&url).await;
        let _routed = pool
            .client()
            .subscribe(ReqTarget::manual(vec![(
                url.as_str(),
                vec![
                    Filter::new()
                        .kinds(vec![Kind::TextNote])
                        .author(alice.public_key()),
                ],
            )]))
            .await
            .expect("routed sub");
        pool.add_routed(&url2).await;

        let mut notifications = pool.client().notifications();
        mock.wait_open_subs(2).await;

        // GREEN: the pipe works — a published note lands on the stream.
        let n1 = EventBuilder::new(Kind::TextNote, "before the trim")
            .finalize(&alice)
            .unwrap();
        mock.publish(&n1);
        assert!(
            crate::test_relay::delivered(&mut notifications, n1.id).await,
            "live delivery broken even BEFORE the trim — the harness is wrong"
        );

        // Age every routed stamp past ROUTED_IDLE, then trim the way
        // every routed call does (fetch_route, subscribe_routed,
        // get_routed all open with it).
        {
            let mut map = pool.routed.lock();
            for at in map.values_mut() {
                *at = Instant::now() - ROUTED_IDLE - Duration::from_secs(1);
            }
        }
        pool.trim_routed().await;

        // The subscribed relay is spared (re-stamped, still connected).
        assert!(
            pool.client().relay(&url).await.unwrap().is_some(),
            "trim evicted a relay still hosting the live subs — the bell would die silently"
        );
        // The idle, subscription-free relay is gone for real.
        assert!(
            pool.client().relay(&url2).await.unwrap().is_none(),
            "trim did NOT evict the stale idle relay — the fd bound is a no-op"
        );

        // The spared relay's live subs still deliver.
        let n2 = EventBuilder::new(Kind::TextNote, "after the trim")
            .finalize(&alice)
            .unwrap();
        mock.publish(&n2);
        assert!(
            crate::test_relay::delivered(&mut notifications, n2.id).await,
            "delivery died across the trim — the sparing broke the live sub"
        );
    }
}
