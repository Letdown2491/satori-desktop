//! Editable posts (#104): NIP-01's replaceable and addressable events.
//!
//! Each edit of an article (30023) or any other addressable post is a new
//! event with a new id, so a view that dedups by id alone shows the old
//! and the new version side by side. These helpers name a post by its
//! address instead (kind, author and `d` tag) and decide which version
//! wins: the newest `created_at`, and on a tie the lowest id (NIP-01).
//!
//! Kinds 20 to 22 (NIP-68 pictures, NIP-71 videos) are regular events even
//! when they carry a `d` tag: their numbers are outside NIP-01's ranges,
//! so they are never replaced here (decided for #104). Comments still use
//! their address where Satori builds one (`nip::comment`).
//!
//! Core-clean: no UI deps. The feed keeps one [`Versions`] per window.

use std::collections::HashMap;

use nostr::prelude::*;

/// The post's address, `kind:pubkey:d`, when its kind is replaceable or
/// addressable (NIP-01). Replaceable kinds have no `d` tag, and a missing
/// `d` tag on an addressable kind counts as the empty string, so both
/// shapes end in an empty identifier. `None` for regular events.
pub fn address(ev: &Event) -> Option<String> {
    if ev.kind.is_addressable() {
        let d = ev
            .tags
            .identifier()
            .map(|d| d.to_string())
            .unwrap_or_default();
        Some(format!("{}:{}:{d}", u16::from(ev.kind), ev.pubkey.to_hex()))
    } else if ev.kind.is_replaceable() {
        Some(format!("{}:{}:", u16::from(ev.kind), ev.pubkey.to_hex()))
    } else {
        None
    }
}

/// Whether version `a` replaces version `b` of the same post: newer wins,
/// and of two with the same date the lowest id stays (NIP-01).
pub fn supersedes(a: (Timestamp, EventId), b: (Timestamp, EventId)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 < b.1)
}

/// [`supersedes`] for two events.
pub fn newer(a: &Event, b: &Event) -> bool {
    supersedes((a.created_at, a.id), (b.created_at, b.id))
}

/// The newest version among `events`, by [`supersedes`].
pub fn newest(events: impl IntoIterator<Item = Event>) -> Option<Event> {
    events
        .into_iter()
        .reduce(|best, ev| if newer(&ev, &best) { ev } else { best })
}

/// The newest of `events` at one address (`kind`, `author`, `d`). The
/// rest are dropped: the client doesn't check that relays answer what was
/// asked, so a relay could send someone else's post, dated later, to take
/// its place.
pub fn newest_at(
    events: impl IntoIterator<Item = Event>,
    kind: u16,
    author: &PublicKey,
    d: &str,
) -> Option<Event> {
    newest(events.into_iter().filter(|ev| {
        u16::from(ev.kind) == kind
            && ev.pubkey == *author
            && ev.tags.identifier().unwrap_or_default() == d
    }))
}

/// What [`Versions::admit`] decided for an incoming event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    /// A regular event, or the first version of its post seen here.
    Fresh,
    /// A newer version of a post already shown: it takes that event's place.
    Replaces(EventId),
    /// An older (or the same-date, higher id) version of a post already
    /// shown: it never replaces the newer one.
    Stale,
}

/// The version of each editable post a view currently shows.
#[derive(Debug, Default, Clone)]
pub struct Versions {
    by_addr: HashMap<String, (Timestamp, EventId)>,
    by_id: HashMap<EventId, String>,
}

impl Versions {
    /// Decide what to do with `ev`, and record it when it is shown.
    /// An event already recorded under its own id is [`Admit::Fresh`] again
    /// (the caller's id dedup handles repeats).
    pub fn admit(&mut self, ev: &Event) -> Admit {
        let Some(addr) = address(ev) else {
            return Admit::Fresh;
        };
        let incoming = (ev.created_at, ev.id);
        match self.by_addr.get(&addr).copied() {
            Some((_, id)) if id == ev.id => Admit::Fresh,
            Some(held) if !supersedes(incoming, held) => Admit::Stale,
            Some((_, old)) => {
                self.by_id.remove(&old);
                self.by_id.insert(ev.id, addr.clone());
                self.by_addr.insert(addr, incoming);
                Admit::Replaces(old)
            }
            None => {
                self.by_id.insert(ev.id, addr.clone());
                self.by_addr.insert(addr, incoming);
                Admit::Fresh
            }
        }
    }

    /// The view dropped `id` (a trim, a cleared window): its post is no
    /// longer shown, so any version may come back later.
    pub fn forget(&mut self, id: &EventId) {
        if let Some(addr) = self.by_id.remove(id) {
            self.by_addr.remove(&addr);
        }
    }

    pub fn clear(&mut self) {
        self.by_addr.clear();
        self.by_id.clear();
    }

    /// How many editable posts are tracked (tests and diagnostics).
    pub fn len(&self) -> usize {
        self.by_addr.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_addr.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(keys: &Keys, kind: u16, d: Option<&str>, at: u64, body: &str) -> Event {
        let mut b =
            EventBuilder::new(Kind::from_u16(kind), body).custom_created_at(Timestamp::from(at));
        if let Some(d) = d {
            b = b.tag(Tag::identifier(d));
        }
        b.finalize(keys).expect("signs")
    }

    #[test]
    fn addresses_follow_nip01_ranges() {
        let k = Keys::generate();
        let hex = k.public_key().to_hex();
        assert_eq!(
            address(&ev(&k, 30023, Some("a"), 1, "")),
            Some(format!("30023:{hex}:a"))
        );
        // Missing and empty d tags are the same address.
        assert_eq!(
            address(&ev(&k, 30023, None, 1, "")),
            address(&ev(&k, 30023, Some(""), 1, ""))
        );
        assert_eq!(
            address(&ev(&k, 10002, None, 1, "")),
            Some(format!("10002:{hex}:"))
        );
        assert_eq!(address(&ev(&k, 1, None, 1, "")), None);
        // Pictures and videos stay regular, even with a d tag (#104).
        for kind in [20, 21, 22] {
            assert_eq!(
                address(&ev(&k, kind, Some("x"), 1, "")),
                None,
                "kind {kind}"
            );
        }
    }

    #[test]
    fn newer_wins_in_every_arrival_order() {
        let k = Keys::generate();
        let old = ev(&k, 30023, Some("a"), 100, "v1");
        let new = ev(&k, 30023, Some("a"), 200, "v2");

        let mut v = Versions::default();
        assert_eq!(v.admit(&old), Admit::Fresh);
        assert_eq!(v.admit(&new), Admit::Replaces(old.id));
        assert_eq!(v.admit(&old), Admit::Stale);

        let mut v = Versions::default();
        assert_eq!(v.admit(&new), Admit::Fresh);
        assert_eq!(v.admit(&old), Admit::Stale);
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn same_date_keeps_the_lowest_id() {
        let k = Keys::generate();
        let a = ev(&k, 30023, Some("a"), 100, "one");
        let b = ev(&k, 30023, Some("a"), 100, "two");
        let (low, high) = if a.id < b.id { (a, b) } else { (b, a) };

        let mut v = Versions::default();
        assert_eq!(v.admit(&high), Admit::Fresh);
        assert_eq!(v.admit(&low), Admit::Replaces(high.id));
        assert_eq!(v.admit(&high), Admit::Stale);

        let mut v = Versions::default();
        assert_eq!(v.admit(&low), Admit::Fresh);
        assert_eq!(v.admit(&high), Admit::Stale);
        assert_eq!(newest([high.clone(), low.clone()]).unwrap().id, low.id);
    }

    #[test]
    fn different_authors_kinds_and_tags_stay_separate() {
        let (k1, k2) = (Keys::generate(), Keys::generate());
        let mut v = Versions::default();
        for e in [
            ev(&k1, 30023, Some("a"), 100, ""),
            ev(&k2, 30023, Some("a"), 200, ""),
            ev(&k1, 30024, Some("a"), 300, ""),
            ev(&k1, 30023, Some("b"), 400, ""),
            ev(&k1, 30023, None, 500, ""),
        ] {
            assert_eq!(v.admit(&e), Admit::Fresh);
        }
        assert_eq!(v.len(), 5);
    }

    #[test]
    fn regular_events_are_never_replaced() {
        let k = Keys::generate();
        let mut v = Versions::default();
        for at in [100, 200] {
            assert_eq!(v.admit(&ev(&k, 1, None, at, "note")), Admit::Fresh);
            assert_eq!(v.admit(&ev(&k, 21, Some("x"), at, "video")), Admit::Fresh);
        }
        assert!(v.is_empty());
    }

    #[test]
    fn repeats_and_forgotten_posts() {
        let k = Keys::generate();
        let old = ev(&k, 30023, Some("a"), 100, "v1");
        let new = ev(&k, 30023, Some("a"), 200, "v2");
        let mut v = Versions::default();
        assert_eq!(v.admit(&new), Admit::Fresh);
        assert_eq!(v.admit(&new), Admit::Fresh);
        v.forget(&new.id);
        assert!(v.is_empty());
        // Once the shown version left the view, any version may come back.
        assert_eq!(v.admit(&old), Admit::Fresh);
        // Forgetting a replaced id is a no-op.
        assert_eq!(v.admit(&new), Admit::Replaces(old.id));
        v.forget(&old.id);
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn only_events_at_the_address_count() {
        let me = Keys::generate();
        let other = Keys::generate();
        let mine = ev(&me, 30023, Some("a"), 10, "mine");
        // A relay answers with someone else's post, and one of mine at
        // another address, both dated later.
        let theirs = ev(&other, 30023, Some("a"), 99, "theirs");
        let elsewhere = ev(&me, 30023, Some("b"), 99, "elsewhere");
        let got = newest_at(
            [theirs, elsewhere, mine.clone()],
            30023,
            &me.public_key(),
            "a",
        );
        assert_eq!(got.map(|e| e.id), Some(mine.id));
        assert!(newest_at([], 30023, &me.public_key(), "a").is_none());
    }
}
