//! The optimistic engagement engine: like/repost/bookmark/zap mirrors and
//! their publish pumps, extracted (#31) from the triplication across
//! feed.rs, thread.rs and notifications.rs (thread was the template; feed
//! added touch() and the Bookmarks row-drop; drift was already visible).
//!
//! The state lives as ONE field ([`Engagement`]) on each host view; the
//! behavior comes from this module's generic functions, driven by the
//! [`Host`] trait. The discipline is §1.2's: mutate the mirror first (the
//! glyph flips vermilion now), reconcile against core's publish events
//! later; core enforces the money rules (one zap per note, §1.2).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{Context, Entity, EventEmitter};
use nostr::prelude::*;
use satori_core::manager::{Core, PublishEvent, reaction_content};
use satori_core::wallet::{Status, WalletEvent};

use super::nav::Nav;
use crate::prefs;

/// The five mirrors + wallet readiness — the glyphs' render state. Every
/// host view holds one; `Engagement::new` seeds it from core's persisted
/// sets at construction.
#[derive(Clone)]
pub struct Engagement {
    pub liked: HashSet<EventId>,
    pub reposted: HashSet<EventId>,
    pub bookmarked: HashSet<EventId>,
    pub zapped: HashSet<EventId>,
    /// Session zap-in-flight set; the wallet broadcast clears it.
    pub zap_pending: HashSet<EventId>,
    /// Whether the NWC wallet answers (the dim-bolt affordance).
    pub wallet_ready: bool,
    /// Which reactions you sent, by post (`+` for a like), so the button
    /// shows yours and the popup marks them (D151).
    pub reactions: HashMap<EventId, Vec<String>>,
}

impl Engagement {
    pub fn new(core: &Arc<Core>) -> Self {
        Self {
            liked: core.liked_set(),
            bookmarked: core.bookmarked_set(),
            reposted: core.reposted_set(),
            zapped: core.zapped_set(),
            zap_pending: HashSet::new(),
            wallet_ready: core.wallet().is_ready(),
            reactions: core.my_reactions(),
        }
    }

    /// Your reactions to `id`, oldest first.
    pub fn mine(&self, id: &EventId) -> Vec<String> {
        self.reactions.get(id).cloned().unwrap_or_default()
    }

    pub fn has_reaction(&self, id: &EventId, content: &str) -> bool {
        self.reactions
            .get(id)
            .is_some_and(|rs| rs.iter().any(|r| r == content))
    }

    pub fn add_reaction(&mut self, id: EventId, content: &str) {
        let list = self.reactions.entry(id).or_default();
        if !list.iter().any(|r| r == content) {
            list.push(content.to_string());
        }
        self.liked.insert(id);
    }

    pub fn drop_reaction(&mut self, id: EventId, content: &str) {
        let empty = match self.reactions.get_mut(&id) {
            Some(rs) => {
                rs.retain(|r| r != content);
                rs.is_empty()
            }
            None => true,
        };
        if empty {
            self.reactions.remove(&id);
            self.liked.remove(&id);
        }
    }

    /// One row's paint state, from the mirrors (the per-id ActionState
    /// build the five views had been spelling out by hand — wire.rs and
    /// notifications.rs verbatim twins born across two releases; the
    /// D55 lens pulled the kernel at birth's end). `reduced_motion` is
    /// the paint-time pref, `actions::reduced_motion(cx)` at the call
    /// site. feed.rs's two rows are NOT this shape (their like/repost
    /// booleans are computed, not mirror lookups) and stay hand-rolled.
    pub fn action_state(
        &self,
        id: &EventId,
        replies: usize,
        reduced_motion: bool,
    ) -> super::actions::ActionState {
        super::actions::ActionState {
            liked: self.liked.contains(id),
            reposted: self.reposted.contains(id),
            bookmarked: self.bookmarked.contains(id),
            zapped: self.zapped.contains(id),
            zapping: self.zap_pending.contains(id),
            wallet_ready: self.wallet_ready,
            mine: self.mine(id),
            replies,
            reduced_motion,
        }
    }
}

/// What the engine needs from its host view. The two optional flourishes
/// were feed.rs's only deltas from the verbatim twins: the snapshot
/// invalidation ([`Host::touched`]) and the Bookmarks row-drop
/// ([`Host::unbookmark_committed`], the Bookmarks page's D38 list).
pub trait Host: EventEmitter<Nav> + Sized + 'static {
    /// The host's mirror field.
    fn engagement(&mut self) -> &mut Engagement;
    fn core(&self) -> &Arc<Core>;
    /// The pane's quiet status whisper (the failure voice).
    fn whisper(&mut self, msg: String);
    /// The host's snapshot invalidation: feed's `touch()` (its render
    /// snapshot must rebuild); a no-op where render reads the mirrors
    /// directly.
    fn touched(&mut self) {}
    /// A COMMITTED unbookmark dropped the row? Only the Bookmarks
    /// page's list is the bookmark set's projection (D38); everywhere
    /// else only the star unfills.
    fn unbookmark_committed(&mut self, _id: EventId, _cx: &mut Context<Self>) {}
}

/// A viewport engagement event landed in the store (WS2): re-seed the
/// own-engagement mirrors (they are the glyphs' render state) and let the
/// host invalidate. Only feed subscribes today.
pub fn reseed<H: Host>(host: &mut H) {
    let (liked, reactions, reposted, zapped) = {
        let core = host.core();
        (
            core.liked_set(),
            core.my_reactions(),
            core.reposted_set(),
            core.zapped_set(),
        )
    };
    let e = host.engagement();
    e.liked = liked;
    e.reactions = reactions;
    e.reposted = reposted;
    e.zapped = zapped;
    host.touched();
}

/// The wallet broadcast → glyph states + the quiet status whisper. (The
/// ConnectFailed arm is the wallet pane's concern, not the mirrors'.)
pub fn on_wallet<H: Host>(host: &mut H, ev: WalletEvent, cx: &mut Context<H>) {
    match ev {
        WalletEvent::Status(s) => {
            host.engagement().wallet_ready = matches!(s, Status::Ready(_));
        }
        WalletEvent::RelayScreened { .. } => {
            // The wallet pane's concern (its dialog derives the banner
            // and the allow list); the mirrors keep their glyph states.
        }
        WalletEvent::ZapPaid { note, .. } => {
            if let Ok(note) = EventId::from_hex(&note) {
                let e = host.engagement();
                e.zap_pending.remove(&note);
                e.zapped.insert(note);
            }
        }
        WalletEvent::ZapUncertain { note, .. } => {
            if let Ok(note) = EventId::from_hex(&note) {
                host.engagement().zap_pending.remove(&note);
            }
            host.whisper("We couldn't tell whether the zap went through. Check your wallet before trying again.".into());
        }
        WalletEvent::ZapFailed { note, reason } => {
            if let Ok(note) = EventId::from_hex(&note) {
                host.engagement().zap_pending.remove(&note);
            }
            host.whisper(format!("That zap didn't go through: {reason}"));
        }
        WalletEvent::ZapReceipt { note, .. } => {
            if let Ok(note) = EventId::from_hex(&note) {
                host.engagement().zapped.insert(note);
            }
        }
        WalletEvent::ConnectFailed(_) => {}
    }
    host.touched();
    cx.notify();
}

/// The wallet broadcast pump (D20): bolt glyphs follow every zap —
/// theirs or the sheet's — wherever it started. Was pasted into the
/// three mirror hosts' constructors (feed, thread, notifications; the
/// wallet and settings panes keep their own richer pumps — they handle
/// arms the mirrors don't).
pub fn pump_wallet<H: Host>(core: &Arc<Core>, entity: &Entity<H>, cx: &mut Context<H>) {
    let this = entity.downgrade();
    let mut wallet_rx = core.subscribe_wallet();
    cx.spawn(async move |_, cx| {
        loop {
            match wallet_rx.recv().await {
                Ok(ev) => {
                    // Dead pane (popped): the pump's exit is update() failing.
                    if this
                        .update(cx, |host, cx| {
                            let ev = ev;
                            on_wallet(host, ev, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Err(_) => continue, // lagged: the next event re-syncs
            }
        }
    })
    .detach();
}

/// React to `ev` with `content`, or take that reaction back if you
/// already sent it (D151, Android's toggleReaction). Optimistic, per
/// §1.2: the button changes now, and a failed publish puts it back.
pub fn toggle_reaction<H: Host>(host: &mut H, ev: &Event, content: &str, cx: &mut Context<H>) {
    let id = ev.id;
    let content = reaction_content(content);
    let taking_back = host.engagement().has_reaction(&id, &content);
    {
        let e = host.engagement();
        if taking_back {
            e.drop_reaction(id, &content);
        } else {
            e.add_reaction(id, &content);
        }
    }
    host.touched();
    let mut rx = if taking_back {
        host.core().unreact(id, &content)
    } else {
        host.core().react(ev, &content)
    };
    cx.spawn(async move |this, cx| {
        while let Some(pv) = rx.recv().await {
            if let PublishEvent::Failed { .. } = pv {
                let _ = this.update(cx, |host, cx| {
                    let e = host.engagement();
                    if taking_back {
                        e.add_reaction(id, &content);
                    } else {
                        e.drop_reaction(id, &content);
                    }
                    host.whisper(if taking_back {
                        "That reaction couldn't be taken back. Try again.".into()
                    } else {
                        "That reaction didn't go through. Try again.".into()
                    });
                    host.touched();
                    cx.notify();
                });
                return;
            }
        }
    })
    .detach();
    cx.notify();
}

/// Reposts still waiting out the undo window, by the post they repost:
/// the hold's token, so "Undo repost" can cancel one from any view (you
/// can repost in the feed and open the thread before it goes out).
static REPOST_HOLDS: std::sync::LazyLock<parking_lot::Mutex<HashMap<EventId, u64>>> =
    std::sync::LazyLock::new(Default::default);

/// Repost `ev`, or take your repost back (NIP-18 kind 6). Optimistic: the
/// glyph changes now and a failure puts it back. A new repost waits out
/// the undo window in core (the shell's toast carries Undo too); taking it
/// back cancels the hold while it waits, or asks your relays to delete it
/// once it has gone out.
pub fn toggle_repost<H: Host>(host: &mut H, ev: &Event, cx: &mut Context<H>) {
    let id = ev.id;
    if host.engagement().reposted.contains(&id) {
        undo_repost(host, id, cx);
        return;
    }
    host.engagement().reposted.insert(id);
    host.touched();
    let mut rx = host.core().repost(ev);
    cx.spawn(async move |this, cx| {
        while let Some(pv) = rx.recv().await {
            match pv {
                PublishEvent::Held { token, .. } => {
                    REPOST_HOLDS.lock().insert(id, token);
                }
                PublishEvent::Committed { .. } => {
                    REPOST_HOLDS.lock().remove(&id);
                    return;
                }
                PublishEvent::Failed { .. } | PublishEvent::Undone { .. } => {
                    REPOST_HOLDS.lock().remove(&id);
                    let failed = matches!(pv, PublishEvent::Failed { .. });
                    let _ = this.update(cx, |host, cx| {
                        host.engagement().reposted.remove(&id);
                        if failed {
                            host.whisper("That repost didn't go through. Try again.".into());
                        }
                        host.touched();
                        cx.notify();
                    });
                    return;
                }
                _ => {}
            }
        }
    })
    .detach();
    cx.notify();
}

/// "Undo repost": cancel the hold if the repost is still waiting, or
/// delete the one that went out (core's `unrepost`, a kind 5 with its `k`).
fn undo_repost<H: Host>(host: &mut H, id: EventId, cx: &mut Context<H>) {
    host.engagement().reposted.remove(&id);
    host.touched();
    if let Some(token) = REPOST_HOLDS.lock().remove(&id) {
        // The repost's own listener sees Undone and settles the rest.
        host.core().undo(token);
        cx.notify();
        return;
    }
    let mut rx = host.core().unrepost(id);
    cx.spawn(async move |this, cx| {
        while let Some(pv) = rx.recv().await {
            if let PublishEvent::Failed { .. } = pv {
                let _ = this.update(cx, |host, cx| {
                    host.engagement().reposted.insert(id);
                    host.whisper("That repost couldn't be taken back. Try again.".into());
                    host.touched();
                    cx.notify();
                });
                return;
            }
        }
    })
    .detach();
    cx.notify();
}

/// Bookmark toggle (D38): a real toggle now. The star fills for either
/// list (private 10003 / public 30001 — the settings pref picks which one
/// a star WRITES); a second click unbookmarks through the RMW that clears
/// both. Optimistic, with rollback (the old add-only star made a second
/// click a no-op).
pub fn toggle_bookmark<H: Host>(host: &mut H, ev: &Event, cx: &mut Context<H>) {
    let id = ev.id;
    let ev_id = ev.id;
    let adding = host.engagement().bookmarked.insert(id);
    if !adding {
        host.engagement().bookmarked.remove(&id);
    }
    // The scope read rides the click: a mid-session pref flip applies to
    // the NEXT star, the running one keeps its list (prefs.rs's mtime
    // cache makes this a file stat).
    let public = crate::prefs::get_bool("bookmarkPublic");
    host.touched();
    let mut rx = if adding {
        host.core().bookmark(ev, public)
    } else {
        host.core().unbookmark(ev_id)
    };
    cx.spawn(async move |this, cx| {
        while let Some(pv) = rx.recv().await {
            match pv {
                PublishEvent::Failed { .. } => {
                    let _ = this.update(cx, |host, cx| {
                        let e = host.engagement();
                        if adding {
                            e.bookmarked.remove(&id);
                        } else {
                            e.bookmarked.insert(id);
                        }
                        host.whisper("That bookmark didn't go through. Try again.".into());
                        host.touched();
                        cx.notify();
                    });
                }
                PublishEvent::Committed { .. } if !adding => {
                    // Unbookmarking from the Bookmarks page's list drops
                    // the row (D38); everywhere else only the star unfills.
                    let _ = this.update(cx, |host, cx| host.unbookmark_committed(ev_id, cx));
                }
                _ => {}
            }
        }
    })
    .detach();
    cx.notify();
}

/// The bolt's tap: 21 sats, no dialog — the money rule. No wallet behind
/// it? The dim glyph opens the wallet pane instead. Errors and settle flow
/// back on the wallet broadcast (on_wallet).
pub fn zap_tap<H: Host>(host: &mut H, ev: &Event, cx: &mut Context<H>) {
    // The instant pref (D92): off means the tap opens the sheet instead
    // (the sheet's toggle row owns it).
    if !prefs::zap_instant() {
        cx.emit(Nav::OpenZapSheet(ev.clone()));
        return;
    }
    // wallet_ready is GLYPH render-state (a broadcast-refreshed mirror);
    // action gating convention (D94's audit): the sheet checks
    // core.wallet().is_ready() live. The tap routes to the wallet pane,
    // so a stale mirror costs one wrong hop at worst.
    if !host.engagement().wallet_ready {
        cx.emit(Nav::OpenWallet);
        return;
    }
    // One zap in flight per note (the Feather rule; core enforces too).
    if !host.engagement().zap_pending.insert(ev.id) {
        return;
    }
    host.touched();
    host.core().zap(
        ev.clone(),
        prefs::zap_instant_sats() * 1000,
        String::new(),
        satori_core::wallet::ZapPrivacy::Attributed,
    );
    cx.notify();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty() -> Engagement {
        Engagement {
            liked: HashSet::new(),
            reposted: HashSet::new(),
            bookmarked: HashSet::new(),
            zapped: HashSet::new(),
            zap_pending: HashSet::new(),
            wallet_ready: false,
            reactions: HashMap::new(),
        }
    }

    #[test]
    fn reactions_add_once_and_the_last_one_out_unlikes() {
        let id = EventId::from_byte_array([3; 32]);
        let mut e = empty();
        e.add_reaction(id, "🚀");
        e.add_reaction(id, "🚀");
        e.add_reaction(id, "+");
        assert_eq!(e.mine(&id), vec!["🚀".to_string(), "+".to_string()]);
        assert!(e.liked.contains(&id));
        e.drop_reaction(id, "🚀");
        assert!(e.has_reaction(&id, "+") && e.liked.contains(&id));
        e.drop_reaction(id, "+");
        assert!(e.mine(&id).is_empty());
        assert!(!e.liked.contains(&id));
    }
}
