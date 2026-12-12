//! The replies under a post: notes' replies and comments alike (#102,
//! D168). Threads and the article page draw them from here, so both get
//! the same layout, buttons, quotes, pictures and folding.
//!
//! The replies are a tree, flattened in reading order with their depths.
//! Each is one row of the page's list, hidden rows included, so opening
//! a fold never renumbers the rows and never moves the reader.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, ListOffset, ListState, SharedString, div,
    prelude::*, px, rgb,
};
use nostr::prelude::*;
use satori_core::manager::{FeedEvent, FeedRx, ParentNote, Profile, tidy_replies};
use satori_core::nip::comment::{self, Ref};
use satori_core::wot::Verdict;

use super::{actions, content, engagement, nav::Nav, quotes};
use crate::a11y::A11y as _;
use crate::{media, theme};

/// Replies deeper than this start folded behind "4 more replies".
const FOLD_DEPTH: usize = 3;
/// Rows stop moving right here, however deep they are; from then on a
/// line names who each reply answers.
const MAX_INDENT_DEPTH: usize = 8;
/// Rows whose pictures load before the list has said what it shows.
const FIRST_ROWS: usize = 8;

/// What one row of the list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Show {
    /// The reply. `true`: its rail starts dashed ([`dashed_tops`]).
    Reply(bool),
    /// "N from outside your network": this reply and those under it.
    Outside(usize),
    /// "N more replies": this deep reply and the rest of its branch.
    More(usize),
    /// Folded away behind a row above.
    Hidden,
}

/// The replies and what the reader has opened.
#[derive(Default)]
pub(crate) struct Replies {
    tree: Arc<Vec<(Event, usize)>>,
    /// Replies no filter holds back: the count in the article's heading.
    pub count: usize,
    /// A check on the replies came back, so an empty list means none.
    pub loaded: bool,
    /// Out-of-network replies the reader opened, for as long as the page
    /// is open.
    expanded: HashSet<EventId>,
    /// Replies at [`FOLD_DEPTH`] whose deeper replies the reader opened.
    unfolded: HashSet<EventId>,
    /// Replies a spam filter veils: not worth a "more replies" line.
    veiled: HashSet<EventId>,
    shows: Arc<Vec<Show>>,
    /// Parents that aren't among the replies, by `Ref::value`.
    parents: HashMap<String, ParentNote>,
    parents_asked: HashSet<String>,
    /// Asked for, and no relay has them.
    parents_gone: HashSet<String>,
    /// There may be replies from before this time.
    older: Option<u64>,
    loading_older: bool,
    /// The reader asked for older replies: a refresh of the newest ones
    /// no longer says where the oldest are.
    paged: bool,
    /// The ids in list order when the list last learned its rows.
    listed: Vec<EventId>,
}

/// A page with replies on it.
pub(crate) trait Host: actions::ActionHost + quotes::Host {
    fn replies(&self) -> &Replies;
    fn replies_mut(&mut self) -> &mut Replies;
    /// The post the replies are under, once it's known.
    fn post(&self) -> Option<&Event>;
    fn on_event(&mut self, ev: FeedEvent, cx: &mut Context<Self>);
}

impl Replies {
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// Which row a reply is on.
    pub fn position(&self, id: EventId) -> Option<usize> {
        self.tree.iter().position(|(ev, _)| ev.id == id)
    }

    /// Add replies to those shown. What was deleted or muted since goes.
    fn add(&mut self, events: Vec<Event>) {
        let mut all: Vec<Event> = self.tree.iter().map(|(ev, _)| ev.clone()).collect();
        all.extend(events);
        tidy_replies(&mut all);
        // Held replies (spam veils, out-of-network collapses) sink below
        // the conversation (D114).
        let collapse = satori_core::filter::thread_collapse_on();
        let held: HashSet<EventId> = all
            .iter()
            .filter(|ev| satori_core::filter::reply_held(ev, collapse))
            .map(|ev| ev.id)
            .collect();
        self.veiled = all
            .iter()
            .filter(|ev| held.contains(&ev.id) && satori_core::filter::reply_held(ev, false))
            .map(|ev| ev.id)
            .collect();
        self.count = all.len() - held.len();
        self.loaded |= !all.is_empty();
        self.tree = Arc::new(nest_replies(&all, &|ev| held.contains(&ev.id)));
    }

    /// Whether the list still has to learn about new or gone replies.
    pub fn changed(&self) -> bool {
        self.listed.len() != self.tree.len()
            || self
                .listed
                .iter()
                .zip(self.tree.iter())
                .any(|(id, (ev, _))| *id != ev.id)
    }

    /// Tell the list its new row count, keeping the reader on the same
    /// row and offset (#100). A reply is found again by its id, so
    /// replies landing above it don't move the reader. `first` is the
    /// first reply's row.
    pub fn relist(&mut self, list: &ListState, first: usize, rows: usize) {
        let top = list.logical_scroll_top();
        let now: Vec<EventId> = self.tree.iter().map(|(ev, _)| ev.id).collect();
        let item_ix = super::same_row(top.item_ix, first, &self.listed, &now, rows);
        list.reset(rows);
        list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: top.offset_in_item,
        });
        self.listed = now;
    }

    /// The line over a reply the rail can't connect to what it answers
    /// (docs/design.md, Reply context). No snippet: the reply's own text
    /// is the focus.
    fn line_above(
        &self,
        (ev, depth): &(Event, usize),
        post: Option<&Event>,
        authors: &HashMap<EventId, PublicKey>,
        profiles: &HashMap<PublicKey, Profile>,
    ) -> Option<String> {
        if (1..=MAX_INDENT_DEPTH).contains(depth) {
            return None;
        }
        let name = |pk: &PublicKey| content::display_name(profiles.get(pk), pk);
        let parent = comment::parent_ref(ev)?;
        if *depth > 0 {
            let Ref::Event(id) = parent else { return None };
            return authors
                .get(&id)
                .map(|pk| format!("Replying to {}", name(pk)));
        }
        // Until the post is known, there's no telling.
        if post.is_none_or(|post| answers_post(ev, &parent, post)) {
            return None;
        }
        Some(self.parent_line(&parent, profiles))
    }

    /// "Replying to Alice" once the parent loads, a plain line until then.
    pub fn parent_line(&self, parent: &Ref, profiles: &HashMap<PublicKey, Profile>) -> String {
        let key = parent.value();
        match self.parents.get(&key) {
            Some(p) => {
                let name = content::display_name(profiles.get(&p.author), &p.author);
                format!("Replying to {name}")
            }
            None if self.parents_gone.contains(&key) => {
                "Replying to an earlier post that isn't available".into()
            }
            None => "Replying to an earlier post".into(),
        }
    }
}

/// Whether a reply answers the post itself. Comments on an older version
/// of an article do, though they may name that version.
fn answers_post(ev: &Event, parent: &Ref, post: &Event) -> bool {
    let address = || comment::CommentTarget::for_event(post).address_string();
    if *parent == Ref::Event(post.id) || Some(parent.value()) == address() {
        return true;
    }
    let comment = Kind::Custom(1111);
    ev.kind == comment
        && post.kind != comment
        && comment::parse_refs(ev)
            .parent_kind
            .is_some_and(|k| k != 1111)
}

/// Replies landed: place them, and look up who they mention and answer.
pub(crate) fn land<H: Host>(host: &mut H, events: Vec<Event>, cx: &mut Context<H>) {
    want_names(host, &events, cx);
    host.replies_mut().add(events.clone());
    want_parents(host, &events, cx);
}

/// Where older replies start (`FeedEvent::MoreReplies`).
pub(crate) fn landed_all(replies: &mut Replies, older: Option<u64>) {
    replies.loaded = true;
    if !replies.paged {
        replies.older = older;
    }
}

/// Hydrate names for authors and mentioned people, or mentions show as
/// @npub1….
pub(crate) fn want_names<H: Host>(host: &mut H, notes: &[Event], cx: &mut Context<H>) {
    let mut seen = HashSet::new();
    let missing: Vec<PublicKey> = notes
        .iter()
        .flat_map(|n| {
            let mut pks = vec![n.pubkey];
            pks.extend(content::mention_pks_cached(n));
            pks
        })
        .filter(|pk| !quotes::Host::profiles(host).contains_key(pk) && seen.insert(*pk))
        .collect();
    if !missing.is_empty() {
        let rx = quotes::Host::core(host).ensure_profiles(missing);
        pump(rx, cx);
    }
}

/// Feed a load's events to the page.
pub(crate) fn pump<H: Host>(mut rx: FeedRx, cx: &mut Context<H>) {
    cx.spawn(async move |this, cx| {
        while let Some(ev) = rx.recv().await {
            if this.update(cx, |this, cx| this.on_event(ev, cx)).is_err() {
                return;
            }
        }
    })
    .detach();
}

/// Look up, once, the parents that aren't among the replies: the line
/// over those replies names them.
pub(crate) fn want_parents<H: Host>(host: &mut H, notes: &[Event], cx: &mut Context<H>) {
    let Some(post) = host.post().cloned() else {
        return;
    };
    let replies = host.replies_mut();
    let present: HashSet<EventId> = replies.tree.iter().map(|(ev, _)| ev.id).collect();
    let mut asked: Vec<String> = Vec::new();
    for ev in notes {
        let Some(parent) = comment::parent_ref(ev) else {
            continue;
        };
        let here = matches!(parent, Ref::Event(id) if present.contains(&id));
        let top = answers_post(ev, &parent, &post);
        let key = parent.value();
        if !here && !top && replies.parents_asked.insert(key.clone()) {
            asked.push(key);
        }
    }
    if asked.is_empty() {
        return;
    }
    let mut rx = quotes::Host::core(host).load_parents(asked.clone());
    cx.spawn(async move |this, cx| {
        while let Some(ev) = rx.recv().await {
            let FeedEvent::Parents(found) = ev else {
                continue;
            };
            let _ = this.update(cx, |this, cx| {
                let missing: Vec<PublicKey> = found
                    .values()
                    .map(|p| p.author)
                    .filter(|pk| !quotes::Host::profiles(this).contains_key(pk))
                    .collect();
                this.replies_mut().parents.extend(found);
                if !missing.is_empty() {
                    let rx = quotes::Host::core(this).ensure_profiles(missing);
                    pump(rx, cx);
                }
                cx.notify();
            });
        }
        let _ = this.update(cx, |this, cx| {
            let replies = this.replies_mut();
            let gone = asked
                .into_iter()
                .filter(|k| !replies.parents.contains_key(k));
            let gone: Vec<String> = gone.collect();
            replies.parents_gone.extend(gone);
            cx.notify();
        });
    })
    .detach();
}

/// [`want_parents`] for the replies already here.
pub(crate) fn want_tree_parents<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let tree = host.replies().tree.clone();
    let events: Vec<Event> = tree.iter().map(|(ev, _)| ev.clone()).collect();
    want_parents(host, &events, cx);
}

/// The pictures and quotes of the replies on screen (D60: only those; a
/// long thread's whole set would fill the media budget). `rows` are reply
/// indices. Returns what to pin.
pub(crate) fn want_visible<H: Host>(
    host: &mut H,
    rows: Range<usize>,
    cx: &mut Context<H>,
) -> Vec<String> {
    let (tree, shows) = (host.replies().tree.clone(), host.replies().shows.clone());
    let start = rows.start.min(tree.len());
    let end = rows.end.max(start + FIRST_ROWS).min(tree.len());
    let core = Arc::clone(quotes::Host::core(host));
    let viewer = cx.entity_id();
    let mut painted: Vec<String> = Vec::new();
    for i in start..end {
        if !matches!(shows.get(i), Some(Show::Reply(_))) {
            continue;
        }
        let ev = &tree[i].0;
        let picture = quotes::Host::profiles(host)
            .get(&ev.pubkey)
            .map(|p| p.picture.clone())
            .unwrap_or_default();
        if !picture.is_empty() {
            // The avatar paints its small thumbnail, so that's the pin.
            let thumb = media::thumb_key(&picture);
            if !painted.contains(&thumb) {
                media::fetch(&core, picture, viewer, cx);
                painted.push(thumb);
            }
        }
        for url in content::note_media_urls(ev) {
            if !painted.contains(&url) {
                media::fetch(&core, url.clone(), viewer, cx);
                painted.push(url);
            }
        }
        quotes::want_quotes(host, ev, cx);
    }
    painted
}

/// Open the deeper replies under `parent` in place, and look for any that
/// haven't loaded.
fn unfold<H: Host>(host: &mut H, parent: &Event, cx: &mut Context<H>) {
    host.replies_mut().unfolded.insert(parent.id);
    let mut rx = quotes::Host::core(host).conversation(parent);
    cx.spawn(async move |this, cx| {
        while let Some(ev) = rx.recv().await {
            // Only the replies: whether there are more, and whether the
            // load failed, is about this branch, not the page.
            if let FeedEvent::Replies(..) | FeedEvent::Profiles(_) = ev
                && this.update(cx, |this, cx| this.on_event(ev, cx)).is_err()
            {
                return;
            }
        }
    })
    .detach();
    cx.notify();
}

/// The `e` key: open the first fold on screen. `rows` are reply indices.
pub(crate) fn open_next_fold<H: Host>(host: &mut H, rows: Range<usize>, cx: &mut Context<H>) {
    let (tree, shows) = (host.replies().tree.clone(), host.replies().shows.clone());
    let end = rows.end.max(rows.start + 1).min(shows.len());
    for i in rows.start.min(end)..end {
        match shows[i] {
            Show::More(_) => return unfold(host, &tree[i - 1].0, cx),
            Show::Outside(_) => {
                host.replies_mut().expanded.insert(tree[i].0.id);
                return cx.notify();
            }
            _ => {}
        }
    }
}

/// "Load older replies", above the first reply, where they will land.
pub(crate) fn older_line<H: Host>(host: &H, handle: &Entity<H>) -> Option<AnyElement> {
    let replies = host.replies();
    replies.older?;
    let line = div()
        .id("older-replies")
        .py_2()
        .text_size(px(theme::T_SMALL));
    if replies.loading_older {
        let line = line.text_color(rgb(theme::muted()));
        return Some(line.child("Loading older replies…").into_any_element());
    }
    let handle = handle.clone();
    Some(
        theme::pressable(line.cursor_pointer())
            .a11y_button("Load older replies")
            .on_click(move |_, _, cx| handle.update(cx, load_older))
            .child("Load older replies")
            .into_any_element(),
    )
}

fn load_older<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let (Some(post), Some(until)) = (host.post().cloned(), host.replies().older) else {
        return;
    };
    let replies = host.replies_mut();
    if std::mem::replace(&mut replies.loading_older, true) {
        return;
    }
    replies.paged = true;
    let shown = replies.tree.iter().map(|(ev, _)| ev.clone()).collect();
    let mut rx = quotes::Host::core(host).conversation_older(&post, until, shown);
    cx.spawn(async move |this, cx| {
        while let Some(ev) = rx.recv().await {
            let alive = this.update(cx, |this, cx| match ev {
                FeedEvent::MoreReplies(older) => {
                    let replies = this.replies_mut();
                    replies.older = older;
                    replies.loading_older = false;
                    cx.notify();
                }
                ev => this.on_event(ev, cx),
            });
            if alive.is_err() {
                return;
            }
        }
        let _ = this.update(cx, |this, cx| {
            this.replies_mut().loading_older = false;
            cx.notify();
        });
    })
    .detach();
    cx.notify();
}

/// Everything the rows are drawn from, for one frame.
pub(crate) struct Drawn<H: Host> {
    tree: Arc<Vec<(Event, usize)>>,
    shows: Arc<Vec<Show>>,
    lines: Vec<Option<String>>,
    media: Arc<media::Snapshot>,
    quotes: Arc<content::Quotes>,
    profiles: Arc<HashMap<PublicKey, Profile>>,
    engagement: Arc<engagement::Engagement>,
    reduced_motion: bool,
    handle: Entity<H>,
}

/// Work out what each row shows. Call it before [`want_visible`].
pub(crate) fn draw<H: Host>(
    host: &mut H,
    quotes: Arc<content::Quotes>,
    profiles: Arc<HashMap<PublicKey, Profile>>,
    engagement: Arc<engagement::Engagement>,
    cx: &mut Context<H>,
) -> Drawn<H> {
    // Out-of-network replies start collapsed, with theirs under them,
    // counted and never deleted. The pref turns the whole rule off.
    let enabled = satori_core::filter::thread_collapse_on();
    let core = Arc::clone(quotes::Host::core(host));
    let outside = |pk: &PublicKey| core.verdict(pk) == Verdict::NotInNetwork;
    let replies = host.replies();
    let tree = replies.tree.clone();
    let plan = collapse_plan(&tree, &outside, &replies.expanded, enabled);
    let shows = shows(&tree, &plan, &replies.veiled, &replies.unfolded);
    let authors = tree.iter().map(|(ev, _)| (ev.id, ev.pubkey)).collect();
    let lines = tree
        .iter()
        .map(|row| replies.line_above(row, host.post(), &authors, &profiles))
        .collect();
    let shows = Arc::new(shows);
    host.replies_mut().shows = shows.clone();
    Drawn {
        tree,
        shows,
        lines,
        media: media::Snapshot::new(cx),
        quotes,
        profiles,
        engagement,
        reduced_motion: actions::reduced_motion(cx),
        handle: cx.entity(),
    }
}

impl<H: Host> Drawn<H> {
    pub fn row(&self, idx: usize, cx: &mut App) -> AnyElement {
        let (Some((ev, depth)), Some(show)) = (self.tree.get(idx), self.shows.get(idx)) else {
            return div().into_any_element();
        };
        match show {
            Show::Hidden => div().into_any_element(),
            Show::Outside(n) => {
                let (handle, id) = (self.handle.clone(), ev.id);
                fold_line(
                    format!("outside-{}", ev.id),
                    *depth,
                    format!("{n} from outside your network, expand"),
                )
                .on_click(move |_, _, cx| {
                    handle.update(cx, |host, cx| {
                        host.replies_mut().expanded.insert(id);
                        cx.notify();
                    })
                })
                .into_any_element()
            }
            Show::More(n) => {
                let (handle, parent) = (self.handle.clone(), self.tree[idx - 1].0.clone());
                let label = match n {
                    1 => "1 more reply".to_string(),
                    n => format!("{n} more replies"),
                };
                fold_line(format!("more-{}", ev.id), *depth, label)
                    .on_click(move |_, _, cx| {
                        handle.update(cx, |host, cx| unfold(host, &parent, cx))
                    })
                    .into_any_element()
            }
            Show::Reply(dashed) => {
                // The stamp reads the current mode and blocktime cache
                // per frame; ensure refines Block mode from the bridge.
                let secs = ev.created_at.as_secs();
                let time = crate::timefmt::stamp(secs, cx);
                crate::timefmt::ensure(secs, cx);
                reply_row(
                    idx,
                    ev,
                    *depth,
                    *dashed,
                    content::display_name(self.profiles.get(&ev.pubkey), &ev.pubkey),
                    self.lines[idx].clone(),
                    &self.media,
                    &self.quotes,
                    &self.profiles,
                    time,
                    // The page shows the replies themselves, so the
                    // bubble has no count to repeat.
                    self.engagement.action_state(&ev.id, 0, self.reduced_motion),
                    self.handle.clone(),
                )
                .into_any_element()
            }
        }
    }
}

/// A line that stands for folded replies, at their depth.
fn fold_line(id: String, depth: usize, label: String) -> gpui::Stateful<gpui::Div> {
    let line = div()
        .id(SharedString::from(id))
        .w_full()
        .max_w(px(content::COL_W))
        .pl(px(indent(depth.max(1))))
        .py_1()
        .cursor_pointer()
        .text_size(px(theme::T_SMALL));
    theme::pressable(line)
        .a11y_button(label.clone())
        .child(label)
}

/// How far in a row sits: 20px for the first level, 14px deeper.
fn indent(depth: usize) -> f32 {
    match depth.min(MAX_INDENT_DEPTH) {
        0 => 0.0,
        depth => 20.0 + 14.0 * (depth - 1) as f32,
    }
}

/// What every row shows: the out-of-network collapse first, then the
/// folding of what's deeper than [`FOLD_DEPTH`]. Veiled and collapsed
/// replies don't count as "more replies". A branch with nothing else in
/// it isn't folded: they show as they would anywhere.
fn shows(
    tree: &[(Event, usize)],
    plan: &[CollapsePlan],
    veiled: &HashSet<EventId>,
    unfolded: &HashSet<EventId>,
) -> Vec<Show> {
    let mut out: Vec<Show> = plan
        .iter()
        .enumerate()
        .map(|(i, p)| match p.hidden_by {
            None => Show::Reply(false),
            Some(j) if j == i => Show::Outside(p.hidden),
            Some(_) => Show::Hidden,
        })
        .collect();
    let mut i = 0;
    while i < tree.len() {
        if tree[i].1 <= FOLD_DEPTH {
            i += 1;
            continue;
        }
        // A run of deep rows starts right under the reply they hang from.
        let end = (i..tree.len())
            .find(|&j| tree[j].1 <= FOLD_DEPTH)
            .unwrap_or(tree.len());
        let more = (i..end)
            .filter(|&j| out[j] == Show::Reply(false) && !veiled.contains(&tree[j].0.id))
            .count();
        if more > 0 && !unfolded.contains(&tree[i - 1].0.id) {
            out[i..end].fill(Show::Hidden);
            out[i] = Show::More(more);
        }
        i = end;
    }
    let depths: Vec<usize> = tree.iter().map(|(_, depth)| *depth).collect();
    let shown: Vec<bool> = out.iter().map(|s| *s != Show::Hidden).collect();
    for (show, dashed) in out.iter_mut().zip(dashed_tops(&depths, &shown)) {
        if let Show::Reply(top) = show {
            *top = dashed;
        }
    }
    out
}

/// The replies as a tree, flattened in reading order with their depths.
/// A reply sits under what it answers ([`comment::parent_ref`]), or at the
/// top when that isn't here. Siblings keep their order, except that `held`
/// replies (D114: the spam veils and out-of-network collapses) sink below
/// the visible ones at every level, each taking its own replies along, so
/// the conversation reads first. Replies that answer each other in a loop
/// still show, once each.
fn nest_replies(replies: &[Event], held: &dyn Fn(&Event) -> bool) -> Vec<(Event, usize)> {
    let ids: HashSet<EventId> = replies.iter().map(|r| r.id).collect();
    let mut children: HashMap<EventId, Vec<&Event>> = HashMap::new();
    let mut tops: Vec<&Event> = Vec::new();
    for r in replies {
        match comment::parent_ref(r) {
            Some(Ref::Event(id)) if ids.contains(&id) => children.entry(id).or_default().push(r),
            _ => tops.push(r),
        }
    }
    // Stable, visible first.
    tops.sort_by_cached_key(|ev| held(ev));
    for kids in children.values_mut() {
        kids.sort_by_cached_key(|ev| held(ev));
    }
    let mut out = Vec::with_capacity(replies.len());
    let mut seen: HashSet<EventId> = HashSet::new();
    // After the real tops, whatever a loop kept out of reach.
    for top in tops.into_iter().chain(replies) {
        let mut stack = vec![(top, 0)];
        while let Some((ev, depth)) = stack.pop() {
            if !seen.insert(ev.id) {
                continue;
            }
            out.push((ev.clone(), depth));
            let kids = children.get(&ev.id).into_iter().flatten().rev();
            stack.extend(kids.map(|kid| (*kid, depth + 1)));
        }
    }
    out
}

/// Which replies' rails start dashed (docs/design.md, Reply context, as
/// Android draws it): a nested reply whose row above sits at another
/// depth, so its rail would otherwise start in mid-air. Rows folded away
/// (`shown` false) don't count as the row above.
fn dashed_tops(depths: &[usize], shown: &[bool]) -> Vec<bool> {
    let mut above: Option<usize> = None;
    depths
        .iter()
        .zip(shown)
        .map(|(&depth, &shown)| {
            if !shown {
                return false;
            }
            let dashed = depth > 0 && above != Some(depth);
            above = Some(depth);
            dashed
        })
        .collect()
}

/// The rail beside a nested reply: a hairline down the left that curves
/// into the row's bottom edge, its top dashed when `dashed_top`. Android's
/// threadConnector, in GPUI boxes.
fn reply_rail(indent: f32, dashed_top: bool) -> Vec<gpui::AnyElement> {
    const R: f32 = 8.0;
    const DASHED: f32 = 14.0;
    let x = (indent - R + 1.0).max(0.0);
    let color = rgb(theme::hairline());
    let mut parts: Vec<gpui::AnyElement> = Vec::new();
    let solid_from = if dashed_top {
        let mut dashes = div()
            .absolute()
            .left(px(x))
            .top_0()
            .w(px(1.0))
            .h(px(DASHED))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .overflow_hidden();
        for _ in 0..3 {
            dashes = dashes.child(div().w(px(1.0)).h(px(3.0)).flex_none().bg(color));
        }
        parts.push(dashes.into_any_element());
        DASHED
    } else {
        0.0
    };
    parts.push(
        div()
            .absolute()
            .left(px(x))
            .top(px(solid_from))
            .bottom(px(R))
            .w(px(1.0))
            .bg(color)
            .into_any_element(),
    );
    parts.push(
        div()
            .absolute()
            .left(px(x))
            .bottom_0()
            .w(px(R))
            .h(px(R))
            .border_l_1()
            .border_b_1()
            .border_color(color)
            .rounded_bl(px(R))
            .into_any_element(),
    );
    parts.push(
        div()
            .absolute()
            .left(px(x + R))
            .right_0()
            .bottom_0()
            .h(px(1.0))
            .bg(color)
            .into_any_element(),
    );
    parts
}

// --- WS3: collapse of out-of-network replies ---------------------------------

/// One reply row's collapse plan (render-time projection; unit-tested
/// below). `hidden_by` is the row index of the collapsed reply that
/// suppresses this row — Some(i) means row i IS a collapsed root; None
/// renders normally. `hidden` counts 1 (the root itself) + every
/// descendant folded under it — the "N from outside your network" line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CollapsePlan {
    hidden_by: Option<usize>,
    hidden: usize,
}

/// The collapse rule (issue #2 WS3, Amethyst ThreadFeedView model): with
/// the pref on, a reply whose author the graph KNOWS is NotInNetwork
/// starts collapsed; its descendants fold under it and are counted (not
/// deleted — one click reveals them). Follows/Self/Trusted never collapse;
/// Unknown authors never collapse (informed absence of judgment); an
/// explicitly expanded reply stays open.
fn collapse_plan(
    replies: &[(Event, usize)],
    outside: &impl Fn(&PublicKey) -> bool,
    expanded: &HashSet<EventId>,
    enabled: bool,
) -> Vec<CollapsePlan> {
    let mut plan = replies
        .iter()
        .map(|_| CollapsePlan {
            hidden_by: None,
            hidden: 0,
        })
        .collect::<Vec<_>>();
    // Roots first: each out-of-network, not-yet-expanded reply collapses.
    for (i, (ev, _)) in replies.iter().enumerate() {
        if enabled && !expanded.contains(&ev.id) && outside(&ev.pubkey) {
            plan[i] = CollapsePlan {
                hidden_by: Some(i),
                hidden: 1,
            };
        }
    }
    // Descendants fold under their nearest collapsed ancestor (the flat
    // list is pre-ordered, so a subtree is a contiguous run of rows deeper
    // than the ancestor's).
    for j in 0..plan.len() {
        if plan[j].hidden_by != Some(j) {
            continue;
        }
        let depth = replies[j].1;
        for i in j + 1..replies.len() {
            if replies[i].1 <= depth {
                break;
            }
            plan[i].hidden_by = Some(j);
            plan[j].hidden += 1;
        }
    }
    plan
}

// The card takes the full render-time snapshot — one struct would hide the
// shape, and GPUI's no-entity-reads-during-render rule makes them explicit.
#[allow(clippy::too_many_arguments)]
fn reply_row<H: Host>(
    idx: usize,
    ev: &Event,
    depth: usize,
    // The rail's top is dashed (dashed_tops).
    dashed_top: bool,
    name: String,
    line_above: Option<String>,
    media: &media::Snapshot,
    quotes: &content::Quotes,
    profiles: &HashMap<PublicKey, Profile>,
    time: String,
    state: actions::ActionState,
    handle: Entity<H>,
) -> impl IntoElement {
    let picture = profiles
        .get(&ev.pubkey)
        .map(|p| p.picture.clone())
        .unwrap_or_default();
    let id = ev.id;
    let open_handle = handle.clone();
    let body_handle = handle.clone();
    let who_handle = handle.clone();
    let who = ev.pubkey;
    let indent = indent(depth);

    super::post_menu::on_right_click(div(), ev, handle.clone())
        .group(super::post_menu::group(&format!("reply-{idx}")))
        .relative()
        .when(depth > 0, |row| {
            row.children(reply_rail(indent, dashed_top))
        })
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .pl(px(indent))
        .pr_4()
        .py_3()
        .children(line_above.map(|line| {
            div()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(line)
        }))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    // The identity opens the profile (the feed's
                    // actor-header discipline): avatar AND name are one
                    // click target — the user report was "clicking a user
                    // in a thread does nothing".
                    div()
                        .id(SharedString::from(format!("reply-who-{idx}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            who_handle.update(cx, |_, cx| cx.emit(Nav::OpenProfile(who)));
                        })
                        .child(media::avatar(media, &picture, &name, 24.0))
                        .child(
                            div()
                                .text_size(px(theme::T_NAME))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::ink()))
                                .child(name),
                        )
                        .children(content::verified_for(
                            &format!("reply-{idx}"),
                            &ev.pubkey,
                            profiles.get(&ev.pubkey),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        // The timestamp is the third mode toggle (timefmt.rs):
                        // tap cycles relative → date → block height.
                        .child(content::time_toggle(
                            SharedString::from(format!("reply-time-{idx}")),
                            time,
                        ))
                        .children(content::pow_for(&format!("reply-{idx}"), ev))
                        .child(super::post_menu::button(
                            &format!("reply-{idx}"),
                            ev,
                            handle.clone(),
                        )),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("reply-{idx}")))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    // Thread option B: a reply row drills in FOCUSED on
                    // that reply (its subtree below, this conversation as
                    // its chain above); back returns here.
                    open_handle.update(cx, |_, cx| cx.emit(Nav::OpenThread(id)));
                })
                .child(content::body(
                    ev,
                    &content::Body {
                        media,
                        quotes,
                        profiles,
                        emoji: content::body_parse(ev).emoji.clone(),
                    },
                    body_handle,
                )),
        )
        .child(actions::action_row(
            &ev.id.to_string(),
            &std::sync::Arc::new(ev.clone()),
            state,
            handle,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rails_start_dashed_where_the_depth_changes() {
        // root, its reply, a sibling reply, a deeper reply, a folded row,
        // then back up a level.
        let depths = [0, 1, 1, 2, 2, 1];
        let shown = [true, true, true, true, false, true];
        assert_eq!(
            dashed_tops(&depths, &shown),
            vec![false, true, false, true, false, true]
        );
    }

    /// D114: held replies sink below visible siblings, subtrees intact.
    #[test]
    fn held_replies_sink_to_the_bottom() {
        let k = Keys::generate();
        let root = EventId::from_byte_array([9u8; 32]);
        let mk = |text: &str, parent: EventId, at: u64| {
            let mut tags = Tags::new();
            tags.push(Tag::event(parent));
            k.sign_event(UnsignedEvent::new(
                k.public_key(),
                Timestamp::from_secs(at),
                Kind::TextNote,
                tags,
                text.to_string(),
            ))
            .unwrap()
        };
        let spam = mk("spam", root, 1);
        let good = mk("good", root, 2);
        let under_spam = mk("under spam", spam.id, 3);
        let replies = vec![spam.clone(), good.clone(), under_spam.clone()];
        let held = |e: &Event| e.content == "spam";
        let order: Vec<String> = nest_replies(&replies, &held)
            .into_iter()
            .map(|(e, _)| e.content)
            .collect();
        assert_eq!(order, ["good", "spam", "under spam"]);
        let plain: Vec<String> = nest_replies(&replies, &|_| false)
            .into_iter()
            .map(|(e, _)| e.content)
            .collect();
        assert_eq!(plain, ["spam", "under spam", "good"]);
    }

    fn keys() -> Keys {
        Keys::generate()
    }

    /// One kind-1 note, optionally an NIP-10 reply to `parent`.
    fn note(author: &Keys, parent: Option<&Event>) -> Event {
        let mut t = Tags::new();
        if let Some(p) = parent {
            t.push(Tag::event(p.id));
        }
        let unsigned = UnsignedEvent::new(
            author.public_key(),
            Timestamp::from_secs(1),
            Kind::TextNote,
            t,
            "a reply body long enough to be a note".to_string(),
        );
        author.sign_event(unsigned).unwrap()
    }

    fn plan(
        replies: &[(Event, usize)],
        outside: &[PublicKey],
        expanded: &HashSet<EventId>,
        enabled: bool,
    ) -> Vec<CollapsePlan> {
        collapse_plan(replies, &|pk| outside.contains(pk), expanded, enabled)
    }

    /// The rule: out-of-network roots collapse (counting themselves);
    /// follows/self/unknown never collapse; Unknown authors pass (informed
    /// absence of judgment); a collapsed subtree folds and is COUNTED,
    /// never deleted; the pref off renders everything.
    #[test]
    fn collapse_counting() {
        let known = keys(); // NotInNetwork author (the graph knows: outside)
        let unseen = keys(); // Unknown author (the graph can't say)
        let root = note(&known, None);
        let child = note(&unseen, Some(&root)); // Unknown under a collapsed root
        let replies = vec![(root, 0), (child, 1)];

        // Both fold under the root's collapse: N = 2 (root + descendant).
        let p = plan(&replies, &[known.public_key()], &HashSet::new(), true);
        assert_eq!(p[0].hidden_by, Some(0));
        assert_eq!(p[0].hidden, 2);
        assert_eq!(p[1].hidden_by, Some(0));

        // Expanded: the user's click is a state change — everything shows.
        let mut expanded = HashSet::new();
        expanded.insert(replies[0].0.id);
        let p = plan(&replies, &[known.public_key()], &expanded, true);
        assert_eq!(p[0].hidden_by, None);
        assert_eq!(p[1].hidden_by, None);

        // An Unknown author never collapses (not a judgment).
        let r = note(&unseen, None);
        let p = plan(
            &[(r.clone(), 0)],
            &[known.public_key()],
            &HashSet::new(),
            true,
        );
        assert_eq!(
            p[0],
            CollapsePlan {
                hidden_by: None,
                hidden: 0
            }
        );

        // The pref off: nothing collapses (feature-off is a first-class state).
        let p = plan(&replies, &[known.public_key()], &HashSet::new(), false);
        assert!(p.iter().all(|p| p.hidden_by.is_none()));

        // Two separate out-of-network roots each count their own subtree.
        let r2 = note(&known, None);
        let replies = vec![(replies[0].0.clone(), 0), (r2, 0)];
        let p = plan(&replies, &[known.public_key()], &HashSet::new(), true);
        assert_eq!(p[0].hidden_by, Some(0));
        assert_eq!(p[0].hidden, 1);
        assert_eq!(p[1].hidden_by, Some(1));
        assert_eq!(p[1].hidden, 1);
    }

    fn reply(at: u64, kind: u16, tags: &[(&str, &str)]) -> Event {
        let tags = tags
            .iter()
            .map(|(name, value)| Tag::custom(*name, [*value]));
        EventBuilder::new(Kind::from_u16(kind), format!("{at}"))
            .tags(tags)
            .custom_created_at(Timestamp::from_secs(at))
            .finalize(&keys())
            .unwrap()
    }

    /// A branch `len` deep, each reply answering the one before.
    fn branch(len: u64, kind: u16) -> Vec<Event> {
        let mut out: Vec<Event> = Vec::new();
        for at in 0..len {
            let up = out.last().map(|p: &Event| p.id.to_hex());
            let tags: Vec<(&str, &str)> = up.iter().map(|id| ("e", id.as_str())).collect();
            out.push(reply(at, kind, &tags));
        }
        out
    }

    fn shown(tree: &[(Event, usize)], veiled: &[EventId], unfolded: &[EventId]) -> Vec<Show> {
        let plan = collapse_plan(tree, &|_| false, &HashSet::new(), true);
        let set = |ids: &[EventId]| ids.iter().copied().collect();
        shows(tree, &plan, &set(veiled), &set(unfolded))
    }

    /// Every reply is in the tree at its own depth, notes and comments
    /// alike: they used to disappear below the fourth level.
    #[test]
    fn deep_replies_are_kept() {
        for kind in [1, 1111] {
            let depths = |len| -> Vec<usize> {
                let tree = nest_replies(&branch(len, kind), &|_| false);
                tree.iter().map(|(_, depth)| *depth).collect()
            };
            for len in [1, 4, 5, 10] {
                assert_eq!(depths(len), (0..len as usize).collect::<Vec<_>>());
            }
        }
    }

    /// The parent is what the tags say it is, not the last `e` tag. A
    /// missing parent puts a reply at the top, and a loop loses nobody.
    #[test]
    fn replies_sit_under_their_real_parent() {
        let top = reply(1, 1, &[]);
        let id = top.id.to_hex();
        let marked = EventBuilder::new(Kind::TextNote, "marked")
            .tag(Tag::custom("e", [id.as_str(), "", "reply"]))
            .tag(Tag::custom("e", [&"b".repeat(64), "", "root"]))
            .finalize(&keys())
            .unwrap();
        let lost = reply(3, 1111, &[("e", &"c".repeat(64))]);
        let tree = nest_replies(&[top.clone(), marked.clone(), lost.clone()], &|_| false);
        let got: Vec<(EventId, usize)> = tree.iter().map(|(ev, d)| (ev.id, *d)).collect();
        assert_eq!(got, [(top.id, 0), (marked.id, 1), (lost.id, 0)]);

        // Ids can't really loop; events built by hand can.
        let with_parent = |ev: &Event, parent: EventId| {
            let mut ev = ev.clone();
            ev.tags = Tags::from_list(vec![Tag::event(parent)]);
            ev
        };
        let a = with_parent(&top, lost.id);
        let b = with_parent(&lost, top.id);
        assert_eq!(nest_replies(&[a, b], &|_| false).len(), 2);
    }

    /// Below the fourth level replies fold behind a line that counts only
    /// what it opens.
    #[test]
    fn deep_replies_fold_behind_a_line() {
        let events = branch(7, 1111);
        let tree = nest_replies(&events, &|_| false);
        let got = shown(&tree, &[], &[]);
        assert_eq!(got[4..], [Show::More(3), Show::Hidden, Show::Hidden]);
        assert!(got[..4].iter().all(|s| matches!(s, Show::Reply(_))));
        // Opened: every reply, on the rows they already had.
        let got = shown(&tree, &[], &[events[3].id]);
        assert!(got.iter().all(|s| matches!(s, Show::Reply(_))));
        // A veiled reply isn't counted, and alone it gets no line.
        assert_eq!(shown(&tree, &[events[5].id], &[])[4], Show::More(2));
        let deep: Vec<EventId> = events[4..].iter().map(|ev| ev.id).collect();
        let got = shown(&tree, &deep, &[]);
        assert!(got.iter().all(|s| matches!(s, Show::Reply(_))));
        // Nothing deep, nothing to open.
        let tree = nest_replies(&branch(4, 1111), &|_| false);
        assert!(
            !shown(&tree, &[], &[])
                .iter()
                .any(|s| matches!(s, Show::More(_)))
        );
    }

    /// Collapsed and folded at once: a collapsed reply takes its deep
    /// replies with it, and a collapsed one deep down isn't counted.
    #[test]
    fn folding_respects_the_collapse() {
        let events = branch(6, 1);
        let tree = nest_replies(&events, &|_| false);
        let at = |n: usize, unfolded: &[EventId]| {
            let who = events[n].pubkey;
            let plan = collapse_plan(&tree, &|pk| *pk == who, &HashSet::new(), true);
            let unfolded = unfolded.iter().copied().collect();
            shows(&tree, &plan, &HashSet::new(), &unfolded)
        };
        let got = at(2, &[]);
        assert_eq!(got[2], Show::Outside(4));
        assert!(got[3..].iter().all(|s| *s == Show::Hidden));
        let got = at(5, &[]);
        assert_eq!(got[4..], [Show::More(1), Show::Hidden]);
        assert_eq!(at(5, &[events[3].id])[5], Show::Outside(1));
        // Only the collapsed reply is deep: its own line shows.
        assert_eq!(at(4, &[])[4], Show::Outside(2));
    }
}
