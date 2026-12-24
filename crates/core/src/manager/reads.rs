//! Search (NIP-50), hashtags, profile pages, and threads.

use super::*;

/// Notes a search shows.
const FIND_NOTES: usize = 30;
/// How many of a profile's notes one attestation ask names (#148).
const ATTESTED_NOTES_CAP: usize = 50;
/// People a search shows.
const FIND_PEOPLE: usize = 20;
/// How long a search waits to learn which search relays can search.
const FIND_INFO_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Starred relays kept.
const MAX_FAVORITES: usize = 50;

/// The relays not known to be unable to search (NIP-11). If every one is
/// known unable, all of them: search degrades rather than breaks.
fn searchable(relays: Vec<String>) -> Vec<String> {
    let kept: Vec<String> = relays
        .iter()
        .filter(|u| crate::nip11::search(u) != Some(false))
        .cloned()
        .collect();
    if kept.is_empty() { relays } else { kept }
}

impl Core {
    // --- search (NIP-50) ----------------------------------------------------------

    /// Note search across the read set, gated by NIP-11 capability
    /// (relay-info.ts:126's nip50Capable): relays KNOWN to lack NIP-50
    /// search are never asked (they can't answer a search filter);
    /// unknown relays stay (absence of evidence isn't refusal); never
    /// empty — all-known-incapable asks everyone, search degrades
    /// instead of breaking.
    pub fn search(self: &Arc<Self>, query: String) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                if crate::tripwire::has_private_key(&query) {
                    return Err(LoginError::Other(crate::tripwire::REFUSED.into()));
                }
                let filter = Filter::new().kind(Kind::TextNote).search(&query).limit(50);
                let mut relays: Vec<String> = active
                    .pool
                    .read_relays()
                    .into_iter()
                    .filter(|url| crate::nip11::search(url) != Some(false))
                    .collect();
                if relays.is_empty() {
                    relays = active.pool.read_relays();
                }
                // The fan-out path (get_from): per-relay queries with
                // latency attribution — and the gate above decides WHICH
                // relays hear the query at all.
                let mut results: Vec<Event> = active
                    .pool
                    .get_from(&relays, &filter)
                    .await
                    .into_iter()
                    .collect();
                // (no explicit save: the SDK persists what it receives)
                // Mutes and deletions gate search like every feed page
                // (search never applied them; D110).
                results
                    .retain(|e| !crate::filter::is_muted(&e.pubkey) && !deletions::is_deleted(e));
                results.sort_by_key(|e| std::cmp::Reverse(e.created_at.as_secs()));
                let profiles = Self::profiles_for(active, &results).await;
                Ok(FeedEvent::Search(results, profiles))
            })
        })
    }

    /// Search as Satori for the web always has (search.rs): free text and
    /// operators, notes and people, over the search relays. `by:` asks the
    /// author's own write relays instead, which hold their whole timeline
    /// but can't search text, so the words are matched here. One answer,
    /// `FeedEvent::Found`.
    pub fn find(self: &Arc<Self>, query: String) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                if crate::tripwire::has_private_key(&query) {
                    return Err(LoginError::Other(crate::tripwire::REFUSED.into()));
                }
                let q = crate::search::Query::parse(&query, Timestamp::now().as_secs());
                let (note_relays, people_relays) = Self::search_relays();
                crate::nip11::ensure(
                    &[note_relays.clone(), people_relays.clone()].concat(),
                    FIND_INFO_WAIT,
                )
                .await;
                let people_relays = searchable(people_relays);
                let note_relays = searchable(note_relays);
                let people = async {
                    if q.text.is_empty() {
                        return Vec::new();
                    }
                    let mut found =
                        Self::people_from(active, &people_relays, &q.text, FIND_PEOPLE).await;
                    // The closest names first, people you follow first
                    // among equals, then the relays' own order.
                    found.sort_by_key(|p| {
                        let score =
                            crate::search::name_score(&p.name, &p.handle, &p.nip05, &q.text);
                        (
                            std::cmp::Reverse(score),
                            !active.follows.contains(&p.pubkey),
                        )
                    });
                    for p in this.search_people(&q.text) {
                        if found.len() >= FIND_PEOPLE {
                            break;
                        }
                        if !found.iter().any(|f| f.pubkey == p.pubkey) {
                            found.push(p);
                        }
                    }
                    found
                };
                let notes = async {
                    let mut authors = Vec::new();
                    for raw in &q.by {
                        if let Some(pk) = this.resolve_person(active, &people_relays, raw).await {
                            authors.push(pk);
                        }
                    }
                    let mut mentions = Vec::new();
                    for raw in &q.mentions {
                        if let Some(pk) = this.resolve_person(active, &people_relays, raw).await {
                            mentions.push(pk);
                        }
                    }
                    // Someone named who can't be found: nothing, rather
                    // than notes by anyone.
                    if authors.len() < q.by.len() || mentions.len() < q.mentions.len() {
                        return Vec::new();
                    }
                    let mut filter = Filter::new().kind(Kind::TextNote);
                    if !mentions.is_empty() {
                        filter = filter.pubkeys(mentions);
                    }
                    if !q.tags.is_empty() {
                        filter = filter.hashtags(q.tags.clone());
                    }
                    if let Some(t) = q.since {
                        filter = filter.since(Timestamp::from(t));
                    }
                    if let Some(t) = q.until {
                        filter = filter.until(Timestamp::from(t));
                    }
                    let (relays, filter, local_text) = if authors.is_empty() {
                        if !q.askable() {
                            return Vec::new();
                        }
                        let filter = if q.text.is_empty() {
                            filter
                        } else {
                            filter.search(&q.text)
                        };
                        let limit = if q.post_filters() {
                            FIND_NOTES * 4
                        } else {
                            FIND_NOTES
                        };
                        (note_relays.clone(), filter.limit(limit), false)
                    } else {
                        let lists = active.pool.relay_lists(&authors).await;
                        let mut relays: Vec<String> = Vec::new();
                        for pk in &authors {
                            for url in lists
                                .get(&pk.to_hex())
                                .map(|l| l.write.clone())
                                .unwrap_or_default()
                            {
                                if !relays.contains(&url) {
                                    relays.push(url);
                                }
                            }
                        }
                        if relays.is_empty() {
                            relays = active.pool.read_relays();
                        }
                        let filter = filter.authors(authors).limit((FIND_NOTES * 4).max(120));
                        (relays, filter, true)
                    };
                    let mut notes: Vec<Event> = active
                        .pool
                        .get_from(&relays, &filter)
                        .await
                        .into_iter()
                        .filter(|e| !local_text || q.text_matches(e))
                        .filter(|e| q.passes(e))
                        .collect();
                    {
                        let muted = this.muted.lock();
                        notes.retain(|e| !muted.contains(&e.pubkey));
                    }
                    let mut notes = this.drop_deleted(notes);
                    notes.sort_by_key(|e| std::cmp::Reverse(e.created_at.as_secs()));
                    notes.truncate(FIND_NOTES);
                    notes
                };
                let (people, notes) = tokio::join!(people, notes);
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Found {
                    people,
                    notes,
                    profiles,
                })
            })
        })
    }

    /// People whose profiles match, from NIP-50 search relays: each
    /// person's newest profile, in the relays' order.
    async fn people_from(
        active: &Active,
        relays: &[String],
        text: &str,
        limit: usize,
    ) -> Vec<Profile> {
        let filter = Filter::new()
            .kind(Kind::Metadata)
            .search(text)
            .limit(limit * 2);
        let events = active.pool.get_from(relays, &filter).await;
        let mut newest: Vec<Event> = Vec::new();
        for ev in events {
            match newest.iter_mut().find(|e| e.pubkey == ev.pubkey) {
                Some(cur) if cur.created_at < ev.created_at => *cur = ev,
                Some(_) => {}
                None => newest.push(ev),
            }
        }
        newest
            .iter()
            .filter_map(Profile::from_event)
            .take(limit)
            .collect()
    }

    /// `by:` or `p:` to a key: written out (npub, nprofile, hex), else the
    /// best name match among the people already known, else the best among
    /// what the search relays find. Among equal names someone you follow
    /// wins, then the relays' own order.
    async fn resolve_person(
        &self,
        active: &Active,
        people_relays: &[String],
        raw: &str,
    ) -> Option<PublicKey> {
        if let Some(pk) = crate::search::key_of(raw) {
            return Some(pk);
        }
        let best = |found: Vec<Profile>| {
            found
                .into_iter()
                .enumerate()
                .map(|(i, p)| {
                    let score = crate::search::name_score(&p.name, &p.handle, &p.nip05, raw);
                    let followed = active.follows.contains(&p.pubkey);
                    (score, followed, std::cmp::Reverse(i), p.pubkey)
                })
                .max()
        };
        if let Some((score, _, _, pk)) = best(self.search_people(raw))
            && score > 0
        {
            return Some(pk);
        }
        best(Self::people_from(active, people_relays, raw, 20).await).map(|(.., pk)| pk)
    }

    /// The search relays: for notes, and for people. The user's choice
    /// (prefs.json), else search.rs's defaults.
    pub fn search_relays() -> (Vec<String>, Vec<String>) {
        let prefs = crate::config::prefs();
        let read = |key: &str, default: &[&str]| -> Vec<String> {
            prefs
                .as_deref()
                .and_then(|v| v.get(key))
                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| default.iter().map(|s| s.to_string()).collect())
        };
        (
            read("search_note_relays", &crate::search::NOTE_RELAYS),
            read("search_people_relays", &crate::search::PEOPLE_RELAYS),
        )
    }

    /// Choose the search relays. An empty list goes back to the defaults.
    pub fn set_search_relays(notes: Vec<String>, people: Vec<String>) {
        let now = Timestamp::now().as_secs();
        write_prefs_overlay(&[
            (
                "search_note_relays".to_string(),
                serde_json::json!(notes),
                now,
            ),
            (
                "search_people_relays".to_string(),
                serde_json::json!(people),
                now,
            ),
        ]);
    }

    // --- one relay --------------------------------------------------------------

    /// One relay's own timeline, every kind Satori shows: the newest page,
    /// or the page at and before `until` (inclusive, as NIP-01's is: the
    /// caller leaves out what it already showed). A page of `PAGE`; `FeedEvent::Older`
    /// says whether there's more. Mutes and deletions apply as on every
    /// feed. A relay the network guard refuses answers nothing.
    pub fn relay_feed(self: &Arc<Self>, url: String, until: Option<u64>) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                let mut filter = Filter::new()
                    .kinds(crate::store::visible_kinds())
                    .limit(PAGE + 1);
                if let Some(t) = until {
                    filter = filter.until(Timestamp::from(t));
                }
                let notes: Vec<Event> = active
                    .pool
                    .get_from(std::slice::from_ref(&url), &filter)
                    .await
                    .into_iter()
                    .collect();
                // Before mutes and deletions: a page with one of those in it
                // isn't the last page.
                let has_more = notes.len() > PAGE;
                // Nothing at all from a relay that isn't connected is no
                // answer, not an empty relay.
                if notes.is_empty() && !active.pool.is_connected(&url).await {
                    return Err(LoginError::Other(
                        "Couldn't connect to the relay.".to_string(),
                    ));
                }
                let notes = {
                    let muted = this.muted.lock();
                    notes
                        .into_iter()
                        .filter(|ev| !muted.contains(&ev.pubkey))
                        .collect::<Vec<_>>()
                };
                let mut notes = this.drop_deleted(notes);
                notes.sort_by_key(|e| std::cmp::Reverse(e.created_at.as_secs()));
                notes.truncate(PAGE);
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Older(FeedPage { notes, profiles }, has_more))
            })
        })
    }

    /// What these relays say about themselves (NIP-11), asking the ones
    /// not known yet and waiting at most `wait`. Every relay gets a row;
    /// one that hasn't said is just its address.
    pub fn relay_infos(
        self: &Arc<Self>,
        urls: Vec<String>,
        wait: std::time::Duration,
    ) -> mpsc::UnboundedReceiver<Vec<crate::nip11::RelayInfo>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.rt.spawn(async move {
            crate::nip11::ensure(&urls, wait).await;
            let infos = urls
                .into_iter()
                .map(|u| {
                    crate::nip11::info(&u).unwrap_or(crate::nip11::RelayInfo {
                        url: u,
                        ..Default::default()
                    })
                })
                .collect();
            let _ = tx.send(infos);
        });
        rx
    }

    /// Relays starred while browsing (prefs.json, this device only), in
    /// the order they were starred.
    pub fn relay_favorites() -> Vec<String> {
        crate::config::prefs()
            .as_deref()
            .and_then(|v| v.get("relay_favorites"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    /// Star or unstar a relay. Returns whether it's starred now.
    pub fn set_relay_favorite(url: &str, on: bool) -> bool {
        let key = crate::outbox::relay_key(url);
        let mut list = Self::relay_favorites();
        list.retain(|u| crate::outbox::relay_key(u) != key);
        if on {
            list.push(url.to_string());
            if list.len() > MAX_FAVORITES {
                list.remove(0);
            }
        }
        write_prefs_overlay(&[(
            "relay_favorites".to_string(),
            serde_json::json!(list),
            Timestamp::now().as_secs(),
        )]);
        on
    }

    // --- profiles ---------------------------------------------------------------

    /// A hashtag timeline (Phase 2 §4.2): the `#t` filter across the
    /// visible catalog, any author — the profile() shape with a tag filter
    /// instead of an author set. Relay fetch into the store, then project
    /// straight off the fetch (the store's matcher isn't trusted for tags);
    /// mutes and deletions gate like every feed page.
    /// `kinds` is the feed's type (#129): the visible kinds for All, or
    /// one type's kinds, so a filtered feed is filtered in the query.
    pub fn hashtag(self: &Arc<Self>, tag: String, kinds: Vec<Kind>) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                // t tags are conventionally lowercase (NIP-24); the tap
                // keeps its raw case for display, the filter normalizes.
                let filter = Filter::new()
                    .kinds(kinds)
                    .custom_tag(SingleLetterTag::LOWERCASE_T, tag.to_lowercase())
                    .limit(PAGE + 1);
                let mut notes: Vec<Event> = active
                    .pool
                    .get(filter)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                // (no explicit save: the SDK persists what it receives)
                {
                    let muted = this.muted.lock();
                    notes.retain(|ev| !muted.contains(&ev.pubkey));
                }
                let mut notes = this.drop_deleted(notes);
                notes.sort_by_key(|e| std::cmp::Reverse(e.created_at.as_secs()));
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Loaded(FeedPage { notes, profiles }))
            })
        })
    }

    /// The hashtag timeline's older page — the home feed's scroll
    /// pagination (older()), with the tag filter standing in for the
    /// follow set. A full page keeps `has_more` lit; the next probe
    /// refetches around the oldest shown.
    pub fn hashtag_older(self: &Arc<Self>, tag: String, until: u64, kinds: Vec<Kind>) -> FeedRx {
        let this = Arc::clone(self);
        self.feed_task(move |active| {
            Box::pin(async move {
                let filter = Filter::new()
                    .kinds(kinds)
                    .custom_tag(SingleLetterTag::LOWERCASE_T, tag.to_lowercase())
                    .until(Timestamp::from(until))
                    .limit(PAGE + 1);
                let mut notes: Vec<Event> = active
                    .pool
                    .get(filter)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                // (no explicit save: the SDK persists what it receives)
                {
                    let muted = this.muted.lock();
                    notes.retain(|ev| !muted.contains(&ev.pubkey));
                }
                let mut notes = this.drop_deleted(notes);
                notes.sort_by_key(|e| std::cmp::Reverse(e.created_at.as_secs()));
                let has_more = notes.len() > PAGE;
                notes.truncate(PAGE);
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Older(FeedPage { notes, profiles }, has_more))
            })
        })
    }

    /// A profile page's projection: their recent notes + their metadata.
    pub fn profile(self: &Arc<Self>, who: PublicKey) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                // Their notes: relay fetch into the store, then project.
                let filter = Filter::new()
                    .kinds(crate::store::visible_kinds())
                    .author(who)
                    .limit(50);
                // (no explicit save: the SDK persists what it receives)
                let _ = active.pool.get(filter).await;
                let notes = active
                    .pool
                    .store
                    .feed_page(&[who], None, PAGE)
                    .await
                    .unwrap_or_default();
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Loaded(FeedPage { notes, profiles }))
            })
        })
    }

    /// The profile's next older page (endless scroll): author-scoped mirror
    /// of `older` — the store page behind the anchor, then a relay top-up
    /// for the author only (deletions ride along), then re-project.
    pub fn profile_older(self: &Arc<Self>, who: PublicKey, until: u64) -> FeedRx {
        self.feed_task(move |active| {
            Box::pin(async move {
                let mut notes = active
                    .pool
                    .store
                    .feed_page(&[who], Some(until), PAGE)
                    .await
                    .unwrap_or_default();
                if notes.len() <= PAGE {
                    let filter = Filter::new()
                        .kinds(crate::store::visible_kinds())
                        .author(who)
                        .until(Timestamp::from(until))
                        .limit(TOPUP_DEPTH);
                    // (no explicit save: the SDK persists what it receives)
                    let _ = active.pool.get(filter).await.unwrap_or_default();
                    let del_filter = Filter::new()
                        .kind(Kind::EventDeletion)
                        .author(who)
                        .until(Timestamp::from(until))
                        .limit(crate::outbox::QUERY_LIMIT);
                    let _ = active.pool.get(del_filter).await;
                    notes = active
                        .pool
                        .store
                        .feed_page(&[who], Some(until), PAGE)
                        .await
                        .unwrap_or_default();
                }
                let has_more = notes.len() > PAGE;
                notes.truncate(PAGE);
                let profiles = Self::profiles_for(active, &notes).await;
                Ok(FeedEvent::Older(FeedPage { notes, profiles }, has_more))
            })
        })
    }

    /// Attestations about `who` (kind 31871, #148): person attestations
    /// naming them, and attestations of their newest notes in the store
    /// (the profile page's own read has just put them there). Asked of
    /// the relays the profile page already uses, never a provider, so it
    /// tells no one more than opening the profile does.
    ///
    /// Two sends, like own_lists: the store's answer at once, then the
    /// store's and the relays' together, unless the relays added nothing.
    /// An empty first send is skipped, so a panel never flashes "nothing".
    pub fn attestations_about(self: &Arc<Self>, who: PublicKey) -> FeedRx {
        use crate::nip::attestation;
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let active = match this.active().await {
                Ok(a) => a,
                Err(e) => {
                    let _ = tx.send(FeedEvent::Failed(e.to_string()));
                    return;
                }
            };
            let kind = Kind::Custom(attestation::KIND);
            let limit = crate::outbox::QUERY_LIMIT;
            // By person (`p`), and about their profile (`a` = `0:<key>:`,
            // the draft's way to name someone, which often comes without
            // a `p`).
            let profile = Coordinate::new(Kind::Metadata, who);
            let mut filters = vec![
                Filter::new().kind(kind).pubkey(who).limit(limit),
                Filter::new().kind(kind).coordinate(&profile).limit(limit),
            ];
            // A bounded ask: the notes a profile page shows first.
            let notes: Vec<EventId> = active
                .pool
                .store
                .feed_page(&[who], None, ATTESTED_NOTES_CAP)
                .await
                .unwrap_or_default()
                .iter()
                .map(|n| n.id)
                .collect();
            if !notes.is_empty() {
                filters.push(Filter::new().kind(kind).events(notes.clone()).limit(limit));
            }
            let wanted: std::collections::HashSet<EventId> = notes.into_iter().collect();
            // The current version of each (a newer one may name nothing:
            // the draft's bare revocation), then the gates.
            let keep = |mut found: Vec<Event>| {
                found.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
                let mut current = attestation::current_about(found, &who, &wanted);
                current.retain(|ev| {
                    !crate::nip40::is_expired(ev)
                        && !crate::deletions::is_deleted(ev)
                        && crate::filter::judge(ev).is_none()
                });
                current
            };
            let mut saved: Vec<Event> = Vec::new();
            for filter in &filters {
                if let Ok(evs) = active.pool.store.events(filter.clone()).await {
                    saved.extend(evs);
                }
            }
            let first = keep(saved.clone());
            if !first.is_empty() {
                let profiles = Self::profiles_for(&active, &first).await;
                let _ = tx.send(FeedEvent::Attestations(first.clone(), profiles));
            }
            // All relay reads at once: each waits out the read budget on
            // a relay that doesn't answer. Attestr's relay too, when the
            // user turned it on.
            let attestr = attestation::use_attestr_relay()
                .then(|| vec![attestation::ATTESTR_RELAY.to_string()]);
            let from_attestr = async {
                let Some(urls) = &attestr else {
                    return Vec::new();
                };
                futures_util::future::join_all(
                    filters.iter().map(|f| active.pool.get_from(urls, f)),
                )
                .await
            };
            let (fetched, extra) = tokio::join!(
                futures_util::future::join_all(filters.iter().cloned().map(|f| active.pool.get(f))),
                from_attestr
            );
            let mut all = saved;
            for evs in fetched.into_iter().flatten() {
                all.extend(evs);
            }
            for evs in extra {
                all.extend(evs);
            }
            // Newer versions of what was found, by author and `d`: a
            // revocation that names nothing can't be found any other way.
            let found = keep(all.clone());
            if !found.is_empty() {
                let authors: Vec<PublicKey> = found.iter().map(|e| e.pubkey).collect();
                let ds: Vec<String> = found.iter().filter_map(|e| e.tags.identifier()).collect();
                let versions = Filter::new()
                    .kind(kind)
                    .authors(authors)
                    .identifiers(ds)
                    .since(found.iter().map(|e| e.created_at).min().unwrap_or_default())
                    .limit(limit);
                if let Ok(evs) = active.pool.store.events(versions.clone()).await {
                    all.extend(evs);
                }
                let (main, extra) = tokio::join!(active.pool.get(versions.clone()), async {
                    match &attestr {
                        Some(urls) => active.pool.get_from(urls, &versions).await,
                        None => Default::default(),
                    }
                });
                if let Ok(evs) = main {
                    all.extend(evs);
                }
                all.extend(extra);
            }
            let merged = keep(all);
            let same =
                merged.len() == first.len() && merged.iter().zip(&first).all(|(a, b)| a.id == b.id);
            if !same || first.is_empty() {
                let profiles = Self::profiles_for(&active, &merged).await;
                let _ = tx.send(FeedEvent::Attestations(merged, profiles));
            }
        });
        rx
    }
}
