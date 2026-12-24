//! Filling the timeline's gaps (#105, D183): before a page is shown, the
//! relays are asked about any part of its period they haven't answered for.

use super::*;
use crate::checked::{self, Ask, Checked, Route, Span};
use crate::pool::Period;
use std::time::{Duration, Instant};

/// Rounds of questions one load may ask. Each goes on from where the last
/// answers stopped.
const ROUNDS: usize = 6;
/// No new round starts after this long: the reader is waiting. What is
/// left is a gap they can load.
/// (Longer in tests, whose reads are slower.)
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 12 });
/// An answer this short is taken as whole. A longer one may have been cut
/// off, even below the limit asked for, since relays have limits of their
/// own and don't say so: the next round asks on from its oldest post.
const WHOLE: usize = 20;
/// The fewest posts to ask a slow relay for at once.
const LEAST: usize = 50;
/// How long a relay that didn't answer is left alone.
const REST: Duration = Duration::from_secs(5 * 60);
/// The same when none did, which says more about our connection.
const REST_ALL: Duration = Duration::from_secs(30);
/// How long a route is kept: working it out reads every follow's relay
/// list, and asks for the missing ones.
const ROUTE_KEPT: Duration = Duration::from_secs(10 * 60);
/// A load this soon after another of the same kinds, as from a second
/// column, reads up to the same second, and so asks nothing new.
const SAME_TIME: u64 = 10;
/// Relays drop posts dated further ahead than this.
const AHEAD: u64 = 15 * 60;

/// What the current account's loads know.
#[derive(Default)]
pub(super) struct Fills {
    held: Mutex<Held>,
    /// One load at a time per set of kinds, so two columns don't ask the
    /// same thing twice.
    turns: Mutex<HashMap<Vec<u16>, Arc<tokio::sync::Mutex<()>>>>,
    /// One write at a time, each of the state as it is then, so an older
    /// one never lands last.
    disk: Mutex<()>,
    /// How many times old posts were cleaned up, and the last cutoff.
    cleaned: Mutex<(u64, u64)>,
}

#[derive(Default)]
struct Held {
    account: Option<PublicKey>,
    checked: Checked,
    route: Option<(Instant, Vec<PublicKey>, Arc<Route>)>,
    resting: HashMap<String, Instant>,
    /// Relays that ran out of time while sending, and how many posts to
    /// ask them for instead.
    slow: HashMap<String, usize>,
    /// What each set of kinds was last read up to.
    read_to: HashMap<Vec<u16>, u64>,
    /// How many times something was recorded.
    learned: u64,
}

impl Held {
    fn rests(&self, relay: &str) -> bool {
        self.resting
            .get(relay)
            .is_some_and(|until| Instant::now() < *until)
    }
}

impl Fills {
    /// Make the state `active`'s account's, read from disk.
    async fn open(&self, active: &Active) {
        let me = active.me;
        if self.held.lock().account == Some(me) {
            return;
        }
        let read = move || checked::load(&crate::config::events_dir(), &me);
        let checked = tokio::task::spawn_blocking(read).await;
        let mut held = self.held.lock();
        if held.account != Some(me) {
            *held = Held {
                account: Some(me),
                checked: checked.unwrap_or_default(),
                ..Held::default()
            };
        }
    }

    /// The state for `active`'s account. A load that outlived its session
    /// gets an empty one, and what it learns is dropped.
    fn with<R>(&self, active: &Active, f: impl FnOnce(&mut Held) -> R) -> R {
        let mut held = self.held.lock();
        if held.account == Some(active.me) {
            f(&mut held)
        } else {
            f(&mut Held::default())
        }
    }

    pub(super) fn turn(&self, kinds: &[u16]) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(self.turns.lock().entry(kinds.to_vec()).or_default())
    }

    /// Relays that didn't answer may now: we're back online.
    pub(super) fn wake(&self) {
        self.held.lock().resting.clear();
    }

    /// The old-post cleanup deleted what is older than `cutoff`.
    pub(super) fn forget_before(&self, cutoff: u64) {
        {
            let mut cleaned = self.cleaned.lock();
            *cleaned = (cleaned.0 + 1, cutoff);
        }
        self.held.lock().checked.forget_before(cutoff);
        let store = crate::config::events_dir();
        self.save(&store);
        let _writing = self.disk.lock();
        checked::forget_everywhere(&store, cutoff);
    }

    fn save(&self, store: &std::path::Path) {
        let _writing = self.disk.lock();
        let (me, body) = {
            let held = self.held.lock();
            let Some(me) = held.account else { return };
            (me, checked::encoded(&held.checked))
        };
        let saved = body.is_ok_and(|body| checked::save(store, &me, &body));
        if !saved {
            // The posts are written to the same disk, and may not have been
            // saved either: go back to what is known to be there.
            let known = checked::load(store, &me);
            let mut held = self.held.lock();
            if held.account == Some(me) {
                held.checked = known;
            }
        }
    }
}

/// Kind numbers, sorted: how the record names a set of kinds.
pub(super) fn kind_set(kinds: &[Kind]) -> Vec<u16> {
    let mut set: Vec<u16> = kinds.iter().map(|k| u16::from(*k)).collect();
    set.sort_unstable();
    set.dedup();
    set
}

/// What an answer to `ask` proves was checked. `sent` is when each of its
/// posts is dated. `None`: nothing, the relay didn't do what was asked.
fn proven(ask: &Ask, sent: &[u64]) -> Option<Span> {
    let (since, until) = ask.span;
    let inside = || sent.iter().filter(|ts| (since..=until).contains(*ts));
    if inside().count() < WHOLE {
        // Posts only from other periods: it ignores dates.
        return (sent.is_empty() || inside().next().is_some()).then_some(ask.span);
    }
    let oldest = *inside().min()?;
    // That second may hold more, so it's asked for again. If the whole
    // answer was that one second, asking again gets the same: move on.
    Some((oldest.saturating_add(1).min(until), until))
}

/// A load's reading so far.
pub(super) struct Fill<'a> {
    core: &'a Core,
    active: &'a Active,
    kinds: &'a [Kind],
    set: Vec<u16>,
    /// Fixed for the whole load, or every round would find new seconds.
    pub(super) now: u64,
    limit: usize,
    rounds: usize,
    started: Instant,
    /// Any relay answered.
    pub(super) asked: bool,
    /// [`Held::learned`] before the page was last read: when it has grown,
    /// another load may have saved posts the page lacks.
    seen: u64,
    /// Taken for the first question: a page that needs none never waits
    /// for another load.
    turn: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Core {
    /// Start filling for one load; `limit` posts per relay and round.
    pub(super) async fn fill<'a>(
        &'a self,
        active: &'a Active,
        kinds: &'a [Kind],
        limit: usize,
    ) -> Fill<'a> {
        let set = kind_set(kinds);
        self.fills.open(active).await;
        let (now, seen) = self.fills.with(active, |held| {
            let now = now_secs();
            held.checked.settle(now);
            let last = held.read_to.get(&set).copied().unwrap_or(0);
            let recent = last <= now && now - last < SAME_TIME;
            (if recent { last } else { now }, held.learned)
        });
        Fill {
            core: self,
            active,
            kinds,
            set,
            now,
            limit,
            rounds: 0,
            started: Instant::now(),
            asked: false,
            seen,
            turn: None,
        }
    }
}

impl Fill<'_> {
    /// Ask the relays about what `need` still lacks, and one round further
    /// down than that, to `floor`. True when something new was learned: the
    /// store may have more posts, so look at the page again and call this
    /// for what it needs now. False when there's nothing left to ask.
    pub(super) async fn round(&mut self, need: Span, floor: u64) -> bool {
        let need = (need.0, need.1.min(self.now));
        if self.rounds >= ROUNDS
            || self.started.elapsed() >= PATIENCE
            || need.0 > need.1
            || self.active.follows.is_empty()
        {
            return false;
        }
        self.rounds += 1;
        let route = self.route().await;
        let mut next = self.next_asks(&route, need, floor);
        if self.turn.is_none() && next.is_some() {
            self.turn = Some(self.core.fills.turn(&self.set).lock_owned().await);
            // Whoever had it may have asked the same.
            next = self.next_asks(&route, need, floor);
        }
        let Some((asks, last_resort)) = next else {
            return self.news();
        };
        let sent: Vec<(Ask, usize)> = self.core.fills.with(self.active, |held| {
            let sized = asks.into_iter().map(|mut ask| {
                if ask.span.1 >= self.now {
                    ask.span.1 = self.now + AHEAD;
                }
                let most = held.slow.get(&ask.relay).copied();
                (ask, most.unwrap_or(self.limit).min(self.limit))
            });
            sized.collect()
        });
        let pool = &self.active.pool;
        let cleaned = *self.core.fills.cleaned.lock();
        let answers = pool.read_periods(self.kinds, &sent).await;
        let any = answers.iter().any(|a| *a != Period::Unanswered);
        let rest = if any || pool.any_connected().await {
            REST
        } else {
            REST_ALL
        };
        let follows: HashSet<PublicKey> = self.active.follows.iter().copied().collect();
        self.core.fills.with(self.active, |held| {
            // The cleanup ran meanwhile, and may have taken some of these.
            // Read under `held`: a later one trims what is recorded here.
            let (cleanups, cutoff) = *self.core.fills.cleaned.lock();
            let kept_from = if cleanups == cleaned.0 { 0 } else { cutoff };
            for ((ask, limit), answer) in sent.iter().zip(&answers) {
                if *answer == Period::CutShort && *limit > LEAST {
                    let fewer = (limit / 4).max(LEAST);
                    held.slow.insert(ask.relay.clone(), fewer);
                    continue;
                }
                let whole = match answer {
                    Period::Answered(times) => proven(ask, times),
                    _ => None,
                };
                match whole {
                    Some(span) => {
                        let from = span.0.max(kept_from).min(self.now);
                        let span = (from, span.1.min(self.now).max(from));
                        held.checked
                            .record(&self.set, &ask.relay, &ask.authors, span, self.now);
                        held.resting.remove(&ask.relay);
                    }
                    None => {
                        held.resting
                            .insert(ask.relay.clone(), Instant::now() + rest);
                    }
                }
            }
            if any {
                held.learned += 1;
                let last = held.read_to.entry(self.set.clone()).or_default();
                *last = self.now.max(*last);
                held.checked.keep_only(&follows);
            }
        });
        self.asked |= any;
        let news = self.news();
        // With no answer, our own relays are still worth a try.
        any || news || !last_resort
    }

    /// Whether any load recorded something since the page was last read.
    fn news(&mut self) -> bool {
        let learned = self.core.fills.with(self.active, |held| held.learned);
        std::mem::replace(&mut self.seen, learned) != learned
    }

    /// The next questions, and whether they are the last resort.
    fn next_asks(&self, route: &Route, need: Span, floor: u64) -> Option<(Vec<Ask>, bool)> {
        let asks = self.plan(route, need, floor);
        if !asks.is_empty() {
            return Some((asks, false));
        }
        // Everyone some relay can answer for has been asked about. For the
        // rest, try our own relays, which see the follow list on every
        // start anyway.
        let missing = self.core.fills.with(self.active, |held| {
            held.checked
                .unanswered(&self.set, &self.active.follows, need)
        });
        if missing.is_empty() {
            return None;
        }
        let own = self.own_relays().into_iter();
        let asks = self.plan(&own.map(|r| (r, missing.clone())).collect(), need, floor);
        (!asks.is_empty()).then_some((asks, true))
    }

    fn plan(&self, route: &Route, need: Span, floor: u64) -> Vec<Ask> {
        self.core.fills.with(self.active, |held| {
            let open: Route = route
                .iter()
                .filter(|(relay, _)| !relay_latency::is_read_dead(relay) && !held.rests(relay))
                .cloned()
                .collect();
            held.checked.plan(&self.set, &open, need, floor, self.now)
        })
    }

    async fn route(&self) -> Arc<Route> {
        let follows = &self.active.follows;
        let kept = self.core.fills.with(self.active, |held| {
            held.route
                .as_ref()
                .filter(|(at, who, _)| at.elapsed() < ROUTE_KEPT && who == follows)
                .map(|(_, _, route)| Arc::clone(route))
        });
        if let Some(route) = kept {
            return route;
        }
        let route = self.active.pool.route(follows).await;
        let mut route: Route = route
            .into_iter()
            .filter(|(relay, _)| crate::pool::keeps_posts(relay))
            .map(|(relay, who)| {
                let who = who.iter().filter_map(|a| PublicKey::from_str(a).ok());
                (relay, who.collect())
            })
            .collect();
        // Follows whose own relays aren't known were sent to the indexers:
        // ask all of ours about them instead.
        let known: HashSet<PublicKey> = route
            .iter()
            .filter(|(relay, _)| !crate::pool::is_indexer(relay))
            .flat_map(|(_, who)| who.iter().copied())
            .collect();
        let lost: Vec<PublicKey> = follows
            .iter()
            .filter(|who| !known.contains(who))
            .copied()
            .collect();
        if !lost.is_empty() {
            for relay in self.own_relays() {
                match route.iter_mut().find(|(r, _)| *r == relay) {
                    Some((_, who)) => {
                        let has: HashSet<PublicKey> = who.iter().copied().collect();
                        who.extend(lost.iter().filter(|w| !has.contains(w)));
                    }
                    None => route.push((relay, lost.clone())),
                }
            }
        }
        let route = Arc::new(route);
        self.core.fills.with(self.active, |held| {
            held.route = Some((Instant::now(), follows.clone(), Arc::clone(&route)));
        });
        route
    }

    /// The session's own relays that keep posts.
    fn own_relays(&self) -> Vec<String> {
        let mut own = self.active.pool.read_relays();
        own.retain(|r| crate::pool::keeps_posts(r));
        own
    }

    /// What the pane should know about the period it now shows: where
    /// nobody could answer, posts may be missing.
    pub(super) fn found(&self, looked: Span) -> FeedEvent {
        // All of it is dated later than our clock says it is.
        if looked.0 > self.now {
            return FeedEvent::Gaps {
                looked,
                gaps: Vec::new(),
            };
        }
        let looked = (looked.0, looked.1.min(self.now).max(looked.0));
        let gaps = self.core.fills.with(self.active, |held| {
            held.checked.gaps(&self.set, &self.active.follows, looked)
        });
        if self.asked {
            let fills = Arc::clone(&self.core.fills);
            let store = crate::config::events_dir();
            tokio::task::spawn_blocking(move || fills.save(&store));
        }
        if !gaps.is_empty() {
            crate::dlog!("feed: {} period(s) no relay answered for", gaps.len());
        }
        FeedEvent::Gaps { looked, gaps }
    }

    /// Deletions of what was just read (NIP-09).
    pub(super) async fn deletions(&self, span: Span) {
        let filter = Filter::new()
            .kind(Kind::EventDeletion)
            .authors(self.active.follows.clone())
            .since(Timestamp::from(span.0.saturating_sub(86_400)))
            .limit(crate::outbox::QUERY_LIMIT);
        let filter = if span.1 >= self.now {
            filter
        } else {
            filter.until(Timestamp::from(span.1))
        };
        let _ = self.active.pool.get(filter).await;
    }
}

impl Core {
    /// **Load missing posts**: ask again about a gap a pane knows of, now,
    /// whatever failed before. Sends the newest posts in it, then what is
    /// still missing: with more posts than one load shows, the rest of the
    /// period stays a gap to load next.
    pub fn load_gap(self: &Arc<Self>, gap: Span, kinds: Vec<Kind>) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            if let Err(e) = this.load_gap_inner(gap, &kinds, &tx).await {
                let _ = tx.send(FeedEvent::Failed(e.to_string()));
            }
        });
        rx
    }

    async fn load_gap_inner(
        &self,
        gap: Span,
        kinds: &[Kind],
        tx: &mpsc::UnboundedSender<FeedEvent>,
    ) -> Result<()> {
        let active = self.active().await?;
        let mut fill = self.fill(&active, kinds, TOPUP_DEPTH * 2).await;
        self.fills.wake();
        let window = async || {
            let store = &active.pool.store;
            store
                .feed_window(&active.follows, Some(gap.1), REFRESH_CAP, kinds.to_vec())
                .await
                .map_err(|e| LoginError::Resume(e.to_string()))
        };
        let mut page = window().await?;
        while fill.round((page.bottom.max(gap.0), gap.1), gap.0).await {
            page = window().await?;
        }
        let low = page.bottom.max(gap.0);
        if fill.asked {
            fill.deletions((low, gap.1)).await;
        }
        let mut notes = page.notes;
        notes.retain(|ev| ev.created_at.as_secs() >= low);
        let _ = tx.send(FeedEvent::Loaded(self.finish_page(&active, notes).await));
        let mut found = fill.found((low, gap.1));
        if let FeedEvent::Gaps { looked, gaps } = &mut found
            && low > gap.0
        {
            looked.0 = gap.0;
            *gaps = checked::update_gaps(gaps, (gap.0, low), &[(gap.0, low)]);
        }
        let _ = tx.send(found);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_proves_only_what_it_covers() {
        let ask = Ask {
            relay: "a".into(),
            authors: Vec::new(),
            span: (100, 900),
        };
        let sent = |r: std::ops::Range<u64>| r.collect::<Vec<_>>();
        assert_eq!(proven(&ask, &[]), Some((100, 900)));
        assert_eq!(proven(&ask, &sent(500..505)), Some((100, 900)));
        // Long enough to have been cut off: only down to its oldest post.
        assert_eq!(proven(&ask, &sent(500..600)), Some((501, 900)));
        // All in one second: that second can't be read further.
        assert_eq!(proven(&ask, &[900; 50]), Some((900, 900)));
        // A relay that ignores dates proves nothing.
        assert_eq!(proven(&ask, &sent(950..990)), None);
    }
}
