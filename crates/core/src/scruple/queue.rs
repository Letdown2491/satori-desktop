//! Zaps waiting to be claimed. Anyone can send made-up ones for free, so
//! they must not keep out real ones.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use nostr::prelude::*;

/// Most zaps held at once for each mint. A mint that's gone holds up only
/// its own.
pub const MAX: usize = 300;
/// A sender's clock may be a little off.
pub const MAX_AHEAD_SECS: u64 = 60 * 60;
/// How many zaps are remembered, so each is tried once.
const MAX_KNOWN: usize = 3_000;
/// How many claims may fail in this time at each mint. Each asks the mint
/// several questions, and anyone can send zaps that fail.
const MAX_FAILED: usize = 60;
const FAILED_WITHIN: Duration = Duration::from_secs(10 * 60);
/// What was wrong may pass, but not at once.
const SECOND_TRY_AFTER: Duration = Duration::from_secs(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    New,
    /// It was here before, or its date is too far off.
    Known,
    /// Its mint has enough of them waiting. Add it again later.
    Full,
}

struct Waiting {
    ev: Event,
    mint: String,
    tries: u32,
    failed_at: Option<Instant>,
    /// There's no room for it in the wallet.
    is_held: bool,
    place: u64,
}

#[derive(Default)]
pub struct ZapQueue {
    waiting: HashMap<EventId, Waiting>,
    known: HashSet<EventId>,
    order: VecDeque<EventId>,
    next: u64,
    /// By mint, when claims failed.
    failures: HashMap<String, Vec<Instant>>,
}

impl ZapQueue {
    /// Adds a zap to the end. In a full queue, one that failed or is held
    /// makes room.
    pub fn add(&mut self, ev: Event, mint: &str, now: u64) -> Added {
        if self.knows(&ev.id) || ev.created_at.as_secs() > now + MAX_AHEAD_SECS {
            return Added::Known;
        }
        let same = || self.waiting.iter().filter(|(_, w)| w.mint == mint);
        if same().count() >= MAX {
            let failed = same().find(|(_, w)| w.tries > 0).map(|(id, _)| *id);
            let held = same().find(|(_, w)| w.is_held).map(|(id, _)| *id);
            let Some(out) = failed.or(held) else {
                return Added::Full;
            };
            self.waiting.remove(&out);
            if failed.is_none() {
                // Nothing is wrong with it, so it may come back.
                self.known.remove(&out);
                self.order.retain(|id| *id != out);
            }
        }
        self.ignore(ev.id);
        self.next += 1;
        let zap = Waiting {
            mint: mint.to_string(),
            tries: 0,
            failed_at: None,
            is_held: false,
            place: self.next,
            ev,
        };
        self.waiting.insert(zap.ev.id, zap);
        Added::New
    }

    /// Remembers a zap, so it isn't looked at again.
    pub fn ignore(&mut self, id: EventId) {
        if !self.known.insert(id) {
            return;
        }
        self.order.push_back(id);
        if self.order.len() > MAX_KNOWN
            && let Some(old) = self.order.pop_front()
        {
            self.known.remove(&old);
        }
    }

    pub fn knows(&self, id: &EventId) -> bool {
        self.known.contains(id) || self.waiting.contains_key(id)
    }

    /// The order to claim them in: the one that just `came`, then whoever has
    /// waited longest. After many failures the one that came waits too, or a
    /// stream of made-up ones would always be first.
    pub fn in_turn(&self, came: Option<EventId>, now: Instant) -> Vec<Event> {
        let is_calm = |w: &Waiting| self.failed_lately(&w.mint, now) < MAX_FAILED / 2;
        let came = came.filter(|id| self.waiting.get(id).is_some_and(is_calm));
        let is_ready = |w: &&Waiting| {
            let failed = w.failed_at.map(|at| now.duration_since(at));
            failed.is_none_or(|ago| ago >= SECOND_TRY_AFTER)
        };
        let mut out: Vec<&Waiting> = self.waiting.values().filter(is_ready).collect();
        out.sort_by_key(|w| (Some(w.ev.id) != came, w.is_held, w.tries, w.place));
        out.into_iter().map(|w| w.ev.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn remove(&mut self, id: &EventId) {
        self.waiting.remove(id);
    }

    pub fn remove_up_to(&mut self, at: Timestamp) {
        self.waiting.retain(|_, w| w.ev.created_at > at);
    }

    fn failed_lately(&self, mint: &str, now: Instant) -> usize {
        let is_recent = |at: &&Instant| now.duration_since(**at) < FAILED_WITHIN;
        let failures = self.failures.get(mint).into_iter().flatten();
        failures.filter(is_recent).count()
    }

    /// Whether too many claims failed at this mint to try another one now.
    pub fn is_paused(&self, mint: &str, now: Instant) -> bool {
        self.failed_lately(mint, now) >= MAX_FAILED
    }

    /// It gets a second try, and that's it.
    pub fn failed(&mut self, id: &EventId, now: Instant) {
        let Some(zap) = self.waiting.get_mut(id) else {
            return;
        };
        let failures = self.failures.entry(zap.mint.clone()).or_default();
        failures.retain(|at| now.duration_since(*at) < FAILED_WITHIN);
        failures.push(now);
        zap.tries += 1;
        zap.failed_at = Some(now);
        if zap.tries >= 2 {
            self.waiting.remove(id);
        }
    }

    pub fn hold(&mut self, id: &EventId) {
        if let Some(zap) = self.waiting.get_mut(id) {
            zap.is_held = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zap(at: u64) -> Event {
        EventBuilder::new(Kind::Custom(9322), "")
            .custom_created_at(Timestamp::from(at))
            .finalize(&Keys::generate())
            .unwrap()
    }

    #[test]
    fn each_zap_is_tried_at_most_twice() {
        let mut q = ZapQueue::default();
        let ev = zap(10);
        assert_eq!(q.add(ev.clone(), "a", 100), Added::New);
        assert_eq!(q.add(ev.clone(), "a", 100), Added::Known);
        let now = Instant::now();
        q.failed(&ev.id, now);
        assert_eq!(q.len(), 1);
        assert!(q.in_turn(Some(ev.id), now).is_empty(), "not right away");
        assert_eq!(q.in_turn(None, now + SECOND_TRY_AFTER).len(), 1);
        q.failed(&ev.id, Instant::now());
        assert!(q.is_empty());
        assert_eq!(q.add(ev, "a", 100), Added::Known, "it doesn't come back");
    }

    #[test]
    fn far_off_dates_are_refused() {
        let mut q = ZapQueue::default();
        let far = zap(100 + MAX_AHEAD_SECS + 1);
        assert_eq!(q.add(far, "a", 100), Added::Known);
        assert_eq!(q.add(zap(100 + MAX_AHEAD_SECS), "a", 100), Added::New);
    }

    #[test]
    fn a_full_queue_turns_new_ones_away_and_keeps_its_order() {
        let mut q = ZapQueue::default();
        let first = zap(1);
        q.add(first.clone(), "a", 10_000);
        for i in 1..MAX as u64 {
            assert_eq!(q.add(zap(100 + i), "a", 10_000), Added::New);
        }
        assert_eq!(
            q.in_turn(None, Instant::now())[0].id,
            first.id,
            "it came first"
        );
        let late = zap(6_000);
        assert_eq!(q.add(late.clone(), "a", 10_000), Added::Full);
        assert_eq!(q.add(zap(6_001), "b", 10_000), Added::New, "its own room");
        // One that failed makes room, and doesn't come back.
        let failed = q.in_turn(None, Instant::now())[5].clone();
        q.failed(&failed.id, Instant::now());
        assert_eq!(q.add(late.clone(), "a", 10_000), Added::New);
        assert!(
            q.in_turn(None, Instant::now())
                .iter()
                .all(|e| e.id != failed.id)
        );
        assert_eq!(q.add(failed, "a", 10_000), Added::Known);
        assert_eq!(q.in_turn(Some(late.id), Instant::now())[0].id, late.id);
        // One that's held makes room too, and may come back.
        q.hold(&first.id);
        assert_eq!(q.add(zap(6_002), "a", 10_000), Added::New);
        assert!(!q.knows(&first.id));
    }

    /// 60 in 10 minutes, so a new fake every 5 seconds could take each try
    /// that comes free.
    #[test]
    fn a_stream_of_made_up_zaps_does_not_keep_a_real_one_waiting() {
        let mut q = ZapQueue::default();
        let start = Instant::now();
        let real = zap(1);
        for i in 0..200 {
            let now = start + Duration::from_secs(5 * i);
            if i == 60 {
                q.add(real.clone(), "a", 10_000);
            }
            let fake = zap(100 + i);
            q.add(fake.clone(), "a", 10_000);
            for ev in q.in_turn(Some(fake.id), now) {
                if q.is_paused("a", now) {
                    break;
                }
                if ev.id == real.id {
                    return;
                }
                q.failed(&ev.id, now);
            }
        }
        panic!("the real one never got its turn");
    }

    #[test]
    fn failures_at_one_mint_leave_the_others_alone() {
        let mut q = ZapQueue::default();
        let now = Instant::now();
        for i in 0..MAX_FAILED as u64 {
            let fake = zap(i);
            q.add(fake.clone(), "a", 10_000);
            q.failed(&fake.id, now);
        }
        assert!(q.is_paused("a", now));
        assert!(!q.is_paused("b", now));
        assert!(!q.is_paused("a", now + FAILED_WITHIN));
    }

    #[test]
    fn older_ones_can_be_dropped_together() {
        let mut q = ZapQueue::default();
        for at in [1, 2, 3] {
            q.add(zap(at), "a", 10);
        }
        q.remove_up_to(Timestamp::from(2));
        assert_eq!(q.in_turn(None, Instant::now())[0].created_at.as_secs(), 3);
        assert_eq!(q.len(), 1);
    }
}
