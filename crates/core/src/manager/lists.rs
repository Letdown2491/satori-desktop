//! The own NIP-51 lists (D38) and their lazy member decryption.

use super::*;

impl Core {
    /// The own NIP-51 lists (D38's Lists tab): kind 30000 (follow sets)
    /// plus kind 30001 (categorized people/bookmark sets — Primal's
    /// "custom sets" live there), EXCEPT the 30001 d="bookmark" — that
    /// one IS the public bookmarks list and shows in the Bookmarks tab.
    /// TWO deliveries: a store-only snapshot first (the tab paints
    /// instantly — the relay round never gates the rows), then the
    /// merged fresh one. The relay round saves every fetched event
    /// EXPLICITLY before the read: the one-shot fetch's SDK-side saves
    /// are async and can still be landing when the read runs (v1.2's
    /// empty-tab race). Newest event per (kind, d) wins (parameterized
    /// replaceable); a private list's members (encrypted tag-JSON
    /// content, Bloom's folders) decrypt to-self. Sorted by display
    /// name.
    pub fn own_lists(self: &Arc<Self>) -> tokio::sync::mpsc::UnboundedReceiver<Vec<NostrList>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            // Snapshot 1: whatever the store holds right now.
            if let Ok(active) = this.active().await {
                let me = active.me();
                let snapshot = Self::lists_from_store(&active, me).await;
                eprintln!(
                    "[core] own_lists: store snapshot: {} list(s)",
                    snapshot.len()
                );
                let _ = tx.send(snapshot);
            }
            // Snapshot 2: after the relay round + explicit saves.
            let lists = async {
                let active = this.active().await?;
                let me = active.me();
                for kind in [30000u16, 30001] {
                    let filter = Filter::new().author(me).kind(Kind::Custom(kind)).limit(200);
                    let fetched = active.pool.get(filter).await.unwrap_or_default();
                    eprintln!(
                        "[core] own_lists: kind {kind}: {} event(s) fetched",
                        fetched.len()
                    );
                    for ev in &fetched {
                        let _ = active.pool.store.save(ev).await;
                    }
                }
                let merged = Self::lists_from_store(&active, me).await;
                eprintln!("[core] own_lists: merged: {} list(s)", merged.len());
                Ok::<Vec<NostrList>, LoginError>(merged)
            }
            .await;
            // Send ONLY on Ok (v1.2): an error's empty-default must never
            // overwrite the snapshot the tab already painted.
            match lists {
                Ok(merged) => {
                    let _ = tx.send(merged);
                }
                Err(e) => eprintln!("[core] own_lists: merge failed ({e}), snapshot stands"),
            }
        });
        rx
    }

    /// The store's own list events, collapsed to newest per (kind, d),
    /// display-sorted (own_lists' read side). Members stay undecrypted —
    /// the detail view decrypts them lazily (v1.3).
    pub(super) async fn lists_from_store(active: &Active, me: PublicKey) -> Vec<NostrList> {
        // (kind, d) is the replaceable coordinate; a plain d key would
        // collide 30000 and 30001 sets.
        let mut newest: HashMap<(u16, String), Event> = HashMap::new();
        for kind in [30000u16, 30001] {
            for ev in active
                .pool
                .store
                .all_by_kind(me, Kind::Custom(kind))
                .await
                .unwrap_or_default()
            {
                let Some(d) = ev
                    .tags
                    .iter()
                    .find(|t| t.kind() == "d")
                    .and_then(|t| t.content().map(str::to_string))
                else {
                    continue;
                };
                if kind == 30001 && d == "bookmark" {
                    continue;
                }
                match newest.get(&(kind, d.clone())) {
                    Some(old) if old.created_at >= ev.created_at => {}
                    _ => {
                        newest.insert((kind, d), ev);
                    }
                }
            }
        }
        let mut lists: Vec<NostrList> = Vec::new();
        for ev in newest.values() {
            // No decryption here (v1.2): rows paint from plain tags only;
            // a private list's members decrypt lazily in the detail view
            // (decrypt_list_members) — 78 serial decrypts blocked the
            // snapshot and the tab crawled.
            if let Some(l) = NostrList::from_event(ev) {
                lists.push(l);
            }
        }
        lists.sort_by_key(|l| l.display().to_lowercase());
        lists
    }

    /// A private list's members (NIP-51: the content is nip44-to-self of
    /// the tag array). The detail view's lazy path — called per open, so
    /// the Library rows never wait on crypto. Empty when the content is
    /// empty or undecryptable.
    pub fn decrypt_list_members(
        self: &Arc<Self>,
        ev: Event,
    ) -> tokio::sync::mpsc::UnboundedReceiver<Vec<PublicKey>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let members = async {
                if ev.content.is_empty() {
                    return Ok(Vec::new());
                }
                let active = this.active().await?;
                let me = active.me();
                let plain = active
                    .signer
                    .nip44_decrypt_self(&me, ev.content.as_str())
                    .await?;
                let mut members = Vec::new();
                if let Ok(tags) = serde_json::from_str::<Vec<Vec<String>>>(&plain) {
                    for tag in tags {
                        if tag.first().map(String::as_str) == Some("p")
                            && let Some(pk) = tag.get(1).and_then(|c| c.parse::<PublicKey>().ok())
                        {
                            members.push(pk);
                        }
                    }
                }
                Ok::<Vec<PublicKey>, LoginError>(members)
            }
            .await;
            let _ = tx.send(members.unwrap_or_default());
        });
        rx
    }
}

/// One of your bookmark lists (NIP-51 kind 30003), for Add to List
/// (D148). `notes` are its public `e` entries, the ones Android writes.
#[derive(Clone, Debug, PartialEq)]
pub struct BookmarkSet {
    pub d: String,
    pub name: String,
    pub notes: Vec<EventId>,
}

impl BookmarkSet {
    /// The list's name: its `title`, then its `name`, then its `d`, as
    /// Android reads it. None for an event with no `d`.
    pub fn from_event(ev: &Event) -> Option<Self> {
        let tag = |name: &str| {
            ev.tags
                .iter()
                .find(|t| t.kind() == name)
                .and_then(|t| t.content().map(str::to_string))
                .filter(|v| !v.trim().is_empty())
        };
        let d = ev
            .tags
            .iter()
            .find(|t| t.kind() == "d")
            .and_then(|t| t.content().map(str::to_string))?;
        let name = tag("title")
            .or_else(|| tag("name"))
            .unwrap_or_else(|| percent_decode(&d));
        let mut notes: Vec<EventId> = Vec::new();
        for id in ev.tags.event_ids() {
            if !notes.contains(&id) {
                notes.push(id);
            }
        }
        Some(Self { d, name, notes })
    }
}

/// A bookmark list's tags with `id` taken out, then `add` (its `e` tag)
/// put last when given. Every other tag stays as it was.
pub(super) fn bookmark_set_tags(mut tags: Vec<Tag>, id: EventId, add: Option<Tag>) -> Vec<Tag> {
    let hex = id.to_hex();
    tags.retain(|t| !(t.kind() == "e" && t.content() == Some(hex.as_str())));
    tags.extend(add);
    tags
}

impl Core {
    /// Your bookmark lists, newest per `d`, sorted by name: the store's
    /// first, then again after a relay round.
    pub fn bookmark_sets(self: &Arc<Self>) -> mpsc::UnboundedReceiver<Vec<BookmarkSet>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let Ok(active) = this.active().await else {
                return;
            };
            let me = active.me();
            let _ = tx.send(Self::bookmark_sets_from_store(&active, me).await);
            let filter = Filter::new()
                .author(me)
                .kind(Kind::Custom(30003))
                .limit(200);
            if let Ok(fetched) = active.pool.get(filter).await {
                for ev in &fetched {
                    let _ = active.pool.store.save(ev).await;
                }
                let _ = tx.send(Self::bookmark_sets_from_store(&active, me).await);
            }
        });
        rx
    }

    async fn bookmark_sets_from_store(active: &Active, me: PublicKey) -> Vec<BookmarkSet> {
        let mut newest: HashMap<String, Event> = HashMap::new();
        for ev in active
            .pool
            .store
            .all_by_kind(me, Kind::Custom(30003))
            .await
            .unwrap_or_default()
        {
            if crate::deletions::is_deleted(&ev) {
                continue;
            }
            let Some(set) = BookmarkSet::from_event(&ev) else {
                continue;
            };
            match newest.get(&set.d) {
                Some(old) if old.created_at >= ev.created_at => {}
                _ => {
                    newest.insert(set.d, ev);
                }
            }
        }
        let mut sets: Vec<BookmarkSet> = newest
            .values()
            .filter_map(BookmarkSet::from_event)
            .collect();
        sets.sort_by_key(|s| s.name.to_lowercase());
        sets
    }

    /// Add `target` to your bookmark list `d`, or take it out. The list's
    /// other entries, title and private content are kept.
    pub fn set_in_bookmark_set(
        self: &Arc<Self>,
        d: String,
        target: &Event,
        add: bool,
    ) -> PublishRx {
        let id = target.id;
        let author = target.pubkey;
        self.publish_task(move |active, tx| {
            Box::pin(async move {
                let me = active.me();
                let stored =
                    Self::latest_list_event(active, me, Kind::Custom(30003), Some(&d)).await;
                let next_at = super::write::newer_than(stored.as_ref());
                let (tags, content) = match stored {
                    Some(ev) => (ev.tags.clone().to_vec(), ev.content.clone()),
                    None => (vec![Tag::identifier(d.clone())], String::new()),
                };
                // The relay hint, as Android adds it.
                let entry = add.then(|| crate::seen::hint_tag(id, &author));
                let tags = bookmark_set_tags(tags, id, entry);
                let unsigned = UnsignedEvent::new(me, next_at, Kind::Custom(30003), tags, content);
                let signed = active.sign_report(unsigned).await?;
                Self::commit(active, &signed, tx).await
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_and_removing_keeps_the_other_tags() {
        let a = EventId::from_byte_array([1; 32]);
        let b = EventId::from_byte_array([2; 32]);
        let tags = vec![
            Tag::identifier("reads"),
            Tag::event(a),
            Tag::hashtag("rust"),
        ];
        let added = bookmark_set_tags(tags.clone(), b, Some(Tag::event(b)));
        assert_eq!(added.len(), 4);
        assert_eq!(added.last(), Some(&Tag::event(b)));
        // Adding twice doesn't list it twice.
        assert_eq!(
            bookmark_set_tags(added.clone(), b, Some(Tag::event(b))).len(),
            4
        );
        let removed = bookmark_set_tags(added, a, None);
        assert_eq!(
            removed,
            vec![
                Tag::identifier("reads"),
                Tag::hashtag("rust"),
                Tag::event(b)
            ]
        );
    }

    #[test]
    fn a_list_is_named_by_title_then_name_then_d() {
        let keys = Keys::generate();
        let list = |tags: Vec<Tag>| {
            let ev = EventBuilder::new(Kind::Custom(30003), "")
                .tags(tags)
                .finalize(&keys)
                .expect("signs");
            BookmarkSet::from_event(&ev)
        };
        let id = EventId::from_byte_array([3; 32]);
        let named = list(vec![
            Tag::identifier("x"),
            Tag::custom("name", ["Later"]),
            Tag::event(id),
            Tag::event(id),
        ])
        .expect("has a d");
        assert_eq!(named.name, "Later");
        assert_eq!(named.notes, vec![id]);
        let titled = list(vec![
            Tag::identifier("x"),
            Tag::custom("name", ["Later"]),
            Tag::custom("title", ["Reading"]),
        ])
        .expect("has a d");
        assert_eq!(titled.name, "Reading");
        assert_eq!(
            list(vec![Tag::identifier("read%20later")])
                .expect("has a d")
                .name,
            "read later"
        );
        assert!(list(vec![]).is_none());
    }
}
