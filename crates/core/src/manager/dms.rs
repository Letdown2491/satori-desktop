//! Direct messages for the signed-in account (NIP-17, #134): fetch and
//! open them, list conversations, send. The envelope and the mailbox are
//! in `crate::dms`; this is where they meet the relays and the signer.
//!
//! Opening goes in two rounds, each one batch for the signer (one round
//! trip for a browser): every new wrap's seal, then every seal's message.
//! Muted senders are dropped after the first round, so their messages are
//! never decrypted. Plaintext stays in [`crate::dms::Mailbox`], in memory.

use std::collections::HashSet;

use super::*;
use crate::dms::{
    self, BACKDATE_SECS, Conversation, KIND_DM_RELAYS, KIND_LEGACY, KIND_WRAP, Message, Opened,
    PrivateReply,
};

/// How long a sync waits for each relay's answer.
const SYNC_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

/// What a DM sync reports: the conversations as they stand (sent from
/// memory at once, then again once the relays have answered), or why the
/// new messages couldn't be opened.
#[derive(Debug, Clone)]
pub enum DmEvent {
    Conversations(Vec<Conversation>),
    Failed(String),
}

impl Core {
    /// Fetch new messages and open them. The receiver gets the
    /// conversations from memory first, then again after the sync, and
    /// closes. Syncs don't overlap: a second waits for the first.
    pub fn dm_sync(self: &Arc<Self>) -> mpsc::UnboundedReceiver<DmEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let Ok(active) = this.active().await else {
                return;
            };
            let _ = tx.send(DmEvent::Conversations(this.dm_conversations()));
            let _one_at_a_time = this.dm_sync_lock.lock().await;
            match this.dm_fetch_and_open(&active).await {
                Ok(()) => {
                    let _ = tx.send(DmEvent::Conversations(this.dm_conversations()));
                }
                Err(e) => {
                    let _ = tx.send(DmEvent::Failed(e.to_string()));
                }
            }
        });
        rx
    }

    /// The conversations as they stand in memory, newest first.
    pub fn dm_conversations(&self) -> Vec<Conversation> {
        let Some(active) = self.active.lock().clone() else {
            return Vec::new();
        };
        let me = active.me;
        let follows: HashSet<PublicKey> = active.follows.iter().copied().collect();
        let read = dm_read_times(me);
        let mut mailbox = self.dms.lock();
        mailbox.for_account(me).conversations(
            me,
            &follows,
            |p| self.is_muted(p),
            |p| read.get(&p.to_hex()).copied().unwrap_or(0),
        )
    }

    /// The conversation with `peer`, oldest first.
    pub fn dm_thread(&self, peer: &PublicKey) -> Vec<Message> {
        let Some(me) = self.active.lock().as_ref().map(|a| a.me) else {
            return Vec::new();
        };
        self.dms.lock().for_account(me).thread(peer)
    }

    /// Replies sent privately to the post `parent`, oldest first.
    pub fn dm_private_replies(&self, parent: &EventId) -> Vec<PrivateReply> {
        let Some(me) = self.active.lock().as_ref().map(|a| a.me) else {
            return Vec::new();
        };
        self.dms.lock().for_account(me).replies_to(parent)
    }

    /// Mark the conversation with `peer` read up to its newest message.
    pub fn dm_mark_read(&self, peer: &PublicKey) {
        let Some(me) = self.active.lock().as_ref().map(|a| a.me) else {
            return;
        };
        let newest = self
            .dm_thread(peer)
            .iter()
            .map(|m| m.at.as_secs())
            .max()
            .unwrap_or(0);
        crate::read_state::advance(|s| {
            let read = s.dm_read.entry(me.to_hex()).or_default();
            let at = read.entry(peer.to_hex()).or_insert(0);
            *at = (*at).max(newest);
        });
    }

    /// Whether any inbox conversation has a message you haven't read
    /// (the unread dot). Requests don't count.
    pub fn dm_unread(&self) -> bool {
        self.dm_conversations()
            .iter()
            .any(|c| c.unread && c.bucket == dms::Bucket::Inbox)
    }

    /// Send `text` to `peer`, as a reply to `reply_to` when given. One copy
    /// goes to their DM relays and one to yours. NIP-17 only: Satori never
    /// sends NIP-04.
    pub fn dm_send(
        self: &Arc<Self>,
        peer: PublicKey,
        text: String,
        reply_to: Option<EventId>,
    ) -> PublishRx {
        let core = Arc::clone(self);
        self.publish_task(move |active, _tx| {
            Box::pin(async move {
                let me = active.me;
                // Where it goes first: no point asking the signer for a
                // message that can't be delivered.
                let peer_relays = Self::dm_publish_relays(active, peer).await;
                if peer_relays.is_empty() {
                    return Err(LoginError::Other(
                        "They haven't said where they receive messages, so it can't be delivered."
                            .into(),
                    ));
                }
                let rumor = dms::rumor(me, peer, &text, reply_to);
                let json = rumor.as_json();
                let to_peer = active.signer.nip44_encrypt_to(&peer, &json).await?;
                let seal_peer = active.sign_report(dms::seal_unsigned(me, to_peer)).await?;
                let seal_self = if peer == me {
                    seal_peer.clone()
                } else {
                    let to_self = active.signer.nip44_encrypt_to(&me, &json).await?;
                    active.sign_report(dms::seal_unsigned(me, to_self)).await?
                };
                let bad = |_| LoginError::Other("Couldn't seal the message.".into());
                let wrap_peer = dms::wrap(&seal_peer, peer).map_err(bad)?;
                let wrap_self = dms::wrap(&seal_self, me).map_err(bad)?;

                let report = active.pool.publish(&wrap_peer, &peer_relays).await;
                if !report.accepted() {
                    return Err(LoginError::Other(
                        "None of their relays took the message. Try again.".into(),
                    ));
                }
                if peer != me {
                    // Kept here too: if none of your relays takes your copy,
                    // a restart still finds what you sent.
                    let _ = active.pool.store.save(&wrap_self).await;
                    let own = Self::dm_publish_relays(active, me).await;
                    if own.is_empty() || !active.pool.publish(&wrap_self, &own).await.accepted() {
                        crate::dlog!("dm: no relay took your own copy of a sent message");
                    }
                }
                let opened = dms::classify(&rumor, me);
                let mut mailbox = core.dms.lock();
                let mailbox = mailbox.for_account(me);
                mailbox.record(wrap_self.id, opened);
                Ok(())
            })
        })
    }

    /// Your DM relays (kind 10050), empty when you haven't published any.
    pub fn dm_relays(self: &Arc<Self>) -> mpsc::UnboundedReceiver<Vec<String>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            if let Ok(active) = this.active().await {
                let _ = tx.send(Self::dm_relays_of(&active, active.me).await);
            }
        });
        rx
    }

    /// Publish your DM relays (kind 10050), replacing the list.
    pub fn set_dm_relays(self: &Arc<Self>, urls: Vec<String>) -> PublishRx {
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                let me = active.me;
                let mut tags = Vec::new();
                for url in &urls {
                    let url = RelayUrl::parse(url.trim())
                        .map_err(|_| LoginError::Other(format!("{url} isn't a relay address.")))?;
                    tags.push(
                        Tag::parse(["relay".to_string(), url.to_string()])
                            .map_err(|e| LoginError::Other(e.to_string()))?,
                    );
                }
                let stored =
                    Self::latest_list_event(active, me, Kind::Custom(KIND_DM_RELAYS), None).await;
                let at = super::write::newer_than(stored.as_ref());
                let unsigned = UnsignedEvent::new(me, at, Kind::Custom(KIND_DM_RELAYS), tags, "");
                let signed = active.sign_report(unsigned).await?;
                Self::commit(active, &signed, tx).await
            })
        })
    }

    async fn dm_relays_of(active: &Active, who: PublicKey) -> Vec<String> {
        Self::latest_list_event(active, who, Kind::Custom(KIND_DM_RELAYS), None)
            .await
            .map(|ev| dms::dm_relays(&ev))
            .unwrap_or_default()
    }

    /// Where a wrap for `who` goes. NIP-17: only the relays in their kind
    /// 10050, never public indexers. When they have none, their NIP-65
    /// read relays (still relays they named), and for yourself your own.
    async fn dm_publish_relays(active: &Active, who: PublicKey) -> Vec<String> {
        let listed = Self::dm_relays_of(active, who).await;
        if !listed.is_empty() {
            return listed;
        }
        if who == active.me {
            return active.read_relays.clone();
        }
        let mut lists = active
            .pool
            .store
            .relay_lists(&[who])
            .await
            .unwrap_or_default();
        if lists.is_empty() {
            let _ = active
                .pool
                .get(Filter::new().kind(Kind::RelayList).author(who).limit(1))
                .await;
            lists = active
                .pool
                .store
                .relay_lists(&[who])
                .await
                .unwrap_or_default();
        }
        lists
            .iter()
            .max_by_key(|ev| ev.created_at)
            .map(|ev| crate::outbox::parse_relay_list(ev).read)
            .unwrap_or_default()
    }

    /// Fetch the wraps and kind 4s addressed to you (and your own kind 4s)
    /// that aren't open yet, and open them.
    async fn dm_fetch_and_open(&self, active: &Active) -> Result<()> {
        let me = active.me;
        let started = Timestamp::now().as_secs();

        let mut urls = Self::dm_relays_of(active, me).await;
        urls.extend(active.read_relays.iter().cloned());
        urls.extend(crate::pool::indexers());
        let mut seen_url = HashSet::new();
        urls.retain(|u| seen_url.insert(u.clone()));

        // Each relay is asked for what's new since it last answered, so one
        // that was away hands over what it was holding.
        let synced = self.dm_synced_at.lock().get(&me).cloned();
        let synced = synced.unwrap_or_default();
        let asks = urls.iter().map(|url| {
            let since = synced.get(url).map(|at| at.saturating_sub(BACKDATE_SECS));
            let filter = |kind: u16| {
                let f = Filter::new().kind(Kind::Custom(kind));
                match since {
                    Some(at) => f.since(Timestamp::from(at)),
                    None => f,
                }
            };
            let filters = [
                filter(KIND_WRAP).pubkey(me),
                filter(KIND_LEGACY).pubkey(me),
                filter(KIND_LEGACY).author(me),
            ];
            async move {
                let urls = std::slice::from_ref(url);
                let got = futures_util::future::join_all(
                    filters.map(|f| active.pool.fetch_answered(urls, f, SYNC_BUDGET)),
                )
                .await;
                let complete = got.iter().all(|a| a.answered > 0);
                let events: Vec<Event> = got.into_iter().flat_map(|a| a.events).collect();
                (url, events, complete)
            }
        });
        for (url, events, complete) in futures_util::future::join_all(asks).await {
            let mut saved = true;
            for ev in events {
                saved &= active.pool.store.save(&ev).await.is_ok();
            }
            if complete && saved {
                let mut synced = self.dm_synced_at.lock();
                synced.entry(me).or_default().insert(url.clone(), started);
            }
        }
        let envelopes = active.pool.store.dm_envelopes(me).await.unwrap_or_default();
        let fresh: Vec<Event> = {
            let mut mailbox = self.dms.lock();
            let mailbox = mailbox.for_account(me);
            envelopes
                .into_iter()
                .filter(|e| !mailbox.is_opened(&e.id))
                .collect()
        };
        let (wraps, legacy): (Vec<Event>, Vec<Event>) = fresh
            .into_iter()
            .partition(|e| e.kind == Kind::Custom(KIND_WRAP));
        let mut opened: Vec<(EventId, Opened)> = Vec::new();
        self.open_wraps(active, wraps, &mut opened).await?;
        self.open_legacy(active, legacy, &mut opened).await?;

        {
            let mut mailbox = self.dms.lock();
            let mailbox = mailbox.for_account(me);
            for (outer, what) in opened {
                mailbox.record(outer, what);
            }
        }
        Ok(())
    }

    async fn open_wraps(
        &self,
        active: &Active,
        wraps: Vec<Event>,
        opened: &mut Vec<(EventId, Opened)>,
    ) -> Result<()> {
        let me = active.me;
        // Round one: each wrap's seal. A wrap that doesn't verify is never
        // sent to the signer.
        let (wraps, forged): (Vec<Event>, Vec<Event>) =
            wraps.into_iter().partition(|w| w.verify().is_ok());
        opened.extend(forged.into_iter().map(|w| (w.id, Opened::Skip)));
        let asks: Vec<(PublicKey, String)> = wraps
            .iter()
            .map(|w| (w.pubkey, w.content.clone()))
            .collect();
        let seals = active.signer.nip44_decrypt_many(&asks).await?;
        let mut sealed: Vec<(EventId, Event)> = Vec::new();
        for (w, seal_json) in wraps.iter().zip(seals) {
            match seal_json.and_then(|json| dms::open_wrap(w, &json).ok()) {
                // A muted sender's message is never decrypted.
                Some(seal) if seal.pubkey != me && self.is_muted(&seal.pubkey) => {
                    opened.push((w.id, Opened::Skip));
                }
                Some(seal) => sealed.push((w.id, seal)),
                None => opened.push((w.id, Opened::Skip)),
            }
        }
        // Round two: each seal's message.
        let asks: Vec<(PublicKey, String)> = sealed
            .iter()
            .map(|(_, s)| (s.pubkey, s.content.clone()))
            .collect();
        let rumors = active.signer.nip44_decrypt_many(&asks).await?;
        for ((outer, seal), rumor_json) in sealed.iter().zip(rumors) {
            let what = rumor_json
                .and_then(|json| dms::open_seal(seal, &json).ok())
                .map(|r| dms::classify(&r, me))
                .unwrap_or(Opened::Skip);
            opened.push((*outer, what));
        }
        Ok(())
    }

    async fn open_legacy(
        &self,
        active: &Active,
        legacy: Vec<Event>,
        opened: &mut Vec<(EventId, Opened)>,
    ) -> Result<()> {
        let me = active.me;
        let mut asks = Vec::new();
        let mut readable = Vec::new();
        for ev in legacy {
            let other = if ev.pubkey == me {
                ev.tags.public_keys().next()
            } else {
                Some(ev.pubkey)
            };
            match other {
                Some(o) if ev.verify().is_ok() && !self.is_muted(&o) => {
                    asks.push((o, ev.content.clone()));
                    readable.push(ev);
                }
                _ => opened.push((ev.id, Opened::Skip)),
            }
        }
        let texts = active.signer.nip04_decrypt_many(&asks).await?;
        for (ev, text) in readable.iter().zip(texts) {
            let what = match text {
                Some(t) => dms::legacy_message(ev, t, me),
                None => Opened::Skip,
            };
            opened.push((ev.id, what));
        }
        Ok(())
    }
}

/// When each of `me`'s conversations was last read, by peer (hex).
fn dm_read_times(me: PublicKey) -> HashMap<String, u64> {
    crate::read_state::load()
        .dm_read
        .remove(&me.to_hex())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::drafts::tests::{finish, signed_in};
    use super::*;
    use crate::dms::Bucket;
    use crate::test_relay::pool_with_mock;

    async fn ends(mut rx: PublishRx) -> Vec<PublishEvent> {
        let mut seen = Vec::new();
        while let Some(ev) = rx.recv().await {
            seen.push(ev);
        }
        seen
    }

    async fn synced(core: &Arc<Core>) -> Vec<Conversation> {
        let mut rx = core.dm_sync();
        let mut last = None;
        while let Some(ev) = rx.recv().await {
            match ev {
                DmEvent::Conversations(c) => last = Some(c),
                DmEvent::Failed(e) => panic!("sync failed: {e}"),
            }
        }
        last.expect("conversations")
    }

    /// A message the way another client sends it.
    fn wrapped(from: &Keys, to: PublicKey, text: &str) -> Event {
        let r = dms::rumor(from.public_key(), to, text, None);
        let ciphertext =
            nip44::encrypt(from.secret_key(), &to, r.as_json(), nip44::Version::V2).unwrap();
        let seal = from
            .sign_event(dms::seal_unsigned(from.public_key(), ciphertext))
            .unwrap();
        dms::wrap(&seal, to).unwrap()
    }

    /// A DM relay list (kind 10050) naming `url`.
    fn dm_relay_list(keys: &Keys, url: &str) -> Event {
        keys.sign_event(UnsignedEvent::new(
            keys.public_key(),
            Timestamp::now(),
            Kind::Custom(KIND_DM_RELAYS),
            [Tag::parse(["relay", url]).unwrap()],
            "",
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn a_message_goes_to_both_inboxes_and_only_they_can_read_it() {
        let (_guard, mock, pool, url) = pool_with_mock("dm-send").await;
        let alice = Keys::generate();
        let bob = Keys::generate();
        mock.seed([dm_relay_list(&bob, &url)]);
        let (core, active) = signed_in(pool, &url, &alice);

        let sent = ends(core.dm_send(bob.public_key(), "hi Bob".into(), None)).await;
        assert!(
            matches!(sent.last(), Some(PublishEvent::Committed { .. })),
            "{sent:?}"
        );
        let wraps = mock.stored(Kind::Custom(KIND_WRAP));
        assert_eq!(wraps.len(), 2, "one copy each");
        for w in &wraps {
            assert!(!w.content.contains("hi Bob"));
            assert_ne!(
                w.pubkey,
                alice.public_key(),
                "the wrap doesn't name the sender"
            );
        }
        let for_bob = wraps
            .iter()
            .find(|w| w.tags.public_keys().next() == Some(bob.public_key()))
            .expect("Bob's copy");
        let seal_json =
            nip44::decrypt(bob.secret_key(), &for_bob.pubkey, &for_bob.content).unwrap();
        let seal = dms::open_wrap(for_bob, &seal_json).unwrap();
        let rumor_json = nip44::decrypt(bob.secret_key(), &seal.pubkey, &seal.content).unwrap();
        let rumor = dms::open_seal(&seal, &rumor_json).unwrap();
        assert_eq!(
            (rumor.pubkey, rumor.content.as_str()),
            (alice.public_key(), "hi Bob")
        );
        let stranger = Keys::generate();
        assert!(nip44::decrypt(stranger.secret_key(), &for_bob.pubkey, &for_bob.content).is_err());

        let list = core.dm_conversations();
        assert_eq!(list.len(), 1);
        assert_eq!(
            (list[0].peer, list[0].bucket, list[0].last_is_mine),
            (bob.public_key(), Bucket::Inbox, true)
        );
        // A sync finds the account's own copy and doesn't show it twice.
        let list = synced(&core).await;
        assert_eq!(core.dm_thread(&bob.public_key()).len(), 1);
        assert_eq!(list.len(), 1);
        finish(core, active).await;
    }

    #[tokio::test]
    async fn incoming_messages_are_sorted_and_muted_ones_never_opened() {
        let (_guard, mock, pool, url) = pool_with_mock("dm-receive").await;
        let me = Keys::generate();
        let friend = Keys::generate();
        let stranger = Keys::generate();
        let muted = Keys::generate();
        let old_timer = Keys::generate();
        let mallory = Keys::generate();
        let forged = {
            // Mallory seals a message that claims to be from the friend.
            let r = dms::rumor(friend.public_key(), me.public_key(), "send sats", None);
            let ct = nip44::encrypt(
                mallory.secret_key(),
                &me.public_key(),
                r.as_json(),
                nip44::Version::V2,
            )
            .unwrap();
            let seal = mallory
                .sign_event(dms::seal_unsigned(mallory.public_key(), ct))
                .unwrap();
            dms::wrap(&seal, me.public_key()).unwrap()
        };
        let legacy = {
            let ct = nip04::encrypt(old_timer.secret_key(), &me.public_key(), "from 2022").unwrap();
            old_timer
                .sign_event(UnsignedEvent::new(
                    old_timer.public_key(),
                    Timestamp::now(),
                    Kind::Custom(KIND_LEGACY),
                    [Tag::public_key(me.public_key())],
                    ct,
                ))
                .unwrap()
        };
        mock.seed([
            wrapped(&friend, me.public_key(), "lunch?"),
            wrapped(&stranger, me.public_key(), "hello there"),
            wrapped(&muted, me.public_key(), "spam"),
            forged,
            legacy,
        ]);
        let (core, active) = signed_in(pool, &url, &me);
        core.active
            .lock()
            .as_mut()
            .unwrap()
            .follows
            .push(friend.public_key());
        core.muted.lock().insert(muted.public_key());

        let list = synced(&core).await;
        let by = |k: &Keys| list.iter().find(|c| c.peer == k.public_key());
        assert_eq!(list.len(), 3, "{list:?}");
        let f = by(&friend).expect("the friend");
        assert_eq!(
            (f.bucket, f.preview.as_str(), f.unread),
            (Bucket::Inbox, "lunch?", true)
        );
        let s = by(&stranger).expect("the stranger");
        assert_eq!(s.bucket, Bucket::Requests);
        assert_eq!(
            by(&old_timer).expect("the NIP-04 sender").preview,
            "from 2022"
        );
        assert!(by(&muted).is_none(), "muted");
        assert!(
            core.dm_thread(&friend.public_key())
                .iter()
                .all(|m| m.text != "send sats"),
            "the forgery isn't filed under the friend"
        );
        assert!(
            core.dm_thread(&muted.public_key()).is_empty(),
            "never decrypted"
        );
        assert!(core.dm_unread());

        core.dm_mark_read(&friend.public_key());
        assert!(
            !core
                .dm_conversations()
                .iter()
                .any(|c| c.peer == friend.public_key() && c.unread)
        );
        assert!(!core.dm_unread(), "requests don't light the dot");

        // Signing out forgets every message.
        core.dms.lock().clear();
        assert!(core.dm_conversations().is_empty());
        finish(core, active).await;
    }

    #[tokio::test]
    async fn a_message_to_someone_with_no_relays_is_not_sent() {
        let (_guard, mock, pool, url) = pool_with_mock("dm-nowhere").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let sent = ends(core.dm_send(Keys::generate().public_key(), "hello?".into(), None)).await;
        assert!(
            matches!(sent.last(), Some(PublishEvent::Failed { error, .. }) if error.contains("haven't said where")),
            "{sent:?}"
        );
        assert!(mock.stored(Kind::Custom(KIND_WRAP)).is_empty());
        finish(core, active).await;
    }
}
