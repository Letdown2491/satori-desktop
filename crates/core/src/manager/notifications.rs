//! Notifications, read-state dots, list backup, comments, polls, goals.

use super::*;

/// The page's order: the newest on top.
fn newest_first(notifs: &mut [Event]) {
    notifs.sort_by_key(|e| std::cmp::Reverse(e.created_at));
}

/// See [`Core::reaction_notifs`].
fn reactions_wanted() -> bool {
    crate::config::prefs()
        .and_then(|v| v.get("reactionNotifs").and_then(|b| b.as_bool()))
        .unwrap_or(false)
}

/// The kinds the live subscription asks for by my key: everything the
/// page shows that names me, so it's saved before the page opens (D184).
pub(super) fn live_kinds() -> Vec<Kind> {
    let mut kinds = vec![
        Kind::TextNote,
        Kind::Custom(1111),
        Kind::Custom(9735),
        Kind::Repost,
        Kind::Custom(16),
    ];
    if reactions_wanted() {
        kinds.push(Kind::Reaction);
    }
    if cfg!(feature = "scruple") {
        kinds.push(Kind::Custom(SCRUPLE_ZAP));
    }
    kinds
}

/// Whether a live event that names me lights the dot: only what the page
/// will show.
pub(super) fn lights_dot(ev: &Event, me: &PublicKey) -> bool {
    let reaction = ev.kind == Kind::Reaction;
    ev.pubkey != *me
        && !(reaction && (!reactions_wanted() || ev.content.trim() == "-"))
        && !bell_holds(ev)
}

impl Core {
    // --- notifications ------------------------------------------------------------

    /// The notification stream (port of `src/data/notifications.ts`, slice 1):
    /// replies to my notes + mentions (#p=me), newest first, own events
    /// dropped, reactions/poll-votes/zap classes land with their milestones.
    pub fn notifications(self: &Arc<Self>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let res: Result<(Vec<Event>, Vec<Profile>, bool)> = async {
                let active = this.active().await?;
                let me = active.me();

                // Cached candidates paint instantly; the relay phase runs in
                // parallel below and the response re-renders.
                let my_notes = active
                    .pool
                    .store
                    // 500, not 100: bots hunt OLDER notes (a reply to
                    // anything past the window isn't a "reply" and would
                    // ring the bell ungated). 500 own ids is still one
                    // small HashSet (D24: bounded, named).
                    .feed_page(&[me], None, 500)
                    .await
                    .unwrap_or_default();
                let ids: Vec<EventId> = my_notes.iter().map(|e| e.id).collect();

                // Instant paint: the store's cached candidates (kind-1
                // replies, NIP-22 comments — the Amethyst migration
                // made 1111 the carrier for non-kind-1 replies — and the
                // engagement kinds: reactions/zaps/votes by `e` tag).
                // Three batched index passes for the whole id set: this
                // used to run one query per category PER NOTE — up to 300
                // sequential LMDB transactions for a 100-note window.
                let reaction_notifs = this.reaction_notifs();
                let mut cached: Vec<Event> = Vec::new();
                cached.extend(
                    active
                        .pool
                        .store
                        .replies_of(ids.clone())
                        .await
                        .unwrap_or_default(),
                );
                cached.extend(
                    active
                        .pool
                        .store
                        .comments_of(ids.clone())
                        .await
                        .unwrap_or_default(),
                );
                cached.extend(
                    active
                        .pool
                        .store
                        .engagement_of(ids.clone())
                        .await
                        .unwrap_or_default(),
                );
                cached.extend(
                    active
                        .pool
                        .store
                        .notif_extras(me, ids.clone(), 200)
                        .await
                        .unwrap_or_default(),
                );
                #[cfg(feature = "scruple")]
                cached.extend(this.claimed_zaps(&active).await);
                cached.retain(|ev| ev.pubkey != me);
                // Dedup (the extras overlap replies: a reply p-tags me
                // too) and the relay phase's @geek gate: a store row must
                // be about me as much as a relay answer must.
                {
                    let mut seen_ids = HashSet::new();
                    cached.retain(|ev| seen_ids.insert(ev.id));
                }
                let my_note_ids: HashSet<EventId> = ids.iter().copied().collect();
                cached.retain(|ev| notif_about_me(ev, &me, &my_note_ids));
                // The relay phase filters these too — the cached phase
                // must wear the same gates (a cold start previously showed
                // a stranger's thumbs-down the relay phase would have
                // dropped, and reactions when the pref was off).
                cached.retain(|ev| {
                    !(u16::from(ev.kind) == 7 && (!reaction_notifs || ev.content.trim() == "-"))
                });
                // The chokepoint gates too: the union keeps cached rows in
                // the final page, so a deleted (NIP-09) or expired
                // (NIP-40) cached copy must not paint here either.
                cached.retain(|ev| !nip40::is_expired(ev) && !deletions::is_deleted(ev));
                {
                    let muted = this.muted.lock();
                    cached.retain(|ev| {
                        !muted.contains(&ev.pubkey)
                            && !muted.contains(&crate::notifications::actor(ev))
                    });
                }
                // The WoT tier (WS4): out-of-network reactions/reposts come
                // out as receipts — the cached phase's list rides the same
                // gates the relay phase wears (the phase-equality rule
                // above). The final union re-splits; the receipts store
                // holds the union.
                let (kept, mut cached_suppressed) = split_wot_tier(cached, false);
                let mut cached = kept;
                // Each query above has its own order (replies come oldest
                // first), and the page shows them as they come (D184).
                newest_first(&mut cached);
                let profiles = Self::profiles_for(&active, &cached).await;
                // A clone rides the instant paint; `cached` stays here
                // for the final union (below) — the second emit must be
                // a SUPERSET of the first, never a replacement.
                let _ = tx.send(FeedEvent::Notifications(cached.clone(), profiles));

                let since = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
                    .saturating_sub(7 * 86400);

                // Mentions (#p=me) and replies (#e=my notes): PARALLEL.
                // (The pref was already read for the cached phase — no
                // second disk read here.)
                let mut mention_kinds =
                    vec![Kind::TextNote, Kind::Custom(1111), Kind::Custom(9735)];
                if reaction_notifs {
                    mention_kinds.push(Kind::Reaction);
                }
                let mention_q = Box::pin(
                    active.pool.get(
                        Filter::new()
                            .kinds(mention_kinds)
                            .pubkeys([me])
                            .since(Timestamp::from(since))
                            .limit(200),
                    ),
                );
                let reply_q = if ids.is_empty() {
                    None
                } else {
                    Some(Box::pin(
                        active.pool.get(
                            Filter::new()
                                .kinds([Kind::TextNote, Kind::Custom(1111)])
                                .events(ids.clone())
                                .since(Timestamp::from(since))
                                .limit(200),
                        ),
                    ))
                };
                let poll_ids: Vec<EventId> = my_notes
                    .iter()
                    .filter(|e| u16::from(e.kind) == 1068)
                    .map(|e| e.id)
                    .collect();
                let vote_q = Box::pin(async {
                    if poll_ids.is_empty() {
                        return Default::default();
                    }
                    let mut f = Filter::new()
                        .kind(Kind::Custom(1018))
                        .since(Timestamp::from(since))
                        .limit(200);
                    for id in poll_ids {
                        f = f.event(id);
                    }
                    active.pool.get(f).await.unwrap_or_default()
                });
                // NIP-18 reach (this task): reposts of my notes (kind 6,
                // or 16 for the verticals) arrive #e-tagged; a QUOTE of my
                // note (kind 1/1111 carrying `q`) tags nobody at all —
                // each needs its own query. No pref gate: direct
                // engagement, like a reply.
                let repost_q = if ids.is_empty() {
                    None
                } else {
                    Some(Box::pin(
                        active.pool.get(
                            Filter::new()
                                .kinds([Kind::Repost, Kind::Custom(16)])
                                .events(ids.clone())
                                .since(Timestamp::from(since))
                                .limit(200),
                        ),
                    ))
                };
                let quote_ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                let quote_q = if quote_ids.is_empty() {
                    None
                } else {
                    Some(Box::pin(
                        active.pool.get(
                            Filter::new()
                                .kinds([Kind::TextNote, Kind::Custom(1111)])
                                .custom_tags(SingleLetterTag::LOWERCASE_Q, quote_ids)
                                .since(Timestamp::from(since))
                                .limit(200),
                        ),
                    ))
                };
                let (mentions_res, replies_res, votes_res, reposts_res, quotes_res) = tokio::join!(
                    mention_q,
                    async {
                        match reply_q {
                            Some(q) => q.await.unwrap_or_default(),
                            None => Default::default(),
                        }
                    },
                    vote_q,
                    async {
                        match repost_q {
                            Some(q) => q.await.unwrap_or_default(),
                            None => Default::default(),
                        }
                    },
                    async {
                        match quote_q {
                            Some(q) => q.await.unwrap_or_default(),
                            None => Default::default(),
                        }
                    }
                );
                let mine_events: Vec<Event> = mentions_res
                    .into_iter()
                    .flat_map(|set| set.into_iter())
                    .chain(replies_res)
                    .chain(votes_res)
                    .chain(reposts_res)
                    .chain(quotes_res)
                    .collect();
                // (no explicit save: the SDK persists what it receives)

                // Dedup + drop own + sort desc — as a UNION with the
                // cached paint, not a replacement. The two phases have
                // different memberships (the cached paint is
                // replies/comments/engagement on my recent notes, any age;
                // the relay phase is mentions/replies/votes within the
                // 7-day window), so emitting the relay set ALONE made the
                // list visibly reload on every open: old rows vanished
                // while the window's new ones appeared. The union keeps
                // both: the page paints instantly, then only GROWS as the
                // fresh rows land on top.
                let mut seen = std::collections::HashSet::new();
                let muted = this.muted.lock().clone();
                let mut notifs: Vec<Event> = mine_events
                    .into_iter()
                    .chain(cached)
                    .filter(|ev| {
                        ev.pubkey != me
                            && seen.insert(ev.id)
                            // The @geek gate: the relay's answer to the
                            // #p=me filter must BE about me (the bell
                            // already verified; the page now does too).
                            && notif_about_me(ev, &me, &my_note_ids)
                            && !muted.contains(&ev.pubkey)
                            && !muted.contains(&crate::notifications::actor(ev))
                            // A stranger's thumbs-down is pure agitation
                            // (notifications.ts): never shown. +/emoji stay.
                            && !(u16::from(ev.kind) == 7 && ev.content.trim() == "-")
                    })
                    .collect();
                newest_first(&mut notifs);

                // The tier on the final union, then the receipts store
                // becomes the union of both phases' pulls (deduped by id) —
                // the bell's "N hidden" reads exactly this.
                // `count_velocity = true`: this is the delivering split —
                // the receipts store is written from it, so only its
                // admitted replies feed the velocity counter (a suppressed
                // reply must never count toward the flood verdict; the
                // cached-phase pass above checked the gate without
                // counting).
                let (kept, mut suppressed) = split_wot_tier(notifs, true);
                cached_suppressed.append(&mut suppressed);
                let mut seen_sup = HashSet::new();
                cached_suppressed.retain(|s| seen_sup.insert(s.event.id));
                // RAM wears the same cap as the disk ledger (the memory
                // lens: the boot load and the flusher truncate; the
                // in-memory store must not hold more than it writes).
                cached_suppressed.truncate(SUPPRESSED_CAP);
                *SUPPRESSED.lock() = cached_suppressed;
                suppressed_dirty(); // the receipts ledger persists (D48)
                let notifs = kept;

                let profiles = Self::profiles_for(&active, &notifs).await;

                // Dot state: anything newer than the high-water?
                let high_water = crate::read_state::load().notif;
                let unread = notifs
                    .first()
                    .map(|e| e.created_at.as_secs() > high_water)
                    .unwrap_or(false);

                Ok((notifs, profiles, unread))
            }
            .await;
            match res {
                Ok((notifs, profiles, unread)) => {
                    let _ = tx.send(FeedEvent::Notifications(notifs, profiles));
                    let _ = tx.send(FeedEvent::NotifDot(unread));
                }
                Err(e) => {
                    let _ = tx.send(FeedEvent::Failed(e.to_string()));
                }
            }
        });
        rx
    }

    /// The "Show reactions in notifications" pref (prefs.json
    /// reactionNotifs, default off — render/settings.ts PREF_LABELS).
    pub(super) fn reaction_notifs(&self) -> bool {
        reactions_wanted()
    }

    /// Opening the notifications page advances the high-water (monotonic).
    pub fn mark_notifications_seen(self: &Arc<Self>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        crate::read_state::advance(|s| s.notif = s.notif.max(now));
    }

    /// Reply-presence: per note, who replied (up to 3, earliest first) —
    /// the web app's "faces" hydration (routes/feed.ts getFaces).
    pub fn reply_faces(self: &Arc<Self>, ids: Vec<EventId>) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                let filter = Filter::new()
                    .kind(Kind::TextNote)
                    .events(ids.clone())
                    .limit(600);
                let mut out: Vec<(EventId, Vec<PublicKey>)> = Vec::new();
                let mut per_note: std::collections::HashMap<EventId, Vec<PublicKey>> =
                    std::collections::HashMap::new();
                let id_set: std::collections::HashSet<EventId> = ids.iter().copied().collect();
                let mut replies: Vec<Event> = active
                    .pool
                    .get(filter)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                replies.sort_by_key(|e| e.created_at.as_secs());
                for r in replies {
                    // Parent = last e tag within the requested set.
                    if let Some(pid) = r.tags.event_ids().last().filter(|pid| id_set.contains(pid))
                    {
                        let names = per_note.entry(pid).or_default();
                        if names.len() < 3 && !names.contains(&r.pubkey) {
                            names.push(r.pubkey);
                        }
                    }
                }
                for (id, names) in per_note {
                    out.push((id, names));
                }
                Ok(FeedEvent::Faces(out))
            })
        })
    }

    /// Comment counts per note (the action row's bubble): how many
    /// kind-1 replies + kind-1111 comments name the note as their parent.
    /// One batched relay round (reply_faces' shape — the REQ also
    /// hydrates the store for later thread opens), parent = the last `e`
    /// tag within the requested set (a reply-to-a-reply counts for the
    /// reply, not the note — the same parent rule the faces use).
    /// Addressable parents (pictures with a d tag, articles) are keyed by
    /// ADDRESS, not event id — their counts ride the address-carrying
    /// path, not this one (#32's notifications-door item).
    pub fn comment_counts(
        self: &Arc<Self>,
        targets: Vec<(EventId, crate::nip::comment::CommentTarget)>,
    ) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                // Two filter shapes per page, BOTH batched (one REQ each):
                // a #e OR-list for the event-target rows and #a OR-lists
                // for the addressable rows (a parameterized picture's
                // comment thread hangs off the ADDRESS). The addresses
                // chunk at 8 per filter — the fan-out is bounded by page
                // size, not by row count (audit usage/security: the old
                // per-row REQ fired one subscription per picture row, and
                // Bookmarks mode had no page bound at all). custom_tags
                // serializes a NIP-01 OR list — the same form the quotes
                // fetch rides (.custom_tags(LOWERCASE_Q, ...)).
                let mut ids: Vec<EventId> = Vec::new();
                let mut addrs: Vec<String> = Vec::new();
                let mut addr_rows: std::collections::HashMap<String, EventId> =
                    std::collections::HashMap::new();
                for (row, t) in &targets {
                    match t {
                        crate::nip::comment::CommentTarget::Event { .. } => ids.push(*row),
                        _ => {
                            let a = t
                                .address_string()
                                .expect("only the Address arm falls out of for_event's else");
                            addrs.push(a.clone());
                            addr_rows.insert(a, *row);
                        }
                    }
                }
                let mut filters = Vec::new();
                if !ids.is_empty() {
                    filters.push(
                        Filter::new()
                            .kinds([Kind::TextNote, Kind::Custom(1111)])
                            .events(ids)
                            .limit(crate::outbox::QUERY_LIMIT),
                    );
                }
                const ADDR_CHUNK: usize = 8;
                for chunk in addrs.chunks(ADDR_CHUNK) {
                    filters.push(
                        Filter::new()
                            .kind(Kind::Custom(1111))
                            .custom_tags(SingleLetterTag::LOWERCASE_A, chunk.iter().cloned())
                            .limit(crate::outbox::QUERY_LIMIT),
                    );
                }
                // The shapes fetch concurrently (each READ_BUDGET-bounded);
                // the tally dedups by id — a both-shapes comment comes back
                // from two filters.
                let gets: Vec<_> = filters.into_iter().map(|f| active.pool.get(f)).collect();
                let rows: Vec<Event> = futures_util::future::join_all(gets)
                    .await
                    .into_iter()
                    .flat_map(|r| r.unwrap_or_default())
                    .collect();
                // The bubble counts what the thread shows by default
                // (D112): a spam reply the thread veils or collapses must
                // not read as "1 reply".
                let collapse_on = crate::filter::thread_collapse_on();
                let rows: Vec<Event> = rows
                    .into_iter()
                    .filter(|r| !crate::filter::reply_held(r, collapse_on))
                    .collect();
                Ok(FeedEvent::CommentCounts(
                    count_comment_targets(rows, &targets).into_iter().collect(),
                ))
            })
        })
    }

    /// Does the following feed hold notes newer than the last home view?
    /// (Quiet-dot poll — the store answers, no relays.)
    pub fn feed_dot(self: &Arc<Self>) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                // Same probe as refresh (newest_created_at docs): the
                // all-kinds page materialized one event per author-kind
                // pair per poll.
                let newest = active
                    .pool
                    .store
                    .newest_created_at(&active.follows)
                    .await
                    .map_err(|e| LoginError::Resume(e.to_string()))?;
                Ok(FeedEvent::NotifDot(
                    newest
                        .map(|t| t > crate::read_state::load().feed_seen)
                        .unwrap_or(false),
                ))
            })
        })
    }

    /// Home opened: the feed is seen up to now (monotonic).
    pub fn mark_feed_seen(self: &Arc<Self>) {
        crate::read_state::advance(|s| s.feed_seen = s.feed_seen.max(now_secs()));
    }

    /// Export the user's list events (kinds 3/10000/10002/10003) as raw
    /// signed JSON (the list-backup.ts export): the newest of each that
    /// the relays or the store have. The relays' answer alone can hold
    /// several versions, and the oldest used to win (D134).
    pub fn export_lists(self: &Arc<Self>) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                let me = active.me();
                let kinds = [
                    Kind::ContactList,
                    Kind::Custom(10000),
                    Kind::Custom(10002),
                    Kind::Custom(10003),
                ];
                let filter = Filter::new().author(me).kinds(kinds);
                // The SDK saves what it receives; the store keeps the newest.
                let _ = active.pool.get(filter).await;
                let mut events: Vec<Event> = Vec::new();
                for kind in kinds {
                    let newest = active.pool.store.latest_by_kind(me, kind).await;
                    events.extend(newest.map_err(|e| LoginError::Other(e.to_string()))?);
                }
                let json = serde_json::to_string_pretty(&events)
                    .map_err(|e| LoginError::Resume(e.to_string()))?;
                Ok(FeedEvent::BackupJson(json))
            })
        })
    }

    /// Restore from a backup: re-sign each event fresh (list-backup.ts:
    /// replace = same tags/content, new created_at) and publish.
    pub fn import_lists(self: &Arc<Self>, json: String) -> PublishRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let res: Result<u32> = async {
                let active = this.active().await?;
                let me = active.me();
                let events: Vec<Event> = serde_json::from_str(&json)
                    .map_err(|e| LoginError::Resume(format!("bad backup: {e}")))?;
                let mut n = 0;
                for ev in events {
                    if ev.pubkey != me {
                        continue; // only restore own lists
                    }
                    let unsigned = UnsignedEvent::new(
                        me,
                        Timestamp::now(),
                        ev.kind,
                        ev.tags.clone().to_vec(),
                        ev.content.clone(),
                    );
                    let signed = active.sign_report(unsigned).await?;
                    Self::commit(&active, &signed, &tx).await?;
                    n += 1;
                }
                Ok(n)
            }
            .await;
            match res {
                Ok(n) => {
                    let _ = tx.send(PublishEvent::Restored(n));
                }
                Err(e) => {
                    let _ = tx.send(PublishEvent::Failed {
                        token: 0,
                        error: e.to_string(),
                    });
                }
            }
        });
        rx
    }

    /// Publish a comment (top-level when `parent` is None, else a reply).
    /// `imetas` (the uploaded NIP-92 arrays) ride the kind-1111 when the
    /// comment carries media — NIP-92 is event-kind agnostic, and dropping
    /// them here would silently lose an attachment on every reply to a
    /// non-kind-1 root (issue #3 WS1).
    pub fn comment(
        self: &Arc<Self>,
        content: String,
        target: crate::nip::comment::CommentTarget,
        parent: Option<Event>,
        mentions: Vec<PublicKey>,
        imetas: Vec<Vec<String>>,
    ) -> PublishRx {
        let core = Arc::clone(self);
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                let mut tags = match &parent {
                    Some(p) => crate::nip::comment::reply_tags(p, &target),
                    None => target.root_tags(),
                };
                let mut seen_p: Vec<String> = tags
                    .iter()
                    .filter(|t| t.as_slice().first().map(String::as_str) == Some("p"))
                    .filter_map(|t| t.as_slice().get(1).cloned())
                    .collect();
                for who in mentions {
                    let hex = who.to_string();
                    if hex != active.me().to_string() && !seen_p.contains(&hex) {
                        seen_p.push(hex.clone());
                        tags.push(Tag::public_key(who));
                    }
                }
                for m in &imetas {
                    if m.len() >= 2 && m[0] == "imeta" {
                        tags.push(Tag::custom("imeta", m[1..].iter()));
                    }
                }
                tags.push(Tag::custom("client", ["satori-desktop"]));
                let unsigned = UnsignedEvent::new(
                    active.me(),
                    Timestamp::now(),
                    Kind::Custom(1111),
                    tags,
                    Self::content_with_media_urls(content, &imetas),
                );
                let signed = active.sign_report(unsigned).await?;
                // Same undo window as notes (the reply toast is the note
                // toast — one seam, hold_and_commit).
                match active.undo.hold_duration() {
                    Some(hold) => {
                        let token = core.hold_seq.fetch_add(1, Ordering::SeqCst);
                        let _ = tx.send(PublishEvent::Held {
                            token,
                            event: signed.clone(),
                            hold_secs: hold.as_secs(),
                        });
                        core.hold_and_commit(
                            Arc::new(active.clone()),
                            token,
                            signed,
                            hold,
                            tx.clone(),
                        )
                        .await;
                    }
                    None => {
                        Self::commit(active, &signed, tx).await?;
                    }
                }
                Ok(())
            })
        })
    }

    /// Tallies for a poll: kind:1018 ballots #e=poll id. The read relays
    /// answer first, then the poll's own (NIP-88), so a slow one never
    /// holds up the rest.
    pub fn poll_votes(self: &Arc<Self>, poll: &Event) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        let poll = poll.clone();
        self.rt.spawn(async move {
            let Ok(active) = this.active().await else {
                return;
            };
            let fetched = active.pool.get(Self::ballot_filter(&poll)).await;
            let mut votes: Vec<Event> = fetched.unwrap_or_default().into_iter().collect();
            Self::send_poll_votes(&active, &poll, &votes, &tx).await;
            let more = Self::ask_poll_relays(&active, &poll).await;
            if !more.is_empty() {
                votes.extend(more);
                Self::send_poll_votes(&active, &poll, &votes, &tx).await;
            }
        });
        rx
    }

    /// Everyone's ballots in a poll.
    fn ballot_filter(poll: &Event) -> Filter {
        Filter::new()
            .kind(Kind::Custom(1018))
            .event(poll.id)
            .limit(crate::outbox::QUERY_LIMIT)
    }

    /// Ballots on the relays the poll names. Its author picks them, so
    /// they are only ever asked for everyone's: a filter for our own
    /// would tell them who scrolled past. A few polls at a time.
    async fn ask_poll_relays(active: &Active, poll: &Event) -> Vec<Event> {
        static ASKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
        let pool = &active.pool;
        let mut relays = crate::routing::poll_relays(pool, poll);
        let read: Vec<String> = pool
            .read_relays()
            .iter()
            .map(|url| crate::outbox::relay_key(url))
            .collect();
        relays.retain(|url| !read.contains(url));
        if relays.is_empty() {
            return Vec::new();
        }
        let Ok(_permit) = ASKS.acquire().await else {
            return Vec::new();
        };
        pool.trim_routed().await;
        let votes = pool.get_from(&relays, &Self::ballot_filter(poll)).await;
        votes.into_iter().collect()
    }

    /// The tally, and our own ballot if one is among them. Saved ballots
    /// count too: ours may not have reached a relay we asked, or may be
    /// newer than the fetch.
    async fn send_poll_votes(
        active: &Active,
        poll: &Event,
        fetched: &[Event],
        tx: &mpsc::UnboundedSender<FeedEvent>,
    ) {
        let store = &active.pool.store;
        let saved = store.poll_ballots(vec![poll.id], None).await;
        let mut votes = saved.unwrap_or_default();
        votes.extend_from_slice(fetched);
        let tally = crate::nip::poll::tally(poll, &votes);
        let _ = tx.send(FeedEvent::PollVotes(tally));
        if let Some(mine) = crate::nip::poll::picked(poll, &votes, &active.me()) {
            let _ = tx.send(FeedEvent::OwnBallots(vec![(poll.id, mine)]));
        }
    }

    /// The user's own ballots in these polls: what the store has at once,
    /// then again after one ask (for the whole page) of the relays we
    /// read and write, for votes cast in other apps.
    pub fn own_ballots(self: &Arc<Self>, polls: Vec<Event>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            // A lookup that fails leaves the polls as they are.
            if let Ok(active) = this.active().await {
                Self::load_own_ballots(&active, &polls, &tx).await;
            }
        });
        rx
    }

    async fn load_own_ballots(
        active: &Active,
        polls: &[Event],
        tx: &mpsc::UnboundedSender<FeedEvent>,
    ) {
        let me = active.me();
        let store = &active.pool.store;
        let ids: Vec<EventId> = polls.iter().map(|p| p.id).collect();
        let send = |votes: &[Event]| {
            let mine: Vec<(EventId, Vec<String>)> = polls
                .iter()
                .filter_map(|p| Some((p.id, crate::nip::poll::picked(p, votes, &me)?)))
                .collect();
            if !mine.is_empty() {
                let _ = tx.send(FeedEvent::OwnBallots(mine));
            }
        };
        let saved = store.poll_ballots(ids.clone(), Some(me)).await;
        send(&saved.unwrap_or_default());

        let mut relays: std::collections::BTreeSet<String> = active
            .write_relays
            .iter()
            .chain(&active.read_relays)
            .cloned()
            .collect();
        if relays.is_empty() {
            // The first page of a launch beats the session's relay lists.
            let list = store.latest_by_kind(me, Kind::RelayList).await;
            if let Ok(Some(ev)) = list {
                let list = crate::outbox::parse_relay_list(&ev);
                relays.extend(list.write.into_iter().chain(list.read));
            }
        }
        if relays.is_empty() {
            // No relay list: votes went to the indexers.
            relays.extend(active.pool.read_relays());
        }
        let relays: Vec<String> = relays.into_iter().collect();
        let filter = Filter::new()
            .kind(Kind::Custom(1018))
            .author(me)
            .events(ids.clone())
            .limit(crate::outbox::QUERY_LIMIT);
        let budget = std::time::Duration::from_secs(5);
        let fetched = active.pool.fetch_answered(&relays, filter, budget).await;
        let mut votes = fetched.events;
        votes.retain(|ev| !crate::deletions::is_deleted(ev));
        // Read the store again: a vote cast during the fetch is newer.
        let saved = store.poll_ballots(ids, Some(me)).await;
        votes.extend(saved.unwrap_or_default());
        send(&votes);
    }

    /// A zap goal's raised total (NIP-75): the receipts that name the
    /// goal's coordinate in their `a` tag, summed. The goal rides in (the
    /// view has it in hand); the store/network ask is receipts-only, `a`
    /// -scoped so other goals' receipts never land here.
    pub fn goal_progress(self: &Arc<Self>, goal: &Event) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        let goal = goal.clone();
        self.rt.spawn(async move {
            let res: Result<u64> = async {
                let coord = match crate::nip::goal::coordinate(&goal) {
                    Some(c) => c,
                    None => return Ok(0),
                };
                let active = this.active().await?;
                let filter = Filter::new()
                    .kind(Kind::Custom(9735))
                    .custom_tag(SingleLetterTag::LOWERCASE_A, coord)
                    .limit(crate::outbox::QUERY_LIMIT);
                let receipts: Vec<Event> = active
                    .pool
                    .get(filter)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                // (no explicit save: the SDK persists what it receives)
                Ok(crate::nip::goal::raised_msat(&goal, &receipts))
            }
            .await;
            match res {
                Ok(msat) => {
                    let _ = tx.send(FeedEvent::GoalMsat(goal.id, msat));
                }
                Err(e) => {
                    let _ = tx.send(FeedEvent::Failed(e.to_string()));
                }
            }
        });
        rx
    }

    /// Vote in a poll (NIP-88 kind:1018; re-voting replaces your ballot).
    pub fn poll_vote(self: &Arc<Self>, poll: &Event, option_ids: Vec<String>) -> PublishRx {
        let poll = poll.clone();
        let live = self.live.clone();
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                // The vote's e tag hints the poll author's most-recent
                // seen relay (actions.ts:118) so clients that never saw
                // the poll can still ask where it lives.
                let mut tags = vec![
                    seen::hint_tag(poll.id, &poll.pubkey),
                    Tag::public_key(poll.pubkey),
                ];
                for opt in option_ids {
                    tags.push(Tag::custom("response", [opt]));
                }
                let unsigned =
                    UnsignedEvent::new(active.me(), Timestamp::now(), Kind::Custom(1018), tags, "");
                let signed = active.sign_report(unsigned).await?;
                // Routing (and a retry after a restart) reads the poll's
                // relays from the store. A reposted poll is only JSON
                // inside the repost, so check it before saving it.
                if poll.verify().is_ok() {
                    let _ = active.pool.store.save(&poll).await;
                }
                // Saved first, and queued if no relay takes it: either
                // way the ballot is in, so every open page shows it.
                let sent = Self::commit(active, &signed, tx).await;
                let _ = live.send(super::Live::Voted(poll.id));
                sent
            })
        })
    }

    /// RSVP to a calendar event (NIP-52 kind:31925).
    pub fn rsvp(self: &Arc<Self>, calendar: &Event, status: &str) -> PublishRx {
        let calendar = calendar.clone();
        let status = status.to_string();
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                let data = crate::nip::calendar::parse(&calendar)
                    .ok_or_else(|| LoginError::Resume("bad calendar event".into()))?;
                let unsigned = UnsignedEvent::new(
                    active.me(),
                    Timestamp::now(),
                    Kind::Custom(31925),
                    crate::nip::calendar::rsvp_tags(&calendar, &data, &status),
                    "",
                );
                let signed = active.sign_report(unsigned).await?;
                Self::commit(active, &signed, tx).await?;
                Ok(())
            })
        })
    }

    /// Repost (NIP-18): kind 6 for notes, kind 16 + a `k` tag for anything
    /// else — and the same undo window as every publish (hold_and_commit;
    /// the shell's toast carries the countdown and the Undo).
    pub fn repost(self: &Arc<Self>, target: &Event) -> PublishRx {
        let core = Arc::clone(self);
        let target = target.clone();
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                let note = u16::from(target.kind) == 1;
                let mut tags = vec![
                    seen::hint_tag(target.id, &target.pubkey),
                    Tag::public_key(target.pubkey),
                ];
                if !note {
                    tags.push(Tag::custom("k", [u16::from(target.kind).to_string()]));
                }
                let unsigned = UnsignedEvent::new(
                    active.me(),
                    Timestamp::now(),
                    if note { Kind::Repost } else { Kind::Custom(16) },
                    tags,
                    format!("nostr:{}", target.id.to_bech32().unwrap_or_default()),
                );
                let signed = active.sign_report(unsigned).await?;
                // Same undo window as every publish (hold_and_commit — the
                // comment/poll_vote shape; the audit's duplication lens:
                // this was the 15th site the #81 collapse missed).
                match active.undo.hold_duration() {
                    Some(hold) => {
                        let token = core.hold_seq.fetch_add(1, Ordering::SeqCst);
                        let _ = tx.send(PublishEvent::Held {
                            token,
                            event: signed.clone(),
                            hold_secs: hold.as_secs(),
                        });
                        core.hold_and_commit(
                            Arc::new(active.clone()),
                            token,
                            signed,
                            hold,
                            tx.clone(),
                        )
                        .await;
                    }
                    None => {
                        Self::commit(active, &signed, tx).await?;
                        core.note_own_published(active, &signed);
                    }
                }
                Ok(())
            })
        })
    }

    /// Take back your repost of `target`: one NIP-09 deletion naming each
    /// of your reposts of it, as `unreact` does for reactions. Fails if
    /// you have none.
    pub fn unrepost(self: &Arc<Self>, target: EventId) -> PublishRx {
        let core = Arc::clone(self);
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                let mine: Vec<Event> = active
                    .pool
                    .store
                    .own_reposts(active.me())
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|ev| !deletions::is_deleted(ev))
                    .collect();
                let (ids, kinds) = reposts_of(&mine, target);
                if ids.is_empty() {
                    return Err(crate::error::LoginError::Other(
                        "There's no repost of yours to take back.".into(),
                    ));
                }
                let mut tags: Vec<Tag> = ids.iter().map(|id| Tag::event(*id)).collect();
                for k in kinds {
                    tags.push(Tag::custom("k", [k.to_string()]));
                }
                let unsigned = UnsignedEvent::new(
                    active.me(),
                    Timestamp::now(),
                    Kind::EventDeletion,
                    tags,
                    "",
                );
                let signed = active.sign_report(unsigned).await?;
                Self::commit(active, &signed, tx).await?;
                deletions::record(&signed, true);
                for id in &ids {
                    let _ = active.pool.store.delete_event(*id).await;
                }
                let _ = core.with_session(active, |_| core.own_reposted.lock().remove(&target));
                Ok(())
            })
        })
    }

    /// Remember what one of your events did once it has gone out, so a
    /// reposted post reads as reposted without waiting for a relay to echo
    /// the repost back (the live subscription's own-event branch, early).
    pub(super) fn note_own_published(&self, active: &Active, event: &Event) {
        if matches!(u16::from(event.kind), 6 | 16)
            && let Some(target) = event.tags.event_ids().next()
        {
            let _ = self.with_session(active, |_| self.own_reposted.lock().insert(target));
        }
    }

    /// Resolve a note/nevent bech32 to its event (embed/quote previews).
    pub fn event_by_id_dech32(self: &Arc<Self>, bech32: &str) -> FeedRx {
        use nostr::prelude::*;
        match Nip19::from_bech32(bech32) {
            // The nevent carries author + relay hints when the publisher
            // was polite (NIP-01 recommends both) — resolveEvent uses
            // them to skip the indexer fallback entirely.
            Ok(Nip19::Event(e)) => self.event_by_id(
                e.event_id,
                e.relays.iter().map(|r| r.to_string()).collect(),
                e.author,
            ),
            Ok(Nip19::EventId(id)) => self.event_by_id(id, Vec::new(), None),
            // An naddr (an attestation's addressable target): the newest
            // version at the coordinate.
            Ok(Nip19::Coordinate(c)) => self.event_by_address_hinted(
                u16::from(c.coordinate.kind),
                c.coordinate.public_key,
                c.coordinate.identifier,
                c.relays.iter().map(|r| r.to_string()).collect(),
            ),
            _ => {
                let (tx, rx) = mpsc::unbounded_channel();
                let _ = tx.send(FeedEvent::One(None, None));
                rx
            }
        }
    }

    /// Resolve one event by id (repost targets); None if unknown everywhere.
    /// Batch-resolve reply parents (the timeline's context whisper): store
    /// first, then one by-id relay round trip for the misses. Emits
    /// FeedEvent::Parents with whatever resolved — misses (deleted parents,
    /// relay gaps) just don't resolve, and the whisper degrades.
    /// The signed-in identity's pubkey hex, if any — views use it to
    /// phrase "your note" vs "{name}'s note" (the notifications whisper).
    pub fn me(&self) -> Option<String> {
        self.active
            .lock()
            .as_ref()
            .map(|a| a.session.pubkey.clone())
    }

    pub fn load_parents(self: &Arc<Self>, ids: Vec<String>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let mut resolved: std::collections::HashMap<String, ParentNote> =
                std::collections::HashMap::new();
            let _: Result<()> = async {
                let active = this.active().await?;
                // Parents key by hex id OR coordinate ("kind:author:d" —
                // NIP-22 address parents have no event id to resolve; the
                // coordinate's replaceable pointer is the target).
                let mut want: Vec<EventId> = Vec::new();
                let mut coords: Vec<(u16, PublicKey, String)> = Vec::new();
                for id in &ids {
                    if let Ok(eid) = EventId::from_hex(id) {
                        want.push(eid);
                    } else if let Some(crate::nip::comment::Ref::Address { kind, author, d }) =
                        crate::nip::comment::Ref::from_coordinate(id)
                    {
                        coords.push((kind, author, d));
                    }
                }
                let mut events: Vec<Event> = Vec::new();
                for id in &want {
                    // The store hit path wears the same gates as the
                    // network one (the chokepoint): expired or
                    // author-deleted parents don't resolve — the whisper
                    // degrades, which is the point.
                    if let Some(ev) = active.pool.store.event_by_id(*id).await.ok().flatten()
                        && !nip40::is_expired(&ev)
                        && !deletions::is_deleted(&ev)
                    {
                        events.push(ev);
                    }
                }
                for (kind, author, d) in &coords {
                    let k = Kind::from_u16(*kind);
                    if let Ok(Some(ev)) = active.pool.store.latest_by_kind_d(*author, k, d).await
                        && !nip40::is_expired(&ev)
                        && !deletions::is_deleted(&ev)
                    {
                        events.push(ev);
                    }
                }
                let have: HashSet<EventId> = events.iter().map(|e| e.id).collect();
                let missing: Vec<EventId> = want
                    .iter()
                    .filter(|id| !have.contains(id))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    // feeds.ts fetchEventsByIds: a TARGETED query on the
                    // indexers (parents' authors are unknown until they
                    // resolve, so seen-on can't narrow this one). Split at
                    // the REQ ceiling (WS1: OutboxRouter.kt
                    // MAX_ETAGS_PER_FILTER — big relays reject oversized
                    // filters).
                    let fallback: Vec<String> = crate::pool::indexers();
                    for id_shard in outbox::chunk(&missing, outbox::MAX_ETAGS_PER_FILTER) {
                        let n = id_shard.len();
                        let filter = Filter::new().ids(id_shard).limit(n);
                        let fetched: Vec<Event> = active
                            .pool
                            .get_from(&fallback, &filter)
                            .await
                            .into_iter()
                            .collect();
                        // (no explicit save: the SDK persists what it receives)
                        events.extend(fetched);
                    }
                }
                // Coordinate misses: one filter per coordinate (they're
                // rare — only comments on addressable parents land here),
                // on the indexers. Concurrent (audit: the serial loop was
                // up to 60 sequential indexer round-trips inside one
                // spawned task — one comment-heavy thread on addressable
                // parents stalled the whole ask; the shape count() uses).
                let misses = futures_util::future::join_all(coords.iter().filter_map(
                    |(kind, author, d)| {
                        // A store hit already resolved this coordinate.
                        if events.iter().any(|e| {
                            u16::from(e.kind) == *kind
                                && e.pubkey == *author
                                && e.tags.identifier().as_deref() == Some(d.as_str())
                        }) {
                            return None;
                        }
                        let k = Kind::from_u16(*kind);
                        let filter = Filter::new().kind(k).author(*author).identifier(d).limit(1);
                        let pool = &active.pool;
                        Some(async move {
                            let fetched = pool.get_from(&crate::pool::indexers(), &filter).await;
                            // (no explicit save: the SDK persists what it
                            // receives)
                            fetched
                                .into_iter()
                                .filter(|ev| !nip40::is_expired(ev) && !deletions::is_deleted(ev))
                                .collect::<Vec<_>>()
                        })
                    },
                ))
                .await;
                for batch in misses {
                    events.extend(batch);
                }
                for ev in &events {
                    let snippet = plain_snippet(&ev.content, 140);
                    resolved.insert(
                        ev.id.to_string(),
                        ParentNote {
                            author: ev.pubkey,
                            snippet,
                        },
                    );
                }
                // The coordinate parents key by the coordinate (the string
                // notif_parent_id returned), not the event id.
                for (kind, author, d) in &coords {
                    let key = format!("{kind}:{author}:{d}");
                    // The newest version when several came back (#104).
                    let versions = events.iter().filter(|e| {
                        u16::from(e.kind) == *kind
                            && e.pubkey == *author
                            && e.tags.identifier().as_deref() == Some(d.as_str())
                    });
                    if let Some(ev) = crate::edits::newest(versions.cloned()) {
                        resolved.insert(
                            key,
                            ParentNote {
                                author: ev.pubkey,
                                snippet: plain_snippet(&ev.content, 140),
                            },
                        );
                    }
                }
                Ok(())
            }
            .await;
            if !resolved.is_empty() {
                let _ = tx.send(FeedEvent::Parents(resolved));
            }
        });
        rx
    }

    /// One event by id: the store, then the author's declared write
    /// relays + where we've seen them (+ hints), then the indexers;
    /// NIP-40/NIP-09 screened. Shared by `event_by_id` and the thread's
    /// ancestor walk.
    pub(super) async fn resolve_event(
        self: &Arc<Self>,
        active: &Active,
        id: EventId,
        hints: Vec<String>,
        author: Option<PublicKey>,
    ) -> Option<Event> {
        let this = self;
        let cached = active.pool.store.event_by_id(id).await.ok().flatten();
        match cached {
            Some(ev) => Some(ev),
            None => {
                // feeds.ts resolveEvent: with a known author, race
                // their DECLARED write relays + the relays we've
                // empirically SEEN them on (+ nevent hints) first —
                // read-dead relays dropped, a get against one just
                // burns its share of the race. The big indexers are
                // the fallback (an aggregator that can miss), not
                // the primary.
                let filter = Filter::new().id(id).limit(1);
                let mut primary = hints.clone();
                if let Some(pk) = author {
                    let lists = active.pool.relay_lists(&[pk]).await;
                    if let Some(list) = lists.get(&pk.to_string()) {
                        primary.extend(list.write.iter().cloned());
                    }
                    primary.extend(seen::for_pubkey(&pk));
                }
                primary.retain(|u| !relay_latency::is_read_dead(u));
                primary.sort();
                primary.dedup();
                let mut ev = if primary.is_empty() {
                    None
                } else {
                    active
                        .pool
                        .get_from(&primary, &filter)
                        .await
                        .into_iter()
                        .next()
                };
                if ev.is_none() {
                    let mut fallback = hints;
                    fallback.extend(crate::pool::indexers());
                    fallback.sort();
                    fallback.dedup();
                    ev = active
                        .pool
                        .get_from(&fallback, &filter)
                        .await
                        .into_iter()
                        .next();
                }
                // NIP-40 + NIP-09 re-check on the resolution (the
                // pool chokepoint covers the network paths; the
                // STORE hit needs this gate — a long-lived cache
                // can serve an event that expired mid-retention
                // or was deleted after it landed). A deleted
                // event also earns one background sweep: ask the
                // relays for its tombstone (at most once per TTL
                // per id — deletions.ts checkDeletions) so the
                // NEXT open reflects it.
                let ev = ev.filter(|e| !nip40::is_expired(e) && !deletions::is_deleted(e));
                if let Some(resolved) = &ev
                    && deletions::should_check(&resolved.id.to_string())
                {
                    let pool = Arc::clone(&active.pool);
                    let sweep = Filter::new()
                        .kind(Kind::EventDeletion)
                        .event(resolved.id)
                        .limit(50);
                    // Phase 2 (NIP-65/#32): the tombstone ask goes
                    // to the relays the ORIGINAL was seen on (the
                    // per-event sidecar) — the places a deletion
                    // would have been published to and seen — with
                    // the blanket read-set req (pool.get) as the
                    // fallback when we've never seen it with
                    // attribution.
                    let seen_on = seen_event::for_event(&resolved.id);
                    this.rt.spawn(async move {
                        if seen_on.is_empty() {
                            // The chokepoint inside get() records
                            // whatever comes back; nothing else to
                            // do with the (filtered) result.
                            let _ = pool.get(sweep).await;
                        } else {
                            let _ = pool.get_from(&seen_on, &sweep).await;
                        }
                    });
                }
                ev
            }
        }
    }

    pub fn event_by_id(
        self: &Arc<Self>,
        id: EventId,
        hints: Vec<String>,
        author: Option<PublicKey>,
    ) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                let ev = this.resolve_event(active, id, hints, author).await;
                let profile = match &ev {
                    Some(ev) => {
                        let authors = [ev.pubkey];
                        let cached = active
                            .pool
                            .store
                            .profiles(&authors)
                            .await
                            .unwrap_or_default();
                        let mut p: Option<Profile> =
                            cached.iter().filter_map(Profile::from_event).next();
                        if p.is_none() {
                            let filter = Filter::new()
                                .kind(Kind::Metadata)
                                .author(ev.pubkey)
                                .limit(1);
                            for meta in active.pool.get(filter).await.unwrap_or_default() {
                                if p.is_none() {
                                    p = Profile::from_event(&meta);
                                }
                            }
                        }
                        p
                    }
                    None => None,
                };
                Ok(FeedEvent::One(ev, profile))
            })
        })
    }

    /// The newest version of an addressable event: the store, then the
    /// relays. Expired and deleted ones don't count, in the store either.
    /// The relays are `resolve_event`'s: the naddr's hints, the author's
    /// declared write relays and the ones we've seen them on, then the
    /// pool's own set. Before, only the pool's set was asked, so an
    /// address kept on its author's relays alone never resolved.
    pub(super) async fn resolve_address(
        &self,
        active: &Active,
        kind: u16,
        author: PublicKey,
        d: &str,
        hints: Vec<String>,
    ) -> Option<Event> {
        let stored = active
            .pool
            .store
            .latest_by_kind_d(author, Kind::from_u16(kind), d)
            .await
            .ok()
            .flatten()
            .filter(|e| !nip40::is_expired(e) && !deletions::is_deleted(e));
        if stored.is_some() {
            return stored;
        }
        let filter = Filter::new()
            .author(author)
            .kind(Kind::from_u16(kind))
            .identifier(d)
            .limit(1);
        let mut primary = hints;
        let lists = active.pool.relay_lists(&[author]).await;
        if let Some(list) = lists.get(&author.to_string()) {
            primary.extend(list.write.iter().cloned());
        }
        primary.extend(seen::for_pubkey(&author));
        primary.retain(|u| !relay_latency::is_read_dead(u));
        primary.sort();
        primary.dedup();
        // Both at once: a relay that doesn't answer costs one read budget,
        // not two.
        let hinted = async {
            if primary.is_empty() {
                std::collections::BTreeSet::new()
            } else {
                active.pool.get_from(&primary, &filter).await
            }
        };
        let (hinted, pooled) = tokio::join!(hinted, active.pool.get(filter.clone()));
        let mut fetched: Vec<Event> = hinted.into_iter().collect();
        fetched.extend(pooled.unwrap_or_default());
        // Relays can answer with several versions, and the set is ordered
        // by id, not date (#104). Only events at this address count.
        crate::edits::newest_at(fetched, kind, &author, d)
    }

    /// One addressable event by (kind, author, d) — naddr resolution.
    pub fn event_by_address(
        self: &Arc<Self>,
        kind: u16,
        author: PublicKey,
        identifier: String,
    ) -> FeedRx {
        self.event_by_address_hinted(kind, author, identifier, Vec::new())
    }

    /// `event_by_address` with an naddr's relay hints asked first (an
    /// Attestr link names the relay that keeps the attestation).
    pub fn event_by_address_hinted(
        self: &Arc<Self>,
        kind: u16,
        author: PublicKey,
        identifier: String,
        hints: Vec<String>,
    ) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                let ev = this
                    .resolve_address(active, kind, author, &identifier, hints)
                    .await;
                // (no explicit save: the SDK persists what it receives)
                let profile = match &ev {
                    Some(ev) => {
                        let authors = [ev.pubkey];
                        let cached = active
                            .pool
                            .store
                            .profiles(&authors)
                            .await
                            .unwrap_or_default();
                        let mut p: Option<Profile> =
                            cached.iter().filter_map(Profile::from_event).next();
                        if p.is_none() {
                            let f = Filter::new()
                                .kind(Kind::Metadata)
                                .author(ev.pubkey)
                                .limit(1);
                            for meta in active.pool.get(f).await.unwrap_or_default() {
                                if p.is_none() {
                                    p = Profile::from_event(&meta);
                                }
                            }
                        }
                        p
                    }
                    None => None,
                };
                if let Some(p) = &profile {
                    this.absorb_profiles(std::slice::from_ref(p));
                }
                Ok(FeedEvent::One(ev, profile))
            })
        })
    }
}

/// Your reposts of `target` (the repost's first `e` tag names what it
/// reposts, as load_own_sets reads it), and the kinds they are, for the
/// deletion's `k` tags.
fn reposts_of(mine: &[Event], target: EventId) -> (Vec<EventId>, Vec<u16>) {
    let mut ids = Vec::new();
    let mut kinds = Vec::new();
    for ev in mine {
        if ev.tags.event_ids().next() == Some(target) {
            ids.push(ev.id);
            let k = u16::from(ev.kind);
            if !kinds.contains(&k) {
                kinds.push(k);
            }
        }
    }
    (ids, kinds)
}

#[cfg(test)]
mod poll_tests {
    use super::super::drafts::tests::{finish, signed_in};
    use super::*;
    use crate::test_relay::pool_with_mock;

    #[tokio::test]
    async fn votes_cast_before_are_found_again() {
        let (_guard, mock, pool, url) = pool_with_mock("own-ballots").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let author = Signer::Local(Keys::generate());
        let mut polls = Vec::new();
        for question in ["saved here", "from another app", "no vote"] {
            let pk = match &author {
                Signer::Local(keys) => keys.public_key(),
                _ => unreachable!(),
            };
            let tags = [
                Tag::custom("option", ["y", "yes"]),
                Tag::custom("option", ["n", "no"]),
            ];
            let poll = UnsignedEvent::new(pk, Timestamp::now(), Kind::Custom(1068), tags, question);
            polls.push(author.sign_event(poll).await.unwrap());
        }
        let mut votes = Vec::new();
        for (poll, pick) in [(&polls[0], "y"), (&polls[1], "n")] {
            let tags = [Tag::event(poll.id), Tag::custom("response", [pick])];
            let vote =
                UnsignedEvent::new(active.me, Timestamp::now(), Kind::Custom(1018), tags, "");
            votes.push(active.signer.sign_event(vote).await.unwrap());
        }
        active.pool.store.save(&votes[0]).await.unwrap();
        mock.publish(&votes[1]);

        let (tx, mut rx) = mpsc::unbounded_channel();
        Core::load_own_ballots(&active, &polls, &tx).await;
        drop(tx);
        let mut sent = Vec::new();
        while let Some(FeedEvent::OwnBallots(mine)) = rx.recv().await {
            sent.push(mine);
        }
        let here = (polls[0].id, vec!["y".to_string()]);
        let elsewhere = (polls[1].id, vec!["n".to_string()]);
        assert_eq!(sent, [vec![here.clone()], vec![here, elsewhere]]);
        finish(core, active).await;
    }

    #[tokio::test]
    async fn votes_on_a_polls_own_relays_are_found() {
        let (_guard, _mock, pool, url) = pool_with_mock("poll-relays").await;
        let theirs = crate::test_relay::MockRelay::spawn().await;
        crate::net_guard::allow_direct_url(&theirs.url());
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        let author = Keys::generate();
        let tags = [
            Tag::custom("option", ["y", "yes"]),
            Tag::custom("option", ["n", "no"]),
            Tag::custom("relay", [theirs.url()]),
        ];
        let kind = Kind::Custom(1068);
        let poll = UnsignedEvent::new(author.public_key(), Timestamp::now(), kind, tags, "?");
        let poll = author.sign_event(poll).unwrap();
        for (signer, pick) in [
            (&active.signer, "n"),
            (&Signer::Local(Keys::generate()), "y"),
        ] {
            let me = signer.public_key().await.unwrap();
            let tags = [Tag::event(poll.id), Tag::custom("response", [pick])];
            let vote = UnsignedEvent::new(me, Timestamp::now(), Kind::Custom(1018), tags, "");
            theirs.publish(&signer.sign_event(vote).await.unwrap());
        }

        let votes = Core::ask_poll_relays(&active, &poll).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        Core::send_poll_votes(&active, &poll, &votes, &tx).await;
        let Some(FeedEvent::PollVotes(tally)) = rx.recv().await else {
            panic!("the tally comes first");
        };
        assert_eq!(tally, [("n".to_string(), 1), ("y".to_string(), 1)]);
        let Some(FeedEvent::OwnBallots(mine)) = rx.recv().await else {
            panic!("our own ballot is among them");
        };
        assert_eq!(mine, [(poll.id, vec!["n".to_string()])]);
        finish(core, active).await;
    }
}

#[cfg(test)]
mod repost_tests {
    use super::super::drafts::tests::{finish, signed_in};
    use super::*;
    use crate::test_relay::pool_with_mock;

    #[test]
    fn only_your_reposts_of_that_post_are_named() {
        let keys = Keys::generate();
        let target = EventId::from_byte_array([7; 32]);
        let other = EventId::from_byte_array([8; 32]);
        let repost = |kind: Kind, of: EventId| {
            keys.sign_event(UnsignedEvent::new(
                keys.public_key(),
                Timestamp::now(),
                kind,
                [Tag::event(of)],
                "",
            ))
            .unwrap()
        };
        let a = repost(Kind::Repost, target);
        let b = repost(Kind::Custom(16), target);
        let c = repost(Kind::Repost, other);
        let (ids, kinds) = reposts_of(&[a.clone(), b.clone(), c], target);
        assert_eq!(ids, vec![a.id, b.id]);
        assert_eq!(kinds, vec![6, 16]);
    }

    async fn ends(mut rx: PublishRx) -> Vec<PublishEvent> {
        let mut seen = Vec::new();
        while let Some(ev) = rx.recv().await {
            seen.push(ev);
        }
        seen
    }

    #[tokio::test]
    async fn a_repost_reads_as_reposted_once_sent_and_can_be_taken_back() {
        let (_guard, mock, pool, url) = pool_with_mock("repost-and-back").await;
        let (core, active) = signed_in(pool, &url, &Keys::generate());
        core.active.lock().as_mut().unwrap().undo.set_seconds(1);
        let author = Keys::generate();
        let note = UnsignedEvent::new(
            author.public_key(),
            Timestamp::now(),
            Kind::TextNote,
            [],
            "worth sharing",
        );
        let note = author.sign_event(note).unwrap();

        let sent = ends(core.repost(&note)).await;
        assert!(
            matches!(sent.last(), Some(PublishEvent::Committed { .. })),
            "{sent:?}"
        );
        let reposts = mock.stored(Kind::Repost);
        assert_eq!(reposts.len(), 1, "the repost reached the account's relay");
        assert!(
            core.reposted_set().contains(&note.id),
            "reposted without waiting for an echo"
        );

        let back = ends(core.unrepost(note.id)).await;
        assert!(
            matches!(back.last(), Some(PublishEvent::Committed { .. })),
            "{back:?}"
        );
        let deletion = mock.stored(Kind::EventDeletion);
        assert_eq!(deletion.len(), 1);
        assert!(deletion[0].tags.event_ids().any(|id| id == reposts[0].id));
        assert!(deletion[0].tags.iter().any(|t| t.as_slice() == ["k", "6"]));
        assert!(!core.reposted_set().contains(&note.id));

        let again = ends(core.unrepost(note.id)).await;
        assert!(
            matches!(again.last(), Some(PublishEvent::Failed { .. })),
            "{again:?}"
        );
        finish(core, active).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::drafts::tests::{finish, signed_in};
    use crate::test_relay::{Mode, pool_with_mock};

    fn event(keys: &Keys, kind: u16, at: u64, tags: &[(&str, String)], text: &str) -> Event {
        EventBuilder::new(Kind::Custom(kind), text)
            .tags(tags.iter().map(|(k, v)| Tag::custom(*k, [v.clone()])))
            .custom_created_at(Timestamp::from(at))
            .finalize(keys)
            .unwrap()
    }

    /// The saved page is right before any relay answers: newest on top,
    /// whatever kind each one is (D184).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_saved_page_opens_on_the_newest() {
        let (_guard, mock, pool, url) = pool_with_mock("notif-order").await;
        mock.set_mode(Mode::Silent);
        let me = Keys::generate();
        let note = event(&me, 1, 1000, &[], "mine");
        let to_me = |id: bool| {
            let mut tags = vec![("p", me.public_key().to_hex())];
            if id {
                tags.push(("e", note.id.to_hex()));
            }
            tags
        };
        let saved = [
            event(&Keys::generate(), 1, 1010, &to_me(true), "old reply"),
            event(&Keys::generate(), 1, 1050, &to_me(true), "newest reply"),
            event(&Keys::generate(), 1111, 1020, &to_me(true), "comment"),
            event(&Keys::generate(), 1, 1040, &to_me(false), "mention"),
            event(&Keys::generate(), 6, 1030, &to_me(true), "repost"),
        ];
        for ev in saved.iter().chain([&note]) {
            pool.store.save(ev).await.unwrap();
        }
        let (core, active) = signed_in(pool, &url, &me);
        let Some(FeedEvent::Notifications(page, _)) = core.notifications().recv().await else {
            panic!("no page");
        };
        let times: Vec<u64> = page.iter().map(|e| e.created_at.as_secs()).collect();
        assert_eq!(times, [1050, 1040, 1030, 1020, 1010]);
        finish(core, active).await;
    }

    #[test]
    fn the_dot_lights_for_what_the_page_shows() {
        let _env = crate::test_env::EnvGuard::new("notif-dot");
        let (me, them) = (Keys::generate(), Keys::generate());
        let tags = [("p", me.public_key().to_hex())];
        let lights =
            |who, kind, text| lights_dot(&event(who, kind, 1, &tags, text), &me.public_key());
        assert!(lights(&them, 1, "hello"));
        assert!(lights(&them, 6, ""));
        // My own reply from another app.
        assert!(!lights(&me, 1, "hello"));
        // Reactions are off unless asked for.
        assert!(!lights(&them, 7, "+"));
        assert!(!live_kinds().contains(&Kind::Reaction));
        assert!(live_kinds().contains(&Kind::Repost));
    }
}
