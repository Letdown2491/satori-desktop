//! Drafts (D127): the local box (`draft_box.rs`) kept in step with NIP-37
//! wraps, one kind 31234 event per draft.
//!
//! Saving is local and instant. Syncing runs behind it, one task at a
//! time, and asks the signer only for drafts that changed. Wraps go to
//! the private relays (kind 10013) when the account lists any, else to
//! the write relays. Reads cover both: Dark Wisp and others write drafts
//! to the write relays whatever that list says.
//!
//! The old NIP-78 list (d="satori/drafts", D38/D125) is imported, never
//! written, and left where it is.

use super::*;
use crate::draft_box::{self, DraftBox, DraftRow, Job, Wrap};
use crate::nip::comment::{CommentTarget, Ref};
use crate::nip::nip37::{self, Form, Inner, Shape};

const WRAP: Kind = Kind::Custom(nip37::KIND);
const LEGACY_D: &str = "satori/drafts";
const LEGACY: Kind = Kind::Custom(nip78::KIND);
/// Per-relay budget for reads (connect, then query).
const FETCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
/// The same, for the relays that keep the drafts: a private one may ask
/// us to sign in first, and the signer can take a while to answer.
/// Nothing on screen waits for this.
const HOME_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
/// Retry delays after a relay failure: doubling, up to the cap. A signer
/// failure is never retried on a timer: each try can be a phone prompt.
const RETRY_SECS: u64 = if cfg!(test) { 1 } else { 60 };
const RETRY_MAX_SECS: u64 = 15 * 60;
/// How often a longer wait checks whether a lost relay is back.
const RETRY_POLL_SECS: u64 = 5;
/// NIP-44's plaintext ceiling. A longer draft stays on this computer.
const MAX_PLAINTEXT: usize = 65_535;

/// The signed-in account's drafts, and this session's sync state.
#[derive(Default)]
pub(super) struct DraftStash {
    me: Option<PublicKey>,
    drafts: DraftBox,
    /// `None` while the file can't be read: nothing is written over it.
    path: Option<std::path::PathBuf>,
    /// The last write failed, or the file can't be read.
    unsaved: bool,
    /// Bumped at sign-out: work begun under an earlier session stops.
    session: u64,
    relays: Option<DraftRelays>,
    /// The last signed wrap. A retry after a relay failure reuses it
    /// instead of asking the signer again.
    signed: Option<(Job, Event)>,
    /// What kept the last sync from finishing. Shown on the Drafts page,
    /// never logged.
    blocked: Option<DraftsBlocked>,
    /// No full read since the last one failed, so drafts from elsewhere
    /// may be missing: the next push reads first.
    unread: bool,
}

/// What keeps drafts from syncing.
#[derive(Debug, Clone, PartialEq)]
pub enum DraftsBlocked {
    /// These relays can't be reached, didn't answer or refused. `unread`:
    /// drafts saved by other devices may be missing here.
    Relays { urls: Vec<String>, unread: bool },
    /// The signer failed or didn't answer.
    Signer,
    /// The private relay list can't be read, or names no relay we can use.
    PrivateRelays,
}

/// The private relay list (kind 10013) as Settings read it, tied to its
/// account and event: a save is refused if either has changed (D132).
#[derive(Debug, Clone)]
pub struct PrivateRelayList {
    me: PublicKey,
    event: Option<String>,
    pub urls: Vec<String>,
}

#[derive(Debug, Clone)]
struct DraftRelays {
    /// Where drafts are kept: asked before replacing one.
    home: Vec<String>,
    /// Where they're sent: `home`, or fewer when some of the write relays
    /// keep refusing.
    write: Vec<String>,
    /// Also read, for apps that ignore the private relay list.
    also: Vec<String>,
}

/// Why a sync stopped.
struct Stop {
    error: LoginError,
    /// Worth another try without the user.
    retry: bool,
    /// What to tell the user.
    blocked: Option<DraftsBlocked>,
    /// The relays behind it that weren't connected.
    away: Vec<String>,
}

impl Stop {
    fn relays(error: LoginError) -> Self {
        Self {
            error,
            retry: true,
            blocked: None,
            away: Vec::new(),
        }
    }

    fn signer(error: LoginError) -> Self {
        Self {
            error,
            retry: false,
            blocked: Some(DraftsBlocked::Signer),
            away: Vec::new(),
        }
    }

    /// Neither the relays' fault nor the signer's.
    fn other(why: impl Into<String>) -> Self {
        Self {
            blocked: None,
            ..Self::signer(LoginError::Other(why.into()))
        }
    }

    fn private_relays(why: &str) -> Self {
        Self {
            blocked: Some(DraftsBlocked::PrivateRelays),
            ..Self::other(why)
        }
    }

    fn at(mut self, urls: Vec<String>, away: Vec<String>) -> Self {
        let unread = false;
        self.blocked = Some(DraftsBlocked::Relays { urls, unread });
        self.away = away;
        self
    }

    fn unanswered(why: String, got: crate::pool::Answers) -> Self {
        let why = format!("{why}: {}", got.missed.join("; "));
        Self::relays(LoginError::Other(why)).at(got.unanswered, got.away)
    }
}

impl DraftStash {
    /// Sign-out: forget this account and orphan in-flight work. The file
    /// stays: it may hold drafts no relay has.
    pub(super) fn reset(&mut self) {
        *self = Self {
            session: self.session + 1,
            ..Self::default()
        };
    }

    fn load(&mut self, me: PublicKey) {
        if self.me == Some(me) {
            return;
        }
        self.reset();
        self.me = Some(me);
        let path = draft_box::path(&me.to_hex());
        match draft_box::load(&path) {
            Ok(drafts) => {
                self.drafts = drafts;
                self.path = Some(path);
            }
            Err(e) => {
                eprintln!("[core] drafts: can't read the file ({})", e.kind());
                self.unsaved = true;
            }
        }
    }
}

/// Whether enough of the relays that store the drafts answered for
/// "none found" to mean there are none: more than half. One dead relay
/// must not block a new account, and one reply is not proof.
fn absence_confirmed(answered: usize, asked: usize) -> bool {
    answered * 2 > asked
}

/// The newest of each draft's wraps (a tie goes to the lower id, NIP-01).
fn newest_wraps(events: Vec<Event>, me: &PublicKey) -> HashMap<String, Wrap> {
    let mut newest: HashMap<String, Wrap> = HashMap::new();
    for ev in events {
        if ev.kind != WRAP || ev.pubkey != *me || nip40::is_expired(&ev) {
            continue;
        }
        let Some(d) = nip78::d_tag(&ev) else {
            continue;
        };
        let wrap = Wrap {
            event: ev.id.to_hex(),
            at: ev.created_at.as_secs(),
            kind: ev
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some("k"))
                .and_then(|t| t.as_slice().get(1)?.parse().ok()),
            cipher: ev.content.clone(),
        };
        match newest.get(&d) {
            Some(old) if (old.at, &wrap.event) >= (wrap.at, &old.event) => {}
            _ => {
                newest.insert(d, wrap);
            }
        }
    }
    newest
}

/// The relays in a decrypted kind 10013 list: `[["relay", "wss://..."]]`.
fn private_relays(plain: &str) -> Option<Vec<String>> {
    if plain.trim().is_empty() {
        return Some(Vec::new());
    }
    let tags: Vec<Vec<String>> = serde_json::from_str(plain).ok()?;
    Some(
        tags.into_iter()
            .filter(|t| t.first().map(String::as_str) == Some("relay"))
            .filter_map(|mut t| (t.len() > 1).then(|| t.swap_remove(1)))
            .collect(),
    )
}

/// A decrypted list changed to name `urls`. Entries that aren't relays,
/// and anything extra on the relays that stay, are kept. `None` if it
/// can't be read.
fn edit_private_relays(plain: &str, urls: &[String]) -> Option<String> {
    let mut tags: Vec<Vec<String>> = match plain.trim() {
        "" => Vec::new(),
        plain => serde_json::from_str(plain).ok()?,
    };
    let relay = |t: &[String]| match t {
        [name, url, ..] if name == "relay" => Some(url.clone()),
        _ => None,
    };
    tags.retain(|t| relay(t).is_none_or(|url| urls.contains(&url)));
    for url in urls {
        if !tags.iter().any(|t| relay(t).as_ref() == Some(url)) {
            tags.push(vec!["relay".into(), url.clone()]);
        }
    }
    serde_json::to_string(&tags).ok()
}

/// An old list entry as a draft. It kept only the ids of what it replies
/// to and quotes; the full tags are written on the next save.
fn legacy_inner(d: &DraftEntry) -> Inner {
    let mut context = Vec::new();
    let mut add = |id: &Option<String>, name: &str, marker: &[&str]| {
        if let Some(id) = id {
            let mut tag = vec![name.to_string(), id.clone()];
            tag.extend(marker.iter().map(|m| m.to_string()));
            context.push(tag);
        }
    };
    add(&d.quote, "q", &[]);
    add(&d.reply_to, "e", &["", "reply"]);
    Form {
        shape: if d.photo_post {
            Shape::Photo
        } else {
            Shape::Note
        },
        text: d.text.clone(),
        imetas: d.attachments.clone(),
        context,
        ..Form::default()
    }
    .inner()
}

fn session_ended() -> LoginError {
    LoginError::Resume("the session ended".into())
}

fn store_err(e: impl std::fmt::Display) -> LoginError {
    LoginError::Other(format!("drafts store: {e}"))
}

impl Core {
    /// Run `f` on the signed-in account's drafts, loading them first.
    fn with_drafts<R>(&self, f: impl FnOnce(&mut DraftStash) -> R) -> Option<R> {
        let me = self.active_pubkey_opt()?;
        let mut s = self.own_drafts.lock();
        s.load(me);
        Some(f(&mut s))
    }

    /// The drafts, newest first.
    pub fn draft_rows(&self) -> Vec<DraftRow> {
        self.with_drafts(|s| s.drafts.rows()).unwrap_or_default()
    }

    /// Drafts with changes no relay has yet. Signing out asks first.
    pub fn unsynced_drafts(&self) -> usize {
        self.with_drafts(|s| s.drafts.unsynced()).unwrap_or(0)
    }

    /// Drafts aren't reaching this computer's disk.
    pub fn drafts_unsaved(&self) -> bool {
        self.with_drafts(|s| s.unsaved).unwrap_or(true)
    }

    /// The relays that kept the last sync from finishing.
    pub fn drafts_unreached(&self) -> Vec<String> {
        match self.drafts_blocked() {
            Some(DraftsBlocked::Relays { urls, .. }) => urls,
            _ => Vec::new(),
        }
    }

    /// What kept the last sync from finishing.
    pub fn drafts_blocked(&self) -> Option<DraftsBlocked> {
        self.with_drafts(|s| s.blocked.clone()).flatten()
    }

    /// The private relay list, checked on the relays. One message.
    pub fn private_relay_list(
        self: &Arc<Self>,
    ) -> mpsc::UnboundedReceiver<std::result::Result<PrivateRelayList, String>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let session = self.with_drafts(|s| s.session);
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            // Not under `draft_sync`: a sync stuck on a dead private relay
            // is why someone would be looking.
            let res = async {
                let active = this.active().await.map_err(Stop::relays)?;
                let session = session.ok_or_else(|| Stop::signer(session_ended()))?;
                let (list, _, _) = this.private_list(&active, session).await?;
                Ok::<_, Stop>(list)
            }
            .await;
            let _ = tx.send(res.map_err(|stop| stop.error.to_string()));
        });
        rx
    }

    /// Replace the private relays in `seen` with `urls`, then sync. With
    /// none left, drafts go to the write relays: ask the user first.
    pub fn set_private_relays(
        self: &Arc<Self>,
        seen: PrivateRelayList,
        urls: Vec<String>,
    ) -> PublishRx {
        let core = Arc::clone(self);
        let session = self.with_drafts(|s| s.session);
        self.publish_task(move |active, _tx| {
            Box::pin(async move {
                let session = session.ok_or_else(session_ended)?;
                {
                    // No draft may be on its way to the old relays.
                    let _sync = core.draft_sync.lock().await;
                    core.save_private_relays(active, session, seen, urls)
                        .await
                        .map_err(|stop| stop.error)?;
                }
                core.drafts_changed();
                core.push_drafts();
                Ok(())
            })
        })
    }

    /// Caller holds `draft_sync`. Nothing changes here until a relay has
    /// the new list: it isn't queued, so a failed save stays failed.
    async fn save_private_relays(
        &self,
        active: &Active,
        session: u64,
        seen: PrivateRelayList,
        urls: Vec<String>,
    ) -> std::result::Result<(), Stop> {
        let refuse = |why: &str| Err(Stop::signer(LoginError::Other(why.into())));
        if seen.me != active.me {
            return Err(Stop::signer(session_ended()));
        }
        let (now, old, got) = self.private_list(active, session).await?;
        let general = Self::general_relays(active);
        if !absence_confirmed(got.answered, general.len()) {
            return refuse("too few of your relays answered to change the list safely");
        }
        if now.event != seen.event {
            return refuse("the list changed since it was loaded, so reload it first");
        }
        let added = urls.iter().filter(|url| !now.urls.contains(url));
        for url in added {
            if !active.pool.routable(&crate::outbox::relay_key(url)) {
                return refuse("Satori can't connect to that kind of relay address");
            }
        }
        let cipher = old.as_ref().map_or("", |ev| ev.content.trim());
        let plain = match cipher {
            "" => String::new(),
            cipher => active
                .signer
                .nip44_decrypt_self(&active.me, cipher)
                .await
                .map_err(Stop::signer)?,
        };
        let Some(plain) = edit_private_relays(&plain, &urls) else {
            return refuse("the private relay list is unreadable");
        };
        let content = active
            .signer
            .nip44_encrypt_self(&active.me, &plain)
            .await
            .map_err(Stop::signer)?;
        // Newer than the old one even if this clock is behind.
        let after = old.as_ref().map_or(0, |ev| ev.created_at.as_secs() + 1);
        let at = Timestamp::now().as_secs().max(after);
        let tags: Vec<Tag> = old.map(|ev| ev.tags.to_vec()).unwrap_or_default();
        let kind = Kind::Custom(nip37::RELAYS_KIND);
        let list = UnsignedEvent::new(active.me, Timestamp::from(at), kind, tags, content);
        let signed = active.sign_report(list).await.map_err(Stop::signer)?;
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        let to = Self::general_writes(active);
        if !active.pool.publish(&signed, &to).await.accepted() {
            return refuse("no relay accepted the new list");
        }
        let saved = active.pool.store.save(&signed).await;
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        let mut s = self.own_drafts.lock();
        s.relays = None;
        s.blocked = None;
        saved.map_err(|e| Stop::relays(store_err(e)))?;
        s.drafts.private = Some((signed.id.to_hex(), urls));
        Ok(())
    }

    /// Save a draft on this computer. `handle` is what the last save
    /// returned; keep the one this returns. Syncing is separate
    /// ([`Core::push_drafts`]). `None` when signed out.
    pub fn put_draft(self: &Arc<Self>, handle: Option<u64>, form: &Form) -> Option<u64> {
        let now = Timestamp::now().as_secs();
        let handle = self.with_drafts(|s| s.drafts.put(handle, form.inner(), now))?;
        self.drafts_changed();
        Some(handle)
    }

    /// Delete a draft, here and then on the relays.
    pub fn remove_draft(self: &Arc<Self>, handle: u64) {
        if self.with_drafts(|s| s.drafts.remove(handle)) == Some(true) {
            self.drafts_changed();
            self.push_drafts();
        }
    }

    /// Write the drafts now. The app calls this on its way out; saves
    /// otherwise write in the background.
    pub fn flush_drafts(&self) -> bool {
        // Held across the snapshot, so an older one never lands last.
        let _disk = self.draft_disk.lock();
        let (session, snapshot) = {
            let s = self.own_drafts.lock();
            let Some(path) = s.path.clone() else {
                return s.me.is_none();
            };
            (s.session, (path, s.drafts.clone()))
        };
        let saved = draft_box::save(&snapshot.0, &snapshot.1);
        if let Err(e) = &saved {
            eprintln!("[core] drafts: not saved ({})", e.kind());
        }
        let mut s = self.own_drafts.lock();
        if s.session == session {
            s.unsaved = saved.is_err();
        }
        saved.is_ok()
    }

    fn drafts_changed(self: &Arc<Self>) {
        let this = Arc::clone(self);
        self.rt.spawn_blocking(move || {
            this.flush_drafts();
            let _ = this.live.send(Live::Drafts);
        });
    }

    /// The tags a draft needs to say what it replies to and quotes: the
    /// publish builders' own, without the `p`s (those are mentions).
    pub fn draft_context(
        &self,
        reply: Option<&Event>,
        quote: Option<&Event>,
    ) -> (Shape, Vec<Vec<String>>) {
        let (shape, tags) = match reply {
            Some(r) if r.kind != Kind::TextNote => (
                Shape::Comment,
                crate::nip::comment::reply_tags(r, &CommentTarget::for_event(r)),
            ),
            _ => {
                let Some(me) = self.active_pubkey_opt() else {
                    return (Shape::Note, Vec::new());
                };
                let (_, tags) = Self::note_tags(
                    String::new(),
                    reply.cloned(),
                    Vec::new(),
                    quote.cloned(),
                    &[],
                    me,
                );
                (Shape::Note, tags)
            }
        };
        let tags = tags
            .iter()
            .map(|t| t.as_slice().to_vec())
            .filter(|t| t.first().map(String::as_str) != Some("p"))
            .collect();
        (shape, tags)
    }

    /// Find the post a draft replies to. `None` means it wasn't found, so
    /// the draft must not open as a top-level post.
    pub fn event_by_ref(self: &Arc<Self>, target: Ref) -> mpsc::UnboundedReceiver<Option<Event>> {
        match target {
            Ref::Event(id) => self.note_by_id(id),
            Ref::Address { kind, author, d } => {
                let (tx, rx) = mpsc::unbounded_channel();
                let mut found = self.event_by_address(kind, author, d);
                self.rt.spawn(async move {
                    let mut event = None;
                    while let Some(ev) = found.recv().await {
                        if let FeedEvent::One(ev, _) = ev {
                            event = ev;
                            break;
                        }
                    }
                    let _ = tx.send(event);
                });
                rx
            }
            Ref::Url(_) => {
                let (tx, rx) = mpsc::unbounded_channel();
                let _ = tx.send(None);
                rx
            }
        }
    }

    /// Publish what changed, in the background.
    pub fn push_drafts(self: &Arc<Self>) {
        self.push_drafts_after(0);
    }

    fn push_drafts_after(self: &Arc<Self>, tries: u32) {
        let Some(session) = self.with_drafts(|s| s.session) else {
            return;
        };
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let res = async {
                let active = this.active().await.map_err(Stop::relays)?;
                let _sync = this.draft_sync.lock().await;
                let unread = this.own_drafts.lock().unread;
                if unread {
                    this.sync_drafts_locked(&active, session).await
                } else {
                    this.publish_drafts_locked(&active, session).await
                }
            }
            .await;
            this.draft_sync_done(res, session, tries);
        });
    }

    /// Report a sync, and arm a retry if the relays were the problem. It
    /// replaces one still waiting, which may be many minutes off.
    fn draft_sync_done(
        self: &Arc<Self>,
        res: std::result::Result<(), Stop>,
        session: u64,
        tries: u32,
    ) {
        let current = {
            let mut s = self.own_drafts.lock();
            let current = s.session == session;
            if current {
                s.blocked = res.as_ref().err().and_then(|stop| stop.blocked.clone());
                let missing = s.unread;
                if let Some(DraftsBlocked::Relays { unread, .. }) = &mut s.blocked {
                    *unread = missing;
                }
            }
            current
        };
        let _ = self.live.send(Live::Drafts);
        let Err(stop) = res else {
            if current {
                // Nothing left for a waiting retry to do.
                *self.draft_retry.lock() += 1;
            }
            return;
        };
        crate::dlog!("drafts: not synced ({})", stop.error);
        if !stop.retry || !current {
            return;
        }
        let turn = {
            let mut newest = self.draft_retry.lock();
            *newest += 1;
            *newest
        };
        let secs = (RETRY_SECS << tries.min(8)).min(RETRY_MAX_SECS);
        let weak = Arc::downgrade(self);
        self.rt.spawn(async move {
            let end = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
            let mut pause = RETRY_SECS;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(pause)).await;
                pause = RETRY_POLL_SECS;
                let Some(core) = weak.upgrade() else {
                    return;
                };
                if core.own_drafts.lock().session != session || *core.draft_retry.lock() != turn {
                    return;
                }
                // A lost relay that's back is worth a try right away. One
                // that was connected and failed isn't: it waits its turn.
                let pool = core.active.lock().as_ref().map(|a| Arc::clone(&a.pool));
                let back = match pool {
                    Some(pool) => pool.away(&stop.away).await.len() < stop.away.len(),
                    None => false,
                };
                if back || tokio::time::Instant::now() >= end {
                    core.push_drafts_after(tries + 1);
                    return;
                }
            }
        });
    }

    /// Fetch, merge, then publish what changed. Never decrypts drafts.
    pub(super) async fn sync_drafts(self: &Arc<Self>, active: &Active) {
        let Some(session) = self.with_drafts(|s| s.session) else {
            return;
        };
        let res = {
            let _sync = self.draft_sync.lock().await;
            self.sync_drafts_locked(active, session).await
        };
        self.draft_sync_done(res, session, 0);
    }

    /// The Drafts page opened: sync, then decrypt what is still locked,
    /// newest first. `Live::Drafts` fires as results land; the channel
    /// closes when it's done.
    pub fn refresh_drafts(self: &Arc<Self>) -> mpsc::UnboundedReceiver<()> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let _done = tx;
            let Ok(active) = this.active().await else {
                return;
            };
            let Some(session) = this.with_drafts(|s| s.session) else {
                return;
            };
            // What's already here first: it needs no relay.
            this.unlock_drafts(&active, session).await;
            this.sync_drafts(&active).await;
            this.unlock_drafts(&active, session).await;
        });
        rx
    }

    async fn unlock_drafts(self: &Arc<Self>, active: &Active, session: u64) {
        let _sync = self.draft_sync.lock().await;
        let locked = self.own_drafts.lock().drafts.locked();
        // One bad wrap must not hide the rest, and a signer that isn't
        // answering must not be asked for every draft.
        let mut failures = 0;
        for (handle, wrap) in locked {
            let plain = active
                .signer
                .nip44_decrypt_self(&active.me, &wrap.cipher)
                .await;
            if self.check_draft_session(active, session).is_err() {
                return;
            }
            let opened = match plain {
                Ok(plain) => {
                    failures = 0;
                    nip37::open(&plain, wrap.kind, &active.me)
                }
                Err(e) => {
                    crate::dlog!("drafts: one didn't decrypt ({e})");
                    failures += 1;
                    if failures == 2 {
                        return;
                    }
                    None
                }
            };
            if let Some(opened) = opened {
                self.own_drafts
                    .lock()
                    .drafts
                    .unlock(handle, &wrap.event, opened);
                self.drafts_changed();
            }
        }
    }

    /// Still the session this work began under, for this account?
    fn check_draft_session(&self, active: &Active, session: u64) -> Result<()> {
        let same_account = self
            .active
            .lock()
            .as_ref()
            .is_some_and(|a| a.me == active.me);
        let s = self.own_drafts.lock();
        if same_account && s.session == session && s.me == Some(active.me) {
            Ok(())
        } else {
            Err(session_ended())
        }
    }

    /// Where the private relay list itself is kept. All of them: one that
    /// refuses writes may still hold something newer, and leaving it out
    /// would let fewer answers pass for most (#108).
    fn general_relays(active: &Active) -> Vec<String> {
        let general = crate::outbox_queue::normalized(&active.write_relays);
        if general.is_empty() {
            return crate::pool::indexers();
        }
        general
    }

    /// The same, without those that keep refusing writes.
    fn general_writes(active: &Active) -> Vec<String> {
        let general = crate::outbox_queue::targets(&active.write_relays);
        if general.is_empty() {
            return crate::pool::indexers();
        }
        general
    }

    /// The newest private relay list, its event and what the relays
    /// answered. `Err` means unknown: a list that can't be found for sure
    /// or decrypted is never read as "no private relays", or drafts would
    /// go to public ones.
    async fn private_list(
        &self,
        active: &Active,
        session: u64,
    ) -> std::result::Result<(PrivateRelayList, Option<Event>, crate::pool::Answers), Stop> {
        let general = Self::general_relays(active);
        let kind = Kind::Custom(nip37::RELAYS_KIND);
        let filter = Filter::new().kind(kind).author(active.me);
        let got = active
            .pool
            .fetch_answered(&general, filter, FETCH_BUDGET)
            .await;
        for ev in got.events.iter().filter(|ev| ev.kind == kind) {
            let saved = active.pool.store.save(ev).await;
            saved.map_err(|e| Stop::relays(store_err(e)))?;
        }
        let list = active
            .pool
            .store
            .latest_by_kind(active.me, kind)
            .await
            .map_err(|e| Stop::relays(store_err(e)))?;
        let (event, urls) = match &list {
            None if !absence_confirmed(got.answered, general.len()) => {
                let why = format!(
                    "only {} of {} relays answered for the private relay list",
                    got.answered,
                    general.len(),
                );
                return Err(Stop::unanswered(why, got));
            }
            None => (None, Vec::new()),
            Some(ev) => {
                let id = ev.id.to_hex();
                self.check_draft_session(active, session)
                    .map_err(Stop::signer)?;
                let known = self.own_drafts.lock().drafts.private.clone();
                let urls = match known {
                    Some((of, urls)) if of == id => urls,
                    _ => {
                        let plain = if ev.content.trim().is_empty() {
                            String::new()
                        } else {
                            active
                                .signer
                                .nip44_decrypt_self(&active.me, &ev.content)
                                .await
                                .map_err(Stop::signer)?
                        };
                        let urls = private_relays(&plain).ok_or_else(|| {
                            Stop::private_relays("the private relay list is unreadable")
                        })?;
                        self.check_draft_session(active, session)
                            .map_err(Stop::signer)?;
                        self.own_drafts.lock().drafts.private = Some((id.clone(), urls.clone()));
                        urls
                    }
                };
                (Some(id), urls)
            }
        };
        let seen = PrivateRelayList {
            me: active.me,
            event,
            urls,
        };
        Ok((seen, list, got))
    }

    /// Where drafts are kept, remembered for the session. `Err` means
    /// unknown (see [`Core::private_list`]).
    async fn draft_relays(
        &self,
        active: &Active,
        session: u64,
    ) -> std::result::Result<DraftRelays, Stop> {
        if let Some(relays) = self.own_drafts.lock().relays.clone() {
            return Ok(relays);
        }
        let mut general = Self::general_relays(active);
        let (list, _, _) = self.private_list(active, session).await?;
        let private = list.urls;
        let relays = if private.is_empty() {
            // Emptied, here or on another device: no more sign-ins there.
            self.with_session(active, |a| a.pool.set_private_relays(&[]))
                .map_err(Stop::signer)?;
            DraftRelays {
                home: general,
                write: Self::general_writes(active),
                also: Vec::new(),
            }
        } else {
            let mut home: Vec<String> = Vec::new();
            for url in &private {
                let url = crate::outbox::relay_key(url);
                if active.pool.routable(&url) && !home.contains(&url) {
                    home.push(url);
                }
            }
            if home.is_empty() {
                // Never fall back to public relays.
                return Err(Stop::private_relays(
                    "none of the private relays can be used",
                ));
            }
            general.retain(|url| !home.contains(url));
            // They may ask who we are, and only known ones are told.
            self.check_draft_session(active, session)
                .map_err(Stop::signer)?;
            self.with_session(active, |a| a.pool.set_private_relays(&home))
                .map_err(Stop::signer)?;
            DraftRelays {
                write: home.clone(),
                home,
                also: general,
            }
        };
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        self.own_drafts.lock().relays = Some(relays.clone());
        Ok(relays)
    }

    /// Ask both relay sets. Returns what they hold, and `Err` with the
    /// home relays' answers if too few came to rely on what's missing.
    async fn fetch_drafts(
        active: &Active,
        relays: &DraftRelays,
        filter: Filter,
    ) -> (Vec<Event>, std::result::Result<(), crate::pool::Answers>) {
        let pool = &active.pool;
        let (mut home, also) = futures_util::future::join(
            pool.fetch_answered(&relays.home, filter.clone(), HOME_BUDGET),
            pool.fetch_answered(&relays.also, filter, FETCH_BUDGET),
        )
        .await;
        let mut found = std::mem::take(&mut home.events);
        found.extend(also.events);
        let known = if absence_confirmed(home.answered, relays.home.len()) {
            Ok(())
        } else {
            Err(home)
        };
        (found, known)
    }

    /// Caller holds `draft_sync`.
    async fn sync_drafts_locked(
        self: &Arc<Self>,
        active: &Active,
        session: u64,
    ) -> std::result::Result<(), Stop> {
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        {
            let mut s = self.own_drafts.lock();
            // The list may have changed on another device.
            s.relays = None;
            s.unread = true;
        }
        let relays = self.draft_relays(active, session).await?;
        let filter = Filter::new().kind(WRAP).author(active.me);
        let (found, known) = Self::fetch_drafts(active, &relays, filter).await;
        let wraps = newest_wraps(found, &active.me);
        let ids = {
            self.check_draft_session(active, session)
                .map_err(Stop::signer)?;
            let mut s = self.own_drafts.lock();
            for (id, wrap) in &wraps {
                s.drafts.merge(id, wrap.clone());
            }
            s.unread = known.is_err();
            s.drafts.ids()
        };
        self.merge_draft_deletions(active, session, &relays, &ids)
            .await?;
        // Old drafts only once the synced ones are known, or one deleted
        // on another device would come back.
        let imported = if known.is_ok() {
            self.import_legacy(active, session, &wraps).await
        } else {
            Ok(())
        };
        self.drafts_changed();
        let published = self.publish_drafts_locked(active, session).await;
        imported.and(published)?;
        // Nothing to send isn't "in sync" when the read failed.
        known.map_err(|got| Stop::unanswered("too few relays answered to read drafts".into(), got))
    }

    /// NIP-09 deletes naming a draft's address. Dark Wisp sends one, and a
    /// relay may then refuse the blank wrap that follows it.
    async fn merge_draft_deletions(
        &self,
        active: &Active,
        session: u64,
        relays: &DraftRelays,
        ids: &[String],
    ) -> std::result::Result<(), Stop> {
        let prefix = format!("{}:{}:", nip37::KIND, active.me.to_hex());
        for chunk in ids.chunks(50) {
            let filter = Filter::new()
                .kind(Kind::EventDeletion)
                .author(active.me)
                .custom_tags(
                    SingleLetterTag::LOWERCASE_A,
                    chunk.iter().map(|id| format!("{prefix}{id}")),
                );
            let (found, _) = Self::fetch_drafts(active, relays, filter).await;
            self.check_draft_session(active, session)
                .map_err(Stop::signer)?;
            let mut s = self.own_drafts.lock();
            for ev in found {
                if ev.kind != Kind::EventDeletion || ev.pubkey != active.me {
                    continue;
                }
                for tag in ev.tags.iter() {
                    if let [name, address, ..] = tag.as_slice()
                        && name == "a"
                        && let Some(id) = address.strip_prefix(&prefix)
                    {
                        s.drafts.merge_deletion(id, ev.created_at.as_secs());
                    }
                }
            }
        }
        Ok(())
    }

    /// Import the old NIP-78 list's entries not imported before (0.14 on
    /// another device may still add some).
    async fn import_legacy(
        &self,
        active: &Active,
        session: u64,
        wraps: &HashMap<String, Wrap>,
    ) -> std::result::Result<(), Stop> {
        let me = active.me;
        // Where 0.14 wrote it, whatever the private list says.
        let relays = crate::outbox_queue::targets(&active.write_relays);
        let filter = Filter::new().kind(LEGACY).author(me).identifier(LEGACY_D);
        let got = active
            .pool
            .fetch_answered(&relays, filter, FETCH_BUDGET)
            .await;
        for ev in got.events.iter().filter(|ev| ev.kind == LEGACY) {
            let saved = active.pool.store.save(ev).await;
            saved.map_err(|e| Stop::relays(store_err(e)))?;
        }
        // Not found is fine: nothing is concluded from it, and the next
        // sync looks again.
        let Some(list) = active
            .pool
            .store
            .latest_by_kind_d(me, LEGACY, LEGACY_D)
            .await
            .map_err(|e| Stop::relays(store_err(e)))?
        else {
            return Ok(());
        };
        let id = list.id.to_hex();
        if self.own_drafts.lock().drafts.legacy.as_ref() == Some(&id) {
            return Ok(());
        }
        let entries: Vec<DraftEntry> = if list.content.is_empty() {
            Vec::new()
        } else {
            let plain = active
                .signer
                .nip44_decrypt_self(&me, &list.content)
                .await
                .map_err(Stop::signer)?;
            serde_json::from_str(&plain).map_err(|e| {
                Stop::other(format!("old drafts unreadable (column {})", e.column()))
            })?
        };
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        let mut s = self.own_drafts.lock();
        let have = s.drafts.ids();
        for d in &entries {
            // Itself imported from a wrap that still exists.
            if let Some(id) = &d.id
                && (wraps.contains_key(id) || have.contains(id))
            {
                continue;
            }
            let Ok(json) = serde_json::to_string(d) else {
                continue;
            };
            // An event id is a hash every device agrees on.
            let mut hashed = UnsignedEvent::new(me, Timestamp::from(d.at), LEGACY, [], json);
            hashed.ensure_id();
            if let Some(key) = hashed.id {
                s.drafts.import(&key.to_hex(), legacy_inner(d), d.at);
            }
        }
        s.drafts.legacy = Some(id);
        Ok(())
    }

    /// Caller holds `draft_sync`. One draft's relay trouble doesn't hold
    /// up the rest; a signer that fails stops the run.
    async fn publish_drafts_locked(
        self: &Arc<Self>,
        active: &Active,
        session: u64,
    ) -> std::result::Result<(), Stop> {
        let mut done = std::collections::BTreeSet::new();
        let mut first = Ok(());
        loop {
            self.check_draft_session(active, session)
                .map_err(Stop::signer)?;
            let job = self.own_drafts.lock().drafts.next_job(&done);
            let Some(job) = job else {
                return first;
            };
            done.insert(job.id.clone());
            if let Err(stop) = self.publish_draft(active, session, job).await {
                if !stop.retry {
                    return Err(stop);
                }
                if first.is_ok() {
                    first = Err(stop);
                }
            }
        }
    }

    async fn publish_draft(
        self: &Arc<Self>,
        active: &Active,
        session: u64,
        mut job: Job,
    ) -> std::result::Result<(), Stop> {
        let me = active.me;
        let relays = self.draft_relays(active, session).await?;
        if job.check {
            // Another device may have saved since. Two devices publishing
            // in the same moment can still cross: relays keep the newer
            // wrap, and nothing in the protocol prevents it.
            let filter = Filter::new().kind(WRAP).author(me).identifier(&job.id);
            let (found, known) = Self::fetch_drafts(active, &relays, filter).await;
            self.check_draft_session(active, session)
                .map_err(Stop::signer)?;
            let mut s = self.own_drafts.lock();
            for (id, wrap) in newest_wraps(found, &me) {
                s.drafts.merge(&id, wrap);
            }
            if let Err(got) = known {
                let why = "too few relays answered to replace a draft safely";
                return Err(Stop::unanswered(why.into(), got));
            }
            match s.drafts.job(&job.id) {
                Some(now) => job = now,
                None => return Ok(()),
            }
        }
        // A first try adds to `pending`, which turns `check` on: the retry
        // is still the same change.
        let mut signed_for = job.clone();
        signed_for.check = true;
        let reuse = {
            let s = self.own_drafts.lock();
            let signed = s.signed.as_ref().filter(|(of, _)| *of == signed_for);
            signed.map(|(_, ev)| ev.clone())
        };
        let signed = match reuse {
            Some(ev) => ev,
            None => {
                let at = Timestamp::now().as_secs().max(job.after + 1);
                let content = match &job.inner {
                    None => String::new(),
                    Some(inner) => {
                        let plain = inner.plaintext(me, at).unwrap_or_default();
                        if plain.is_empty() || plain.len() > MAX_PLAINTEXT {
                            // It can't be a wrap. It stays unsynced here.
                            crate::dlog!("drafts: one can't sync ({} bytes)", plain.len());
                            return Ok(());
                        }
                        active
                            .signer
                            .nip44_encrypt_self(&me, &plain)
                            .await
                            .map_err(Stop::signer)?
                    }
                };
                let tags = [
                    Tag::custom("d", [job.id.clone()]),
                    Tag::custom("k", [job.kind.to_string()]),
                ];
                active
                    .sign_report(UnsignedEvent::new(
                        me,
                        Timestamp::from(at),
                        WRAP,
                        tags,
                        content,
                    ))
                    .await
                    .map_err(Stop::signer)?
            }
        };
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        let event = signed.id.to_hex();
        {
            let mut s = self.own_drafts.lock();
            if !s.drafts.begin(&job, &event) {
                // Edited meanwhile: whoever edited it pushes again.
                return Ok(());
            }
            s.signed = Some((signed_for, signed.clone()));
        }
        // On disk before it's sent, or after a crash our own wrap would
        // look like another device's.
        let this = Arc::clone(self);
        let saved = tokio::task::spawn_blocking(move || this.flush_drafts()).await;
        if !matches!(saved, Ok(true)) {
            return Err(Stop::other("drafts can't be saved on this computer"));
        }
        // In the pool first, or the publish would remove them afterwards
        // and nothing would notice a lost one coming back.
        active.pool.away(&relays.write).await;
        let report = active.pool.publish(&signed, &relays.write).await;
        self.check_draft_session(active, session)
            .map_err(Stop::signer)?;
        if !report.accepted() {
            let why = format!(
                "no relay accepted the draft ({} tried)",
                report.failed.len()
            );
            let away = active.pool.away(&relays.write).await;
            return Err(Stop::relays(LoginError::Other(why)).at(relays.write, away));
        }
        {
            let mut s = self.own_drafts.lock();
            s.drafts.finish(&job, &event, signed.created_at.as_secs());
            s.signed = None;
        }
        self.drafts_changed();
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::nip::nip37::Opened;
    use crate::test_relay::{MockRelay, Mode, offline_addr, pool_with_mock};

    /// A signed-in Core on a mock relay: every read and publish stays on
    /// loopback.
    pub(in crate::manager) fn signed_in(pool: Pool, url: &str, keys: &Keys) -> (Arc<Core>, Active) {
        let core = Arc::new(Core::new());
        let pool = Arc::new(pool);
        let me = keys.public_key();
        let active = Active {
            session: Session {
                pubkey: me.to_string(),
                mode: SessionMode::Local,
            },
            signer: Signer::Local(keys.clone()),
            signer_health: Arc::clone(&core.signer_health),
            profiles: crate::profiles::ProfileService::new(Arc::clone(&pool)),
            pool,
            undo: crate::undo::UndoWindow::default(),
            write_relays: vec![url.to_string()],
            read_relays: vec![url.to_string()],
            follows: Vec::new(),
            follows_hex: Arc::new(Vec::new()),
            me,
        };
        *core.active.lock() = Some(active.clone());
        (core, active)
    }

    /// Core owns a runtime, which must not drop in async context.
    pub(in crate::manager) async fn finish(core: Arc<Core>, active: Active) {
        let path = draft_box::path(&active.me.to_hex());
        tokio::task::spawn_blocking(move || {
            core.flush_drafts();
            drop(core);
            let _ = std::fs::remove_file(path);
        })
        .await
        .unwrap();
    }

    async fn encrypted(active: &Active, kind: Kind, d: &str, at: u64, plain: &str) -> Event {
        let signer = &active.signer;
        let content = match plain {
            "" => String::new(),
            plain => signer.nip44_encrypt_self(&active.me, plain).await.unwrap(),
        };
        let tags = [Tag::custom("d", [d]), Tag::custom("k", ["1"])];
        let unsigned = UnsignedEvent::new(active.me, Timestamp::from(at), kind, tags, content);
        signer.sign_event(unsigned).await.unwrap()
    }

    fn form(text: &str) -> Form {
        Form {
            text: text.into(),
            ..Form::default()
        }
    }

    fn texts(core: &Core) -> Vec<String> {
        let mut out: Vec<String> = core
            .draft_rows()
            .into_iter()
            .map(|r| r.inner.map_or("locked".into(), |i| i.content))
            .collect();
        out.sort();
        out
    }

    async fn unlock(core: &Arc<Core>, active: &Active) {
        let session = core.with_drafts(|s| s.session).unwrap();
        core.unlock_drafts(active, session).await;
    }

    fn now() -> u64 {
        Timestamp::now().as_secs()
    }

    #[tokio::test]
    async fn a_draft_syncs_updates_and_deletes_in_place() {
        let (_guard, mock, pool, url) = pool_with_mock("draft-cycle").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let handle = core.put_draft(None, &form("one")).unwrap();
        assert_eq!(core.unsynced_drafts(), 1);
        core.sync_drafts(&active).await;
        assert_eq!(core.unsynced_drafts(), 0);
        assert_eq!(core.put_draft(Some(handle), &form("two")), Some(handle));
        core.sync_drafts(&active).await;
        // Nothing changed: nothing is signed or sent.
        core.sync_drafts(&active).await;
        let wraps = mock.stored(WRAP);
        assert_eq!(wraps.len(), 2);
        assert_eq!(nip78::d_tag(&wraps[0]), nip78::d_tag(&wraps[1]));
        assert!(wraps[0].created_at < wraps[1].created_at);
        assert!(!wraps[1].tags.iter().any(|t| t.kind() == "expiration"));
        let plain = active
            .signer
            .nip44_decrypt_self(&active.me, &wraps[1].content)
            .await
            .unwrap();
        assert_eq!(
            nip37::open(&plain, None, &active.me),
            Some(Opened::Draft(form("two").inner()))
        );
        core.with_drafts(|s| s.drafts.remove(handle));
        core.sync_drafts(&active).await;
        assert!(mock.stored(WRAP)[2].content.is_empty());
        assert!(texts(&core).is_empty() && core.unsynced_drafts() == 0);
        finish(core, active).await;
    }

    #[tokio::test]
    async fn edits_on_two_devices_are_both_kept() {
        let (_guard, mock, pool, url) = pool_with_mock("draft-conflict").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let handle = core.put_draft(None, &form("one")).unwrap();
        core.sync_drafts(&active).await;
        let d = nip78::d_tag(&mock.stored(WRAP)[0]).unwrap();
        let theirs = form("theirs").inner();
        let plain = theirs.plaintext(active.me, now()).unwrap();
        let other = encrypted(&active, WRAP, &d, now() + 30, &plain).await;
        mock.publish(&other);
        core.put_draft(Some(handle), &form("mine")).unwrap();
        core.sync_drafts(&active).await;
        unlock(&core, &active).await;
        assert_eq!(texts(&core), ["mine", "theirs"]);
        assert_eq!(core.unsynced_drafts(), 0);
        // Ours went out under an id of its own, not over theirs.
        for wrap in mock.stored(WRAP) {
            assert!(wrap.created_at <= other.created_at || nip78::d_tag(&wrap) != Some(d.clone()));
        }
        finish(core, active).await;
    }

    #[tokio::test]
    async fn dark_wisp_deletes_are_understood() {
        let (_guard, mock, pool, url) = pool_with_mock("draft-wisp").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let at = now() - 100;
        let plain = form("hi").inner().plaintext(active.me, at).unwrap();
        for d in ["a", "b"] {
            mock.publish(&encrypted(&active, WRAP, d, at, &plain).await);
        }
        core.sync_drafts(&active).await;
        // The type shows before anything is decrypted.
        assert!(core.draft_rows().iter().all(|r| r.kind == Some(1)));
        assert_eq!(texts(&core), ["locked", "locked"]);
        unlock(&core, &active).await;
        assert_eq!(texts(&core), ["hi", "hi"]);
        // One goes by NIP-09, the other by an encrypted empty string.
        let address = format!("31234:{}:a", active.me);
        let deletion = UnsignedEvent::new(
            active.me,
            Timestamp::from(at + 1),
            Kind::EventDeletion,
            [Tag::custom("a", [address])],
            "",
        );
        mock.publish(&active.signer.sign_event(deletion).await.unwrap());
        let Signer::Local(keys) = &active.signer else {
            unreachable!()
        };
        let empty = nostr::nips::nip44::encrypt(
            keys.secret_key(),
            &active.me,
            "",
            nostr::nips::nip44::Version::V2,
        );
        core.sync_drafts(&active).await;
        assert_eq!(texts(&core), ["hi"]);
        // Some nip44 libraries refuse to encrypt nothing.
        if let Ok(content) = empty {
            let tags = [Tag::custom("d", ["b"]), Tag::custom("k", ["1"])];
            let blank = UnsignedEvent::new(active.me, Timestamp::from(at + 2), WRAP, tags, content);
            mock.publish(&active.signer.sign_event(blank).await.unwrap());
            core.sync_drafts(&active).await;
            unlock(&core, &active).await;
            assert!(texts(&core).is_empty());
        }
        finish(core, active).await;
    }

    #[tokio::test]
    async fn private_relays_get_the_drafts_and_public_ones_do_not() {
        let (_guard, public, pool, url) = pool_with_mock("draft-private").await;
        let private = MockRelay::spawn().await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let kind = Kind::Custom(nip37::RELAYS_KIND);
        let list = serde_json::json!([["relay", private.url()]]).to_string();
        public.publish(&encrypted(&active, kind, "", now(), &list).await);
        // Dark Wisp leaves its drafts on the write relays: still read.
        let plain = form("wisp").inner().plaintext(active.me, 7).unwrap();
        public.publish(&encrypted(&active, WRAP, "w", now() - 9, &plain).await);

        core.put_draft(None, &form("mine")).unwrap();
        core.sync_drafts(&active).await;
        unlock(&core, &active).await;
        assert_eq!(texts(&core), ["mine", "wisp"]);
        assert_eq!(core.unsynced_drafts(), 0);
        assert_eq!(private.stored(WRAP).len(), 1);
        assert_eq!(public.stored(WRAP).len(), 1);
        finish(core, active).await;
    }

    /// D132: a private relay that's gone is named, and can be removed
    /// without touching the list's other entries. A stale list, another
    /// account's or an address we can't dial changes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_private_relay_can_be_removed() {
        let (_guard, public, pool, url) = pool_with_mock("draft-private-edit").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let kind = Kind::Custom(nip37::RELAYS_KIND);
        let dead = "ws://127.0.0.1:1".to_string();
        let plain = serde_json::json!([["relay", dead], ["other", "kept"]]).to_string();
        let at = now() + 60;
        public.publish(&encrypted(&active, kind, "", at, &plain).await);
        core.put_draft(None, &form("mine")).unwrap();
        core.sync_drafts(&active).await;
        assert_eq!(core.unsynced_drafts(), 1);
        assert_eq!(core.drafts_unreached(), std::slice::from_ref(&dead));
        assert!(public.stored(WRAP).is_empty());

        let seen = core.private_relay_list().recv().await.unwrap().unwrap();
        assert_eq!(seen.urls, std::slice::from_ref(&dead));
        let session = core.with_drafts(|s| s.session).unwrap();
        let mut stale = seen.clone();
        stale.event = None;
        let mut other = seen.clone();
        other.me = Keys::generate().public_key();
        let lan = vec!["ws://192.168.1.5".to_string()];
        for (seen, urls) in [(stale, vec![]), (other, vec![]), (seen.clone(), lan)] {
            let res = core.save_private_relays(&active, session, seen, urls);
            assert!(res.await.is_err());
        }
        assert_eq!(public.stored(kind).len(), 1);

        let res = core.save_private_relays(&active, session, seen, Vec::new());
        assert!(res.await.is_ok());
        let lists = public.stored(kind);
        let new = lists.iter().max_by_key(|ev| ev.created_at).unwrap();
        assert!(new.created_at.as_secs() > at);
        let plain = active.signer.nip44_decrypt_self(&active.me, &new.content);
        assert_eq!(plain.await.unwrap(), r#"[["other","kept"]]"#);
        core.sync_drafts(&active).await;
        assert_eq!(core.unsynced_drafts(), 0);
        assert!(core.drafts_unreached().is_empty());
        assert_eq!(public.stored(WRAP).len(), 1);
        finish(core, active).await;
    }

    /// D134: a relay list changed elsewhere isn't replaced unseen, and a
    /// backup holds the newest lists even if the relay sends old ones too.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_newest_relay_list_is_checked_and_backed_up() {
        let (_guard, mock, pool, url) = pool_with_mock("relay-list-newest").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let must = std::slice::from_ref(&url);
        let none = (Vec::new(), Vec::new());
        let dead = ["ws://127.0.0.1:1".to_string()];
        let res = core.check_relay_list(&active, none.clone(), &dead, &[]);
        assert!(res.await.is_err(), "nothing answered");
        let res = core.check_relay_list(&active, none.clone(), must, &dead);
        assert_eq!(res.await.unwrap(), 0);

        let at = now() + 60;
        for (at, relay) in [
            (at, "wss://new.example/AbC"),
            (at - 99, "wss://old.example"),
        ] {
            // With the mock, or taking up the list would drop it.
            let tags = [relay, url.as_str()].map(|url| Tag::custom("r", [url]));
            let list =
                UnsignedEvent::new(active.me, Timestamp::from(at), Kind::RelayList, tags, "");
            mock.publish(&active.signer.sign_event(list).await.unwrap());
        }
        let res = core.check_relay_list(&active, none, must, &[]);
        assert!(res.await.is_err(), "the newer list wasn't noticed");
        let seen = core.current_relays();
        assert_eq!(seen.0.len(), 2);
        assert!(seen.0.contains(&"wss://new.example/AbC".to_string()));
        let res = core.check_relay_list(&active, seen, must, &[]);
        assert_eq!(res.await.unwrap(), at + 1);

        let Some(FeedEvent::BackupJson(json)) = core.export_lists().recv().await else {
            panic!("no backup");
        };
        let lists: Vec<Event> = serde_json::from_str(&json).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].created_at.as_secs(), at);
        finish(core, active).await;
    }

    /// A private relay list that can't be read is unknown, not empty.
    #[tokio::test]
    async fn an_unreadable_relay_list_publishes_nothing() {
        let (_guard, mock, pool, url) = pool_with_mock("draft-locked-relays").await;
        let keys = Keys::generate();
        let (core, active) = signed_in(pool, &url, &keys);
        for content in ["not a nip44 payload", ""] {
            let at = Timestamp::from(now() + u64::from(content.is_empty()));
            let kind = Kind::Custom(nip37::RELAYS_KIND);
            let list = UnsignedEvent::new(active.me, at, kind, [], content);
            mock.publish(&keys.sign_event(list).unwrap());
            core.put_draft(None, &form("mine")).unwrap();
            core.sync_drafts(&active).await;
            if !content.is_empty() {
                assert!(mock.stored(WRAP).is_empty());
                assert_eq!(core.unsynced_drafts(), 1);
            }
        }
        // A blank list names none: the write relays it is.
        assert_eq!(core.unsynced_drafts(), 0);
        finish(core, active).await;
    }

    /// No relay reachable: the draft is on disk, waiting, and signing out
    /// leaves it there.
    #[tokio::test]
    async fn offline_drafts_wait_on_disk_through_sign_out() {
        let (_guard, _mock, pool, _url) = pool_with_mock("draft-offline").await;
        let (core, active) = signed_in(pool, "ws://127.0.0.1:1", &Keys::generate());
        core.put_draft(None, &form("kept")).unwrap();
        core.sync_drafts(&active).await;
        assert_eq!(core.unsynced_drafts(), 1);
        core.teardown_session();
        assert!(core.draft_rows().is_empty());
        let other = draft_box::load(&draft_box::path(&active.me.to_hex())).unwrap();
        assert_eq!(other.unsynced(), 1);
        *core.active.lock() = Some(active.clone());
        assert_eq!(texts(&core), ["kept"]);
        finish(core, active).await;
    }

    /// D130: slow startup work from the last account (its signer took a
    /// while) must not fill the next account's lists. Satori publishes
    /// what's in them.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_last_accounts_lists_stay_out_of_the_next_one() {
        let (_guard, _mock, pool, url) =
            crate::test_relay::pool_with_mock("lists-account-switch").await;
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (core, active) = signed_in(pool, &url, &alice);
        let target = Keys::generate().public_key();
        let mutes = UnsignedEvent::new(
            active.me,
            Timestamp::now(),
            Kind::Custom(10000),
            [Tag::public_key(target)],
            "",
        );
        let mutes = active.signer.sign_event(mutes).await.unwrap();
        active.pool.store.save(&mutes).await.unwrap();

        let mut next = active.clone();
        next.me = bob.public_key();
        next.signer = Signer::Local(bob);
        *core.active.lock() = Some(next);
        core.load_private_lists(&active).await;
        assert!(core.mutes().is_empty(), "the last account's mutes leaked");
        assert!(
            core.with_session(&active, |a| a.set_follows(vec![target]))
                .is_err()
        );
        assert!(core.follows().is_empty());

        *core.active.lock() = Some(active.clone());
        core.load_private_lists(&active).await;
        assert_eq!(core.mutes(), [target]);
        crate::filter::clear();
        finish(core, active).await;
    }

    #[tokio::test]
    async fn the_old_list_is_imported_once_and_left_alone() {
        let (_guard, mock, pool, url) = pool_with_mock("draft-import").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let entry = |text: &str, id: Option<&str>| DraftEntry {
            text: text.into(),
            reply_to: None,
            quote: None,
            id: id.map(String::from),
            attachments: Vec::new(),
            photo_post: false,
            at: 7,
        };
        let entries = [
            entry("slot", None),
            entry("kept", Some("kept-7-0")),
            // Came from a wrap that still exists: not a second draft.
            entry("wrapped", Some("w")),
        ];
        let json = serde_json::to_string(&entries).unwrap();
        mock.publish(&encrypted(&active, LEGACY, LEGACY_D, now(), &json).await);
        let plain = form("wrapped").inner().plaintext(active.me, 7).unwrap();
        mock.publish(&encrypted(&active, WRAP, "w", 7, &plain).await);

        core.sync_drafts(&active).await;
        unlock(&core, &active).await;
        assert_eq!(texts(&core), ["kept", "slot", "wrapped"]);
        assert_eq!(core.unsynced_drafts(), 0);
        for row in core.draft_rows() {
            core.with_drafts(|s| s.drafts.remove(row.handle));
        }
        core.sync_drafts(&active).await;
        // Even when the list is read again, as on another device.
        core.with_drafts(|s| s.drafts.legacy = None);
        core.sync_drafts(&active).await;
        assert!(texts(&core).is_empty());
        let fresh = core.with_drafts(|s| std::mem::take(&mut s.drafts));
        assert!(fresh.is_some());
        core.sync_drafts(&active).await;
        assert!(texts(&core).is_empty(), "{:?}", texts(&core));
        assert_eq!(mock.stored(LEGACY).len(), 1);
        finish(core, active).await;
    }

    #[test]
    fn old_replies_keep_their_context() {
        let id = "aa".repeat(32);
        let inner = legacy_inner(&DraftEntry {
            text: "x".into(),
            reply_to: Some(id.clone()),
            quote: Some(id.clone()),
            id: None,
            attachments: Vec::new(),
            photo_post: false,
            at: 7,
        });
        let form = inner.form().unwrap();
        assert_eq!(form.text, "x");
        assert_eq!(form.reply(), Ref::from_tag('e', &id));
        assert_eq!(form.quote(), EventId::from_hex(&id).ok());
    }

    /// Wait for `done`, or fail after `secs`.
    async fn within(secs: u64, what: &str, done: impl Fn() -> bool) {
        for _ in 0..secs * 10 {
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("{what}: not within {secs} s");
    }

    async fn list_private(active: &Active, on: &MockRelay, urls: &[&str]) {
        let tags: Vec<_> = urls.iter().map(|url| ["relay", url]).collect();
        let plain = serde_json::json!(tags).to_string();
        let kind = Kind::Custom(nip37::RELAYS_KIND);
        on.publish(&encrypted(active, kind, "", now(), &plain).await);
    }

    /// #108: relays that stopped taking writes still count when asking
    /// for the private relay list. Leaving them out made one answer of
    /// three a majority, and a private draft went to a public relay.
    #[tokio::test(flavor = "multi_thread")]
    async fn write_dead_relays_still_count_towards_most() {
        let (_guard, mock, pool, url) = pool_with_mock("draft-write-dead").await;
        let (core, mut active) = signed_in(pool, &url, &Keys::generate());
        for _ in 0..2 {
            let dead = format!("ws://{}", offline_addr().await);
            for _ in 0..3 {
                crate::relay_latency::record_write_result(&dead, false);
            }
            assert!(crate::relay_latency::is_write_dead(&dead));
            active.write_relays.push(dead);
        }
        *core.active.lock() = Some(active.clone());
        core.put_draft(None, &form("mine")).unwrap();
        core.sync_drafts(&active).await;
        assert!(mock.stored(WRAP).is_empty(), "sent without knowing");
        assert_eq!(core.unsynced_drafts(), 1);
        assert_eq!(core.drafts_unreached(), active.write_relays[1..]);
        finish(core, active).await;
    }

    /// #108: with nothing of our own to send, a failed read still says
    /// so. The page used to look empty, as if there were no drafts. When
    /// the relay is back, its drafts arrive without anyone asking.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_read_is_reported_and_read_again() {
        let (_guard, public, pool, url) = pool_with_mock("draft-unread").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let addr = offline_addr().await;
        let private = format!("ws://{addr}");
        list_private(&active, &public, &[&private]).await;
        core.sync_drafts(&active).await;
        assert_eq!(core.drafts_unreached(), std::slice::from_ref(&private));

        let back = MockRelay::spawn_at(addr).await;
        let plain = form("theirs").inner().plaintext(active.me, 7).unwrap();
        back.publish(&encrypted(&active, WRAP, "t", now(), &plain).await);
        within(60, "read again", || core.draft_rows().len() == 1).await;
        within(5, "message gone", || core.drafts_unreached().is_empty()).await;
        finish(core, active).await;
    }

    /// #108: after many failures the next try can be 15 minutes off. A
    /// relay that comes back brings it forward.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_coming_back_ends_a_long_wait() {
        let (_guard, public, pool, url) = pool_with_mock("draft-back").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let addr = offline_addr().await;
        list_private(&active, &public, &[&format!("ws://{addr}")]).await;
        core.put_draft(None, &form("mine")).unwrap();
        core.push_drafts_after(10);
        within(20, "failed", || !core.drafts_unreached().is_empty()).await;
        let back = MockRelay::spawn_at(addr).await;
        within(60, "synced", || core.unsynced_drafts() == 0).await;
        // The SDK holds the first try for the relay. If it lands before the
        // retry looks, the retry replaces it: still one draft.
        let wraps = back.stored(WRAP);
        let d = nip78::d_tag(&wraps[0]);
        assert!(wraps.iter().all(|ev| nip78::d_tag(ev) == d));
        assert_eq!(texts(&core), ["mine"]);
        assert!(public.stored(WRAP).is_empty());
        finish(core, active).await;
    }

    /// #108: each way a relay can fail to answer, in lists of one to
    /// four. Most must answer, so one lost relay blocks a list of two
    /// and not a list of three.
    #[tokio::test(flavor = "multi_thread")]
    async fn most_relays_must_answer_whatever_the_failure() {
        let (_guard, good, pool, _url) = pool_with_mock("draft-most").await;
        let (more, last) = (MockRelay::spawn().await, MockRelay::spawn().await);
        let (silent, closes) = (MockRelay::spawn().await, MockRelay::spawn().await);
        silent.set_mode(Mode::Silent);
        closes.set_mode(Mode::Closes);
        let gated = MockRelay::spawn_auth_gated().await;
        // Takes the connection and never finishes the handshake.
        let stuck = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stuck = format!("ws://{}", stuck.local_addr().unwrap());
        let offline = format!("ws://{}", offline_addr().await);
        let (core, active) = signed_in(pool, &good.url(), &Keys::generate());
        let bad = [silent.url(), closes.url(), gated.url(), stuck, offline];
        let good = [good.url(), more.url(), last.url()];
        for url in bad.iter().chain(&good) {
            crate::net_guard::allow_direct_url(url);
        }
        let ask = |home: Vec<String>, enough: bool| {
            let active = &active;
            async move {
                let relays = DraftRelays {
                    write: home.clone(),
                    home,
                    also: vec![],
                };
                let filter = Filter::new().kind(WRAP).author(active.me);
                let (_, known) = Core::fetch_drafts(active, &relays, filter).await;
                assert_eq!(known.is_ok(), enough, "{relays:?}");
            }
        };
        let mut asks = Vec::new();
        for url in &bad {
            for n in 0..=3 {
                let mut home = good[..n].to_vec();
                home.push(url.clone());
                asks.push(ask(home, n >= 2));
            }
        }
        asks.push(ask([&good[..2], &bad[..2]].concat(), false));
        asks.push(ask(good[..1].to_vec(), true));
        futures_util::future::join_all(asks).await;
        finish(core, active).await;
    }

    /// A private relay that asks us to sign in gets the drafts, and one
    /// that refuses them is named.
    #[tokio::test(flavor = "multi_thread")]
    async fn sign_in_and_refusals_at_private_relays() {
        let (_guard, public, pool, url) = pool_with_mock("draft-auth").await;
        let gated = MockRelay::spawn_auth_gated().await;
        crate::net_guard::allow_direct_url(&gated.url());
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        active.pool.set_identity(active.signer.clone());
        list_private(&active, &public, &[&gated.url()]).await;
        let handle = core.put_draft(None, &form("one")).unwrap();
        core.sync_drafts(&active).await;
        assert_eq!(gated.stored(WRAP).len(), 1);
        assert_eq!(core.unsynced_drafts(), 0);

        gated.set_mode(Mode::ReadOnly);
        core.put_draft(Some(handle), &form("two")).unwrap();
        core.sync_drafts(&active).await;
        assert_eq!(core.unsynced_drafts(), 1);
        assert_eq!(core.drafts_unreached(), [gated.url()]);
        gated.set_mode(Mode::Normal);
        within(20, "synced", || core.unsynced_drafts() == 0).await;
        assert!(public.stored(WRAP).is_empty());
        finish(core, active).await;
    }

    /// A list we can't use says so, and nothing goes to a public relay.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unusable_private_list_is_reported() {
        let (_guard, public, pool, url) = pool_with_mock("draft-bad-list").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        core.put_draft(None, &form("mine")).unwrap();
        let kind = Kind::Custom(nip37::RELAYS_KIND);
        for (at, plain) in [
            (now(), r#"[["relay","ws://192.168.1.5"]]"#),
            (now() + 9, "{}"),
        ] {
            public.publish(&encrypted(&active, kind, "", at, plain).await);
            core.sync_drafts(&active).await;
            assert_eq!(core.drafts_blocked(), Some(DraftsBlocked::PrivateRelays));
        }
        assert_eq!(core.unsynced_drafts(), 1);
        assert!(public.stored(WRAP).is_empty());
        finish(core, active).await;
    }

    #[test]
    fn absence_needs_most_relays() {
        assert!(!absence_confirmed(0, 0));
        assert!(!absence_confirmed(0, 1));
        assert!(!absence_confirmed(1, 2));
        assert!(absence_confirmed(1, 1));
        assert!(absence_confirmed(2, 3));
    }
}
