//! The home timeline: bootstrap, refresh, paging, profiles for the feed.

use super::*;

impl Core {
    // --- feed ------------------------------------------------------------------

    /// Bootstrap: NIP-65 relay lists, follows, connect reads, first page
    /// (deep fetch for older pagination), own engagement sets, profiles.
    /// Bootstrap the given surface: `visible_kinds()` for the timeline, a
    /// single kind for a narrow one (articles).
    pub fn bootstrap(self: &Arc<Self>, kinds: Vec<Kind>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            // D36: the outbox drainer arms on the first bootstrap —
            // crash leftovers and queued failures come due here.
            this.spawn_outbox_drain();
            // WS4: the scheduled-posts sweep arms alongside it — restart
            // catch-up is just its first tick finding due entries on disk.
            this.spawn_scheduled_sweep();
            #[cfg(feature = "scruple")]
            this.spawn_scruple();
            if let Err(e) = this.bootstrap_inner(&tx, kinds).await {
                let _ = tx.send(FeedEvent::Failed(e.to_string()));
            }
        });
        rx
    }

    pub(super) async fn bootstrap_inner(
        self: &Arc<Self>,
        tx: &mpsc::UnboundedSender<FeedEvent>,
        kinds: Vec<Kind>,
    ) -> Result<()> {
        let mut active = self.active().await?;
        let me = active.me();

        // 1. PAINT FIRST: whatever the store already holds (instant — the
        // LMDB cache persists across runs). Cached follows drive the filter.
        let cached_follows: Vec<PublicKey> = active
            .pool
            .store
            .latest_by_kind(me, Kind::ContactList)
            .await
            .unwrap_or(None)
            .map(|ev| ev.tags.public_keys().collect())
            .unwrap_or_default();
        // D117: the relays start dialing WHILE the store paints. The
        // session phase below used to be the first connect, and it waited
        // for the paint (a cold-cache store page is seconds). The early
        // dial uses the store's copy of the own kind:10002; it is joined
        // (not spawned) so it lands before the phase sets the fresh list
        // (connect_reads replaces the read set; a late stale call would
        // retire the fresh relays).
        let early_pool = Arc::clone(&active.pool);
        let early_active = active.clone();
        let early_connect = async move {
            let list = early_pool.store.latest_by_kind(me, Kind::RelayList).await;
            let list = match list {
                Ok(Some(ev)) => outbox::parse_relay_list(&ev),
                _ => Default::default(),
            };
            // Always, even if relays are already connected: an account
            // switch clears the list (D130).
            let set = self.with_session(&early_active, |_| {
                early_pool.set_own_relays(list.read.iter().chain(&list.write));
            });
            if set.is_ok() && early_pool.reads_empty() {
                let read: Vec<String> = list.read.into_iter().collect();
                early_pool.connect_reads(read).await.ok();
                crate::boot_mark!("relays dialing");
            }
        };
        let mut anchor: Option<u64> = None;
        if !cached_follows.is_empty() {
            active.set_follows(cached_follows.clone());
            let (page, ()) =
                tokio::join!(self.page_from_store(&active, None, &kinds), early_connect);
            let page = page?;
            // The fresh page below reads back to here (#92).
            anchor = page.notes.last().map(|ev| ev.created_at.as_secs());
            crate::boot_mark!("store paint sent ({} notes)", page.notes.len());
            // `Loaded` ends the page's loading state. An empty store says
            // nothing about the relays, so the fetched page below decides
            // (a Browse type hidden until now has nothing saved).
            if !page.notes.is_empty() {
                let _ = tx.send(FeedEvent::Loaded(page));
            }
        } else {
            early_connect.await;
        }
        let _ = tx.send(FeedEvent::BootstrapDone);

        // 2. The network phase — everything independent, IN PARALLEL. The
        // UI re-renders when the fresh page lands (the reactive profile
        // patching fills names/avatars as they arrive).
        // Session-phase single-flight (audit perf M5): surfaces opened in
        // quick succession re-ran the nip65/follows phase CONCURRENTLY
        // against the same relays. The first surface runs it; the rest
        // wait, then read the (now warm) store. Keyed per account —
        // read_state persists across logouts — TTL 1h, armed only when a
        // phase actually found follows.
        let phase_key = format!("session-phase-{me}");
        {
            let _guard = self.session_boot.lock().await;
            let ran = crate::read_state::load()
                .warm_at
                .get(&phase_key)
                .is_some_and(|t| *t > now_secs().saturating_sub(3600));
            if !ran {
                active.pool.connect_reads(Vec::new()).await.ok();
                let (read, write) = active.pool.nip65(me).await.unwrap_or_else(|_| {
                    eprintln!("[core] nip65 fetch failed or timed out");
                    (Vec::new(), Vec::new())
                });
                eprintln!(
                    "[core] bootstrap: {} read relay(s), {} write relay(s)",
                    read.len(),
                    write.len()
                );
                crate::boot_mark!("relay lists fetched ({} read)", read.len());
                self.with_session(&active, |a| {
                    // A failed fetch says nothing: keep the saved list's.
                    if !read.is_empty() || !write.is_empty() {
                        a.pool.set_own_relays(read.iter().chain(&write));
                    }
                    a.read_relays = read.clone();
                    a.write_relays = write.clone();
                })?;
                active.read_relays = read.clone();
                active.write_relays = write;
                let n = crate::outbox_queue::len();
                if n > 0 {
                    eprintln!("[core] outbox: {n} item(s) pending, drain armed");
                }
                active.pool.connect_reads(read.clone()).await.ok();
                self.spawn_relay_info(&read);
                // D48: the anti-spam ledgers reload before anything can
                // paint — dedup's caught-spammer records + recent keys,
                // the velocity stamps + counted ids, the receipted
                // suppressions. Boot gates from last session's knowledge
                // instead of re-learning it from relays (a minute of
                // spam on the first frame). Guards make re-arms no-ops.
                crate::dedup::load_disk();
                crate::rate::load_disk();
                load_suppressed_disk();
                // Arm the trust vocabulary from LOCAL state first (D45):
                // the fresh contact-list fetch below is a relay round-trip,
                // and until the graph is armed every verdict reads Unknown,
                // which lets the notification tier pass everything — spam
                // painted first and got cleaned up a minute later. The
                // store's cached own list + the wot sidecar are local
                // reads; gating must be correct from the FIRST paint.
                // The fresh fetch below re-arms with a newer list (all
                // rebuilds are idempotent and ms-cheap; observe is
                // newest-wins).
                if let Ok(Some(own)) = active
                    .pool
                    .store
                    .latest_by_kind(me, Kind::ContactList)
                    .await
                {
                    let local_follows: Vec<PublicKey> = own.tags.public_keys().collect();
                    self.with_session(&active, |_| {
                        crate::wot::set_identity(me, &local_follows);
                        self.push_wot_mutes();
                        crate::dedup::set_exemptions(me, &local_follows);
                    })?;
                    self.rebuild_wot_graph(&active, &local_follows).await;
                }
                let follows = active.pool.follows(me).await.unwrap_or_default();
                self.with_session(&active, |a| a.set_follows(follows.clone()))?;
                active.set_follows(follows.clone());
                if !follows.is_empty() {
                    crate::read_state::advance(|st| {
                        st.warm_at.insert(phase_key.clone(), now_secs());
                    });
                }
            } else {
                // The phase ran recently (this or a previous launch): no
                // relay round trips for nip65/follows. But the pool is
                // PER PROCESS — the session's reads must still join it,
                // from the store's copy of the own kind:10002 (no
                // network). Without this the main live sub armed with
                // zero relays and "subscribe failed; re-arming" every
                // surface (live loop, stderr8).
                let (read, write): (Vec<String>, Vec<String>) = active
                    .pool
                    .store
                    .latest_by_kind(me, Kind::RelayList)
                    .await
                    .ok()
                    .flatten()
                    .map(|ev| {
                        let lists = outbox::parse_relay_list(&ev);
                        (
                            lists.read.into_iter().collect(),
                            lists.write.into_iter().collect(),
                        )
                    })
                    .unwrap_or_default();
                self.with_session(&active, |a| {
                    a.pool.set_own_relays(read.iter().chain(&write));
                    if !read.is_empty() {
                        a.read_relays = read.clone();
                    }
                })?;
                if !read.is_empty() {
                    active.read_relays = read.clone();
                    active.pool.connect_reads(read.clone()).await.ok();
                    self.spawn_relay_info(&read);
                } else {
                    // No cached list at all: indexers only, still connect.
                    active.pool.connect_reads(Vec::new()).await.ok();
                    self.spawn_relay_info(&[]);
                }
                // D36: the WRITE half too. A warm start previously left
                // the write set empty (only `.read` was hydrated), so
                // every publish — commit or outbox drain — fell back to
                // the indexer fan-out instead of the user's declared
                // write relays until the next full phase ran (the
                // three recovered notes went out via indexers for
                // exactly this reason). Same staleness contract as the
                // read half: the store copy until a full phase refreshes.
                if !write.is_empty() {
                    eprintln!(
                        "[core] bootstrap: write set from store: {} relay(s)",
                        write.len()
                    );
                    self.with_session(&active, |a| a.write_relays = write.clone())?;
                    active.write_relays = write;
                }
                // The phase already landed the fresh contact list; pick it
                // up (a store read).
                if let Ok(Some(ev)) = active
                    .pool
                    .store
                    .latest_by_kind(me, Kind::ContactList)
                    .await
                {
                    let follows: Vec<PublicKey> = ev.tags.public_keys().collect();
                    self.with_session(&active, |a| a.set_follows(follows.clone()))?;
                    active.set_follows(follows);
                }
            }
        }
        // The phase (or its store pickup) left active.follows authoritative.
        let follows = active.follows.clone();
        // Trust graph (issue #2 WS1): arm the WoT vocabulary + dedup
        // exemptions for this session, then rebuild the two-hop graph
        // from the store's cached kind-3s (an in-memory projection —
        // new kind-3s apply incrementally at the chokepoint/live bell).
        self.with_session(&active, |_| {
            crate::wot::set_identity(me, &follows);
            self.push_wot_mutes();
            crate::dedup::set_exemptions(me, &follows);
        })?;
        self.rebuild_wot_graph(&active, &follows).await;
        crate::boot_mark!("graph rebuilt ({} follows)", follows.len());
        // One live sub serves every surface, and the first to boot arms
        // it: a restored Photos column must not narrow the timeline's.
        self.start_live(crate::store::visible_kinds()).await;

        // Profiles + engagement + deep fetch: parallel, none block paint.
        let mut warm_set = follows.clone();
        warm_set.push(me);
        active.profiles.warm(warm_set);

        // The warm skip is per surface (keyed by kind set) — a timeline
        // deep-filled five minutes ago says nothing about the articles
        // shelf's store depth.
        let warm_key: String = {
            let mut ks: Vec<u16> = kinds.iter().map(|k| u16::from(*k)).collect();
            ks.sort();
            ks.dedup();
            ks.iter()
                .map(|k| k.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let warm = crate::read_state::load()
            .warm_at
            .get(&warm_key)
            .is_some_and(|t| *t > now_secs().saturating_sub(600));
        // Only a deep fetch that actually RAN earns the stamp — stamping a
        // skipped bootstrap would let a surface opened every few minutes
        // defer its fill forever.
        let ran_deep = !follows.is_empty() && !warm;
        // The fetches' values are not read: their effect is the SDK's
        // save-on-receive; the page projects from the store below.
        let browse = !kinds.contains(&Kind::TextNote);
        let (engagement, fetched, _dels) = tokio::join!(
            async {
                let mine = Filter::new()
                    .author(me)
                    .kinds([
                        Kind::Reaction,
                        Kind::Repost,
                        Kind::Custom(16),
                        Kind::Custom(10003),
                        // D38 v1.1: the own surfaces the store never had a
                        // fetch for — the public bookmarks list (30001)
                        // and the NIP-51 named lists (30000, one per d).
                        // Drafts have their own sync (drafts.rs).
                        Kind::Custom(30000),
                        Kind::Custom(30001),
                    ])
                    .limit(crate::outbox::QUERY_LIMIT);
                active.pool.get(mine).await.unwrap_or_default()
            },
            async {
                // A Browse surface (D127) waits for the catch-up below: its
                // kinds are rare enough that our own read relays may hold
                // none, and that asks the relays the follows write to.
                if !follows.is_empty() && !warm && !browse {
                    let filter = Filter::new()
                        .kinds(kinds.clone())
                        .authors(follows.clone())
                        .limit(BOOTSTRAP_DEPTH);
                    active.pool.get(filter).await.unwrap_or_default()
                } else {
                    eprintln!(
                        "[core] deep fetch skipped: follows_empty={} warm={}",
                        follows.is_empty(),
                        warm
                    );
                    Default::default()
                }
            },
            // Deletions ride along (NIP-09): rare, follows-scoped, needed
            // before the render filter can drop what they cover. The
            // chokepoint consumes the kind:5s (records them, filters them
            // from the set), so the arm's value is the tombstones it
            // seeds plus the ordering — the projection waits on it.
            async {
                if !follows.is_empty() && !warm {
                    let filter = Filter::new()
                        .kind(Kind::EventDeletion)
                        .authors(follows.clone())
                        .limit(crate::outbox::QUERY_LIMIT);
                    let _ = active.pool.get(filter).await;
                }
                0usize
            }
        );
        eprintln!(
            "[core] deep fetch: {} events",
            engagement.len() + fetched.len()
        );
        // No explicit saves: the SDK persists every relay-received event
        // before notifying (relay/inner.rs), so these loops re-saved what
        // was already on disk (audit perf M2). The page projects from the
        // store below.
        self.load_own_sets(&active).await;

        if ran_deep {
            crate::read_state::advance(|st| {
                st.warm_at.insert(warm_key, now_secs());
            });
        }
        let (page, reached) = self.page_down_to(&active, &kinds, anchor).await?;
        eprintln!("[core] bootstrap page: {} notes", page.notes.len());
        crate::boot_mark!("fresh page sent ({} notes)", page.notes.len());
        // D121: the store's background copy (btrfs NOCOW rewrite, size
        // trigger, or the Settings ask) runs once per process, 15 s after
        // the fresh timeline is up (after the first paint, early enough
        // that a short session still finishes the copy; 60 s lost the
        // maintainer's first attempt). The handoff is the next launch.
        {
            static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ARMED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                let store = active.pool.store.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    // D122: retired store dirs (an old generation, a
                    // dropped copy) are deleted here, never at startup.
                    let _ = tokio::task::spawn_blocking(crate::store::sweep_trash).await;
                    if !crate::store::compaction_due() {
                        return;
                    }
                    crate::dlog!("store: background copy started");
                    let t = std::time::Instant::now();
                    match crate::store::background_compact(&store).await {
                        Ok(bytes) => crate::dlog!(
                            "store: background copy done in {:.0}s ({:.1} MB); it takes over at the next launch",
                            t.elapsed().as_secs_f64(),
                            bytes as f64 / 1048576.0
                        ),
                        Err(e) => crate::dlog!(
                            "store: background copy failed ({e}); the live store is untouched"
                        ),
                    }
                });
            }
        }
        let shown: Vec<PublicKey> = page.notes.iter().map(|e| e.pubkey).collect();
        // An empty page isn't an answer yet: the catch-up below is.
        if !page.notes.is_empty() {
            Self::send_down_to(tx, page, reached, &mut anchor);
        }
        // D116: the signer round trips come AFTER the page. If the mute
        // list turned out to cover an author on the page just sent,
        // re-project once so they drop (the veil covers them meanwhile:
        // filter::judge reads Muted).
        self.load_private_lists(&active).await;
        crate::boot_mark!("private lists loaded");
        let now_muted = {
            let m = self.muted.lock();
            shown.iter().any(|pk| m.contains(pk))
        };
        if now_muted {
            let (page, reached) = self.page_down_to(&active, &kinds, anchor).await?;
            Self::send_down_to(tx, page, reached, &mut anchor);
        }
        // Whatever the page above still lacks (#105): the fetch before it
        // is one capped question, and doesn't run at all after a restart
        // within ten minutes.
        self.catch_up(tx, &active, &kinds, anchor).await
    }

    pub(super) async fn load_own_sets(&self, active: &Active) {
        let me = active.me();
        if let Ok(reactions) = active.pool.store.own_reactions(me).await {
            let _ = self.with_session(active, |_| {
                for ev in reactions.iter().filter(|ev| !deletions::is_deleted(ev)) {
                    self.note_own_reaction(ev);
                }
            });
        }

        // Own reposts (kind 6 and its generic cousin 16): the e-tag IS the
        // target.
        if let Ok(reposts) = active.pool.store.own_reposts(me).await {
            let targets = reposts.iter().filter_map(|ev| ev.tags.event_ids().next());
            let _ = self.with_session(active, |_| self.own_reposted.lock().extend(targets));
        }
    }

    /// The signer-bound half of the own sets (D116): fetch the private
    /// lists fresh and decrypt them (bookmarks 10003, mutes 10000 with
    /// its words and hashtags, the public bookmarks list). Every decrypt is a signer
    /// round trip, and with a remote (NIP-46) signer each one waits on
    /// the user's phone, up to the signer timeout; bootstrap used to run
    /// all of this BEFORE sending the fresh page. It now runs after.
    pub(super) async fn load_private_lists(self: &Arc<Self>, active: &Active) {
        let me = active.me();
        // Private lists (NIP-51, content = nip44-encrypted tag JSON — the web
        // app's private-by-default semantics): bookmarks 10003, mutes 10000.
        // FRESH FROM RELAYS first (the follows/nip65 pattern): the reads
        // below are store-fed, and a list published by ANOTHER client
        // never lands in the store unless something fetches it — mutes
        // set elsewhere were invisible for the whole session (the 0.10.0
        // test round: "i have mutes and they dont show"). One
        // client-level read each, newest only; the SDK persists what it
        // receives, so the store reads see it. Relay misses degrade to
        // the cached copies.
        let _ = futures_util::future::join3(
            active
                .pool
                .get(Filter::new().kind(Kind::Custom(10000)).author(me).limit(1)),
            active
                .pool
                .get(Filter::new().kind(Kind::Custom(10003)).author(me).limit(1)),
            // Pinned posts (10001) are public, so no signer round trip;
            // they ride along so the post menu knows what is pinned.
            active
                .pool
                .get(Filter::new().kind(Kind::Custom(10001)).author(me).limit(1)),
        )
        .await;
        if let Ok(Some(ev)) = active
            .pool
            .store
            .latest_by_kind(me, Kind::Custom(10003))
            .await
        {
            // Public tags count too (merge public+private, list semantics).
            let mut ids: Vec<EventId> = ev.tags.event_ids().collect();
            if !ev.content.is_empty()
                && let Ok(plain) = active
                    .signer
                    .nip44_decrypt_self(&me, ev.content.as_str())
                    .await
            {
                let entries = parse_list_entries(&plain);
                ids.extend(list_values(&entries, "e").filter_map(|id| EventId::from_hex(id).ok()));
            }
            let _ = self.with_session(active, |_| self.own_bookmarked.lock().extend(ids));
        }

        // The public bookmarks list (D38: NIP-51 kind 30001 d="bookmarks")
        // merges into the same display set — the star fills for either,
        // unbookmarking clears both.
        if let Ok(Some(ev)) = active
            .pool
            .store
            .latest_by_kind_d(me, Kind::Custom(30001), "bookmarks")
            .await
        {
            let ids = ev.tags.event_ids();
            let _ = self.with_session(active, |_| self.own_bookmarked.lock().extend(ids));
        }

        // Pinned posts (NIP-51 kind 10001): public e tags, in list order.
        if let Ok(Some(ev)) = active
            .pool
            .store
            .latest_by_kind(me, Kind::Custom(10001))
            .await
        {
            let ids = pinned_ids(&ev);
            let _ = self.with_session(active, |_| *self.own_pinned.lock() = ids);
        }

        if let Ok(Some(ev)) = active
            .pool
            .store
            .latest_by_kind(me, Kind::Custom(10000))
            .await
        {
            let decrypted: Vec<Vec<String>> = if ev.content.is_empty() {
                Vec::new()
            } else {
                match active
                    .signer
                    .nip44_decrypt_self(&me, ev.content.as_str())
                    .await
                {
                    Ok(plain) => parse_list_entries(&plain),
                    Err(e) => {
                        // The list was published by another client with a
                        // different crypto/shape — say so instead of a
                        // silent empty mirror (the blank-Muted report).
                        eprintln!("[core] mutes: content DECRYPT FAILED: {e}");
                        Vec::new()
                    }
                }
            };
            let mut muted: Vec<PublicKey> = ev.tags.public_keys().collect();
            muted
                .extend(list_values(&decrypted, "p").filter_map(|pk| PublicKey::from_hex(pk).ok()));
            let (words, hashtags, threads) = mute_list_rules(&decrypted, &ev);
            let _ = self.with_session(active, |_| {
                self.muted.lock().extend(muted);
                // The WoT graph consults mutes at qualification time
                // (dark-wisp filters muted/blocked out): push the set.
                self.push_wot_mutes();
                // The list's muted words and hashtags (NIP-51 `word` /
                // `t`, private or public; any client's) drive the content
                // filter (D110). They were parsed and carried through the
                // RMW, but never acted on. `e` entries are muted threads.
                crate::filter::set_list_rules(words, hashtags, threads);
            });
        }

        // Behind everything else: their relay checks must not hold up
        // the mutes.
        let (this, active) = (Arc::clone(self), active.clone());
        self.rt
            .spawn(async move { this.sync_drafts(&active).await });
    }

    /// Newest page (home button): relay fetch since the newest known note.
    /// Paint-first: the live sub has already persisted every pushed note,
    /// so a store projection IS the news — the relay fan-out is a
    /// deepener whose second Loaded dedups in the pane (note_ids). The
    /// badge's click-to-paint delay was this fan-out gating the paint.
    /// `anchor` is the pane's starting point ([`refresh_anchor`]): the
    /// pages sent read the store back to it, so nothing between the new
    /// notes and the ones shown is skipped (#92).
    pub fn refresh(self: &Arc<Self>, kinds: Vec<Kind>, anchor: Option<u64>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        // Overlapping refreshes wait for each other in `fill`, and the later
        // ones find nothing left to ask.
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            if let Err(e) = this.refresh_inner(&tx, kinds, anchor).await {
                let _ = tx.send(FeedEvent::Failed(e.to_string()));
            }
        });
        rx
    }

    /// The store's newest notes, read back to `anchor` (#94): what the live
    /// subscription saved since the pane last loaded. No relay trip, so a
    /// timeline can take new posts in as they arrive. Sends `Loaded`, or
    /// `Restart` when more arrived than one load shows (#92). A failure
    /// sends nothing: the next live post asks again.
    pub fn latest(self: &Arc<Self>, kinds: Vec<Kind>, anchor: Option<u64>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            if let Ok(active) = this.active().await
                && let Ok((page, reached)) = this.page_down_to(&active, &kinds, anchor).await
            {
                Self::send_down_to(&tx, page, reached, &mut None);
            }
        });
        rx
    }

    pub(super) async fn refresh_inner(
        self: &Arc<Self>,
        tx: &mpsc::UnboundedSender<FeedEvent>,
        kinds: Vec<Kind>,
        mut anchor: Option<u64>,
    ) -> Result<()> {
        let active = self.active().await?;
        let follows = active.follows.clone();
        if follows.is_empty() {
            return self.bootstrap_inner(tx, kinds).await;
        }
        // The store paints NOW (see refresh's doc): the badge's promise is
        // the notes the live sub already saved, and they are on disk.
        // An empty store waits for the relays, as in the bootstrap.
        // Both loads read back to the same starting point. If the first
        // starts the pane again, its page is the second's starting point.
        let (page, reached) = self.page_down_to(&active, &kinds, anchor).await?;
        if !page.notes.is_empty() {
            Self::send_down_to(tx, page, reached, &mut anchor);
        }
        self.catch_up(tx, &active, &kinds, anchor).await
    }

    /// Ask the relays for everything between now and the bottom of the
    /// newest page that they haven't answered for (#105), each follow from
    /// the relays they write to, and send that page. It's sent whatever the
    /// relays said: the live subscription may have saved posts meanwhile.
    async fn catch_up(
        &self,
        tx: &mpsc::UnboundedSender<FeedEvent>,
        active: &Active,
        kinds: &[Kind],
        mut anchor: Option<u64>,
    ) -> Result<()> {
        let mut fill = self.fill(active, kinds, CATCH_UP_DEPTH).await;
        // More posts than one load shows move the bottom up, so a long
        // time offline ends with a page that is whole, and `older` reads on.
        let mut read = self.read_down_to(active, kinds, anchor).await?;
        while fill.round((read.bottom, fill.now), read.bottom).await {
            read = self.read_down_to(active, kinds, anchor).await?;
        }
        if fill.asked {
            fill.deletions((read.bottom, fill.now)).await;
        }
        let (mut page, reached) = self.page_down_to(active, kinds, anchor).await?;
        // Deleted posts make room for older ones, and nobody was asked
        // about those.
        page.notes.retain(|n| n.created_at.as_secs() >= read.bottom);
        eprintln!("[core] caught up: {} notes", page.notes.len());
        Self::send_down_to(tx, page, reached, &mut anchor);
        let _ = tx.send(fill.found((read.bottom, fill.now)));
        Ok(())
    }

    /// The newest notes, read back to `anchor` (#92). At least a page, so
    /// a short feed still picks up older posts, and at most
    /// [`REFRESH_CAP`]. `reached` is false when the store holds more than
    /// that above the anchor: the page is then just the newest one, and
    /// the pane must start again from it. No anchor reads one page.
    ///
    /// Whether the anchor was reached is decided before mutes and
    /// deletions thin the page, so a muted author can't fake a gap.
    pub(super) async fn page_down_to(
        &self,
        active: &Active,
        kinds: &[Kind],
        anchor: Option<u64>,
    ) -> Result<(FeedPage, bool)> {
        let read = self.read_down_to(active, kinds, anchor).await?;
        let page = self.finish_page(active, read.notes).await;
        Ok((page, read.reached))
    }

    async fn read_down_to(
        &self,
        active: &Active,
        kinds: &[Kind],
        anchor: Option<u64>,
    ) -> Result<DownTo> {
        let query = async |limit| {
            let store = &active.pool.store;
            store
                .feed_window(&active.follows, None, limit, kinds.to_vec())
                .await
                .map_err(|e| LoginError::Resume(e.to_string()))
        };
        let mut read = query(PAGE).await?;
        if anchor.is_some_and(|a| read.full && read.bottom > a) {
            read = query(REFRESH_CAP + 1).await?;
        }
        let (keep, reached) = down_to(&read.notes, anchor, read.full);
        // Nothing was cut off here, so the read's own end is the bottom.
        let bottom = match read.notes.get(keep.saturating_sub(1)) {
            Some(last) if keep < read.notes.len() => last.created_at.as_secs(),
            _ => read.bottom,
        };
        read.notes.truncate(keep);
        Ok(DownTo {
            notes: read.notes,
            reached,
            bottom,
        })
    }

    /// Send a [`page_down_to`] page: `Loaded` when it joins the pane's
    /// notes, `Restart` when it doesn't, which also makes the page's
    /// bottom the starting point for the next load of the same refresh.
    pub(super) fn send_down_to(
        tx: &mpsc::UnboundedSender<FeedEvent>,
        page: FeedPage,
        reached: bool,
        anchor: &mut Option<u64>,
    ) {
        if reached {
            let _ = tx.send(FeedEvent::Loaded(page));
        } else {
            *anchor = page.notes.last().map(|ev| ev.created_at.as_secs());
            let _ = tx.send(FeedEvent::Restart(page));
        }
    }

    /// Older page: the store's posts before `until` (the oldest note shown),
    /// after asking the relays about any part of the page's period they
    /// haven't answered for (#105), or everything older when the store runs
    /// out. The SDK saves what it receives; the page always comes from the
    /// store. A page's gaps follow it.
    pub fn older(self: &Arc<Self>, until: u64, kinds: Vec<Kind>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            if let Err(e) = this.older_inner(&tx, until, &kinds).await {
                let _ = tx.send(FeedEvent::Failed(e.to_string()));
            }
        });
        rx
    }

    async fn older_inner(
        &self,
        tx: &mpsc::UnboundedSender<FeedEvent>,
        until: u64,
        kinds: &[Kind],
    ) -> Result<()> {
        let active = self.active().await?;
        let mut fill = self.fill(&active, kinds, TOPUP_DEPTH * 2).await;
        let mut from = until;
        let mut kept = FeedPage::default();
        // A page with nothing older to show (muted, deleted) would leave
        // the reader where they are, so go on to the next.
        for _ in 0..200 {
            let mut read = self.read_older(&active, kinds, from).await?;
            let mut asked = false;
            while fill.round((read.bottom, from), 0).await {
                asked = true;
                read = self.read_older(&active, kinds, from).await?;
            }
            if asked {
                fill.deletions((read.bottom, from)).await;
            }
            let page = self.finish_page(&active, read.notes).await;
            let older = page.notes.iter().any(|n| n.created_at.as_secs() < until);
            for note in page.notes {
                if !kept.notes.iter().any(|k| k.id == note.id) {
                    kept.notes.push(note);
                }
            }
            kept.profiles.extend(page.profiles);
            if !older && read.full && read.bottom < from {
                from = read.bottom;
                continue;
            }
            let _ = tx.send(FeedEvent::Older(kept, read.full && older));
            let _ = tx.send(fill.found((read.bottom, until)));
            return Ok(());
        }
        let _ = tx.send(FeedEvent::Older(kept, false));
        let _ = tx.send(fill.found((from, until)));
        Ok(())
    }

    /// The store's page of posts dated `until` or before. One second can
    /// hold more posts than a page: read on until the page gets past it.
    async fn read_older(
        &self,
        active: &Active,
        kinds: &[Kind],
        until: u64,
    ) -> Result<crate::store::FeedWindow> {
        let mut limit = PAGE + 1;
        loop {
            let store = &active.pool.store;
            let read = store
                .feed_window(&active.follows, Some(until), limit, kinds.to_vec())
                .await
                .map_err(|e| LoginError::Resume(e.to_string()))?;
            if !read.full || read.bottom < until || limit > 5000 {
                return Ok(read);
            }
            limit *= 4;
        }
    }

    pub(super) fn absorb_profiles(&self, profiles: &[Profile]) {
        let mut m = self.profiles_mem.lock();
        for p in profiles {
            m.insert(p.clone());
        }
    }

    /// Resolve profiles reactively: cards call this with whatever pks they
    /// need; the service coalesces + fetches, the UI patches on arrival.
    pub fn ensure_profiles(self: &Arc<Self>, pks: Vec<PublicKey>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        match &*self.active.lock() {
            Some(active) => {
                let service = Arc::clone(&active.profiles);
                let service2 = Arc::clone(&active.profiles);
                self.rt.spawn(async move {
                    let mut inner = service.ensure_many(pks);
                    while let Some(profs) = inner.recv().await {
                        let _ = tx.send(FeedEvent::Profiles(profs));
                    }
                    let _ = service2;
                });
            }
            None => {
                let _ = tx.send(FeedEvent::Profiles(Vec::new()));
            }
        }
        rx
    }

    /// Display resolution for inline mentions (content.ts: @names from the
    /// profile cache; misses render as short npubs).
    pub fn profile_of(&self, pk: &PublicKey) -> Option<Profile> {
        self.profiles_mem.lock().get(pk).cloned()
    }

    /// @-mention candidates for the composer (content.ts: @names from the
    /// profile cache): a substring scan of the whole hydrated profile
    /// cache — display name, raw kind-0 handle, NIP-05, pubkey hex —
    /// follow-ranked. The follow gate it replaced hid anyone you interact
    /// with but don't follow, and the display-name-only match hid handles
    /// (the reported case: followed, typed "@mpft", unfindable because
    /// `name` stores the display name). Profiles not yet in the cache
    /// can't match — the profiles service fills the rest as the feed
    /// loads them. One lock, eight hits max: this runs per keystroke on
    /// the UI thread, so per-call work is the query's lowercase plus
    /// borrowed lookups — matching keys were pre-lowered at absorb time
    /// and the follow list rides its cached hex mirror.
    pub fn mention_candidates(&self, query: &str) -> Vec<Profile> {
        let (follows, me): (Arc<Vec<String>>, String) = {
            let held = self.active.lock();
            let me = held
                .as_ref()
                .map(|a| a.session.pubkey.to_string())
                .unwrap_or_default();
            let follows = held
                .as_ref()
                .map(|a| Arc::clone(&a.follows_hex))
                .unwrap_or_default();
            (follows, me)
        };
        let m = self.profiles_mem.lock();
        let cache: Vec<&ProfileEntry> = m.entries().collect();
        select_mention_candidates(query, follows.as_slice(), &me, &cache)
    }

    /// People results for the search pane: a substring scan of the hydrated
    /// profile cache (name, NIP-05, pubkey hex), any author — mention
    /// candidates without the follow gate. Cache-local by design: kind-0
    /// search is thin relay-side, and the cache hydrates as the session
    /// reads. Sorted by name so the rows hold still run to run.
    pub fn search_people(&self, query: &str) -> Vec<Profile> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return vec![];
        }
        let m = self.profiles_mem.lock();
        let mut hits: Vec<&ProfileEntry> = m
            .entries()
            .filter(|e| e.name_l.contains(&q) || e.nip05_l.contains(&q) || e.hex.contains(&q))
            .collect();
        hits.sort_by(|a, b| a.name_l.cmp(&b.name_l));
        // The search pane's People tab is a proper results page now (not a
        // sidebar strip) — room for a real page.
        hits.truncate(20);
        hits.into_iter().map(|e| e.profile.clone()).collect()
    }

    pub(super) fn active_pubkey(&self) -> String {
        self.active
            .lock()
            .as_ref()
            .map(|a| a.session.pubkey.clone())
            .unwrap_or_default()
    }

    /// The active account's pubkey, when logged in — scheduled_list /
    /// scheduled_cancel gate on it (only the author touches their posts).
    pub(super) fn active_pubkey_opt(&self) -> Option<PublicKey> {
        PublicKey::from_str(&self.active_pubkey()).ok()
    }

    /// NIP-09/NIP-40 render filter: drop events their own author deleted
    /// (deletions.rs tombstone lookups — O(1), persisted, fed by the pool
    /// chokepoint) and events whose NIP-40 expiration has passed (the SDK
    /// persists expired copies; they must not paint). A stranger's
    /// kind:5 can't delete your notes, so the author must match — the
    /// tombstone store enforces that structurally.
    pub(super) fn drop_deleted(&self, notes: Vec<Event>) -> Vec<Event> {
        // One-time hydration: tombstones that entered the store BEFORE
        // the deletions module shipped would otherwise resurrect (the
        // module's own file starts empty). Idempotent — record keeps the
        // newest per key.
        if !self
            .tombstones_hydrated
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let pool = self.pool.lock().as_ref().map(Arc::clone);
            if let Some(pool) = pool {
                self.rt.spawn(async move {
                    if let Ok(tombs) = pool.store.tombstones().await {
                        for t in &tombs {
                            crate::deletions::record(t, false);
                        }
                        eprintln!("[core] tombstones hydrated: {}", tombs.len());
                    }
                });
            }
        }
        notes
            .into_iter()
            .filter(|ev| !crate::nip40::is_expired(ev) && !crate::deletions::is_deleted(ev))
            .collect()
    }

    pub(super) async fn page_from_store(
        &self,
        active: &Active,
        until: Option<u64>,
        kinds: &[Kind],
    ) -> Result<FeedPage> {
        let follows = active.follows.clone();
        let notes = active
            .pool
            .store
            .feed_page_kinds(&follows, until, PAGE, kinds.to_vec())
            .await
            .map_err(|e| LoginError::Resume(e.to_string()))?;
        Ok(self.finish_page(active, notes).await)
    }

    /// A store page's last steps: the mutes and deletions gate, then the
    /// cached profiles.
    pub(super) async fn finish_page(&self, active: &Active, mut notes: Vec<Event>) -> FeedPage {
        // Mutes + deletions gate here — every feed page passes this
        // chokepoint (pool.ts: NIP-09/NIP-40 consume-at-the-chokepoint role).
        {
            let muted = self.muted.lock();
            notes.retain(|ev| !muted.contains(&ev.pubkey));
        }
        notes = self.drop_deleted(notes);
        let profiles = Self::profiles_for(active, &notes).await;
        self.absorb_profiles(&profiles);
        for p in &profiles {
            active.profiles.absorb(p.clone());
        }
        FeedPage { notes, profiles }
    }

    /// The per-event mention scan memo (D80 perf lens): profiles_for runs
    /// repeatedly over overlapping pages (the notifications task's cached
    /// and union phases, endless-scroll paging), and each scan is a bech32
    /// decode attempt per whitespace token — the render side already memos
    /// its own twin (content.rs's media_urls_cached shape). Keyed by event
    /// id, FIFO capped.
    pub(super) fn mention_pks_cached(note: &Event) -> Vec<PublicKey> {
        const CAP: usize = 4096;
        struct Memo {
            map: HashMap<EventId, std::sync::Arc<[PublicKey]>>,
            order: std::collections::VecDeque<EventId>,
        }
        static MEMO: std::sync::OnceLock<parking_lot::Mutex<Memo>> = std::sync::OnceLock::new();
        let memo = MEMO.get_or_init(|| {
            parking_lot::Mutex::new(Memo {
                map: HashMap::new(),
                order: std::collections::VecDeque::new(),
            })
        });
        let mut memo = memo.lock();
        if let Some(hit) = memo.map.get(&note.id) {
            return hit.to_vec();
        }
        let pks: std::sync::Arc<[PublicKey]> = crate::nip::nip19::mention_pks(&note.content).into();
        if memo.map.len() >= CAP
            && let Some(old) = memo.order.pop_front()
        {
            memo.map.remove(&old);
        }
        memo.order.push_back(note.id);
        memo.map.insert(note.id, pks.clone());
        pks.to_vec()
    }

    /// Cached profiles for a page's authors. Missing metadata is NOT
    /// fetched here — this sat between the deep fetch and every page
    /// landing (bootstrap, badge click, older), gating the paint on a
    /// client-wide relay round trip. The misses go to the profiles
    /// service's background warm instead; the reactive machinery (the
    /// panes' ensure_profiles pumps) patches names/avatars as they land.
    pub(super) async fn profiles_for(active: &Active, notes: &[Event]) -> Vec<Profile> {
        // Authors PLUS everyone a body @-mentions (nip19::mention_pks):
        // mention names used to resolve only where a view pumped them
        // (feed/reader/thread), so the same note showed @name in the
        // timeline and @npub1… in the notifications pane or on a profile.
        // The store cache answers what it has; the misses warm in the
        // background.
        // D80 (security lens): mention pks are attacker-controlled — a
        // hostile note can carry thousands of distinct npub tokens — so
        // the collection is deduped across the page and the mention count
        // CAPPED. Without the cap one page load scaled the warm set (and
        // the chunked kind-0 queries behind it) with the attacker's
        // tokens; the cap bounds it to a handful of round trips.
        const MENTION_HYDRATE_CAP: usize = 512;
        let mut seen: std::collections::HashSet<PublicKey> = std::collections::HashSet::new();
        let mut authors: Vec<PublicKey> = Vec::with_capacity(notes.len());
        for e in notes {
            // A zap's person is its sender, not the receipt's signer.
            let who = crate::notifications::actor(e);
            if seen.insert(who) {
                authors.push(who);
            }
        }
        let mut mentions = 0usize;
        'scan: for note in notes {
            for pk in Self::mention_pks_cached(note) {
                if seen.insert(pk) {
                    if mentions >= MENTION_HYDRATE_CAP {
                        break 'scan;
                    }
                    mentions += 1;
                    authors.push(pk);
                }
            }
        }
        let cached = active
            .pool
            .store
            .profiles(&authors)
            .await
            .unwrap_or_default();
        let profiles: Vec<Profile> = cached.iter().filter_map(Profile::from_event).collect();
        // The resolved set once, not a String allocation per (author ×
        // profile) comparison (D80 perf lens).
        let resolved: std::collections::HashSet<PublicKey> =
            profiles.iter().map(|p| p.pubkey).collect();
        let missing: Vec<PublicKey> = authors
            .into_iter()
            .filter(|a| !resolved.contains(a))
            .collect();
        active.profiles.warm(missing);
        profiles
    }
}

/// A pane's starting point for a refresh (#92): about a page down from
/// its top, not its newest note, so a note dated in the future can't hide
/// a gap and late arrivals just above the anchor are still read.
/// `created_at` is the pane's notes, newest first.
pub fn refresh_anchor(created_at: impl IntoIterator<Item = u64>) -> Option<u64> {
    created_at.into_iter().take(PAGE).last()
}

/// What [`Core::read_down_to`] read.
struct DownTo {
    notes: Vec<Event>,
    reached: bool,
    /// How far back `notes` is everything the store has; 0 is all of it.
    bottom: u64,
}

/// How many of `notes` (newest first; `full` when the store may hold more)
/// a refresh keeps,
/// and whether they reach `anchor`. Everything down to the anchor, and at
/// least a page. If the read was full and never got down to the anchor,
/// only the newest page.
fn down_to(notes: &[Event], anchor: Option<u64>, full: bool) -> (usize, bool) {
    let Some(a) = anchor else {
        return (notes.len().min(PAGE), true);
    };
    let reached = !full || notes.iter().any(|ev| ev.created_at.as_secs() <= a);
    if !reached {
        return (notes.len().min(PAGE), false);
    }
    let above = notes
        .iter()
        .take_while(|ev| ev.created_at.as_secs() >= a)
        .count();
    (above.max(PAGE).min(notes.len()), true)
}

#[cfg(test)]
mod tests {
    use super::super::drafts::tests::{finish, signed_in};
    use super::*;
    use crate::test_relay::{Mode, pool_with_mock};

    /// A page reads its first `Loaded` as "done loading": an empty store
    /// must not send one before any relay has been asked.
    #[tokio::test]
    async fn an_empty_store_is_not_an_empty_feed() {
        let (_guard, _mock, pool, url) = pool_with_mock("feed-first-paint").await;
        let keys = Keys::generate();
        let author = Keys::generate();
        let (core, active) = signed_in(pool, &url, &keys);
        let tags = [Tag::public_key(author.public_key())];
        let follows = UnsignedEvent::new(active.me, Timestamp::now(), Kind::ContactList, tags, "");
        let follows = active.signer.sign_event(follows).await.unwrap();
        active.pool.store.save(&follows).await.unwrap();

        // What the store alone paints. Holding the session phase's lock
        // stops the bootstrap before the network.
        async fn paints(core: &Arc<Core>) -> Vec<usize> {
            let _held = core.session_boot.lock().await;
            let (tx, mut rx) = mpsc::unbounded_channel();
            let this = Arc::clone(core);
            let boot = tokio::spawn(async move {
                let _ = this.bootstrap_inner(&tx, vec![Kind::Custom(20)]).await;
            });
            let mut pages = Vec::new();
            while let Some(ev) = rx.recv().await {
                match ev {
                    FeedEvent::Loaded(page) => pages.push(page.notes.len()),
                    FeedEvent::BootstrapDone => break,
                    _ => {}
                }
            }
            boot.abort();
            let _ = boot.await;
            pages
        }
        assert_eq!(paints(&core).await, Vec::<usize>::new());

        // Saved posts still paint at once.
        let photo = UnsignedEvent::new(
            author.public_key(),
            Timestamp::now(),
            Kind::Custom(20),
            Vec::<Tag>::new(),
            "a photo",
        );
        let photo = Signer::Local(author).sign_event(photo).await.unwrap();
        active.pool.store.save(&photo).await.unwrap();
        assert_eq!(paints(&core).await, vec![1]);
        finish(core, active).await;
    }

    fn at(ts: u64) -> Event {
        EventBuilder::new(Kind::TextNote, format!("note {ts}"))
            .custom_created_at(Timestamp::from(ts))
            .finalize(&Keys::generate())
            .unwrap()
    }

    fn times(range: std::ops::Range<u64>) -> Vec<Event> {
        range.rev().map(at).collect()
    }

    #[test]
    fn the_anchor_is_about_a_page_down_from_the_top() {
        assert_eq!(refresh_anchor([]), None);
        assert_eq!(refresh_anchor([9, 8, 7]), Some(7));
        // A note dated far in the future sits at the top; the anchor is
        // still a page below it, among the notes actually shown.
        let shown = std::iter::once(u64::MAX).chain((1000..1100).rev());
        assert_eq!(refresh_anchor(shown), Some(1061));
    }

    #[test]
    fn a_refresh_keeps_everything_down_to_the_anchor() {
        // No anchor: the newest page, as before.
        assert_eq!(down_to(&times(0..100), None, false), (40, true));
        // 100 new notes above the anchor at 50: all of them are kept.
        let notes = times(0..150);
        assert_eq!(down_to(&notes, Some(50), false), (100, true));
        // Few new notes: still a whole page, for short feeds.
        assert_eq!(down_to(&notes, Some(140), false), (40, true));
        // A store that runs out before the anchor reached everything.
        assert_eq!(down_to(&times(100..130), Some(50), false), (30, true));
        // More than the cap above the anchor: only the newest page, and
        // the pane must start again.
        assert_eq!(down_to(&times(100..301), Some(10), true), (40, false));
    }

    /// #92: more than a page of new notes in the store. The refresh used
    /// to paint only the newest 40, leaving the rest between that page and
    /// the notes already shown, where paging never looks.
    #[tokio::test]
    async fn a_refresh_reads_the_store_back_to_the_notes_shown() {
        let (_guard, _mock, pool, url) = pool_with_mock("feed-refresh-gap").await;
        let me = Keys::generate();
        let author = Keys::generate();
        let (core, mut active) = signed_in(pool, &url, &me);
        active.set_follows(vec![author.public_key()]);
        let note = |ts: u64| {
            EventBuilder::new(Kind::TextNote, format!("note {ts}"))
                .custom_created_at(Timestamp::from(ts))
                .finalize(&author)
                .unwrap()
        };
        // The pane shows 1000..1040; 90 notes arrive above them.
        for ts in 1000..1130 {
            active.pool.store.save(&note(ts)).await.unwrap();
        }
        let anchor = refresh_anchor((1000..1040).rev());
        let kinds = [Kind::TextNote];
        let (page, reached) = core.page_down_to(&active, &kinds, anchor).await.unwrap();
        assert!(reached);
        let ts: Vec<u64> = page.notes.iter().map(|e| e.created_at.as_secs()).collect();
        assert_eq!(ts.first(), Some(&1129));
        assert_eq!(ts.last(), Some(&1000), "no gap above the notes shown");
        assert_eq!(ts.len(), 130);

        // Past the cap the newest page comes back alone, flagged.
        for ts in 1130..1300 {
            active.pool.store.save(&note(ts)).await.unwrap();
        }
        let (page, reached) = core.page_down_to(&active, &kinds, anchor).await.unwrap();
        assert!(!reached);
        assert_eq!(page.notes.len(), PAGE);
        finish(core, active).await;
    }

    // --- #105: posts that were never downloaded ------------------------------

    /// Signed in, following one author whose notes the mock relay holds.
    struct Follower {
        _guard: crate::test_relay::LiveGuard,
        mock: crate::test_relay::MockRelay,
        core: Arc<Core>,
        active: Active,
        author: Keys,
    }

    async fn follower(tag: &str) -> Follower {
        let (guard, mock, pool, url) = pool_with_mock(tag).await;
        pool.only_read(&url);
        let author = Keys::generate();
        let list = EventBuilder::new(Kind::RelayList, "")
            .tags([Tag::custom("r", [url.clone()])])
            .finalize(&author)
            .unwrap();
        pool.store.save(&list).await.unwrap();
        let (core, mut active) = signed_in(pool, &url, &Keys::generate());
        active.set_follows(vec![author.public_key()]);
        *core.active.lock() = Some(active.clone());
        Follower {
            _guard: guard,
            mock,
            core,
            active,
            author,
        }
    }

    impl Follower {
        fn notes(&self, times: impl IntoIterator<Item = u64>) -> Vec<Event> {
            times
                .into_iter()
                .map(|ts| {
                    EventBuilder::new(Kind::TextNote, format!("note {ts}"))
                        .custom_created_at(Timestamp::from(ts))
                        .finalize(&self.author)
                        .unwrap()
                })
                .collect()
        }

        async fn save(&self, notes: &[Event]) {
            for note in notes {
                self.active.pool.store.save(note).await.unwrap();
            }
        }

        /// Page down from `until` like the reader, to `to`.
        async fn read_down(&self, mut until: u64, to: u64) -> Vec<u64> {
            let mut seen = std::collections::BTreeSet::new();
            while until > to {
                let mut rx = self.core.older(until, vec![Kind::TextNote]);
                let before = until;
                while let Some(ev) = rx.recv().await {
                    if let FeedEvent::Older(page, _) = ev {
                        for n in page.notes {
                            until = until.min(n.created_at.as_secs());
                            seen.insert(n.created_at.as_secs());
                        }
                    }
                }
                if until == before {
                    break;
                }
            }
            seen.into_iter().rev().collect()
        }
    }

    /// D186: a private key typed into search reaches no relay.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_private_key_is_never_searched_for() {
        let f = follower("search-private-key").await;
        let url = f.mock.url();
        Core::set_search_relays(vec![url.clone()], vec![url]);
        let key = Keys::generate().secret_key().to_bech32().unwrap();
        let asked = || f.mock.asked_for(Kind::TextNote) + f.mock.asked_for(Kind::Metadata);
        for query in [key.clone(), format!("by:{key}"), format!("hello {key}")] {
            for mut rx in [f.core.search(query.clone()), f.core.find(query.clone())] {
                match rx.recv().await {
                    Some(FeedEvent::Failed(why)) => {
                        assert_eq!(why, crate::tripwire::REFUSED);
                    }
                    _ => panic!("the search should be refused"),
                }
            }
        }
        assert_eq!(asked(), 0);
        // An ordinary search does ask, or the count above means nothing.
        let mut rx = f.core.search("hello".into());
        while rx.recv().await.is_some() {}
        let after_search = asked();
        assert!(after_search > 0);
        let mut rx = f.core.find("hello".into());
        while rx.recv().await.is_some() {}
        assert!(asked() > after_search);
        finish(f.core, f.active).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn paging_fills_a_gap_between_saved_posts() {
        let f = follower("gap-older").await;
        let all = f.notes(1000..1200);
        f.mock.seed(all.clone());
        // Saved: the oldest 50 and the newest 50.
        f.save(&all[..50]).await;
        f.save(&all[150..]).await;
        let seen = f.read_down(1199, 1000).await;
        assert_eq!(seen, (1000..1200).rev().collect::<Vec<_>>());
        finish(f.core, f.active).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_long_time_offline_is_read_whole() {
        let f = follower("gap-refresh").await;
        let all = f.notes(1000..1300);
        f.mock.seed(all.clone());
        f.save(&all[..40]).await;
        // A live post arrived before the refresh.
        f.save(&all[299..]).await;
        let anchor = refresh_anchor((1000..1040).rev());
        let mut rx = f.core.refresh(vec![Kind::TextNote], anchor);
        let (mut bottom, mut restarted) = (u64::MAX, false);
        while let Some(ev) = rx.recv().await {
            match ev {
                FeedEvent::Restart(page) => {
                    restarted = true;
                    bottom = page.notes.last().unwrap().created_at.as_secs();
                }
                FeedEvent::Loaded(page) => {
                    bottom = bottom.min(page.notes.last().unwrap().created_at.as_secs());
                }
                _ => {}
            }
        }
        assert!(restarted, "more arrived than one load shows");
        let seen = f.read_down(bottom, 1000).await;
        assert_eq!(seen, (1000..=bottom).rev().collect::<Vec<_>>());
        finish(f.core, f.active).await;
    }

    impl Follower {
        /// One load: the posts it sent, and the gaps it reported.
        async fn load(&self, mut rx: FeedRx) -> (Vec<u64>, Vec<(u64, u64)>) {
            let (mut seen, mut known) = (std::collections::BTreeSet::new(), Vec::new());
            while let Some(ev) = rx.recv().await {
                match ev {
                    FeedEvent::Older(page, _)
                    | FeedEvent::Loaded(page)
                    | FeedEvent::Restart(page) => {
                        seen.extend(page.notes.iter().map(|n| n.created_at.as_secs()))
                    }
                    FeedEvent::Gaps { looked, gaps } => {
                        known = crate::checked::update_gaps(&known, looked, &gaps)
                    }
                    FeedEvent::Failed(e) => panic!("{e}"),
                    _ => {}
                }
            }
            (seen.into_iter().rev().collect(), known)
        }

        fn older(&self, until: u64) -> FeedRx {
            self.core.older(until, vec![Kind::TextNote])
        }
    }

    fn down(range: std::ops::RangeInclusive<u64>) -> Vec<u64> {
        range.rev().collect()
    }

    /// A checked period isn't asked about again: not by the next reader of
    /// the page, nor after a restart. A new follow's posts are.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_checked_period_is_asked_about_once() {
        let mut f = follower("gap-once").await;
        // Few enough to be checked within one read's time on a busy machine:
        // an answer that is cut short is rightly asked for again.
        f.mock.seed(f.notes(1000..1090));
        let first = f.load(f.older(1089)).await;
        assert_eq!(first.0.len(), PAGE + 1);
        let asked = f.mock.asked_for(Kind::TextNote);
        assert_eq!(f.load(f.older(1089)).await, first);
        assert_eq!(f.mock.asked_for(Kind::TextNote), asked);
        // The whole way down, three pages, takes two questions at most.
        assert_eq!(f.read_down(1089, 1000).await.len(), 90);
        let asked = f.mock.asked_for(Kind::TextNote);
        assert!(asked <= 2, "{asked} questions");

        // As after a restart: only what's on disk.
        let dir = crate::config::events_dir();
        let me = f.active.me;
        let who = [f.author.public_key()];
        for _ in 0..100 {
            if crate::checked::load(&dir, &me)
                .gaps(&[1], &who, (0, 1089))
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (core, active) = {
            let core = Arc::new(Core::new());
            *core.active.lock() = Some(f.active.clone());
            (core, f.active.clone())
        };
        let old = std::mem::replace(&mut f.core, core);
        finish(old, active).await;
        assert_eq!(f.load(f.older(1089)).await, first);
        assert_eq!(f.mock.asked_for(Kind::TextNote), asked);

        // Someone new: their past was never checked.
        let new = Keys::generate();
        f.active.set_follows(vec![who[0], new.public_key()]);
        *f.core.active.lock() = Some(f.active.clone());
        let theirs = EventBuilder::new(Kind::TextNote, "hello")
            .custom_created_at(Timestamp::from(1080))
            .finalize(&new)
            .unwrap();
        f.mock.seed([theirs.clone()]);
        let mut rx = f.older(1089);
        let mut found = false;
        while let Some(ev) = rx.recv().await {
            if let FeedEvent::Older(page, _) = ev {
                found |= page.notes.iter().any(|n| n.id == theirs.id);
            }
        }
        assert!(found);
        finish(f.core, f.active).await;
    }

    /// A relay that sends less than asked for, without saying so, and more
    /// posts in one second than a page holds.
    #[tokio::test(flavor = "multi_thread")]
    async fn short_answers_and_crowded_seconds_are_read_whole() {
        let f = follower("gap-cap").await;
        f.mock.set_cap(60);
        f.mock.seed(f.notes(1000..1250));
        assert_eq!(f.read_down(1249, 1000).await, down(1000..=1249));

        // 50 posts share second 2000; 55 are around it.
        let crowd: Vec<Event> = (0..50)
            .map(|n| {
                EventBuilder::new(Kind::TextNote, format!("crowd {n}"))
                    .custom_created_at(Timestamp::from(2000))
                    .finalize(&f.author)
                    .unwrap()
            })
            .collect();
        f.mock.seed(crowd);
        f.mock.seed(f.notes((1950..2000).chain(2001..2006)));
        assert_eq!(f.read_down(2005, 1950).await[..56], down(1950..=2005)[..]);
        let filter = Filter::new()
            .since(Timestamp::from(2000))
            .until(Timestamp::from(2000));
        let saved = f.active.pool.store.events(filter).await.unwrap();
        assert_eq!(saved.len(), 50);
        finish(f.core, f.active).await;
    }

    /// No answer, or a refusal, is not "nothing there": the pane is told,
    /// saved posts still show, and asking again fills it.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unanswered_period_is_a_known_gap_until_it_loads() {
        for mode in [Mode::Closes, Mode::ClosesPlainly, Mode::Silent] {
            let f = follower("gap-known").await;
            let all = f.notes(1000..1100);
            f.mock.seed(all.clone());
            f.save(&all[..20]).await;
            f.save(&all[80..]).await;
            f.mock.set_mode(mode);
            let (seen, gaps) = f.load(f.older(1099)).await;
            let mut saved = down(1080..=1099);
            saved.extend(down(1000..=1019));
            assert_eq!(seen, saved, "{mode:?}");
            assert_eq!(gaps, [(0, 1099)], "{mode:?}");
            // At once again: the same page, without waiting on the relay.
            let before = f.mock.asked_for(Kind::TextNote);
            assert_eq!(f.load(f.older(1099)).await.1, [(0, 1099)]);
            assert_eq!(f.mock.asked_for(Kind::TextNote), before);
            // Load missing posts, while it's still down, then after.
            let kinds = vec![Kind::TextNote];
            let (_, gaps) = f.load(f.core.load_gap((0, 1099), kinds.clone())).await;
            assert_eq!(gaps, [(0, 1099)]);
            f.mock.set_mode(Mode::Normal);
            let (seen, gaps) = f.load(f.core.load_gap((0, 1099), kinds)).await;
            assert_eq!(seen, down(1000..=1099), "{mode:?}");
            assert_eq!(gaps, []);
            finish(f.core, f.active).await;
        }
    }

    /// A gap with more posts than one load shows is loaded from its newest
    /// end, and the rest stays a gap.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_large_gap_loads_in_parts() {
        let f = follower("gap-parts").await;
        f.mock.seed(f.notes(1000..1300));
        let mut gap = (900, 1299);
        let mut seen = Vec::new();
        for _ in 0..4 {
            let load = f.core.load_gap(gap, vec![Kind::TextNote]);
            let (posts, gaps) = f.load(load).await;
            seen.extend(posts);
            match gaps[..] {
                [rest] => {
                    assert!(rest.0 == 900 && rest.1 < gap.1);
                    gap = rest;
                }
                [] => break,
                _ => panic!("{gaps:?}"),
            }
        }
        seen.dedup();
        assert_eq!(seen, down(1000..=1299));
        finish(f.core, f.active).await;
    }

    /// Two columns of one feed catch up at once: both get the missed posts,
    /// and the relay is asked once. A page that needs nothing asked doesn't
    /// wait for a load that does.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_columns_share_one_catch_up() {
        let f = follower("gap-columns").await;
        let all = f.notes(1000..1015);
        f.save(&all[..10]).await;
        f.mock.seed(all);
        let kinds = vec![Kind::TextNote];
        let first = f.core.refresh(kinds.clone(), Some(1000));
        let second = f.core.refresh(kinds.clone(), Some(1000));
        let (a, b) = tokio::join!(f.load(first), f.load(second));
        assert_eq!(a, (down(1000..=1014), vec![]));
        assert_eq!(b, a);
        assert_eq!(f.mock.asked_for(Kind::TextNote), 1);

        let _turn = f.core.fills.turn(&[1]).lock_owned().await;
        let page = f.load(f.older(1010));
        let page = tokio::time::timeout(std::time::Duration::from_secs(2), page).await;
        assert_eq!(page.unwrap().0, down(1000..=1010));
        finish(f.core, f.active).await;
    }

    /// Two columns page down through the same missing period: the one that
    /// waited shows what the other loaded.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_columns_page_through_one_gap() {
        let f = follower("gap-two-pages").await;
        let all = f.notes(1000..1030);
        f.save(&all[..2]).await;
        f.save(&all[28..]).await;
        f.mock.seed(all);
        let (a, b) = tokio::join!(f.load(f.older(1029)), f.load(f.older(1029)));
        assert_eq!(a, (down(1000..=1029), vec![]));
        assert_eq!(b, a);
        finish(f.core, f.active).await;
    }

    /// Our clock is slow, so posts are dated after "now": no gap is made
    /// up, since nobody can be asked about the future.
    #[tokio::test(flavor = "multi_thread")]
    async fn posts_from_the_future_are_not_a_gap() {
        let f = follower("gap-future").await;
        let ahead = Timestamp::now().as_secs() + 3600;
        let all = f.notes(ahead..ahead + 60);
        f.save(&all).await;
        let load = f.core.refresh(vec![Kind::TextNote], None);
        assert_eq!(f.load(load).await.1, []);
        finish(f.core, f.active).await;
    }

    /// Another account, and posts the cleanup deleted, are checked anew.
    #[tokio::test(flavor = "multi_thread")]
    async fn accounts_and_the_cleanup_start_over() {
        let f = follower("gap-account").await;
        f.mock.seed(f.notes(1000..1010));
        f.load(f.older(1009)).await;
        let asked = f.mock.asked_for(Kind::TextNote);
        let keys = Keys::generate();
        let other = Active {
            me: keys.public_key(),
            signer: Signer::Local(keys),
            ..f.active.clone()
        };
        *f.core.active.lock() = Some(other);
        f.load(f.older(1009)).await;
        assert_eq!(f.mock.asked_for(Kind::TextNote), asked + 1);

        *f.core.active.lock() = Some(f.active.clone());
        f.core.fills.forget_before(1005);
        f.load(f.older(1009)).await;
        assert_eq!(f.mock.asked_for(Kind::TextNote), asked + 2);
        finish(f.core, f.active).await;
    }

    /// Muted posts can fill whole pages: the reader still gets past them.
    #[tokio::test(flavor = "multi_thread")]
    async fn paging_gets_past_muted_posts() {
        let mut f = follower("gap-muted").await;
        let loud = Keys::generate();
        f.active
            .set_follows(vec![f.author.public_key(), loud.public_key()]);
        *f.core.active.lock() = Some(f.active.clone());
        f.core.muted.lock().insert(loud.public_key());
        f.mock.seed(f.notes((1000..1010).chain([1300])));
        f.mock.seed((1100..1250).map(|ts| {
            EventBuilder::new(Kind::TextNote, format!("loud {ts}"))
                .custom_created_at(Timestamp::from(ts))
                .finalize(&loud)
                .unwrap()
        }));
        // From the last post shown, which every page repeats.
        let mut seen = vec![1300];
        seen.extend(down(1000..=1009));
        assert_eq!(f.load(f.older(1300)).await.0, seen);
        finish(f.core, f.active).await;
    }
}
