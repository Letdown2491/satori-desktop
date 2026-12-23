//! Which periods each relay was asked about, and answered in full (#105,
//! D183). A saved post doesn't prove the time around it was checked, so
//! the timeline looks here before it shows two posts as neighbors.
//!
//! Kept by relay, author and set of kinds, one file per account, inside
//! the store's own directory: a store that is replaced or removed takes
//! its record with it, and everything is checked again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use nostr::prelude::PublicKey;
use serde::{Deserialize, Serialize};

/// Unix seconds, both ends included.
pub type Span = (u64, u64);

/// Posts can reach a relay after their own date. Once a check is this old,
/// the hour before it is checked again.
const RECHECK_AFTER: u64 = 600;
const LATE: u64 = 3600;
/// Sets of kinds kept (the timeline's, each type's): the least recently
/// used goes first. A changed content setting is a new set.
const MAX_SETS: usize = 8;
/// Relays kept per set, the longest unused going first.
const MAX_RELAYS: usize = 250;

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
struct Entry {
    /// Oldest first, never touching.
    spans: Vec<Span>,
    /// When the newest part was first checked.
    at: u64,
}

impl Entry {
    /// What still counts at `now`: see [`RECHECK_AFTER`].
    fn fresh(&self, now: u64) -> Vec<Span> {
        if now.saturating_sub(self.at) < RECHECK_AFTER {
            return self.spans.clone();
        }
        let end = self.at.saturating_sub(LATE);
        self.spans
            .iter()
            .filter(|s| s.0 <= end)
            .map(|s| (s.0, s.1.min(end)))
            .collect()
    }
}

type ByRelay = HashMap<String, HashMap<PublicKey, Entry>>;

#[derive(Debug, Default)]
pub struct Checked {
    /// Most recently used last. Kinds are sorted.
    sets: Vec<(Vec<u16>, ByRelay)>,
}

/// One relay's next question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub relay: String,
    pub authors: Vec<PublicKey>,
    pub span: Span,
}

/// Who is read where.
pub type Route = Vec<(String, Vec<PublicKey>)>;

impl Checked {
    /// `relay` answered in full about `authors` for `span`.
    pub fn record(
        &mut self,
        kinds: &[u16],
        relay: &str,
        authors: &[PublicKey],
        span: Span,
        now: u64,
    ) {
        let ix = match self.sets.iter().position(|(k, _)| k == kinds) {
            Some(ix) => ix,
            None => {
                if self.sets.len() >= MAX_SETS {
                    self.sets.remove(0);
                }
                self.sets.push((kinds.to_vec(), ByRelay::new()));
                self.sets.len() - 1
            }
        };
        let mut set = self.sets.remove(ix);
        let relays = &mut set.1;
        if relays.len() >= MAX_RELAYS && !relays.contains_key(relay) {
            let last_used = |of: &HashMap<PublicKey, Entry>| of.values().map(|e| e.at).max();
            let oldest = relays.iter().min_by_key(|(_, of)| last_used(of));
            if let Some(url) = oldest.map(|(url, _)| url.clone()) {
                relays.remove(&url);
            }
        }
        let of = relays.entry(relay.to_string()).or_default();
        for who in authors {
            let entry = of.entry(*who).or_insert_with(|| Entry {
                spans: Vec::new(),
                at: now,
            });
            if now.saturating_sub(entry.at) >= RECHECK_AFTER
                && span.1 > entry.at.saturating_sub(LATE)
            {
                entry.spans = entry.fresh(now);
                entry.at = now;
            }
            entry.spans.push(span);
            entry.spans = joined(std::mem::take(&mut entry.spans));
        }
        self.sets.push(set);
    }

    /// What to ask next so `need` is checked everywhere on `route`: one
    /// question per relay (and per 200 authors), about the newest unchecked
    /// stretch in `need`. It reaches down as far as that stretch does, but
    /// not below `floor`, so one answer can serve many pages.
    pub fn plan(&self, kinds: &[u16], route: &Route, need: Span, floor: u64, now: u64) -> Vec<Ask> {
        let mut asks = Vec::new();
        for (relay, authors) in route {
            let mut who = Vec::new();
            let mut span = (u64::MAX, 0);
            for author in authors {
                let done = self.spans(kinds, Some(relay), author, Some(now));
                let Some(&(_, top)) = holes(&done, need).last() else {
                    continue;
                };
                let below = done.iter().rev().find(|s| s.1 < top);
                let low = below.map_or(0, |s| s.1 + 1).max(floor).min(top);
                who.push(*author);
                span = (span.0.min(low), span.1.max(top));
            }
            for authors in who.chunks(crate::outbox::MAX_AUTHORS_PER_FILTER) {
                asks.push(Ask {
                    relay: relay.clone(),
                    authors: authors.to_vec(),
                    span,
                });
            }
        }
        asks
    }

    /// The parts of `need` that no relay has answered for, for at least
    /// one of `authors`. An older check still counts here: a gap is only
    /// shown where posts were never asked for.
    pub fn gaps(&self, kinds: &[u16], authors: &[PublicKey], need: Span) -> Vec<Span> {
        let all = authors
            .iter()
            .flat_map(|who| holes(&self.spans(kinds, None, who, None), need));
        joined(all.collect())
    }

    /// The authors behind [`Checked::gaps`].
    pub fn unanswered(&self, kinds: &[u16], authors: &[PublicKey], need: Span) -> Vec<PublicKey> {
        let lacks = |who: &&PublicKey| !holes(&self.spans(kinds, None, who, None), need).is_empty();
        authors.iter().filter(lacks).copied().collect()
    }

    /// An author's checked periods for `kinds`, on one relay or any. A
    /// check of more kinds counts too. `now` leaves out what is due again.
    fn spans(
        &self,
        kinds: &[u16],
        relay: Option<&str>,
        who: &PublicKey,
        now: Option<u64>,
    ) -> Vec<Span> {
        let mut out = Vec::new();
        for (set, relays) in &self.sets {
            if !kinds.iter().all(|k| set.binary_search(k).is_ok()) {
                continue;
            }
            let one = relay.map(|r| relays.get(r).into_iter());
            let any = relay.is_none().then(|| relays.values());
            for of in one.into_iter().flatten().chain(any.into_iter().flatten()) {
                match (of.get(who), now) {
                    (Some(entry), Some(now)) => out.extend(entry.fresh(now)),
                    (Some(entry), None) => out.extend(&entry.spans),
                    (None, _) => {}
                }
            }
        }
        joined(out)
    }

    /// Posts from before `cutoff` were cleaned out of the store.
    pub fn forget_before(&mut self, cutoff: u64) {
        for (_, relays) in &mut self.sets {
            for of in relays.values_mut() {
                of.retain(|_, entry| {
                    entry.spans.retain(|s| s.1 >= cutoff);
                    if let Some(first) = entry.spans.first_mut() {
                        first.0 = first.0.max(cutoff);
                    }
                    !entry.spans.is_empty()
                });
            }
        }
    }

    /// Drop everyone not in `follows`: following them again starts over.
    pub fn keep_only(&mut self, follows: &HashSet<PublicKey>) {
        for (_, relays) in &mut self.sets {
            for of in relays.values_mut() {
                of.retain(|who, _| follows.contains(who));
            }
            relays.retain(|_, of| !of.is_empty());
        }
    }
}

/// Sorted, with overlapping and touching spans joined.
fn joined(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable();
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(last) if s.0 <= last.1.saturating_add(1) => last.1 = last.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

/// The parts of `need` outside `done`, which is sorted and joined.
fn holes(done: &[Span], need: Span) -> Vec<Span> {
    let mut out = Vec::new();
    let mut from = need.0;
    for s in done {
        if s.1 < from {
            continue;
        }
        if s.0 > need.1 {
            break;
        }
        if s.0 > from {
            out.push((from, s.0 - 1));
        }
        from = s.1.saturating_add(1);
    }
    if from <= need.1 {
        out.push((from, need.1));
    }
    out
}

/// A pane's known gaps after a load looked at `looked` and found `found`.
pub fn update_gaps(gaps: &[Span], looked: Span, found: &[Span]) -> Vec<Span> {
    let kept = gaps.iter().flat_map(|g| holes(&[looked], *g));
    joined(kept.chain(found.iter().copied()).collect())
}

// --- on disk ---------------------------------------------------------------

/// Authors checked together share their spans, so the file groups them and
/// names each author once.
#[derive(Serialize, Deserialize)]
struct Disk {
    authors: Vec<PublicKey>,
    sets: Vec<DiskSet>,
}

#[derive(Serialize, Deserialize)]
struct DiskSet {
    kinds: Vec<u16>,
    relays: BTreeMap<String, Vec<DiskGroup>>,
}

#[derive(Serialize, Deserialize)]
struct DiskGroup {
    /// Places in [`Disk::authors`].
    who: Vec<usize>,
    spans: Vec<Span>,
    at: u64,
}

fn path(store: &Path, account: &PublicKey) -> PathBuf {
    store.join(format!("checked-{}.json", account.to_hex()))
}

/// The files of every account in a store's directory.
pub(crate) fn files(store: &Path) -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir(store) else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|f| {
            let name = f.file_name();
            let name = name.to_string_lossy();
            name.starts_with("checked-") && name.ends_with(".json")
        })
        .map(|f| f.path())
        .collect()
}

fn read(path: &Path) -> Checked {
    let disk = std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Disk>(&raw).ok());
    let Some(disk) = disk else {
        return Checked::default();
    };
    let sets = disk.sets.into_iter().map(|set| {
        let relays = set.relays.into_iter().map(|(relay, groups)| {
            let mut of = HashMap::new();
            for g in groups {
                let entry = Entry {
                    spans: joined(g.spans),
                    at: g.at,
                };
                for who in g.who.iter().filter_map(|i| disk.authors.get(*i)) {
                    of.insert(*who, entry.clone());
                }
            }
            (relay, of)
        });
        (set.kinds, relays.collect())
    });
    Checked {
        sets: sets.collect(),
    }
}

fn body(checked: &Checked) -> std::io::Result<Vec<u8>> {
    let mut authors: Vec<PublicKey> = Vec::new();
    let mut place: HashMap<PublicKey, usize> = HashMap::new();
    let mut sets = Vec::new();
    for (kinds, by_relay) in &checked.sets {
        let mut relays = BTreeMap::new();
        for (relay, of) in by_relay {
            let mut groups: HashMap<&Entry, Vec<usize>> = HashMap::new();
            for (who, entry) in of {
                let ix = *place.entry(*who).or_insert_with(|| {
                    authors.push(*who);
                    authors.len() - 1
                });
                groups.entry(entry).or_default().push(ix);
            }
            let groups = groups.into_iter().map(|(entry, who)| DiskGroup {
                who,
                spans: entry.spans.clone(),
                at: entry.at,
            });
            relays.insert(relay.clone(), groups.collect());
        }
        sets.push(DiskSet {
            kinds: kinds.clone(),
            relays,
        });
    }
    Ok(serde_json::to_vec(&Disk { authors, sets })?)
}

fn write(path: &Path, checked: &Checked) -> std::io::Result<()> {
    crate::sidecar::try_write_atomic(path, &body(checked)?)
}

pub fn load(store: &Path, account: &PublicKey) -> Checked {
    read(&path(store, account))
}

pub fn save(store: &Path, account: &PublicKey, checked: &Checked) {
    // Gone with its store: don't bring the directory back.
    if store.is_dir()
        && let Err(e) = write(&path(store, account), checked)
    {
        eprintln!("[core] checked periods: not saved ({})", e.kind());
    }
}

/// [`Checked::forget_before`] for every account that used this store.
pub fn forget_everywhere(store: &Path, cutoff: u64) {
    for file in files(store) {
        let mut checked = read(&file);
        checked.forget_before(cutoff);
        if let Err(e) = write(&file, &checked) {
            // A record that says too much is worse than none.
            eprintln!("[core] checked periods: dropped ({})", e.kind());
            let _ = std::fs::remove_file(&file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::Keys;

    const NOW: u64 = 1_000_000;
    const K: &[u16] = &[1, 6];

    fn people(n: usize) -> Vec<PublicKey> {
        (0..n).map(|_| Keys::generate().public_key()).collect()
    }

    fn route(relays: &[&str], who: &[PublicKey]) -> Route {
        relays
            .iter()
            .map(|r| (r.to_string(), who.to_vec()))
            .collect()
    }

    fn ask(relay: &str, who: &[PublicKey], span: Span) -> Ask {
        Ask {
            relay: relay.into(),
            authors: who.to_vec(),
            span,
        }
    }

    #[test]
    fn spans_join_and_leave_holes() {
        assert_eq!(joined(vec![(5, 9), (1, 4), (20, 30)]), [(1, 9), (20, 30)]);
        let done = [(10, 20), (30, 40)];
        assert_eq!(holes(&done, (0, 50)), [(0, 9), (21, 29), (41, 50)]);
        assert_eq!(holes(&done, (12, 18)), []);
        assert_eq!(holes(&done, (15, 35)), [(21, 29)]);
        assert_eq!(holes(&[], (3, 3)), [(3, 3)]);
    }

    #[test]
    fn only_what_was_never_checked_is_asked() {
        let who = people(1);
        let r = route(&["a", "b"], &who);
        let mut c = Checked::default();
        // Nothing known: ask as far down as one answer can go.
        assert_eq!(
            c.plan(K, &r, (500, 900), 0, NOW),
            [ask("a", &who, (0, 900)), ask("b", &who, (0, 900))]
        );
        c.record(K, "a", &who, (0, 700), NOW);
        c.record(K, "b", &who, (0, 900), NOW);
        assert_eq!(
            c.plan(K, &r, (500, 900), 0, NOW),
            [ask("a", &who, (701, 900))]
        );
        assert_eq!(c.plan(K, &r, (500, 700), 0, NOW), []);
        // The newest unchecked stretch goes first.
        c.record(K, "a", &who, (800, 850), NOW);
        assert_eq!(
            c.plan(K, &r, (500, 900), 0, NOW),
            [ask("a", &who, (851, 900))]
        );
        // One relay's answer means the reader isn't told about a gap.
        assert_eq!(c.gaps(K, &who, (500, 900)), []);
        assert_eq!(c.gaps(K, &who, (500, 950)), [(901, 950)]);
    }

    #[test]
    fn new_follows_relays_and_kinds_start_over() {
        let who = people(2);
        let mut c = Checked::default();
        c.record(K, "a", &who[..1], (0, 900), NOW);
        let need = (500, 900);
        assert_eq!(
            c.plan(K, &route(&["a"], &who), need, 0, NOW),
            [ask("a", &who[1..], (0, 900))]
        );
        assert_eq!(c.plan(K, &route(&["b"], &who[..1]), need, 0, NOW).len(), 1);
        // Fewer kinds were part of that check; other ones weren't.
        assert_eq!(c.plan(&[6], &route(&["a"], &who[..1]), need, 0, NOW), []);
        let more = c.plan(&[1, 20], &route(&["a"], &who[..1]), need, 0, NOW);
        assert_eq!(more.len(), 1);
        // Unfollowed, then followed again.
        c.keep_only(&HashSet::new());
        assert_eq!(c.plan(K, &route(&["a"], &who[..1]), need, 0, NOW).len(), 1);
    }

    #[test]
    fn the_last_hour_is_checked_again_later() {
        let who = people(1);
        let r = route(&["a"], &who);
        let mut c = Checked::default();
        c.record(K, "a", &who, (0, NOW), NOW);
        let soon = NOW + 60;
        assert_eq!(
            c.plan(K, &r, (0, soon), 0, soon),
            [ask("a", &who, (NOW + 1, soon))]
        );
        // Checking the newest minutes often doesn't put the recheck off.
        c.record(K, "a", &who, (NOW + 1, soon), soon);
        let later = NOW + RECHECK_AFTER;
        assert_eq!(
            c.plan(K, &r, (0, later), 0, later),
            [ask("a", &who, (NOW - LATE + 1, later))]
        );
        // It isn't a gap meanwhile: those posts were asked for once.
        assert_eq!(c.gaps(K, &who, (0, soon)), []);
        // A cut-short recheck leaves the rest due.
        c.record(K, "a", &who, (NOW, later), later);
        assert_eq!(
            c.plan(K, &r, (0, later), 0, later),
            [ask("a", &who, (NOW - LATE + 1, NOW - 1))]
        );
    }

    #[test]
    fn records_are_kept_per_account_and_follow_the_store() {
        let dir = std::env::temp_dir().join(format!("satori-checked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (me, who) = (people(2), people(3));
        let mut c = Checked::default();
        c.record(K, "a", &who, (100, 900), NOW);
        c.record(K, "a", &who[..1], (950, 960), NOW);
        c.record(&[20], "b", &who[1..], (0, 50), NOW);
        save(&dir, &me[0], &c);
        let need = (0, 1000);
        let back = load(&dir, &me[0]);
        for kinds in [K, &[20]] {
            for one in who.chunks(1) {
                assert_eq!(back.gaps(kinds, one, need), c.gaps(kinds, one, need));
            }
        }
        assert_eq!(load(&dir, &me[1]).gaps(K, &who, need), [need]);
        // The cleanup deletes old posts: their periods are unchecked again.
        forget_everywhere(&dir, 500);
        let back = load(&dir, &me[0]);
        assert_eq!(back.gaps(K, &who[1..], (0, 900)), [(0, 499)]);
        assert_eq!(back.gaps(&[20], &who, need), [need]);
        // A removed store isn't brought back, and leaves no record.
        std::fs::remove_dir_all(&dir).unwrap();
        save(&dir, &me[0], &c);
        assert!(!dir.exists());
        assert_eq!(load(&dir, &me[0]).gaps(K, &who, need), [need]);
    }

    #[test]
    fn the_record_stays_small() {
        let who = people(1);
        let mut c = Checked::default();
        for n in 0..(MAX_RELAYS as u64 + 5) {
            c.record(K, &format!("r{n}"), &who, (0, 9), NOW + n);
        }
        assert_eq!(c.sets[0].1.len(), MAX_RELAYS);
        assert!(!c.sets[0].1.contains_key("r0"));
        for k in 0..20 {
            c.record(&[k], "a", &who, (0, 9), NOW);
        }
        assert_eq!(c.sets.len(), MAX_SETS);
    }

    #[test]
    fn a_pane_replaces_only_the_gaps_it_looked_at() {
        let known = [(100, 200), (500, 600)];
        assert_eq!(
            update_gaps(&known, (550, 900), &[]),
            [(100, 200), (500, 549)]
        );
        assert_eq!(update_gaps(&known, (201, 499), &[(201, 499)]), [(100, 600)]);
        assert_eq!(update_gaps(&known, (0, 900), &[(5, 9)]), [(5, 9)]);
    }
}
