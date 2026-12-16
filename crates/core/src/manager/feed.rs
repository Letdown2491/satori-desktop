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
                if !follows.is_empty() && !warm && !kinds.contains(&Kind::TextNote) {
                    // A Browse surface (D127): its kinds are rare enough
                    // that our own read relays may hold none. Ask the
                    // relays the follows write to.
                    active
                        .pool
                        .get_routed(kinds.clone(), &follows, None, None, BOOTSTRAP_DEPTH)
                        .await
                } else if !follows.is_empty() && !warm {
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
        Self::send_down_to(tx, page, reached, &mut anchor);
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
        Ok(())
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
        // Single-flight (audit perf M4): overlapping refreshes stacked
        // full routed fan-outs. A click while one runs used to drop the
        // new tx — the caller's pump saw the closed channel and exited,
        // a visible no-op; now it paints the store page (the in-flight
        // refresh deepens further).
        if self
            .refreshing
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let this = Arc::clone(self);
            self.rt.spawn(async move {
                if let Ok(active) = this.active().await
                    && let Ok((page, reached)) = this.page_down_to(&active, &kinds, anchor).await
                {
                    Self::send_down_to(&tx, page, reached, &mut Some(0));
                }
            });
            return rx;
        }
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            if let Err(e) = this.refresh_inner(&tx, kinds, anchor).await {
                let _ = tx.send(FeedEvent::Failed(e.to_string()));
            }
            this.refreshing
                .store(false, std::sync::atomic::Ordering::SeqCst);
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
        let pane_anchor = anchor;
        // The store paints NOW (see refresh's doc): the badge's promise is
        // the notes the live sub already saved, and they are on disk.
        // An empty store waits for the relays, as in the bootstrap.
        // Both loads read back to the same starting point. If the first
        // starts the pane again, its page is the second's starting point.
        let (page, reached) = self.page_down_to(&active, &kinds, anchor).await?;
        if !page.notes.is_empty() {
            Self::send_down_to(tx, page, reached, &mut anchor);
        }
        // The 'since' probe: newest known kind-1 (newest_created_at docs:
        // the all-kinds page materialized one event per author-kind pair,
        // ~7,000 for 500 follows, on every refresh). A kind-1-only newest
        // underestimates, which just widens the refetch window.
        // A Browse surface has no kind 1s: a note newer than its last
        // post would hide everything between the two, so it probes its
        // own few kinds.
        let since = if kinds.contains(&Kind::TextNote) {
            active.pool.store.newest_created_at(&follows).await
        } else {
            let newest = active
                .pool
                .store
                .feed_page_kinds(&follows, None, 1, kinds.clone());
            newest
                .await
                .map(|page| page.first().map(|ev| ev.created_at.as_secs()))
        }
        .map_err(|e| LoginError::Resume(e.to_string()))?;
        let since = refresh_since(since, pane_anchor);
        // The full outbox model (nip65.ts routeAuthorsToRelays): each follow
        // is read from the relays THEY write to — set-cover-bounded, 2x
        // redundancy, orphans recovered to their own relays. The guard
        // upstream already sent no-follow accounts to the bootstrap; the
        // call's own guard makes the empty case a no-op regardless.
        let fetched = active
            .pool
            .get_routed(
                kinds.clone(),
                &follows,
                Some(Timestamp::from(since)),
                None,
                100,
            )
            .await;
        if fetched.is_empty() {
            // Relays unreachable (post-suspend, offline): this used to end
            // the refresh as NothingNew — which the feed swallows — so a
            // new-notes chip click no-oped until the relays recovered. The
            // live sub saves pushed notes to the store even while relays
            // are down, so project from the store regardless: the missed
            // notes appear with zero relay round-trips.
            crate::dlog!("refresh: relay fetch empty; projecting the store");
            let (page, reached) = self.page_down_to(&active, &kinds, anchor).await?;
            Self::send_down_to(tx, page, reached, &mut anchor);
            return Ok(());
        }
        // The SDK saves what it receives; the store projection follows.
        if !follows.is_empty() {
            let del_filter = Filter::new()
                .kind(Kind::EventDeletion)
                .authors(follows.clone())
                .since(Timestamp::from(since.saturating_sub(86400)));
            let _ = active.pool.get(del_filter).await;
        }
        let (page, reached) = self.page_down_to(&active, &kinds, anchor).await?;
        eprintln!("[core] refresh page: {} notes", page.notes.len());
        Self::send_down_to(tx, page, reached, &mut anchor);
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
        let query = |limit| {
            active
                .pool
                .store
                .feed_page_kinds(&active.follows, None, limit, kinds.to_vec())
        };
        let err = |e: nostr_database::error::Error| LoginError::Resume(e.to_string());
        let mut notes = query(PAGE).await.map_err(err)?;
        let mut limit = PAGE;
        if let Some(a) = anchor
            && notes.len() == PAGE
            && notes.last().is_some_and(|ev| ev.created_at.as_secs() > a)
        {
            limit = REFRESH_CAP + 1;
            notes = query(limit).await.map_err(err)?;
        }
        let (keep, reached) = down_to(&notes, anchor, limit);
        notes.truncate(keep);
        let page = self.finish_page(active, notes).await;
        Ok((page, reached))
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

    /// Older page: project the store; when it runs dry, top up from the
    /// relays — strictly older than `until` (the oldest note currently
    /// shown), all visible kinds — and project again. The store stays the
    /// chokepoint; the relays are the reservoir.
    pub fn older(self: &Arc<Self>, until: u64, kinds: Vec<Kind>) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                let mut notes = this.project_page(active, Some(until), &kinds).await?;
                // NIP-01: an empty list can never match — with no follows
                // there is nothing to top up from the relays.
                if notes.len() <= PAGE && !active.follows.is_empty() {
                    // Outbox routing: strictly older than the page bottom,
                    // from each follow's own write relays. The value is not
                    // read - the SDK saves what it receives.
                    let _ = active
                        .pool
                        .get_routed(
                            kinds.clone(),
                            &active.follows,
                            None,
                            Some(Timestamp::from(until)),
                            TOPUP_DEPTH,
                        )
                        .await;
                    // (no explicit save: the SDK persists what it receives;
                    // commit() saves own events)
                    // Deletions ride along (NIP-09).
                    let del_filter = Filter::new()
                        .kind(Kind::EventDeletion)
                        .authors(active.follows.clone())
                        .until(Timestamp::from(until))
                        .limit(crate::outbox::QUERY_LIMIT);
                    let _ = active.pool.get(del_filter).await;
                    notes = this.project_page(active, Some(until), &kinds).await?;
                }
                let has_more = notes.len() > PAGE;
                notes.truncate(PAGE);
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Older(FeedPage { notes, profiles }, has_more))
            })
        })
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

    /// One page projection: store query (a PAGE+1 window so "has more" is
    /// knowable), then the mutes gate at the chokepoint.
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

    pub(super) async fn project_page(
        &self,
        active: &Active,
        until: Option<u64>,
        kinds: &[Kind],
    ) -> Result<Vec<Event>> {
        let mut notes = active
            .pool
            .store
            .feed_page_kinds(&active.follows, until, PAGE + 1, kinds.to_vec())
            .await
            .map_err(|e| LoginError::Resume(e.to_string()))?;
        {
            let muted = self.muted.lock();
            notes.retain(|ev| !muted.contains(&ev.pubkey));
        }
        Ok(self.drop_deleted(notes))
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

/// Where a refresh's relay request starts (#105): the store's newest
/// note, but never later than the pane's starting point. The live
/// subscription saves new posts first after sleep or time offline, which
/// moved the newest note past every post missed meanwhile.
fn refresh_since(newest: Option<u64>, anchor: Option<u64>) -> u64 {
    match (newest, anchor) {
        (Some(n), Some(a)) => n.min(a),
        (n, a) => n.or(a).unwrap_or(0),
    }
}

/// How many of `notes` (newest first, read with `limit`) a refresh keeps,
/// and whether they reach `anchor`. Everything down to the anchor, and at
/// least a page. If the read was full and never got down to the anchor,
/// only the newest page.
fn down_to(notes: &[Event], anchor: Option<u64>, limit: usize) -> (usize, bool) {
    let Some(a) = anchor else {
        return (notes.len().min(PAGE), true);
    };
    let reached = notes.len() < limit || notes.iter().any(|ev| ev.created_at.as_secs() <= a);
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
    use crate::test_relay::pool_with_mock;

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

    /// #105: after time offline, a live note saved on waking sets the
    /// store's newest note to now. The refresh must still ask for
    /// everything since the reader's notes.
    #[test]
    fn a_refresh_asks_relays_from_the_notes_shown() {
        let (asleep, woke) = (1_000, 90_000);
        assert_eq!(refresh_since(Some(woke), Some(asleep)), asleep);
        // A future-dated note shown doesn't push it later than the store.
        assert_eq!(refresh_since(Some(woke), Some(u64::MAX)), woke);
        assert_eq!(refresh_since(None, Some(asleep)), asleep);
        assert_eq!(refresh_since(Some(woke), None), woke);
        assert_eq!(refresh_since(None, None), 0);
    }

    #[test]
    fn a_refresh_keeps_everything_down_to_the_anchor() {
        // No anchor: the newest page, as before.
        assert_eq!(down_to(&times(0..100), None, 201), (40, true));
        // 100 new notes above the anchor at 50: all of them are kept.
        let notes = times(0..150);
        assert_eq!(down_to(&notes, Some(50), 201), (100, true));
        // Few new notes: still a whole page, for short feeds.
        assert_eq!(down_to(&notes, Some(140), 201), (40, true));
        // A store that runs out before the anchor reached everything.
        assert_eq!(down_to(&times(100..130), Some(50), 201), (30, true));
        // More than the cap above the anchor: only the newest page, and
        // the pane must start again.
        assert_eq!(down_to(&times(100..301), Some(10), 201), (40, false));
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
}
