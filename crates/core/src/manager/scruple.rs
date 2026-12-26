//! Zaps in Scruple eCash (D188): sending, delivering and claiming them, and
//! publishing how to zap this wallet. Port of satori-android 1.11.0's
//! `viewmodel/ScrupleZaps.kt`.
//!
//! A Scruple zap is an event with the money inside, so the money leaves the
//! wallet before the zap reaches anyone. Whatever stops it in between, the
//! wallet's record has what's needed to finish it.

use std::time::{Duration, Instant};

use nostr_sdk::prelude::EventSendStatus;
use tokio::task::JoinHandle;

use super::write::newer_than;
use super::*;
use crate::scruple::proto;
use crate::scruple::queue::{self, Added, ZapQueue};
use crate::scruple::wallet::{Receiving, ZapOrder};
use crate::scruple::{
    Config, KIND_CONFIG, KIND_ZAP, Mint, Problem, Record, RecordKind, RecordStatus, State, Target,
    Wallets,
};

/// How long an answer about how someone takes zaps is used for.
const CONFIG_LASTS: Duration = Duration::from_secs(10 * 60);
const MAX_CONFIGS: usize = 500;
const QUERY_BUDGET: Duration = Duration::from_secs(4);
/// How often what's waiting is tried again.
const CHECK_EVERY: Duration = Duration::from_secs(60);
/// A zap only other relays took is offered to the recipient's this often,
/// for this long.
const TRY_ELSEWHERE_EVERY: Duration = Duration::from_secs(30 * 60);
const KEEP_TRYING_SECS: u64 = 7 * 24 * 60 * 60;
/// How often each relay is asked for zaps that came late, and how late.
const ASK_AGAIN_SECS: u64 = 30 * 60;
const DELIVERED_LATE_SECS: u64 = KEEP_TRYING_SECS + 24 * 60 * 60;
const MAX_RELAYS: usize = 8;
/// Each try uses up one of the wallet's counters, and a long run of unused
/// ones can hide money from the next import.
const MAX_SPENT_IN_A_ROW: usize = 30;
/// A signer that took this long may have been overtaken by another app.
const SLOW_SIGNER: Duration = Duration::from_secs(5);
const MAX_SHOWN: usize = 200;
/// How many pages of [`queue::MAX`] zaps one round reads, from this computer
/// and from each relay.
const MAX_PAGES: usize = 10;
/// How many pages to ask one relay for in all, so made-up zaps can't fill the
/// disk.
const MAX_RELAY_PAGES: usize = 50;
/// How many zaps with the same date to read, when they fill a page.
const MAX_IN_A_SECOND: usize = 5_000;

/// How far back one relay has been asked for zaps.
#[derive(Clone, Copy)]
struct Past {
    began: u64,
    /// The first time, everything is asked for.
    since: Option<u64>,
    until: u64,
    pages: usize,
    is_done: bool,
}

/// What [`Core::set_scruple_receiving`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceivingEdit {
    Saved,
    /// Another app's wallet takes this account's zaps, and stays: ask before
    /// replacing it.
    AnotherWallet,
}

/// Who took a zap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    Recipient,
    Elsewhere,
    Nobody,
}

pub(super) struct Scruple {
    wallets: Wallets,
    configs: Mutex<HashMap<PublicKey, (Instant, Option<Config>)>>,
    unclaimed: Mutex<ZapQueue>,
    delivering: tokio::sync::Mutex<()>,
    tried_elsewhere: Mutex<Option<Instant>>,
    /// By relay, the zaps that came while Satori was closed or offline.
    past: Mutex<HashMap<String, Past>>,
    /// Where the next round goes on reading the saved zaps. None: the newest.
    saved_until: Mutex<Option<u64>>,
    /// Mints that gave no answer in the last round.
    unreachable: Mutex<HashSet<String>>,
    started: std::sync::atomic::AtomicBool,
}

impl Scruple {
    pub(super) fn new(wallets: Wallets) -> Self {
        Self {
            wallets,
            configs: Mutex::default(),
            unclaimed: Mutex::default(),
            delivering: tokio::sync::Mutex::default(),
            tried_elsewhere: Mutex::default(),
            past: Mutex::default(),
            saved_until: Mutex::default(),
            unreachable: Mutex::default(),
            started: Default::default(),
        }
    }

    /// Connected again after a break: zaps may have come meanwhile.
    pub(super) fn ask_relays_again(&self) {
        self.past.lock().clear();
    }

    /// Shows this account's wallet, or none.
    pub(super) fn attach(&self, me: Option<&PublicKey>) {
        self.configs.lock().clear();
        *self.unclaimed.lock() = ZapQueue::default();
        *self.tried_elsewhere.lock() = None;
        self.past.lock().clear();
        *self.saved_until.lock() = None;
        self.unreachable.lock().clear();
        self.wallets.attach(me.map(PublicKey::to_hex).as_deref());
    }
}

impl Core {
    /// The signed-in account's Scruple wallet.
    pub fn scruple(&self) -> &Wallets {
        &self.scruple.wallets
    }

    /// How someone takes Scruple zaps, or None if they don't. Err if too few
    /// relays answered to know.
    pub fn scruple_config(
        self: &Arc<Self>,
        who: PublicKey,
    ) -> JoinHandle<std::result::Result<Option<Config>, Problem>> {
        let this = Arc::clone(self);
        self.rt
            .spawn(async move { this.look_up_config(&who).await })
    }

    /// Whether a post may be zapped with Scruple. Everyone can read such a
    /// zap, and it names the post, so private messages are left out. Zap
    /// polls (6969) and zap goals (9041) only count Lightning zaps, and a
    /// Scruple zap can't be split.
    pub fn takes_scruple_zaps(ev: &Event) -> bool {
        !matches!(
            u16::from(ev.kind),
            4 | 13 | 14 | 15 | 1059 | 1060 | 6969 | 9041
        ) && wallet::zap_splits(ev).is_empty()
    }

    /// Pays for a zap and delivers it. It carries on if the caller goes away.
    pub fn zap_scruple(
        self: &Arc<Self>,
        target: Target,
        grains: u64,
        message: String,
        privacy: wallet::ZapPrivacy,
    ) -> JoinHandle<std::result::Result<(), Problem>> {
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let key = target.progress_key().to_string();
            // One in-flight payment per target, whatever it's paid with.
            if !this.wallet.claim_flight(&key) {
                this.wallet.emit(WalletEvent::ZapBusy { note: key });
                return Err(Problem::InFlight);
            }
            let _guard = FlightGuard(&this.wallet, &key);
            this.wallet
                .emit(WalletEvent::ZapStarted { note: key.clone() });
            let sent = this.pay_scruple(target, grains, message, privacy).await;
            this.wallet.emit(WalletEvent::ScrupleZap {
                note: key.clone(),
                problem: sent.err(),
            });
            sent
        })
    }

    /// Tries again to deliver a zap that was paid for.
    pub fn retry_scruple(
        self: &Arc<Self>,
        id: String,
    ) -> JoinHandle<std::result::Result<(), Problem>> {
        let this = Arc::clone(self);
        self.rt.spawn(async move { this.deliver(&id).await })
    }

    /// Publishes how to zap this wallet, or that it no longer takes zaps.
    /// Fails with a sentence for the user.
    pub fn set_scruple_receiving(
        self: &Arc<Self>,
        on: bool,
        replace: bool,
    ) -> JoinHandle<std::result::Result<ReceivingEdit, String>> {
        let this = Arc::clone(self);
        self.rt
            .spawn(async move { this.edit_receiving(on, replace).await })
    }

    /// The grains in a claimed zap, for its notification.
    pub fn claimed_grains(&self, zap: &EventId) -> Option<u64> {
        self.scruple().with_state(|state| {
            let record = state.record(&format!("zap:{}", zap.to_hex()))?;
            (record.status == RecordStatus::Done).then_some(record.amount)
        })
    }

    /// Claimed zaps that prove who sent them, for the notifications page.
    /// Only these are shown: anyone can publish a made-up one.
    pub(super) async fn claimed_zaps(&self, active: &Active) -> Vec<Event> {
        let state = self.scruple().state();
        if state.account.as_deref() != Some(&*active.me.to_hex()) {
            return Vec::new();
        }
        let ids = state
            .records
            .iter()
            .filter(|r| {
                r.kind == RecordKind::ZapReceived
                    && r.status == RecordStatus::Done
                    && r.person.is_some()
            })
            .filter_map(|r| EventId::from_hex(r.id.strip_prefix("zap:")?).ok())
            .take(MAX_SHOWN);
        let mut out = Vec::new();
        for id in ids {
            if let Ok(Some(ev)) = active.pool.store.event_by_id(id).await {
                out.push(ev);
            }
        }
        out
    }

    // --- how someone takes zaps ------------------------------------------------

    /// Err if too few relays answered to know.
    async fn look_up_config(
        &self,
        who: &PublicKey,
    ) -> std::result::Result<Option<Config>, Problem> {
        if let Some((at, config)) = self.scruple.configs.lock().get(who)
            && at.elapsed() < CONFIG_LASTS
        {
            return Ok(config.clone());
        }
        let active = self.active().await.map_err(|_| Problem::Other)?;
        let kind = Kind::Custom(KIND_CONFIG);
        let list = relay_list_of(&active, who).await;
        let theirs = match &list {
            TheirList::Usable(list) => list.write.iter().take(4).cloned().collect(),
            TheirList::None => Vec::new(),
            // Nobody to ask who would know.
            TheirList::Unknown => return Err(Problem::NoAnswer),
        };
        let filter = Filter::new().kind(kind).author(*who).limit(1);
        // An old event may name a wallet that's gone, and one without a key
        // means they turned it off, whatever an old profile says.
        let others = if theirs.is_empty() {
            own_relays(&active)
        } else {
            public_relays()
        };
        let events = ask_enough(&active, theirs, others, filter)
            .await
            .ok_or(Problem::NoAnswer)?;
        let theirs = newest_of(events, who, kind);
        let saved = active.pool.store.latest_by_kind(*who, kind).await;
        let newest = saved
            .ok()
            .flatten()
            .into_iter()
            .chain(theirs)
            .max_by_key(|ev| ev.created_at);
        let config = match newest {
            Some(ev) => proto::parse_config(&ev),
            None => profile_config(&active, *who).await,
        };
        let mut configs = self.scruple.configs.lock();
        if configs.len() >= MAX_CONFIGS {
            configs.clear();
        }
        configs.insert(*who, (Instant::now(), config.clone()));
        Ok(config)
    }

    async fn refresh_receiving(&self, me: &PublicKey, key: &str) {
        let Ok(active) = self.active().await else {
            return;
        };
        let Ok((_, config)) = own_config(&active, &own_relays(&active)).await else {
            return;
        };
        if self.scruple_state_of(me).is_some() {
            self.scruple().set_receiving(match config {
                None => Receiving::Off,
                Some(c) if c.key == key => Receiving::On,
                Some(_) => Receiving::AnotherWallet,
            });
        }
    }

    /// The wallet's state, if it's still this account's.
    fn scruple_state_of(&self, me: &PublicKey) -> Option<State> {
        let state = self.scruple().state();
        (state.account.as_deref() == Some(&*me.to_hex())).then_some(state)
    }

    async fn edit_receiving(
        &self,
        on: bool,
        replace: bool,
    ) -> std::result::Result<ReceivingEdit, String> {
        let active = self.active().await.map_err(|e| e.to_string())?;
        let me = active.me();
        let state = self
            .scruple_state_of(&me)
            .ok_or_else(|| Problem::NoWallet.to_string())?;
        let key = state.key.ok_or_else(|| Problem::NoWallet.to_string())?;
        if on && state.mints.is_empty() {
            return Err(Problem::Unreachable.to_string());
        }
        let mints: Vec<Mint> = state
            .mints
            .into_iter()
            .map(|m| Mint {
                id: m.id,
                url: m.url,
            })
            .collect();

        let relays = own_relays(&active);
        let (current, published) = own_config(&active, &relays).await?;
        let published = published.map(|c| c.key);
        if !replace && published.as_ref().is_some_and(|k| *k != key) {
            self.scruple().set_receiving(Receiving::AnotherWallet);
            return Ok(ReceivingEdit::AnotherWallet);
        }
        let old: Vec<Vec<String>> = current
            .iter()
            .flat_map(|ev| ev.tags.iter().map(|t| t.as_slice().to_vec()))
            .collect();
        let new = if on {
            proto::turn_on(&old, &key, &mints)
        } else {
            proto::turn_off(&old)
        };
        let nothing_to_say = current.is_none() && !on && published.is_none();
        if !nothing_to_say && (current.is_none() || new != old) {
            let content = current.as_ref().map_or("", |ev| &ev.content);
            let unsigned = UnsignedEvent::new(
                me,
                newer_than(current.as_ref()),
                Kind::Custom(KIND_CONFIG),
                tags_of(new).map_err(|p| p.to_string())?,
                content,
            );
            let asked = Instant::now();
            let signed = active
                .sign_report(unsigned)
                .await
                .map_err(|e| e.to_string())?;
            if asked.elapsed() > SLOW_SIGNER
                && own_config(&active, &relays).await?.0.map(|ev| ev.id) != current.map(|ev| ev.id)
            {
                return Err("Another app changed this meanwhile. Try again.".into());
            }
            self.with_session(&active, |_| ())
                .map_err(|e| e.to_string())?;
            // Not queued for later: by then it could undo a newer choice.
            if !active.pool.publish(&signed, &relays).await.accepted() {
                return Err("No relay took the change. Try again later.".into());
            }
            let _ = active.pool.store.save(&signed).await;
        }
        self.scruple.configs.lock().remove(&me);
        if self.scruple_state_of(&me).is_some() {
            let now = if on { Receiving::On } else { Receiving::Off };
            self.scruple().set_receiving(now);
        }
        Ok(ReceivingEdit::Saved)
    }

    // --- sending -----------------------------------------------------------------

    async fn pay_scruple(
        &self,
        target: Target,
        grains: u64,
        message: String,
        privacy: wallet::ZapPrivacy,
    ) -> std::result::Result<(), Problem> {
        let active = self.active().await.map_err(|_| Problem::Other)?;
        let who = PublicKey::from_hex(&target.recipient).map_err(|_| Problem::Other)?;
        let config = self
            .look_up_config(&who)
            .await?
            .ok_or(Problem::NoCommonMint)?;
        // The token is tied to whoever signs the zap, so that's decided
        // before paying.
        let one_time = (privacy == wallet::ZapPrivacy::Anonymous).then(Keys::generate);
        let sender = one_time
            .as_ref()
            .map_or(active.me(), |keys| keys.public_key());
        // The hint can be one of our own relays, which would point at us.
        let relay_hint = (target.event_id.is_some() && one_time.is_none())
            .then(|| crate::hints::for_pubkey(&who).into_iter().next())
            .flatten();
        let order = ZapOrder {
            account: active.me().to_hex(),
            target,
            config,
            amount: grains,
            message,
            sender: sender.to_hex(),
            anonymous_key: one_time.map(|k| k.secret_key().display_secret().to_string()),
            relay_hint,
        };
        let record = self.scruple().lock_zap(order).await?;
        self.deliver(&record.id).await
    }

    /// Signs a paid zap if it isn't yet, and offers it to the recipient's
    /// relays. Trying again always sends the same event.
    async fn deliver(&self, id: &str) -> std::result::Result<(), Problem> {
        let _one_at_a_time = self.scruple.delivering.lock().await;
        let active = self.active().await.map_err(|_| Problem::Undelivered)?;
        let me = active.me();
        // Another attempt may have finished it while this one waited.
        let state = self.scruple_state_of(&me).ok_or(Problem::Undelivered)?;
        let record = state.record(id).ok_or(Problem::Undelivered)?;
        if !record.is_undelivered() {
            return Ok(());
        }
        let (Some(zap), Some(token)) = (&record.zap, &record.token) else {
            return Ok(());
        };
        let event = match &zap.signed {
            Some(json) => Event::from_json(json).map_err(|_| Problem::Undelivered)?,
            None => {
                let event = sign_zap(&active, record, token).await?;
                self.scruple()
                    .keep_signed(id, event.as_json())
                    .await
                    .map_err(|_| Problem::Undelivered)?;
                event
            }
        };
        let who = PublicKey::from_hex(&zap.target.recipient).map_err(|_| Problem::Undelivered)?;
        let mut theirs = zap.relays.clone();
        let list = relay_list_of(&active, &who).await;
        let has_no_list = matches!(list, TheirList::None);
        if let TheirList::Usable(list) = list {
            // Without any to read from, the ones they write to come closest.
            let to = if list.read.is_empty() {
                list.write
            } else {
                list.read
            };
            add_new(&mut theirs, to);
        }
        theirs.retain(|url| active.pool.routable(url));
        theirs.truncate(MAX_RELAYS);
        let anonymous = zap.anonymous_key.is_some();
        let mut public = if has_no_list {
            public_relays()
        } else {
            Vec::new()
        };
        if anonymous {
            leave_out(&mut public, &active.write_relays);
        }
        let others = if zap.elsewhere {
            Vec::new()
        } else {
            other_relays(anonymous, &active.write_relays, public_relays())
        };
        let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reached = reach(&theirs, &public, &others, |relays| {
            let (event, pool) = (event.clone(), Arc::clone(&active.pool));
            let answered = Arc::clone(&answered);
            Box::pin(async move {
                let (taken, heard) = if anonymous {
                    publish_unnamed(&event, &relays).await
                } else {
                    let report = pool.publish(&event, &relays).await;
                    (report.accepted(), !report.unheard())
                };
                answered.fetch_or(heard, Ordering::SeqCst);
                taken
            })
        })
        .await;
        match reached {
            Reached::Recipient => {
                // It's delivered, whether or not that can be written down. If
                // not, the same event goes out once more.
                quietly("save a delivery", self.scruple().mark_delivered(id).await);
                if !anonymous && !zap.elsewhere {
                    let pool = Arc::clone(&active.pool);
                    // Theirs were asked already.
                    let asked: Vec<_> = theirs.iter().map(|u| outbox::relay_key(u)).collect();
                    let mut own = active.write_relays.clone();
                    own.retain(|u| !asked.contains(&outbox::relay_key(u)));
                    self.rt
                        .spawn(async move { pool.publish(&event, &own).await });
                }
            }
            Reached::Elsewhere => {
                quietly("save a delivery", self.scruple().mark_elsewhere(id).await);
            }
            // Theirs may be gone for good. By then there's nothing more to
            // try, unless it's this computer that's offline.
            Reached::Nobody if zap.elsewhere => {
                let old = now_secs().saturating_sub(record.created_at) > KEEP_TRYING_SECS;
                if old && answered.load(Ordering::SeqCst) {
                    self.scruple().mark_delivered(id).await?;
                }
            }
            Reached::Nobody => return Err(Problem::Undelivered),
        }
        self.mark_scruple_zapped(&active, [record]);
        Ok(())
    }

    fn mark_scruple_zapped<'a>(
        &self,
        active: &Active,
        records: impl IntoIterator<Item = &'a Record>,
    ) {
        let ids = records
            .into_iter()
            .filter_map(|r| EventId::from_hex(r.zap.as_ref()?.target.event_id.as_deref()?).ok());
        let _ = self.with_session(active, |_| self.own_zapped.lock().extend(ids));
        let _ = self.live.send(Live::Engagement);
    }

    // --- in the background -------------------------------------------------------

    /// Keeps the signed-in account's wallet up to date, one round at a time:
    /// at once when a wallet opens or a zap comes in, and every minute for
    /// what's still waiting.
    pub(super) fn spawn_scruple(self: &Arc<Self>) {
        if self.scruple.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        let mut live = self.live.subscribe();
        let mut state = self.scruple().subscribe();
        self.rt.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            let mut opened: Option<(String, String)> = None;
            let mut tick = tokio::time::interval(CHECK_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let mut came = None;
                tokio::select! {
                    _ = tick.tick() => {}
                    got = live.recv() => match got {
                        Ok(Live::ScrupleZap(id)) => came = Some(id),
                        Ok(Live::Back) | Err(RecvError::Lagged(_)) => {}
                        Ok(_) => continue,
                        Err(RecvError::Closed) => return,
                    },
                    got = state.changed() => {
                        if got.is_err() {
                            return;
                        }
                        let now = state.borrow_and_update();
                        let is_new = now.exists
                            && now.problem.is_none()
                            && opened.as_ref().map(|(account, key)| (Some(account), Some(key)))
                                != Some((now.account.as_ref(), now.key.as_ref()));
                        if !is_new {
                            continue;
                        }
                    }
                }
                let Some(core) = weak.upgrade() else { return };
                core.scruple_round(&mut opened, came).await;
            }
        });
    }

    /// `came`: the zap that just arrived, if that's what the round is for.
    async fn scruple_round(&self, opened: &mut Option<(String, String)>, came: Option<EventId>) {
        let Ok(active) = self.try_active().await else {
            return;
        };
        let me = active.me();
        if !self.scruple_state_of(&me).is_some_and(|s| s.exists) {
            return;
        }
        if let Err(problem) = self.scruple().open().await {
            return quietly("open the wallet", Err(problem));
        }
        let Some(state) = self.scruple_state_of(&me) else {
            return;
        };
        let Some(key) = state.key.clone() else { return };
        let now = Some((me.to_hex(), key.clone()));
        if *opened == now {
            if state.mints.is_empty() || state.records.iter().any(|r| r.is_waiting_for_mint()) {
                quietly("refresh", self.scruple().refresh().await);
            }
        } else {
            *opened = now;
            quietly("refresh", self.scruple().refresh().await);
            let zapped = state
                .records
                .iter()
                .filter(|r| r.kind == RecordKind::ZapSent && r.status == RecordStatus::Done);
            self.mark_scruple_zapped(&active, zapped);
        }
        self.fetch_missed_zaps(&active).await;
        self.deliver_waiting(&active).await;
        self.claim_waiting(&active, came).await;
        if self
            .scruple_state_of(&me)
            .is_some_and(|s| s.receiving == Receiving::Unknown)
        {
            self.refresh_receiving(&me, &key).await;
        }
    }

    /// Finishes what doesn't need the user. A bunker may ask them, so an
    /// unsigned zap waits for a click.
    async fn deliver_waiting(&self, active: &Active) {
        let can_sign = matches!(active.signer, Signer::Local(_));
        let try_elsewhere = {
            let mut tried = self.scruple.tried_elsewhere.lock();
            let due = tried.is_none_or(|at| at.elapsed() > TRY_ELSEWHERE_EVERY);
            if due {
                *tried = Some(Instant::now());
            }
            due
        };
        let Some(state) = self.scruple_state_of(&active.me()) else {
            return;
        };
        for record in state.records.iter().filter(|r| r.is_undelivered()) {
            let Some(zap) = &record.zap else { continue };
            let signs_itself = zap.signed.is_some() || zap.anonymous_key.is_some() || can_sign;
            if signs_itself && (!zap.elsewhere || try_elsewhere) {
                quietly("deliver a zap", self.deliver(&record.id).await);
            }
        }
    }

    /// Queues the zap that just came, or every saved one that's new, however
    /// many made-up ones are dated after it.
    async fn queue_zaps(&self, active: &Active, came: Option<EventId>) {
        let store = &active.pool.store;
        let me = active.me();
        let mints: HashSet<String> = match self.scruple_state_of(&me) {
            Some(state) => state.mints.into_iter().map(|m| m.id).collect(),
            None => return,
        };
        let unreachable = self.scruple.unreachable.lock().clone();
        // False if it has to wait for room.
        let add = |ev: Event| {
            let mut waiting = self.scruple.unclaimed.lock();
            if waiting.knows(&ev.id) {
                return true;
            }
            match proto::parse_zap(&ev) {
                // Money at another mint waits until the user adds it.
                Some(zap) if !mints.contains(&zap.mint_id) => true,
                Some(zap) => {
                    waiting.add(ev, &zap.mint_id, now_secs()) != Added::Full
                        || unreachable.contains(&zap.mint_id)
                }
                None => {
                    waiting.ignore(ev.id);
                    true
                }
            }
        };
        if let Some(id) = came {
            if let Ok(Some(ev)) = store.event_by_id(id).await {
                add(ev);
            }
            return;
        }
        for _ in 0..MAX_PAGES {
            let from = *self.scruple.saved_until.lock();
            let until = from.unwrap_or_else(|| now_secs() + queue::MAX_AHEAD_SECS);
            let page = store.matching(incoming_filter(&me, until)).await;
            let mut page: Vec<Event> = page.unwrap_or_default().into_iter().collect();
            let is_last = page.len() < queue::MAX;
            let mut next = page.iter().map(|ev| ev.created_at.as_secs()).min();
            if !is_last && next == Some(until) {
                let second = incoming_filter(&me, until)
                    .since(Timestamp::from(until))
                    .limit(MAX_IN_A_SECOND);
                page.extend(store.matching(second).await.into_iter().flatten());
                next = until.checked_sub(1);
            }
            // Newest first: after an import, the oldest ones were most likely
            // claimed before.
            page.sort_by_key(|ev| std::cmp::Reverse(ev.created_at));
            if !page.into_iter().all(&add) {
                // The next round goes on from here, once there's room.
                *self.scruple.saved_until.lock() = Some(until);
                return;
            }
            // From the top again when all have been read: `add` knows them.
            *self.scruple.saved_until.lock() = next.filter(|_| !is_last);
            if is_last {
                return;
            }
        }
    }

    /// Asks each of the user's relays for the zaps that came while Satori was
    /// closed or offline. What they send is saved, and claiming reads that.
    /// One that isn't connected is asked again once it is.
    async fn fetch_missed_zaps(&self, active: &Active) {
        let me = active.me();
        let relays = active.pool.read_relays();
        let ask = relays.iter().map(|url| async move {
            let known = self.scruple.past.lock().get(url).copied();
            let from = |since| Past {
                began: now_secs(),
                since,
                until: now_secs() + queue::MAX_AHEAD_SECS,
                pages: 0,
                is_done: false,
            };
            let mut past = known.unwrap_or_else(|| from(None));
            // A zap that was hard to deliver can come up to a week after its
            // date, and nobody announces those.
            if past.is_done && now_secs().saturating_sub(past.began) >= ASK_AGAIN_SECS {
                past = from(Some(past.began.saturating_sub(DELIVERED_LATE_SECS)));
            }
            if past.is_done || (known.is_some() && !active.pool.is_connected(url).await) {
                return;
            }
            let fetch = |filter| {
                let relay = std::slice::from_ref(url);
                active.pool.fetch_answered(relay, filter, QUERY_BUDGET)
            };
            for _ in 0..MAX_PAGES {
                let mut filter = incoming_filter(&me, past.until);
                if let Some(since) = past.since {
                    filter = filter.since(Timestamp::from(since));
                }
                let got = fetch(filter).await;
                if got.answered == 0 {
                    break;
                }
                past.pages += 1;
                let dates = got.events.iter().map(|ev| ev.created_at.as_secs());
                let oldest = dates.min().filter(|at| *at <= past.until);
                past.is_done = past.pages >= MAX_RELAY_PAGES;
                match oldest {
                    Some(at) if at < past.until => past.until = at,
                    Some(at) if at > 0 => {
                        // All from one second. There may be more of those.
                        let second = incoming_filter(&me, at)
                            .since(Timestamp::from(at))
                            .limit(MAX_IN_A_SECOND);
                        if got.events.len() > 1 && fetch(second).await.answered == 0 {
                            break;
                        }
                        past.until = at - 1;
                    }
                    _ => past.is_done = true,
                }
                past.is_done |= past.since.is_some_and(|since| past.until < since);
                if past.is_done {
                    break;
                }
            }
            if self.scruple_state_of(&me).is_some() {
                self.scruple.past.lock().insert(url.clone(), past);
            }
        });
        futures_util::future::join_all(ask).await;
    }

    async fn claim_waiting(&self, active: &Active, came: Option<EventId>) {
        let me = active.me();
        self.queue_zaps(active, came).await;
        let events = self.scruple.unclaimed.lock().in_turn(came, Instant::now());
        let mut unreachable: HashSet<String> = HashSet::new();
        let mut problem = None;
        let mut spent_in_a_row = 0;
        let mut arrived = false;
        for ev in events {
            if self.scruple_state_of(&me).is_none() {
                return;
            }
            let Some(zap) = proto::parse_zap(&ev) else {
                self.scruple.unclaimed.lock().remove(&ev.id);
                continue;
            };
            let mint = zap.mint_id.clone();
            if unreachable.contains(&mint) {
                continue;
            }
            if (self.scruple.unclaimed.lock()).is_paused(&mint, Instant::now()) {
                continue;
            }
            match self.scruple().claim(zap).await {
                Ok(record) => {
                    self.scruple.unclaimed.lock().remove(&ev.id);
                    if let Some(record) = record {
                        spent_in_a_row = 0;
                        arrived |= record.person.is_some()
                            && ev.created_at.as_secs() > crate::read_state::load().notif;
                    }
                }
                Err(Problem::Spent) => {
                    let mut waiting = self.scruple.unclaimed.lock();
                    waiting.remove(&ev.id);
                    // Older zaps were most likely taken too, and wait for the
                    // next start.
                    spent_in_a_row += 1;
                    if spent_in_a_row >= MAX_SPENT_IN_A_ROW {
                        waiting.remove_up_to(ev.created_at);
                        break;
                    }
                }
                Err(why) => {
                    problem = Some(why);
                    match why {
                        // It's this computer, or another copy of Satori.
                        Problem::Tor | Problem::Storage | Problem::InUse => break,
                        // The others from that mint would fail the same way.
                        Problem::Unreachable => {
                            unreachable.insert(mint);
                        }
                        // It may fit once some of the money is spent.
                        Problem::Full => self.scruple.unclaimed.lock().hold(&ev.id),
                        // Anything else gets a second try, in case it passes.
                        _ => (self.scruple.unclaimed.lock()).failed(&ev.id, Instant::now()),
                    }
                }
            }
        }
        *self.scruple.unreachable.lock() = unreachable;
        let left = self.scruple.unclaimed.lock().len();
        if self.scruple_state_of(&me).is_some() {
            self.scruple()
                .set_waiting(left, problem.filter(|_| left > 0));
        }
        if arrived {
            let _ = self.live.send(Live::Mention);
        }
    }
}

fn quietly(what: &str, result: std::result::Result<(), Problem>) {
    if let Err(problem) = result {
        eprintln!("[scruple] couldn't {what}: {problem:?}");
    }
}

/// The public relays asked and offered besides the user's own. Tests must
/// never reach the real ones.
fn public_relays() -> Vec<String> {
    if cfg!(test) {
        Vec::new()
    } else {
        crate::pool::indexers()
    }
}

/// Zaps sent to `me`, the newest that can be claimed.
fn incoming_filter(me: &PublicKey, until: u64) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_ZAP))
        .pubkey(*me)
        .until(Timestamp::from(until))
        .limit(queue::MAX)
}

fn newest_of(events: Vec<Event>, who: &PublicKey, kind: Kind) -> Option<Event> {
    events
        .into_iter()
        .filter(|ev| ev.pubkey == *who && ev.kind == kind)
        .max_by_key(|ev| ev.created_at)
}

/// What we know about where someone reads and writes.
enum TheirList {
    Usable(outbox::RelayList),
    /// Enough relays say they have none.
    None,
    /// It couldn't be loaded, or names no relay we can use.
    Unknown,
}

async fn relay_list_of(active: &Active, who: &PublicKey) -> TheirList {
    let mut lists = active.pool.relay_lists(&[*who]).await;
    if let Some(list) = lists.remove(&who.to_string()) {
        return TheirList::Usable(list);
    }
    let filter = Filter::new().kind(Kind::RelayList).author(*who).limit(1);
    let saved = active.pool.store.latest_by_kind(*who, Kind::RelayList);
    if !matches!(saved.await, Ok(None)) {
        return TheirList::Unknown;
    }
    match ask_enough(active, Vec::new(), own_relays(active), filter).await {
        Some(events) if events.is_empty() => TheirList::None,
        _ => TheirList::Unknown,
    }
}

/// What the relays have, or None if too few of them answered to be sure. When
/// someone has relays of their `own`, it takes half of those: others may only
/// have an old copy.
async fn ask_enough(
    active: &Active,
    own: Vec<String>,
    others: Vec<String>,
    filter: Filter,
) -> Option<Vec<Event>> {
    let mut rest = Vec::new();
    add_new(&mut rest, others);
    leave_out(&mut rest, &own);
    let ask = |relays| {
        let filter = filter.clone();
        async move {
            let got = active.pool.fetch_answered(relays, filter, QUERY_BUDGET);
            got.await
        }
    };
    let (mine, public) = tokio::join!(ask(&own[..]), ask(&rest[..]));
    let enough = if own.is_empty() {
        public.answered > 0 && public.answered * 2 >= rest.len()
    } else {
        mine.answered * 2 >= own.len()
    };
    enough.then(|| mine.events.into_iter().chain(public.events).collect())
}

fn own_relays(active: &Active) -> Vec<String> {
    let mut relays = active.write_relays.clone();
    add_new(&mut relays, public_relays());
    relays
}

/// This account's newest event about its zaps and what it says, once enough
/// relays have answered to be sure of it. Some apps wrote the key in the
/// profile instead, and only an event of its own can turn that off. Fails
/// with a sentence for the user.
async fn own_config(
    active: &Active,
    relays: &[String],
) -> std::result::Result<(Option<Event>, Option<Config>), String> {
    let kind = Kind::Custom(KIND_CONFIG);
    let filter = Filter::new().kind(kind).author(active.me).limit(1);
    let own = active.write_relays.clone();
    let Some(events) = ask_enough(active, own, relays.to_vec(), filter).await else {
        return Err("Couldn't load the latest version from enough relays, so nothing was changed. Try again later.".into());
    };
    let saved = active.pool.store.latest_by_kind(active.me, kind).await;
    let theirs = newest_of(events, &active.me, kind);
    let newest = saved
        .map_err(|e| e.to_string())?
        .into_iter()
        .chain(theirs)
        .max_by_key(|ev| ev.created_at);
    let config = match &newest {
        Some(ev) => proto::parse_config(ev),
        None => profile_config(active, active.me).await,
    };
    Ok((newest, config))
}

async fn profile_config(active: &Active, who: PublicKey) -> Option<Config> {
    let profile = active.pool.store.latest_by_kind(who, Kind::Metadata).await;
    proto::parse_profile(&profile.ok().flatten()?.content)
}

fn add_new(urls: &mut Vec<String>, more: Vec<String>) {
    for url in more {
        let key = outbox::relay_key(&url);
        if !urls.iter().any(|u| outbox::relay_key(u) == key) {
            urls.push(url);
        }
    }
}

fn tags_of(raw: Vec<Vec<String>>) -> std::result::Result<Tags, Problem> {
    raw.into_iter()
        .map(|t| Tag::parse(t).map_err(|_| Problem::Other))
        .collect()
}

async fn sign_zap(
    active: &Active,
    record: &Record,
    token: &str,
) -> std::result::Result<Event, Problem> {
    let zap = record.zap.as_ref().ok_or(Problem::NotSigned)?;
    let hint = zap.relay_hint.as_deref();
    let raw = proto::zap_tags(
        token,
        &zap.target,
        &zap.mint,
        record.amount,
        &zap.salt,
        hint,
    );
    let sender = PublicKey::from_hex(&zap.sender).map_err(|_| Problem::NotSigned)?;
    let unsigned = UnsignedEvent::new(
        sender,
        Timestamp::now(),
        Kind::Custom(KIND_ZAP),
        tags_of(raw)?,
        record.message.clone(),
    );
    let signed = match &zap.anonymous_key {
        Some(secret) => Keys::parse(secret)
            .map_err(|_| Problem::NotSigned)?
            .sign_event(unsigned)
            .map_err(|_| Problem::NotSigned)?,
        None if active.me() == sender => active
            .sign_report(unsigned)
            .await
            .map_err(|_| Problem::NotSigned)?,
        None => return Err(Problem::NotSigned),
    };
    // A token only opens for the zap it was made for.
    if signed.pubkey != sender || proto::parse_zap(&signed).is_none_or(|z| z.token != token) {
        return Err(Problem::NotSigned);
    }
    Ok(signed)
}

/// Where a zap goes if none of the recipient's relays takes it. Our own
/// relays know who we are, so an anonymous zap doesn't go there.
fn other_relays(anonymous: bool, own: &[String], public: Vec<String>) -> Vec<String> {
    let mut out = if anonymous {
        ANON_ZAP_RELAYS.iter().map(|s| s.to_string()).collect()
    } else {
        own.to_vec()
    };
    add_new(&mut out, public);
    if anonymous {
        leave_out(&mut out, own);
    }
    out
}

fn leave_out(urls: &mut Vec<String>, these: &[String]) {
    urls.retain(|url| {
        let key = outbox::relay_key(url);
        !these.iter().any(|u| outbox::relay_key(u) == key)
    });
}

/// Offers an event to the recipient's relays, and to `others` only if none
/// of those took it. `public`: where someone who surely has no relay list
/// would look, or nothing.
async fn reach(
    theirs: &[String],
    public: &[String],
    others: &[String],
    offer: impl Fn(Vec<String>) -> futures_util::future::BoxFuture<'static, bool>,
) -> Reached {
    let first = if theirs.is_empty() { public } else { theirs };
    if !first.is_empty() && offer(first.to_vec()).await {
        return Reached::Recipient;
    }
    let rest: Vec<String> = others
        .iter()
        .filter(|u| !first.contains(u))
        .cloned()
        .collect();
    if !rest.is_empty() && offer(rest).await {
        Reached::Elsewhere
    } else {
        Reached::Nobody
    }
}

/// Publishes over connections of its own that never sign in, so no relay
/// can tie the event to this account.
/// Returns whether one took it, and whether one answered at all.
async fn publish_unnamed(event: &Event, relays: &[String]) -> (bool, bool) {
    let client = nostr_sdk::client::ClientBuilder::new()
        .proxy(crate::tor::relay_proxy())
        .build();
    for url in relays {
        let _ = client.add_relay(url.clone()).await;
    }
    let sent = tokio::time::timeout(Duration::from_secs(20), async {
        client.connect().await;
        client.send_event(event).to(relays.to_vec()).await
    })
    .await;
    let answer = match sent {
        Ok(Ok(output)) => {
            let acks = output.success.values();
            let taken = acks
                .into_iter()
                .any(|status| matches!(status, EventSendStatus::Ack(_)));
            (
                taken,
                taken || output.failed.values().any(|m| !crate::pool::silent(m)),
            )
        }
        _ => (false, false),
    };
    let _ = client.shutdown().await;
    answer
}

#[cfg(test)]
mod tests {
    use super::super::drafts::tests::{finish, signed_in};
    use super::*;
    use crate::scruple::test_mint::TestMint;
    use crate::test_relay::{MockRelay, Mode, pool_with_mock};

    /// A signed-in account whose wallet uses the test mint. Everything stays
    /// on this computer.
    async fn account(pool: Pool, url: &str, keys: &Keys, mint: &TestMint) -> (Arc<Core>, Active) {
        let (core, active) = signed_in(pool, url, keys);
        let Ok(mut core) = Arc::try_unwrap(core) else {
            panic!("nobody else has it yet");
        };
        core.scruple = Scruple::new(Wallets::new(mint.options()));
        core.scruple.attach(Some(&active.me));
        core.scruple().create().await.unwrap();
        (Arc::new(core), active)
    }

    async fn someone(mint: &TestMint) -> (Keys, Wallets) {
        let keys = Keys::generate();
        let wallets = Wallets::new(mint.options());
        wallets.attach(Some(&keys.public_key().to_hex()));
        wallets.create().await.unwrap();
        (keys, wallets)
    }

    fn mints_of(wallets: &Wallets) -> Vec<Mint> {
        let mints = wallets.state().mints;
        mints
            .into_iter()
            .map(|m| Mint {
                id: m.id,
                url: m.url,
            })
            .collect()
    }

    fn event(keys: &Keys, kind: u16, tags: Vec<Vec<String>>, content: &str) -> Event {
        EventBuilder::new(Kind::Custom(kind), content)
            .tags(tags_of(tags).unwrap())
            .finalize(keys)
            .unwrap()
    }

    /// What someone has published: how to zap them, and their relays.
    fn takes_zaps(keys: &Keys, wallets: &Wallets, url: &str) -> [Event; 2] {
        let key = wallets.state().key.unwrap();
        let tags = proto::turn_on(&[], &key, &mints_of(wallets));
        let relays = vec![vec!["r".to_string(), url.to_string()]];
        [
            event(keys, KIND_CONFIG, tags, ""),
            event(keys, 10002, relays, ""),
        ]
    }

    fn zaps(mock: &MockRelay) -> Vec<Event> {
        mock.stored(Kind::Custom(KIND_ZAP))
    }

    async fn claim(wallets: &Wallets, ev: &Event) -> Option<Record> {
        wallets.claim(proto::parse_zap(ev).unwrap()).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_zap_reaches_its_recipient_and_is_paid_once() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-send").await;
        let mint = TestMint::start(31).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        mint.fund(core.scruple(), 50_000).await;
        let (bob_keys, bob) = someone(&mint).await;
        let post = event(&bob_keys, 1, vec![], "hello");
        let public = wallet::ZapPrivacy::Attributed;
        let zap = |target| core.zap_scruple(target, 1_000, "nice".into(), public);

        // They don't take Scruple zaps yet, so nothing is paid.
        let refused = zap(Target::note(&post)).await.unwrap();
        assert_eq!(refused, Err(Problem::NoCommonMint));
        assert_eq!(core.scruple().state().balance, 50_000);
        assert!(
            core.scruple()
                .state()
                .records
                .iter()
                .all(|r| r.zap.is_none())
        );

        core.scruple.configs.lock().clear();
        mock.seed(takes_zaps(&bob_keys, &bob, &url));
        // No relay takes it: the money is set aside, and it's said so.
        mock.set_mode(Mode::ReadOnly);
        let stuck = zap(Target::note(&post)).await.unwrap();
        assert_eq!(stuck, Err(Problem::Undelivered));
        let state = core.scruple().state();
        let waiting: Vec<_> = state
            .records
            .iter()
            .filter(|r| r.is_undelivered())
            .collect();
        assert_eq!((waiting.len(), state.balance), (1, 48_999));
        let signed = waiting[0].zap.as_ref().unwrap().signed.clone().unwrap();
        assert!(!core.is_zapped(&post.id));

        // Trying again sends that same event, and only once.
        mock.set_mode(Mode::Normal);
        let id = waiting[0].id.clone();
        let (one, two) = tokio::join!(core.retry_scruple(id.clone()), core.retry_scruple(id));
        assert_eq!((one.unwrap(), two.unwrap()), (Ok(()), Ok(())));
        let sent = zaps(&mock);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].as_json(), signed);
        assert_eq!(sent[0].pubkey, active.me);
        assert!(core.is_zapped(&post.id));
        assert_eq!(core.scruple().state().balance, 48_999);
        assert_eq!(claim(&bob, &sent[0]).await.unwrap().amount, 999);
        finish(core, active).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_anonymous_zap_names_nobody() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-anonymous").await;
        let mint = TestMint::start(32).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        mint.fund(core.scruple(), 50_000).await;
        let (bob_keys, bob) = someone(&mint).await;
        mock.seed(takes_zaps(&bob_keys, &bob, &url));
        let post = event(&bob_keys, 1, vec![], "hello");
        crate::hints::observe(&post, "wss://my-own-relay.example");
        let sent = core.zap_scruple(
            Target::note(&post),
            1_000,
            String::new(),
            wallet::ZapPrivacy::Anonymous,
        );
        sent.await.unwrap().unwrap();
        let sent = zaps(&mock);
        assert_eq!(sent.len(), 1);
        assert_ne!(sent[0].pubkey, active.me);
        let json = sent[0].as_json();
        assert!(!json.contains(&active.me.to_hex()));
        assert!(!json.contains("my-own-relay"), "no hint that points at us");
        let got = claim(&bob, &sent[0]).await.unwrap();
        assert_eq!(got.person, Some(sent[0].pubkey.to_hex()));
        // The one-time key is forgotten once it's delivered.
        let state = core.scruple().state();
        let record = state.records.iter().find(|r| r.zap.is_some()).unwrap();
        assert_eq!(record.zap.as_ref().unwrap().anonymous_key, None);
        finish(core, active).await;
    }

    /// A paid zap of 5,000 from `sender` to `me`, dated `ago` seconds back.
    async fn zap_for(
        mine: &Wallets,
        me: &PublicKey,
        sender: &Keys,
        from: &Wallets,
        ago: u64,
    ) -> Event {
        let order = ZapOrder {
            account: sender.public_key().to_hex(),
            target: Target::person(me),
            config: Config {
                key: mine.state().key.unwrap(),
                mints: mints_of(mine),
                ..Config::default()
            },
            amount: 5_000,
            message: "for you".into(),
            sender: sender.public_key().to_hex(),
            anonymous_key: None,
            relay_hint: None,
        };
        let paid = from.lock_zap(order).await.unwrap();
        let out = paid.zap.as_ref().unwrap();
        let token = paid.token.as_deref().unwrap();
        let tags = proto::zap_tags(token, &out.target, &out.mint, 5_000, &out.salt, None);
        EventBuilder::new(Kind::Custom(KIND_ZAP), "for you")
            .tags(tags_of(tags).unwrap())
            .custom_created_at(Timestamp::from(now_secs() - ago))
            .finalize(sender)
            .unwrap()
    }

    /// Neither a pile of made-up zaps nor a mint that's gone keeps a real
    /// one from being claimed.
    #[tokio::test(flavor = "multi_thread")]
    async fn real_zaps_get_past_made_up_ones_and_dead_mints() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-crowd").await;
        let (mint, gone) = (TestMint::start(36).await, TestMint::start(37).await);
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        core.scruple()
            .join_mint(&gone.options().default_mint)
            .await
            .unwrap();
        let (bob_keys, bob) = someone(&mint).await;
        let (carol_keys, carol) = someone(&gone).await;
        mint.fund(&bob, 50_000).await;
        gone.fund(&carol, 50_000).await;
        let real = zap_for(core.scruple(), &active.me, &bob_keys, &bob, 500).await;
        let stuck = zap_for(core.scruple(), &active.me, &carol_keys, &carol, 100).await;
        drop(gone);
        let stranger = Keys::generate();
        let me = active.me.to_hex();
        let crowd = (0..queue::MAX as u64 + 20).map(|i| {
            EventBuilder::new(Kind::Custom(KIND_ZAP), format!("fake {i}"))
                .tags(tags_of(vec![vec!["p".into(), me.clone()]]).unwrap())
                .custom_created_at(Timestamp::from(now_secs() + i))
                .finalize(&stranger)
                .unwrap()
        });
        let store = &active.pool.store;
        for ev in crowd.chain([real.clone(), stuck.clone()]) {
            store.save(&ev).await.unwrap();
        }
        drop(mock);
        core.scruple_round(&mut None, None).await;
        assert_eq!(core.claimed_grains(&real.id), Some(4_999));
        let state = core.scruple().state();
        assert_eq!((state.waiting, state.balance), (1, 4_999));
        assert_eq!(state.waiting_for, Some(Problem::Unreachable));
        finish(core, active).await;
    }

    /// Zaps sent while Satori was closed are found however the relays hold
    /// them: behind a crowd with one date, or on one relay while the other
    /// has much older ones.
    #[tokio::test(flavor = "multi_thread")]
    async fn zaps_from_the_time_away_are_all_found() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-away").await;
        let other = MockRelay::spawn().await;
        crate::net_guard::allow_direct_url(&other.url());
        pool.connect_reads(vec![url.clone(), other.url()])
            .await
            .unwrap();
        let mint = TestMint::start(40).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        let (bob_keys, bob) = someone(&mint).await;
        mint.fund(&bob, 50_000).await;
        let real = zap_for(core.scruple(), &active.me, &bob_keys, &bob, 5_000).await;
        let stranger = Keys::generate();
        let me = active.me.to_hex();
        let now = now_secs();
        let fake = |i: usize, at: u64| {
            EventBuilder::new(Kind::Custom(KIND_ZAP), format!("fake {i}"))
                .tags(tags_of(vec![vec!["p".into(), me.clone()]]).unwrap())
                .custom_created_at(Timestamp::from(at))
                .finalize(&stranger)
                .unwrap()
        };
        mock.seed((0..queue::MAX + 20).map(|i| fake(i, now - 100)));
        mock.seed([real.clone()]);
        other.seed([fake(9_999, now - 1_000_000)]);
        // Only these two. The pool also has public relays, which may be down.
        let ours = [url.clone(), other.url()];
        let all_read = || {
            let past = core.scruple.past.lock();
            ours.iter().all(|u| past.get(u).is_some_and(|p| p.is_done))
        };
        // On a busy computer an answer can come too late, and is asked for
        // again in the next round.
        for _ in 0..5 {
            core.scruple_round(&mut None, None).await;
            if all_read() {
                break;
            }
        }
        assert_eq!(core.claimed_grains(&real.id), Some(4_999));
        assert!(all_read());

        // One that took days to deliver comes with its old date.
        let late = zap_for(core.scruple(), &active.me, &bob_keys, &bob, 200_000).await;
        mock.seed([late.clone()]);
        core.scruple_round(&mut None, None).await;
        assert_eq!(core.claimed_grains(&late.id), None);
        for past in core.scruple.past.lock().values_mut() {
            past.began -= ASK_AGAIN_SECS;
        }
        for _ in 0..5 {
            core.scruple_round(&mut None, None).await;
            if core.claimed_grains(&late.id).is_some() {
                break;
            }
        }
        assert_eq!(core.claimed_grains(&late.id), Some(4_999));
        finish(core, active).await;
    }

    /// When nobody knows where they read, a zap isn't called delivered: it's
    /// kept, and offered again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_zap_to_unknown_relays_is_kept() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-lost-list").await;
        let mint = TestMint::start(41).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        mint.fund(core.scruple(), 50_000).await;
        let (bob_keys, bob) = someone(&mint).await;
        mock.seed(takes_zaps(&bob_keys, &bob, &url));
        let who = bob_keys.public_key();
        core.scruple_config(who).await.unwrap().unwrap().unwrap();
        // Their newest list names only a relay we can't use.
        let hidden = vec![vec!["r".to_string(), "ws://10.0.0.1".to_string()]];
        let list = event(&bob_keys, 10002, hidden, "");
        let newer = EventBuilder::new(list.kind, "")
            .tags(list.tags.clone())
            .custom_created_at(Timestamp::from(now_secs() + 5))
            .finalize(&bob_keys)
            .unwrap();
        active.pool.store.save(&newer).await.unwrap();
        mock.seed([newer]);
        let post = event(&bob_keys, 1, vec![], "hello");
        let public = wallet::ZapPrivacy::Attributed;
        let sent = core.zap_scruple(Target::note(&post), 1_000, String::new(), public);
        assert_eq!(sent.await.unwrap(), Ok(()));
        let state = core.scruple().state();
        let record = state.records.iter().find(|r| r.zap.is_some()).unwrap();
        assert!(record.is_undelivered() && record.is_elsewhere());

        // Having no list is only believed once a relay said so.
        let list = async |who: PublicKey| relay_list_of(&active, &who).await;
        assert!(matches!(list(who).await, TheirList::Unknown));
        let stranger = Keys::generate().public_key();
        assert!(matches!(list(stranger).await, TheirList::None));
        mock.set_mode(Mode::Closes);
        assert!(matches!(list(stranger).await, TheirList::Unknown));
        finish(core, active).await;
    }

    /// One relay's old answer isn't enough to pay the key in it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_zap_needs_an_answer_from_enough_relays() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-few").await;
        let mint = TestMint::start(38).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        let (bob_keys, bob) = someone(&mint).await;
        let [config, _] = takes_zaps(&bob_keys, &bob, &url);
        let gone = ["wss://one.invalid", "wss://two.invalid"];
        let relays = std::iter::once(url.as_str()).chain(gone);
        let relays = relays.map(|u| vec!["r".to_string(), u.to_string()]);
        mock.seed([config, event(&bob_keys, 10002, relays.collect(), "")]);
        let who = bob_keys.public_key();
        assert_eq!(
            core.scruple_config(who).await.unwrap(),
            Err(Problem::NoAnswer)
        );
        finish(core, active).await;
    }

    /// Once a relay has the zap, a full disk must not make it look unsent:
    /// the user would pay again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivered_zap_is_a_success_even_if_that_cannot_be_saved() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-full-disk").await;
        let mint = TestMint::start(39).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        mint.fund(core.scruple(), 50_000).await;
        let (bob_keys, bob) = someone(&mint).await;
        mock.seed(takes_zaps(&bob_keys, &bob, &url));
        mock.set_mode(Mode::ReadOnly);
        let post = event(&bob_keys, 1, vec![], "hello");
        let public = wallet::ZapPrivacy::Attributed;
        let sent = core.zap_scruple(Target::note(&post), 1_000, String::new(), public);
        assert_eq!(sent.await.unwrap(), Err(Problem::Undelivered));
        let state = core.scruple().state();
        let id = state.records.iter().find(|r| r.zap.is_some()).unwrap();
        let id = id.id.clone();

        mock.set_mode(Mode::Normal);
        let dir = crate::scruple::wallet::wallets_dir().join(active.me.to_hex());
        let (file, aside) = (dir.join("records.enc"), dir.join("aside"));
        std::fs::rename(&file, &aside).unwrap();
        std::fs::create_dir_all(file.join("x")).unwrap();
        assert_eq!(core.retry_scruple(id.clone()).await.unwrap(), Ok(()));
        assert_eq!(zaps(&mock).len(), 1);
        std::fs::remove_dir_all(&file).unwrap();
        std::fs::rename(&aside, &file).unwrap();

        // It goes out once more, as the same event.
        assert_eq!(core.retry_scruple(id).await.unwrap(), Ok(()));
        let ids: HashSet<EventId> = zaps(&mock).iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 1);
        assert_eq!(core.scruple().state().balance, 48_999);
        finish(core, active).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_received_zap_is_claimed_and_shown_and_a_made_up_one_is_not() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-claim").await;
        let mint = TestMint::start(33).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        let (bob_keys, bob) = someone(&mint).await;
        mint.fund(&bob, 50_000).await;

        let real = zap_for(core.scruple(), &active.me, &bob_keys, &bob, 0).await;
        let tags: Vec<Vec<String>> = real.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        // Someone copies the token, and someone else makes one up.
        let thief = event(&Keys::generate(), KIND_ZAP, tags.clone(), "mine");
        let mut fake = tags;
        fake[0][1] = "scashAfake".into();
        let fake = event(&Keys::generate(), KIND_ZAP, fake, "a million");
        mock.seed([real.clone(), thief.clone(), fake.clone()]);

        let mut live = core.live.subscribe();
        core.scruple_round(&mut None, None).await;
        let state = core.scruple().state();
        assert_eq!(state.balance, 4_999);
        assert_eq!((state.waiting, state.waiting_for), (0, None));
        let mut rang = 0;
        while let Ok(ev) = live.try_recv() {
            rang += usize::from(ev == Live::Mention);
        }
        assert_eq!(rang, 1);

        assert_eq!(core.claimed_grains(&real.id), Some(4_999));
        assert_eq!(core.claimed_grains(&thief.id), None);
        let mut rx = core.notifications();
        let mut shown = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let FeedEvent::Notifications(events, _) = ev {
                shown = events;
            }
        }
        let shown: Vec<EventId> = shown.iter().map(|e| e.id).collect();
        assert_eq!(shown, [real.id]);

        // The next round has nothing left to do.
        core.scruple_round(&mut None, None).await;
        assert_eq!(core.scruple().state().balance, 4_999);
        finish(core, active).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn taking_zaps_is_published_and_asks_before_replacing() {
        let (_guard, mock, pool, url) = pool_with_mock("scruple-receiving").await;
        let mint = TestMint::start(34).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        let me = active.me;
        let edit = |on, replace| core.set_scruple_receiving(on, replace);
        let published = || {
            let mut all = mock.stored(Kind::Custom(KIND_CONFIG));
            all.sort_by_key(|ev| std::cmp::Reverse(ev.created_at));
            all
        };
        let mine = core.scruple().state().key.unwrap();

        assert_eq!(edit(false, false).await.unwrap(), Ok(ReceivingEdit::Saved));
        assert!(published().is_empty(), "off already, so nothing to say");
        assert_eq!(edit(true, false).await.unwrap(), Ok(ReceivingEdit::Saved));
        assert_eq!(core.scruple().state().receiving, Receiving::On);
        assert_eq!(proto::parse_config(&published()[0]).unwrap().key, mine);

        // Another app replaces it. Satori sees that, and asks.
        let (_, other) = someone(&mint).await;
        let theirs = EventBuilder::new(Kind::Custom(KIND_CONFIG), "")
            .tags(
                tags_of(proto::turn_on(
                    &[],
                    &other.state().key.unwrap(),
                    &mints_of(&other),
                ))
                .unwrap(),
            )
            .custom_created_at(newer_than(published().first()))
            .finalize(&keys)
            .unwrap();
        mock.seed([theirs.clone()]);
        core.refresh_receiving(&me, &mine).await;
        assert_eq!(core.scruple().state().receiving, Receiving::AnotherWallet);
        for on in [true, false] {
            let asked = edit(on, false).await.unwrap();
            assert_eq!(asked, Ok(ReceivingEdit::AnotherWallet));
        }
        assert_eq!(published()[0].id, theirs.id, "nothing was replaced");

        assert_eq!(edit(true, true).await.unwrap(), Ok(ReceivingEdit::Saved));
        let config = proto::parse_config(&published()[0]).unwrap();
        assert_eq!(config.key, mine);
        assert_eq!(config.previous, [other.state().key.unwrap()]);
        assert_eq!(edit(false, false).await.unwrap(), Ok(ReceivingEdit::Saved));
        assert_eq!(proto::parse_config(&published()[0]), None);
        assert_eq!(core.scruple().state().receiving, Receiving::Off);

        // Without an answer, nothing is changed.
        mock.set_mode(Mode::Closes);
        assert!(edit(true, false).await.unwrap().is_err());
        assert_eq!(core.scruple().state().receiving, Receiving::Off);
        finish(core, active).await;
    }

    /// Signing out closes the wallet and keeps it, and the next account
    /// doesn't see it.
    #[tokio::test(flavor = "multi_thread")]
    async fn signing_out_keeps_the_wallet() {
        let (_guard, _mock, pool, url) = pool_with_mock("scruple-sign-out").await;
        let mint = TestMint::start(35).await;
        let keys = Keys::generate();
        let (core, active) = account(pool, &url, &keys, &mint).await;
        let key = core.scruple().state().key;
        core.teardown_session();
        assert_eq!(
            core.scruple().state(),
            State {
                words_saved: true,
                ..State::default()
            }
        );
        core.begin_session(active.clone());
        assert!(core.scruple().state().exists);
        core.scruple().open().await.unwrap();
        assert_eq!(core.scruple().state().key, key);
        finish(core, active).await;
    }

    #[tokio::test]
    async fn a_zap_goes_to_its_recipients_relays_first() {
        let urls = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let try_with =
            async |theirs: &[&str], public: &[&str], others: &[&str], takes: &'static [&str]| {
                reach(&urls(theirs), &urls(public), &urls(others), |relays| {
                    Box::pin(async move { relays.iter().any(|r| takes.contains(&r.as_str())) })
                })
                .await
            };
        for (theirs, public, others, takes, reached) in [
            (
                &["a"][..],
                &[][..],
                &["b"][..],
                &["a", "b"][..],
                Reached::Recipient,
            ),
            (&["a"], &[], &["b"], &["b"], Reached::Elsewhere),
            (&["a"], &[], &["b"], &[], Reached::Nobody),
            (&["a"], &[], &["a"], &["b"], Reached::Nobody),
            // They have no relay list, so public ones are where they'd look.
            (&[], &["b"], &["mine", "b"], &["b"], Reached::Recipient),
            (&[], &["b"], &["mine", "b"], &["mine"], Reached::Elsewhere),
            // Their list couldn't be loaded, so nobody knows if they'll see it.
            (&[], &[], &["mine", "b"], &["b"], Reached::Elsewhere),
        ] {
            let got = try_with(theirs, public, others, takes).await;
            assert_eq!(got, reached, "{theirs:?} {public:?} {others:?} {takes:?}");
        }
    }

    #[test]
    fn an_anonymous_zap_stays_off_our_own_relays() {
        let own = vec![
            "wss://nos.lol".to_string(),
            "wss://mine.example".to_string(),
        ];
        let public = vec!["wss://index.example".to_string()];
        let named = other_relays(false, &own, public.clone());
        assert_eq!(
            named,
            ["wss://nos.lol", "wss://mine.example", "wss://index.example"]
        );
        let unnamed = other_relays(true, &own, public);
        assert!(
            !unnamed
                .iter()
                .any(|u| u.contains("nos.lol") || u.contains("mine"))
        );
        assert!(unnamed.contains(&"wss://index.example".to_string()));
    }

    #[test]
    fn private_messages_polls_goals_and_splits_take_no_scruple_zaps() {
        let keys = Keys::generate();
        assert!(Core::takes_scruple_zaps(&event(&keys, 1, vec![], "")));
        for kind in [4, 14, 15, 1059, 6969, 9041] {
            assert!(!Core::takes_scruple_zaps(&event(&keys, kind, vec![], "")));
        }
        let split = vec![
            "zap".into(),
            keys.public_key().to_hex(),
            String::new(),
            "1".into(),
        ];
        assert!(!Core::takes_scruple_zaps(&event(&keys, 1, vec![split], "")));
    }
}
