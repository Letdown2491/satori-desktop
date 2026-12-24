//! The home feed, GPUI-rendered.
//!
//! TODO(port): crates/app/src/feed.rs + note_card.rs (and src/feed.js) — P0.
//! Read-only following feed with optimistic like; the receiver-pumping seam is
//! the GPUI twin of `bridge.rs`'s `drain`. Rich cards for the manifest
//! registry kinds render via cards.rs (P3).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use crate::a11y::A11y;
use gpui::{
    Context, Div, Entity, EventEmitter, FontWeight, ListAlignment, ListOffset, ListScrollEvent,
    ListState, Render, SharedString, Window, div, list, prelude::*, px, relative, rgb,
};
use nostr::prelude::*;
use satori_core::checked::Span;
use satori_core::manager::{Core, FeedEvent, FeedRx, Live, ParentNote, Profile, PublishEvent};
use satori_core::nip::nip10;

use super::{actions, cards, content, engagement, nav::Nav, quotes, states};
use crate::{icons, media, theme};

/// A feed's type (#129, D161): one type of post. Follows feeds of one
/// type are the old Browse pages (D126), kept as their own feeds so each
/// type keeps its place. Photos and Videos
/// are the dedicated kinds only, not notes that carry media. "All" is no
/// type (`None` where a feed's type is an `Option<FeedType>`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(crate) enum FeedType {
    /// Notes and reposts of notes; quotes are notes too (Android's
    /// `FeedContentFilter.NOTES_ONLY`).
    Notes,
    Articles,
    Photos,
    Videos,
    Polls,
}

impl FeedType {
    /// The type filter's order (Android's list, after All).
    pub(crate) const TYPES: [FeedType; 5] = [
        FeedType::Notes,
        FeedType::Articles,
        FeedType::Photos,
        FeedType::Videos,
        FeedType::Polls,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            FeedType::Notes => "Notes",
            FeedType::Articles => "Articles",
            FeedType::Photos => "Photos",
            FeedType::Videos => "Videos",
            FeedType::Polls => "Polls",
        }
    }

    /// Its saved-column key. "articles" is older than Browse: keep it.
    pub(crate) fn key(self) -> &'static str {
        match self {
            FeedType::Notes => "notes",
            FeedType::Articles => "articles",
            FeedType::Photos => "photos",
            FeedType::Videos => "videos",
            FeedType::Polls => "polls",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::TYPES.into_iter().find(|b| b.key() == key)
    }

    fn kinds(self) -> Vec<Kind> {
        // Android's FeedContentFilter kinds (#129), except zap polls
        // (6969), which Android counts as polls but desktop can't draw
        // yet: they would show as unknown-kind cards.
        let kinds: &[u16] = match self {
            FeedType::Notes => &[1, 6],
            FeedType::Articles => &[30023],
            FeedType::Photos => &[20],
            FeedType::Videos => &[21, 22],
            FeedType::Polls => &[1068],
        };
        kinds.iter().map(|k| Kind::Custom(*k)).collect()
    }
}

/// Which surface a feed pane carries: the timeline (the visible catalog),
/// the articles shelf (kind 30023 from the same follows), or a hashtag
/// timeline (Phase 2 §4.2 — the `#t` filter, any author), of one type
/// or all (#129).
#[derive(Clone, PartialEq)]
pub(crate) enum FeedMode {
    Timeline,
    Typed(FeedType),
    Hashtag(String, Option<FeedType>),
    /// One author's notes — the profile page's Notes tab (an embedded Feed
    /// entity; the profile view only renders the header + media strips).
    Profile(PublicKey),
    /// The Bookmarks page (D38, D81 its own pane): the own bookmark set
    /// (private 10003 + public 30001 merged), no paging.
    Bookmarks,
}

/// The reply-parent whisper cache's bound (#31 latent): a long session's
/// `parents`/`parents_asked` maps used to grow for the process lifetime.
/// 512 tracked parents is far past one sitting's scrolling.
const PARENTS_CAP: usize = 512;
/// Pinned cards' row index base: far past any real row, so their element
/// ids (`note-{idx}`) never collide with the feed's own.
const PINNED_IDX: usize = 1_000_000;
/// How long the placeholder rows wait quietly before the band admits the
/// relays are slow (D115).
const FIRST_LOAD_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

/// Dry rounds before the end-cap seal is believed: the relays genuinely
/// remember nothing older (five straight pages deepened nothing). Impl
/// level, not maybe_older-local — the seal-reopen chain condition (the
/// audit's duplication lens) reads it too, and a literal `5` there
/// drifted from this cap the moment it was inlined.
const DRY_CAP: usize = 5;
/// Cool-off between dry retries: the reader at the end cap fires
/// wheel ticks, not pages — each dry round costs a relay trip.
const DRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(4);

/// The comment-count maps' bound — same discipline as PARENTS_CAP.
const COUNTS_CAP: usize = 512;
impl FeedMode {
    pub(crate) fn kinds(&self) -> Vec<Kind> {
        match self {
            // Never dispatched on for Hashtag/Profile — those fetches switch
            // on the mode (the tag/author filter is the query; there's no
            // follow set). The kinds themselves honor the content prefs.
            FeedMode::Timeline
            | FeedMode::Hashtag(_, None)
            | FeedMode::Profile(_)
            | FeedMode::Bookmarks => satori_core::store::visible_kinds(),
            // Asked for by name, so the content prefs don't apply.
            FeedMode::Typed(which) | FeedMode::Hashtag(_, Some(which)) => which.kinds(),
        }
    }
}

pub struct Feed {
    mode: FeedMode,
    core: Arc<Core>,
    notes: Vec<Event>,
    profiles: HashMap<PublicKey, Profile>,
    /// Reply parents (nip10) resolved for the context whisper: parent id →
    /// author + snippet. `parents_asked` keeps misses from re-requesting.
    /// Both are eviction-capped (#31 latent): a long session's maps used
    /// to grow for the process lifetime. Past the cap the OLDEST key
    /// (insertion order — the scroll origin's side) drops; a re-scroll
    /// back re-asks and re-hydrates it. ASKED ids enter the order queue
    /// too (a miss — deleted parent, relay gap — would otherwise evade
    /// eviction forever): the queue tracks asks, landings only refresh.
    parents: HashMap<String, ParentNote>,
    parents_asked: HashSet<String>,
    /// Insertion order for the parents cap's eviction (front = oldest).
    parents_order: VecDeque<String>,
    /// Comment counts for the bubbles (CommentCounts landings), and the
    /// asked-set that keeps a paging feed from re-asking per page. Capped
    /// on the same insertion-order discipline as the parents maps —
    /// `counts_asked` grew per unique note for the session otherwise.
    counts: HashMap<EventId, usize>,
    counts_asked: HashSet<EventId>,
    counts_order: VecDeque<EventId>,
    /// The new posts pill's count (#94): posts that loaded above the
    /// reader since they left the top. Cleared at the top and by a click.
    new_above: usize,
    /// A live post asked for the store's newest page, and the ask hasn't
    /// gone out yet (one per settle, not one per post).
    latest_pending: bool,
    /// More new posts arrived than one load shows while the reader was
    /// down the timeline: the timeline would start again from the newest
    /// (#92), so it waits for the pill or the top instead of moving them.
    held_restart: Option<satori_core::manager::FeedPage>,
    /// Periods no relay answered for (#105), oldest first: a "Load missing
    /// posts" row marks each.
    gaps: Vec<Span>,
    /// The gaps that go with `held_restart`.
    held_gaps: Option<Vec<Span>>,
    /// The gap being loaded.
    gap_loading: Option<Span>,
    /// The gap whose last try got no answer: its row says so.
    gap_unanswered: Option<Span>,
    /// The reader hasn't scrolled since they clicked it.
    gap_still: bool,
    /// The rows drawn with a gap row above them, `None` being the end cap,
    /// to measure them again when that changes.
    gap_marks: HashSet<Option<EventId>>,
    /// The posts landing now fill a gap the reader clicked.
    filling: bool,
    /// The reader hasn't scrolled since the feed opened: the newest page
    /// may still replace the stored one.
    starting: bool,
    /// The pill's right-click menu is open.
    pill_menu: bool,
    /// The optimistic engagement mirrors (engagement.rs): the action row's
    /// glyph state, seeded from core's persisted sets, mutated optimistically.
    engagement: engagement::Engagement,
    quotes: content::Quotes,
    // Rich-card interaction state (cards.rs): poll tallies + ballots, and
    // my RSVP per calendar event.
    poll_tallies: HashMap<EventId, Vec<(String, u32)>>,
    poll_sel: HashMap<EventId, Vec<String>>,
    voted: HashSet<EventId>,
    rsvped: HashMap<EventId, String>,
    /// NIP-36 warnings revealed this session (veil_card taps Show).
    revealed: HashSet<EventId>,
    /// NIP-75 zap goals' raised totals in msat (goal id → sum).
    goal_msat: HashMap<EventId, u64>,
    status: String,
    /// The first page hasn't landed yet (D115): the column shows
    /// placeholder rows instead of a status line.
    first_load: bool,
    /// The first page is overdue (FIRST_LOAD_PATIENCE): the band speaks.
    first_load_slow: bool,
    /// §4.3: the pane's kinded error — the strip replaces the old raw
    /// `format!("… {e}")` status-line dump (deficiency 8).
    error: Option<states::PaneError>,
    /// Endless scroll: the relays may have more; a round trip is in flight.
    has_more: bool,
    paging: bool,
    /// Bumped when the window's bottom is replaced (a trim, a restart):
    /// an `older()` page asked for before then is dropped, or it would
    /// open the gap again (#92).
    window_gen: u64,
    /// Consecutive dry rounds (pages that came back with no more): the
    /// seal is the LAST round's verdict, not the timeline's — a slow relay
    /// round (the wot graph mid-load, a cold pool) used to seal the reader
    /// out of history that exists. The seal reopens on continued scroll
    /// until DRY_CAP rounds come back dry in a row.
    dry_rounds: usize,
    last_dry: Option<std::time::Instant>,
    /// The paging anchor: the oldest note timestamp absorbed since the
    /// window's bottom was last replaced. A trim or a restart moves it to
    /// the window's new last row (#92).
    oldest_ts: Option<u64>,
    /// Render snapshot (D13's snapshot rule, made cheap): the render item
    /// closure used to clone the whole notes vec + profile map on every
    /// frame — and `cx.notify()` fires for every profile resolution, image
    /// arrival, poll tally and publish event. The snapshot rebuilds only
    /// when the data changed (or the media cache's epoch moved).
    snap: Option<FeedSnap>,
    /// Which snapshot parts must rebuild. Per part, not one flag (review
    /// Nov 27 2026): profile, count and parent trickles land many times a
    /// second during a bootstrap, and each used to deep-copy the whole
    /// notes window on the next frame although only one map moved.
    snap_dirty: SnapDirty,
    /// Mirror of `notes` ids — dedupe was an O(n) scan per incoming note
    /// (O(n·m) per bootstrap batch); now a hash lookup.
    note_ids: HashSet<EventId>,
    /// The scroll stream's last visible end — remembered so a page landing
    /// while the reader idles at the end cap can chain the next one (the
    /// scroll handler only fires on wheel ticks, which stop at the cap).
    last_visible_end: usize,
    /// The round back-to-top button (#101, D161), on every feed.
    back_to_top: super::back_to_top::BackToTop,
    /// The reader scrolled since the last render: only their own scroll
    /// to the top shows the new posts (D164).
    wheeled: bool,
    /// The reader just asked for the newest posts (the pill, Home, the
    /// back-to-top button): until then, posts the relays send for that
    /// ask show at the top instead of starting a new count.
    reveal_until: Option<std::time::Instant>,
    /// j/k's row cursor (key_nav); the scroll handler re-anchors it.
    cursor: usize,
    /// WS2 viewport debounce: bumps on every scroll/nav/landing; the
    /// spawned push only fires if the pulse_id is still current (fast
    /// scrolling coalesces into ONE core.set_viewport per settle).
    viewport_gen: usize,
    list: ListState,
    /// A profile's pinned posts (D146), newest pin first: drawn above
    /// the first row, so the list's rows stay one per note.
    pinned: Arc<Vec<Event>>,
    /// The version of each editable post on screen (#104): a newer
    /// version replaces the row, an older one never does.
    versions: satori_core::edits::Versions,
    /// A replaced post keeps its old row's place (#104): the date it is
    /// sorted by, which is the first version's. Absent for most rows.
    slot_ts: HashMap<EventId, Timestamp>,
    /// Reposted editable posts: address → the newest version known, so a
    /// repost shows the post as it is now (#104). Capped like `parents`.
    newer: HashMap<String, Arc<Event>>,
    newer_order: VecDeque<String>,
}

/// Which parts of the render snapshot are stale (`rest`: engagement,
/// quotes and the rich-card state).
#[derive(Default, Clone, Copy)]
struct SnapDirty {
    notes: bool,
    profiles: bool,
    parents: bool,
    counts: bool,
    rest: bool,
}

impl SnapDirty {
    const ALL: Self = Self {
        notes: true,
        profiles: true,
        parents: true,
        counts: true,
        rest: true,
    };

    fn any(self) -> bool {
        self.notes || self.profiles || self.parents || self.counts || self.rest
    }
}

/// Everything the render's item closure reads, rebuilt (one deep copy) only
/// when the data changed instead of every frame; the Arcs make the per-frame
/// clone a refcount bump.
struct FeedSnap {
    notes: std::sync::Arc<Vec<Event>>,
    profiles: std::sync::Arc<HashMap<PublicKey, Profile>>,
    parents: std::sync::Arc<HashMap<String, ParentNote>>,
    /// Note id → comment count (the bubbles).
    counts: std::sync::Arc<HashMap<EventId, usize>>,
    engagement: std::sync::Arc<engagement::Engagement>,
    quotes: std::sync::Arc<content::Quotes>,
    cards: std::sync::Arc<cards::CardState>,
}

impl EventEmitter<Nav> for Feed {}

impl Feed {
    pub fn new(core: Arc<Core>, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        crate::theme::watch_list(cx, |v: &Self| &v.list);
        crate::timefmt::watch(cx); // repaint on mode/height change
        crate::video::watch(cx); // repaint on player open/toggle/close
        Self::with_mode(core, FeedMode::Timeline, cx)
    }

    /// Follows of one type (D161): same follows, same paging, one type of
    /// post.
    pub(crate) fn typed(core: Arc<Core>, which: FeedType, cx: &mut Context<Self>) -> Self {
        Self::with_mode(core, FeedMode::Typed(which), cx)
    }

    /// The hashtag timeline (Phase 2 §4.2): the `#t` filter, any author —
    /// opened by tapping a #tag in a note body.
    pub fn hashtag(core: Arc<Core>, tag: String, cx: &mut Context<Self>) -> Self {
        Self::with_mode(core, FeedMode::Hashtag(tag, None), cx)
    }

    /// A hashtag feed of one type (#129): a feed whose title is a hashtag.
    pub(crate) fn hashtag_of(
        core: Arc<Core>,
        tag: String,
        ty: Option<FeedType>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_mode(core, FeedMode::Hashtag(tag, ty), cx)
    }

    /// The feed's type (#129): None is All.
    pub(crate) fn feed_type(&self) -> Option<FeedType> {
        match self.mode {
            FeedMode::Typed(which) | FeedMode::Hashtag(_, Some(which)) => Some(which),
            _ => None,
        }
    }

    /// The hashtag feed's tag (the columns workspace pins it — the drill
    /// title row's + Column affordance reads it). None on other modes.
    pub fn tag(&self) -> Option<String> {
        match &self.mode {
            FeedMode::Hashtag(tag, _) => Some(tag.clone()),
            _ => None,
        }
    }

    /// One author's notes: the profile page's Notes tab embeds a full Feed,
    /// so its rows ARE the timeline's rows (avatar, media, reactions) with
    /// the same endless scroll — scoped to the author's pubkey.
    pub fn author(core: Arc<Core>, who: PublicKey, cx: &mut Context<Self>) -> Self {
        let feed = Self::with_mode(core, FeedMode::Profile(who), cx);
        feed.load_pinned(who, cx);
        feed
    }

    /// The profile's pinned posts (D146), for the top of its Notes tab.
    /// Row 0 grows to hold them, so it is re-measured when they land.
    fn load_pinned(&self, who: PublicKey, cx: &mut Context<Self>) {
        let mut rx = self.core.pinned_notes(who);
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                if let FeedEvent::Loaded(page) = ev {
                    let _ = this.update(cx, |feed, cx| {
                        for p in page.profiles {
                            feed.profiles.insert(p.pubkey, p);
                        }
                        feed.pinned = Arc::new(page.notes);
                        feed.list.remeasure();
                        feed.touch();
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// The Bookmarks page (D38, D81 its own pane): the merged own bookmark
    /// set as timeline rows. One shot — the list is finite, no Older rounds.
    pub fn bookmarks(core: Arc<Core>, cx: &mut Context<Self>) -> Self {
        Self::with_mode(core, FeedMode::Bookmarks, cx)
    }

    fn with_mode(core: Arc<Core>, mode: FeedMode, cx: &mut Context<Self>) -> Self {
        let feed = Self {
            engagement: engagement::Engagement::new(&core),
            core,
            notes: vec![],
            profiles: HashMap::new(),
            parents: HashMap::new(),
            parents_asked: HashSet::new(),
            parents_order: VecDeque::new(),
            counts: HashMap::new(),
            counts_asked: HashSet::new(),
            counts_order: VecDeque::new(),
            new_above: 0,
            latest_pending: false,
            held_restart: None,
            gaps: Vec::new(),
            held_gaps: None,
            gap_loading: None,
            gap_unanswered: None,
            gap_still: false,
            gap_marks: HashSet::new(),
            filling: false,
            starting: true,
            pill_menu: false,
            quotes: HashMap::new(),
            poll_tallies: HashMap::new(),
            poll_sel: HashMap::new(),
            voted: HashSet::new(),
            rsvped: HashMap::new(),
            revealed: HashSet::new(),
            goal_msat: HashMap::new(),
            status: String::new(),
            first_load: true,
            first_load_slow: false,
            error: None,
            has_more: true,
            paging: false,
            window_gen: 0,
            dry_rounds: 0,
            last_dry: None,
            oldest_ts: None,
            snap: None,
            snap_dirty: SnapDirty::ALL,
            mode,
            note_ids: HashSet::new(),
            last_visible_end: 0,
            // j/k's row cursor (feed.rs key_nav) — re-anchored by every
            // scroll event, so mouse and keys never disagree for long.
            cursor: 0,
            viewport_gen: 0,
            back_to_top: Default::default(),
            wheeled: false,
            reveal_until: None,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            pinned: Arc::new(Vec::new()),
            versions: Default::default(),
            slot_ts: HashMap::new(),
            newer: HashMap::new(),
            newer_order: VecDeque::new(),
        };
        // Endless scroll: the list's own scroll stream orders the next page
        // (the GTK app prefetched at 70% scroll — same idea). The handler
        // runs on &mut App; WeakEntity::update accepts that.
        let this = cx.entity().downgrade();
        feed.list
            .set_scroll_handler(move |ev: &ListScrollEvent, _w, cx| {
                let _ = this.update(cx, |feed, cx| {
                    feed.last_visible_end = ev.visible_range.end;
                    // j/k's cursor rides the scroll stream: keys move it one
                    // row, the wheel re-anchors it to the top visible row.
                    feed.cursor = ev.visible_range.start;
                    if feed.back_to_top.scrolled(ev.visible_range.start) {
                        cx.notify();
                    }
                    feed.wheeled = true;
                    feed.starting = false;
                    feed.gap_still = false;
                    feed.maybe_older(feed.last_visible_end, cx);
                    // The trim can only fire once the reader is back above the
                    // trim line — the scroll stream is where that happens.
                    feed.trim_window(cx);
                    // WS2: the visible window moved — re-scope the engagement
                    // subscription (debounced in viewport_pulse).
                    feed.viewport_pulse(cx);
                    // The window moved: pin its media, release the old
                    // window's (the idle-pane flash fix).
                    feed.pin_window(cx);
                });
            });
        // Live push: fresh follow posts load above the reader (#94); the
        // list keeps them on the post they were reading, and the new posts
        // pill counts what landed above.
        let this = cx.entity().downgrade();
        let mut live_rx = feed.core.subscribe_live();
        cx.spawn(async move |_, cx| {
            loop {
                match live_rx.recv().await {
                    Ok(Live::Post) => {
                        // A dead pane (popped) must not leave the pump
                        // looping forever: update() failing IS the exit
                        // (audit memory: detached pumps used to ignore it
                        // and tick every broadcast for the process's life).
                        if this
                            .update(cx, |feed, cx| {
                                // Live posts come from follows, so only
                                // follows feeds take them in: the timeline
                                // and its typed pages (#129), whose store
                                // read keeps only their type. Not hashtag,
                                // author or bookmark feeds.
                                if !matches!(feed.mode, FeedMode::Timeline | FeedMode::Typed(_)) {
                                    return;
                                }
                                feed.want_latest(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    // Awake or online again (#105): ask for what was missed.
                    Ok(Live::Back) => {
                        let asked = this.update(cx, |feed, cx| {
                            if matches!(feed.mode, FeedMode::Timeline | FeedMode::Typed(_)) {
                                let kinds = feed.mode.kinds();
                                let rx = feed.core.refresh(kinds, feed.refresh_anchor());
                                feed.pump_refresh(rx, cx);
                            }
                        });
                        if asked.is_err() {
                            break;
                        }
                    }
                    // WS2: engagement on a viewport note arrived live —
                    // the event is in the store (the SDK saves on
                    // receive); re-seed the own-engagement mirrors and
                    // repaint. No new rendering path: this is the same
                    // snapshot invalidation every data change rides.
                    Ok(Live::Engagement) => {
                        if this.update(cx, |feed, cx| feed.on_engagement(cx)).is_err() {
                            break;
                        }
                    }
                    Ok(Live::Voted(id)) => {
                        if this.update(cx, |feed, cx| feed.on_voted(id, cx)).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(_) => continue, // lagged: still true that there's news
                }
            }
        })
        .detach();
        // The wallet broadcast (D20): bolt glyphs follow every zap —
        // theirs or the sheet's — wherever it started.
        engagement::pump_wallet(&feed.core, &cx.entity(), cx);
        // Hashtag feeds have no follow set to deep-fetch — the tag filter
        // IS the query (profile()-shaped); the rest bootstrap as usual.
        let boot = match &feed.mode {
            FeedMode::Hashtag(tag, _) => feed.core.hashtag(tag.clone(), feed.mode.kinds()),
            FeedMode::Profile(who) => feed.core.profile(*who),
            FeedMode::Bookmarks => feed.core.bookmarked_notes(),
            _ => feed.core.bootstrap(feed.mode.kinds()),
        };
        feed.pump_refresh(boot, cx);
        // D115: past FIRST_LOAD_PATIENCE with no page, the band says so.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_LOAD_PATIENCE).await;
            let _ = this.update(cx, |f, cx| {
                if f.first_load {
                    f.first_load_slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
        feed
    }

    /// The shell header's title — the raw-cased tag on hashtag panes.
    pub fn header(&self) -> String {
        match &self.mode {
            FeedMode::Hashtag(tag, _) => format!("#{tag}"),
            FeedMode::Timeline => "Feed".into(),
            FeedMode::Typed(which) => which.label().into(),
            FeedMode::Bookmarks => "Bookmarks".into(),
            // Author feeds nest inside the profile pane, which carries its
            // own header — this title never renders.
            FeedMode::Profile(_) => "Profile".into(),
        }
    }

    /// The list's item count: one row per note + the end cap.
    fn list_len(&self) -> usize {
        self.notes.len() + 1
    }

    /// Back to the top (Home re-clicked, a column header, the new posts
    /// pill, the round button):
    /// home is item zero. The remembered scroll end resets too, or the next
    /// landing page would chain a prefetch for a reader sitting at the top.
    pub fn scroll_top(&mut self) {
        const REVEAL_FOR: std::time::Duration = std::time::Duration::from_secs(8);
        self.reveal_until = Some(std::time::Instant::now() + REVEAL_FOR);
        self.last_visible_end = 0;
        self.cursor = 0;
        self.back_to_top.jump_to_top(&self.list);
    }

    /// WS2: j/k moves the cursor within the buffer — the window is
    /// unchanged unless the anchor scrolls, and scroll_to fires the scroll
    /// stream (which pulses) whenever it does.
    pub fn key_nav(&mut self, delta: isize) {
        let len = self.notes.len();
        if len == 0 {
            return;
        }
        let next = (self.cursor as isize + delta).clamp(0, len as isize - 1) as usize;
        self.cursor = next;
        self.list.scroll_to(ListOffset {
            item_ix: next,
            offset_in_item: px(0.),
        });
    }

    /// ←/→ (shell.rs key handler): step the cursor row's multi-image
    /// carousel — the same selection the ‹ › arrows move (content.rs
    /// carousel_key_step re-derives the carousel's seg id). False = the
    /// row has no carousel; the shell treats the key as unhandled.
    pub fn carousel_nav(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some(ev) = self.notes.get(self.cursor) else {
            return false;
        };
        let media = media::Snapshot::new(cx);
        let stepped = content::carousel_key_step(ev, &media, delta as i64);
        if stepped {
            cx.notify();
        }
        stepped
    }

    /// Near the bottom, order the next older page. The scroll handler calls
    /// this on every wheel tick — `paging` keeps it one round trip at a time.
    /// The lookahead is generous (a third of a page): the order goes out
    /// while the reader is still several screens away, so the relay round
    /// trip (up to READ_BUDGET) overlaps reading instead of parking the
    /// reader at the end cap.
    fn maybe_older(&mut self, visible_end: usize, cx: &mut Context<Self>) {
        const LOOKAHEAD: usize = 12;
        if self.paging || self.notes.is_empty() {
            return;
        }
        // The bookmark list is finite (D38) — the one-shot load never pages.
        if matches!(self.mode, FeedMode::Bookmarks) {
            self.has_more = false;
            return;
        }
        if visible_end + LOOKAHEAD < self.notes.len() {
            return;
        }
        if !self.has_more {
            // A dry seal reopens on the reader's continued scroll: the
            // failed round may have raced the wot graph's load or a cold
            // relay pool, and every retry deepens the store even when it
            // lands nothing. DRY_CAP straight dry rounds is the real end.
            if self.dry_rounds >= DRY_CAP {
                return;
            }
            if self.last_dry.is_some_and(|t| t.elapsed() < DRY_COOLDOWN) {
                return;
            }
        }
        self.paging = true;
        // The anchor, not the window's last row: the RAM window may have
        // trimmed the tail since this page was ordered.
        let oldest = self.oldest_ts.unwrap_or(0);
        let rx = match &self.mode {
            FeedMode::Hashtag(tag, _) => {
                self.core
                    .hashtag_older(tag.clone(), oldest, self.mode.kinds())
            }
            FeedMode::Profile(who) => self.core.profile_older(*who, oldest),
            _ => self.core.older(oldest, self.mode.kinds()),
        };
        self.pump_older(rx, self.window_gen, cx);
        cx.notify();
    }

    /// The date a row is sorted by: its own, or for a replaced post the
    /// first version's, so an edit never moves the row (#104).
    fn order_ts(&self, n: &Event) -> Timestamp {
        self.slot_ts.get(&n.id).copied().unwrap_or(n.created_at)
    }

    /// The refresh's starting point (#92): about a page down from the top.
    fn refresh_anchor(&self) -> Option<u64> {
        satori_core::manager::refresh_anchor(self.notes.iter().map(|n| self.order_ts(n).as_secs()))
    }

    /// The window's bottom was replaced: page on from its new last row,
    /// with paging open again, and drop any page already on its way.
    fn new_window_bottom(&mut self) {
        self.oldest_ts = self.notes.last().map(|n| self.order_ts(n).as_secs());
        self.window_gen += 1;
        self.paging = false;
        self.has_more = !matches!(self.mode, FeedMode::Bookmarks);
        self.dry_rounds = 0;
    }

    /// Drop every row: more new notes arrived than a refresh shows, so the
    /// window starts again from the newest page (#92).
    fn clear_window(&mut self) {
        self.notes.clear();
        self.note_ids.clear();
        self.versions.clear();
        self.slot_ts.clear();
        self.poll_tallies.clear();
        self.poll_sel.clear();
        self.goal_msat.clear();
        self.gaps.clear();
        self.new_window_bottom();
    }

    /// Load the posts missing in `gap` (#105), whatever failed before.
    fn load_gap(&mut self, gap: Span, cx: &mut Context<Self>) {
        if self.gap_loading.is_some() {
            return;
        }
        self.gap_loading = Some(gap);
        self.gap_unanswered = None;
        self.gap_still = true;
        self.mark_gaps();
        let mut rx = self.core.load_gap(gap, self.mode.kinds());
        let asked = self.window_gen;
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |feed, cx| {
                    // Trimmed or restarted meanwhile: these posts would
                    // land below the window, past ones it doesn't have.
                    if asked != feed.window_gen {
                        return;
                    }
                    if let FeedEvent::Gaps { gaps, .. } = &ev {
                        feed.gap_unanswered = gaps.last().copied().filter(|g| g.1 == gap.1);
                    }
                    feed.filling = true;
                    feed.on_event(ev, cx);
                    feed.filling = false;
                });
            }
            let _ = this.update(cx, |feed, cx| {
                feed.gap_loading = None;
                feed.mark_gaps();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The gap rows moved, came or went: measure what they're drawn with.
    fn mark_gaps(&mut self) {
        if self.gaps.is_empty() && self.gap_marks.is_empty() {
            return;
        }
        let times: Vec<u64> = self
            .notes
            .iter()
            .map(|n| self.order_ts(n).as_secs())
            .collect();
        let marks: HashSet<Option<EventId>> = gap_rows(&times, &self.gaps)
            .iter()
            .map(|(ix, _)| self.notes.get(*ix).map(|n| n.id))
            .collect();
        let was = std::mem::take(&mut self.gap_marks);
        // The kept ones too: the row's words may have changed.
        for ix in 0..self.list_len().min(self.list.item_count()) {
            let id = self.notes.get(ix).map(|n| n.id);
            if was.contains(&id) || marks.contains(&id) {
                self.list.remeasure_items(ix..ix + 1);
            }
        }
        self.gap_marks = marks;
    }

    /// `pump` for a load that reads back from now ([`Core::refresh`] and
    /// the first load). It can take a while, so what it brings must not
    /// move a reader who has started reading (#92).
    fn pump_refresh(&self, mut rx: FeedRx, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // This load's newest page is waiting behind the pill.
            let mut held = false;
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |feed, cx| {
                    let asked = feed.starting || feed.revealing();
                    match ev {
                        FeedEvent::Restart(page) if feed.at_top() && asked => {
                            held = false;
                            feed.on_event(FeedEvent::Restart(page), cx);
                        }
                        FeedEvent::Restart(page) => {
                            held = !feed.notes.is_empty();
                            feed.on_latest(FeedEvent::Restart(page), cx);
                        }
                        // It reads on from the held page, so it isn't next
                        // to the posts on screen.
                        FeedEvent::Loaded(page) if held && feed.held_restart.is_some() => {
                            feed.on_latest(FeedEvent::Restart(page), cx);
                        }
                        FeedEvent::Gaps { gaps, .. } if held && feed.held_restart.is_some() => {
                            feed.held_gaps = Some(gaps);
                        }
                        ev => feed.on_event(ev, cx),
                    }
                });
            }
        })
        .detach();
    }

    /// `pump` for an `older()` page asked for at `window_gen` `asked`.
    fn pump_older(&self, mut rx: FeedRx, asked: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if asked == this.window_gen {
                        this.on_event(ev, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// The feed's RAM window. Notes are KB-scale events and the timeline
    /// only ever grows (`absorb` never clears — dedup makes reloads
    /// idempotent), so a long reading session used to hold every note ever
    /// fetched — and `FeedSnap` deep-clones the Vec on every data change,
    /// so unbounded `notes` also unbounded the per-frame rebuild cost.
    /// Past the ceiling the OLDEST tail is dropped, but only when the
    /// reader sits well above the trim line: splice preserves heights (and
    /// the scroll anchor) for rows above the removed range, and the paging
    /// anchor (`oldest_ts`) keeps `older()` streaming from where the stream
    /// ended, not where the Vec ends. Paging then continues from the last
    /// row kept: the dropped ids leave `note_ids` too, so loading them
    /// again is safe, and continuing from the old anchor skipped them
    /// (#92).
    fn trim_window(&mut self, cx: &mut Context<Self>) {
        let Some(to) = trim_target(self.notes.len(), self.last_visible_end) else {
            return;
        };
        let old_len = self.list_len();
        // Shed the trimmed notes' dedup entries too (audit perf L2): the
        // window may hold 1000 while the visible target is 400 - every
        // scrolled-away note carried its id in note_ids for the session.
        // A trimmed note re-delivered by the live bell re-enters as fresh
        // content, which is correct: nothing of it is on screen.
        for note in self.notes.drain(to..) {
            self.note_ids.remove(&note.id);
            self.versions.forget(&note.id);
            self.slot_ts.remove(&note.id);
        }
        // Their poll and goal data too. A poll that comes back is loaded
        // again, our own vote included.
        let polls: HashSet<EventId> = self
            .notes
            .iter()
            .filter_map(poll_in)
            .map(|poll| poll.id)
            .collect();
        self.poll_tallies.retain(|id, _| polls.contains(id));
        self.poll_sel.retain(|id, _| polls.contains(id));
        let note_ids = &self.note_ids;
        self.goal_msat.retain(|id, _| note_ids.contains(id));
        // The end cap replaces the dropped tail: range to..old_len becomes
        // one row. Rows above `to` (the reader's anchor) keep their heights.
        self.list.splice(to..old_len, 1);
        self.new_window_bottom();
        // Paging back down finds the gaps below again.
        if let Some(bottom) = self.oldest_ts {
            let below = (0, bottom.saturating_sub(1));
            self.gaps = satori_core::checked::update_gaps(&self.gaps, below, &[]);
            self.mark_gaps();
        }
        self.touch();
        cx.notify();
    }

    /// The GPUI twin of app/bridge.rs `drain`: core returns receivers, the UI
    /// pumps them. tokio's receiver is executor-agnostic, so gpui's executor
    /// awaits it directly — no tokio context anywhere in the UI.
    fn pump(&self, mut rx: FeedRx, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.on_event(ev, cx));
            }
        })
        .detach();
    }

    /// Any state mutation goes through here so the render snapshot knows to
    /// rebuild. (on_event covers the event-driven arms wholesale.)
    fn touch(&mut self) {
        self.snap_dirty = SnapDirty::ALL;
    }

    /// NIP-36: reveal a warned row (veil_card's Show seal). Stays for the
    /// session — a re-render never re-veils what was revealed.
    pub(crate) fn reveal(&mut self, id: EventId) {
        self.revealed.insert(id);
        self.touch();
    }

    /// §4.3 Retry: re-ask what this pane asks on open, per mode. The strip's
    /// Retry action only re-runs a relay round trip — it never pages.
    fn retry_load(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        // Nothing to show yet: loading again, not "Quiet here".
        self.first_load = self.notes.is_empty();
        let rx = match &self.mode {
            FeedMode::Hashtag(tag, _) => self.core.hashtag(tag.clone(), self.mode.kinds()),
            FeedMode::Profile(who) => self.core.profile(*who),
            FeedMode::Bookmarks => self.core.bookmarked_notes(),
            _ => self.core.refresh(self.mode.kinds(), self.refresh_anchor()),
        };
        self.pump_refresh(rx, cx);
        cx.notify();
    }

    fn on_event(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        // The hot trickles move one map each; everything else may touch
        // anything (the conservative default).
        match &ev {
            FeedEvent::Profiles(_) => self.snap_dirty.profiles = true,
            FeedEvent::CommentCounts(_) => self.snap_dirty.counts = true,
            FeedEvent::Parents(_) => self.snap_dirty.parents = true,
            _ => self.touch(),
        }
        enum Reflow {
            Reset,
            Append(usize),
            None,
        }
        // A restart is a load into an empty window (#92).
        let restart = matches!(ev, FeedEvent::Restart(_));
        let ev = match ev {
            FeedEvent::Restart(page) => {
                self.clear_window();
                FeedEvent::Loaded(page)
            }
            ev => ev,
        };
        let mut reflow = Reflow::Reset;
        let before = self.list_len();
        // The rows on screen before a load, to find where new ones go.
        let mut shown: HashSet<EventId> = HashSet::new();
        match ev {
            FeedEvent::Loaded(page) => {
                shown = self.note_ids.clone();
                shown.extend(self.absorb(page.notes, page.profiles, cx));
                self.want_parents(cx);
                self.want_counts(cx);
                self.status.clear();
                self.first_load = false;
                self.first_load_slow = false;
                self.error = None;
                // The bookmark list is finite (D38) — never page it.
                self.has_more = !matches!(self.mode, FeedMode::Bookmarks);
                self.dry_rounds = 0;
            }
            FeedEvent::Older(page, more) => {
                if more {
                    self.has_more = true;
                    self.dry_rounds = 0;
                } else {
                    self.has_more = false;
                    self.dry_rounds += 1;
                    self.last_dry = Some(std::time::Instant::now());
                }
                self.paging = false;
                let old = self.notes.len();
                let _ = self.absorb(page.notes, page.profiles, cx);
                self.want_parents(cx);
                self.want_counts(cx);
                if self.notes.len() > old {
                    // Appends keep the reader's place: reset() clears the
                    // scroll anchor and would yank the pane to the top,
                    // while splice() leaves logical_scroll_top alone (the
                    // anchor survives a non-overlapping splice).
                    reflow = Reflow::Append(old);
                } else {
                    reflow = Reflow::None;
                }
                // Chain: if the reader is (still) at the end cap — the scroll
                // handler fired its last wheel tick before this page existed —
                // order the next page now instead of waiting for a tick
                // that may never come. Pages served from the store are
                // near-instant, so a dry-spell relay trip deepens the store
                // once and the chain runs free afterwards. A dry round
                // chains too (the cool-off in maybe_older spaces the
                // retries): a slow relay round must not park the reader.
                if self.has_more || self.dry_rounds < DRY_CAP {
                    self.maybe_older(self.last_visible_end, cx);
                }
            }
            FeedEvent::Gaps { looked, gaps } => {
                self.gaps = satori_core::checked::update_gaps(&self.gaps, looked, &gaps);
                reflow = Reflow::None;
            }
            FeedEvent::Profiles(profiles) => self.absorb_profiles(profiles, cx),
            FeedEvent::OwnBallots(mine) => {
                for (id, picks) in mine {
                    self.voted.insert(id);
                    // Not if the poll was trimmed while this loaded.
                    if self.poll_tallies.contains_key(&id) {
                        self.poll_sel.insert(id, picks);
                    }
                }
                cx.notify();
            }
            FeedEvent::CommentCounts(counts) => {
                // The bubble count: same-height patch (a digit appears in
                // an existing row slot) — no reflow, the anchor survives.
                // Re-landed ids re-enter the order queue (a re-ask after a
                // cap eviction refreshes recency, mirroring the parents
                // landing).
                for (id, n) in counts {
                    self.counts_order.retain(|o| o != &id);
                    self.counts_order.push_back(id);
                    self.counts.insert(id, n as usize);
                }
                self.trim_counts();
                cx.notify();
            }
            FeedEvent::Parents(p) => {
                // Height-changing patches (the whisper appears) — the list
                // re-measures; no reset, the anchor survives small shifts.
                // The whisper's NAME resolves through the same profile map
                // as the header — but only note authors and mentions were
                // ever asked for, so every reply whisper fell back to raw
                // hex forever. Ask for the parent authors we can't name.
                let mut seen = HashSet::new();
                let missing: Vec<PublicKey> = p
                    .values()
                    .map(|pn| pn.author)
                    .filter(|a| !self.profiles.contains_key(a) && seen.insert(*a))
                    .collect();
                for (k, v) in p {
                    self.parents.insert(k.clone(), v);
                    self.parents_order.retain(|o| o != &k);
                    self.parents_order.push_back(k);
                }
                self.trim_parents();
                if !missing.is_empty() {
                    let rx = self.core.ensure_profiles(missing);
                    self.pump(rx, cx);
                }
                cx.notify();
            }
            FeedEvent::Failed(e) => {
                // §4.3: the kinded strip, not a raw "… {e}" status dump —
                // the leading ellipsis collided with the loading convention.
                self.error = Some(states::PaneError::transient("The feed", &e));
                // The error strip owns the moment; the placeholders yield.
                self.first_load = false;
                self.first_load_slow = false;
                // A failed round trip must not wedge the end cap.
                self.paging = false;
            }
            _ => {}
        }
        // Reset only when the item count changed: gpui's List drops every
        // scroll event while a reset is pending, so resetting on profile
        // resolutions (constant during a busy feed) ate wheel input mid-scroll
        // and wedged the pane blank. Appends go through splice() instead (the
        // list learns the new count without losing the anchor); same-height
        // patches need neither (list.rs: "elements outside the scrolled area
        // do not change their height").
        match reflow {
            Reflow::Reset if restart => {
                self.list.reset(self.list_len());
                self.scroll_top();
                self.new_above = 0;
                self.held_restart = None;
                self.held_gaps = None;
            }
            // New rows go in where they belong, one splice per run, so the
            // reader stays on the same post at the same offset (#94).
            Reflow::Reset if self.list_len() != before => self.insert_rows(&shown),
            Reflow::Append(old) => {
                // splice inserts `count` items at `old`, keeping the suffix:
                // total = old + count + (state_total − old). The state was in
                // sync (state_total = before), so count is the DELTA — the
                // new-total-shaped call double-counted (the state grew by a
                // full list length per append; probed against gpui 0.2.2).
                let added = self.list_len() - before;
                self.list.splice(old..old, added);
            }
            _ => {}
        }
        self.mark_gaps();
        // A landing can cross the ceiling on its own (a big bootstrap); the
        // reader is above the trim line in that case almost by definition.
        self.trim_window(cx);
        // WS2: a landing changed which notes sit under the viewport.
        self.viewport_pulse(cx);
        cx.notify();
    }

    /// Tell the list about the rows a load added (#94), keeping the reader
    /// on the same post: GPUI moves its anchor along with rows spliced in
    /// above it. New posts wait above and the pill counts them, at the
    /// very top too (D164), unless the reader just asked for the top. The j/k cursor and the visible range move with them.
    fn insert_rows(&mut self, shown: &HashSet<EventId>) {
        let ids: Vec<EventId> = self.notes.iter().map(|n| n.id).collect();
        let runs = insert_runs(shown, &ids);
        let added: usize = runs.iter().map(|(_, len)| len).sum();
        // A list that never learned its rows (the first load: it starts
        // with none, not even the end cap) is told them all at once.
        if self.list.item_count() + added != self.list_len() {
            self.list.reset(self.list_len());
            return;
        }
        let at_top = self.at_top();
        let mut anchor = self.list.logical_scroll_top().item_ix;
        let mut above = 0;
        // The first new row right above the reader's post.
        let mut filled = None;
        for (at, len) in runs {
            self.list.splice(at..at, len);
            if at <= anchor {
                if at == anchor {
                    filled = Some(at);
                }
                above += len;
                anchor += len;
            }
        }
        // New posts never show by themselves, at the top either (D164):
        // the pill counts them. GPUI keeps a scrolled reader on their
        // post, but at a fresh top (no anchor yet) row 0 stays row 0 and
        // the new rows would show, so keep the reader on their post.
        if self.filling {
            // They clicked "Load missing posts" (#105). If that row was at
            // the top of the screen, its posts start there. They aren't
            // new, so the pill doesn't count them.
            if let Some(at) = filled.filter(|_| self.gap_still) {
                self.list.scroll_to(ListOffset {
                    item_ix: at,
                    offset_in_item: px(0.),
                });
            }
            self.cursor += above;
            self.last_visible_end += above;
            above = 0;
        } else if at_top && self.revealing() {
            // The reader asked for the newest: show what that ask brought.
            self.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            above = 0;
        } else if at_top && above > 0 {
            self.list.scroll_to(ListOffset {
                item_ix: above,
                offset_in_item: px(0.),
            });
        }
        if above > 0 {
            self.new_above += above;
            self.cursor += above;
            self.last_visible_end += above;
        }
    }

    /// The reader just asked for the top (the pill, Home, the round
    /// button, a column header): see `reveal_until`.
    fn revealing(&self) -> bool {
        self.reveal_until
            .is_some_and(|until| std::time::Instant::now() < until)
    }

    /// The reader is at the very top of the timeline.
    fn at_top(&self) -> bool {
        let top = self.list.logical_scroll_top();
        top.item_ix == 0 && f32::from(top.offset_in_item) <= 0.5
    }

    /// A live post arrived (#94): load the store's newest page after a
    /// short settle, so a burst of posts is one load.
    fn want_latest(&mut self, cx: &mut Context<Self>) {
        const SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);
        if self.latest_pending {
            return;
        }
        self.latest_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |feed, cx| {
                feed.latest_pending = false;
                let mut rx = feed.core.latest(feed.mode.kinds(), feed.refresh_anchor());
                cx.spawn(async move |this, cx| {
                    while let Some(ev) = rx.recv().await {
                        let _ = this.update(cx, |feed, cx| feed.on_latest(ev, cx));
                    }
                })
                .detach();
            });
        })
        .detach();
    }

    /// A live load landed. A restart would move a reader who is down the
    /// timeline, so it waits for the pill or the top (#92's rule kept).
    fn on_latest(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        match ev {
            // Held at the top too (D164), unless there's nothing to keep.
            FeedEvent::Restart(page) if !self.notes.is_empty() => {
                let newest = self.notes.first().map(|n| self.order_ts(n));
                let fresh = page
                    .notes
                    .iter()
                    .filter(|n| newest.is_none_or(|t| n.created_at > t))
                    .count();
                self.new_above = self.new_above.max(fresh);
                self.held_restart = Some(page);
                cx.notify();
            }
            ev => self.on_event(ev, cx),
        }
    }

    /// The pill was clicked, or the reader reached the top: show the
    /// newest posts. A held restart starts the timeline again from them.
    fn show_newest(&mut self, cx: &mut Context<Self>) {
        self.new_above = 0;
        self.pill_menu = false;
        match self.held_restart.take() {
            Some(page) => {
                let gaps = self.held_gaps.take();
                self.on_event(FeedEvent::Restart(page), cx);
                if let Some(gaps) = gaps {
                    self.gaps = gaps;
                    self.mark_gaps();
                }
                self.scroll_top();
            }
            None => self.scroll_top(),
        }
        cx.notify();
    }

    /// Add a page's notes to the window. Returns the ids of the versions
    /// that replaced a row in place (#104).
    fn absorb(
        &mut self,
        notes: Vec<Event>,
        profiles: Vec<Profile>,
        cx: &mut Context<Self>,
    ) -> Vec<EventId> {
        self.absorb_profiles(profiles, cx);
        // Mention candidates from the notes actually INSERTED (the loop
        // dedups): re-scanning the whole window re-classified every token
        // of every note on every landing (audit perf M6).
        let mut mention_candidates: Vec<PublicKey> = Vec::new();
        // Polls that just landed: one ask for our own votes in them.
        let mut polls: Vec<Event> = Vec::new();
        // Rows a newer version replaced in place (#104).
        let mut replaced: Vec<EventId> = Vec::new();
        for note in notes {
            // The paging anchor advances on EVERY incoming note — even a
            // deduped repeat or a filtered kind marks where the stream has
            // reached; the window may already have trimmed the tail this
            // note belongs to.
            let ts = note.created_at.as_secs();
            self.oldest_ts = Some(self.oldest_ts.map_or(ts, |o: u64| o.min(ts)));
            // The unknown-kind policy (#52, the generic card): everything
            // lands — a kind Satori hasn't heard of renders the muted
            // "unrendered kind N" card (or NIP-31's alt line). Nothing
            // arrives invisible. The never-feed exceptions are structural,
            // not curational: engagement noise (reactions, zap requests —
            // a reaction with an alt tag is still a reaction, and alt is
            // attacker-writable; reposts ride their own guard below) and
            // NIP-22 comments (kind 1111 is a REPLY by definition — it
            // lives in threads and the bell, never in a roots feed).
            let kind_num = u16::from(note.kind);
            let noise = (satori_core::viewport::ENGAGEMENT_KINDS.contains(&kind_num)
                && kind_num != 6)
                || kind_num == 1111;
            if note.kind != Kind::TextNote && !cards::is_feed_kind(note.kind) && noise {
                continue;
            }
            // Amethyst's repost guard: a repost is not content of its own —
            // if the boosted kind has no card here, the row never renders
            // (a kind-6 payload is the original event's JSON; raw text
            // would leak it).
            if u16::from(note.kind) == 6 && content::repost_inner_cached(&note).is_none() {
                continue;
            }
            // Notes (#129): a repost shows the original post, so only
            // reposted notes belong (Android's NOTES_ONLY).
            if self.feed_type() == Some(FeedType::Notes)
                && u16::from(note.kind) == 6
                && content::repost_inner_cached(&note).is_none_or(|i| i.kind != Kind::TextNote)
            {
                continue;
            }
            if self.note_ids.contains(&note.id) {
                continue;
            }
            // Editable posts (#104): one row per address, newest version.
            let replaces = match self.versions.admit(&note) {
                satori_core::edits::Admit::Stale => continue,
                satori_core::edits::Admit::Replaces(old) => Some(old),
                satori_core::edits::Admit::Fresh => None,
            };
            self.note_version(&note);
            self.want_newest_inner(&note, cx);
            self.want_images(&note, cx);
            quotes::want_quotes(self, &note, cx);
            if let Some(poll) = poll_in(&note) {
                self.want_poll(&poll, cx);
                polls.push(poll);
            }
            if u16::from(note.kind) == 9041 {
                self.want_goal(&note, cx);
            }
            mention_candidates.push(note.pubkey);
            mention_candidates.extend(content::mention_pks_cached(&note));
            self.note_ids.insert(note.id);
            if let Some(old) = replaces
                && let Some(ix) = self.notes.iter().position(|n| n.id == old)
            {
                self.replace_row(ix, note);
                replaced.push(self.notes[ix].id);
            } else {
                self.notes.push(note);
            }
        }
        let slots = &self.slot_ts;
        self.notes
            .sort_by_key(|n| std::cmp::Reverse(slots.get(&n.id).copied().unwrap_or(n.created_at)));
        // A replaced row may change height; the list's count is unchanged
        // and the reader's anchor stays on its row.
        for id in &replaced {
            if let Some(ix) = self.notes.iter().position(|n| n.id == *id) {
                self.list.remeasure_items(ix..ix + 1);
            }
        }
        if !polls.is_empty() {
            let rx = self.core.own_ballots(polls);
            self.pump(rx, cx);
        }
        // Ask core for any authors we still can't name — the note's author
        // plus mentioned pubkeys, so a mention renders @name instead of
        // @npub1… (TODO(port): content.ts mentionPubkeys — hydrate before
        // render).
        let missing: Vec<PublicKey> = {
            let mut seen = HashSet::new();
            mention_candidates
                .into_iter()
                .filter(|pk| !self.profiles.contains_key(pk) && seen.insert(*pk))
                .collect()
        };
        if !missing.is_empty() {
            let rx = self.core.ensure_profiles(missing);
            self.pump(rx, cx);
        }
        // Fresh data: pin the visible window's media (the reader may be
        // idle-staring at it for minutes; the grace window cannot cover
        // an idle pane — only renders touch).
        self.pin_window(cx);
        replaced
    }

    /// Put `note`, a newer version of the post at row `ix`, in that row
    /// (#104). The row keeps its place in the order, and the old
    /// version's per-id data goes with it.
    fn replace_row(&mut self, ix: usize, note: Event) {
        let old = std::mem::replace(&mut self.notes[ix], note);
        let slot = self.slot_ts.remove(&old.id).unwrap_or(old.created_at);
        self.slot_ts.insert(self.notes[ix].id, slot);
        self.note_ids.remove(&old.id);
        self.poll_tallies.remove(&old.id);
        self.poll_sel.remove(&old.id);
        self.goal_msat.remove(&old.id);
    }

    /// A version of an editable post arrived: if a repost here shows an
    /// older one, it shows this one now (#104).
    fn note_version(&mut self, ev: &Event) {
        let Some(addr) = satori_core::edits::address(ev) else {
            return;
        };
        let Some(held) = self.newer.get(&addr) else {
            return;
        };
        if !satori_core::edits::newer(ev, held) {
            return;
        }
        self.newer.insert(addr.clone(), Arc::new(ev.clone()));
        // The repost rows showing it may change height.
        for (ix, n) in self.notes.iter().enumerate() {
            if u16::from(n.kind) == 6
                && content::repost_inner_cached(n).is_some_and(|inner| {
                    satori_core::edits::address(&inner).as_ref() == Some(&addr)
                })
            {
                self.list.remeasure_items(ix..ix + 1);
            }
        }
        self.touch();
    }

    /// A repost of an editable post shows its newest version (#104): ask
    /// for it by address (the store first, so usually no relay trip).
    fn want_newest_inner(&mut self, note: &Event, cx: &mut Context<Self>) {
        const NEWER_CAP: usize = 512;
        if u16::from(note.kind) != 6 {
            return;
        }
        let Some(inner) = content::repost_inner_cached(note) else {
            return;
        };
        let Some(addr) = satori_core::edits::address(&inner) else {
            return;
        };
        if self.newer.contains_key(&addr) {
            return;
        }
        // The reposted version holds the slot until a newer one lands.
        self.newer.insert(addr.clone(), inner.clone());
        self.newer_order.push_back(addr);
        content::fifo_trim(&mut self.newer, &mut self.newer_order, NEWER_CAP);
        let d = inner
            .tags
            .identifier()
            .map(|d| d.to_string())
            .unwrap_or_default();
        let mut rx = self
            .core
            .event_by_address(u16::from(inner.kind), inner.pubkey, d);
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                if let FeedEvent::One(Some(found), _) = ev {
                    let _ = this.update(cx, |feed, cx| {
                        feed.note_version(&found);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Pin the visible window's media urls, release the previous
    /// window's. Called when the window moves (the list's scroll stream)
    /// and when data lands (absorb) — the two moments the on-screen set
    /// can change. The set is EVERYTHING the visible cards paint
    /// (card_media_urls: avatars, body pictures, repost inners) — an
    /// idle feed stops rendering, and only renders touch, so a missing
    /// avatar here was the timeline's disappearing-image report.
    fn pin_window(&mut self, cx: &mut Context<Self>) {
        let start = self.cursor.min(self.notes.len());
        // Before the first scroll event the end is still 0: pin the top
        // rows (the list reports the true range once the wheel moves).
        let end = self.last_visible_end.max(start + 8).min(self.notes.len());
        let mut urls: Vec<String> = Vec::new();
        for note in &self.notes[start..end] {
            urls.extend(card_media_urls(note, &self.profiles));
        }
        media::repin(cx.entity_id(), urls, cx);
    }

    /// The bubbles' comment counts (one batched round per page of notes).
    fn want_counts(&mut self, cx: &mut Context<Self>) {
        let mut targets: Vec<(EventId, satori_core::nip::comment::CommentTarget)> = Vec::new();
        for note in &self.notes {
            let id = note.id;
            if self.counts_asked.contains(&id) {
                continue;
            }
            self.counts_asked.insert(id);
            self.counts_order.push_back(id);
            // Mixed targets (#52): a parameterized picture/video hangs its
            // comment thread off the a-tag ADDRESS, a note off its id —
            // core counts each by its own grammar, keyed by note id.
            targets.push((
                note.id,
                satori_core::nip::comment::CommentTarget::for_event(note),
            ));
        }
        if targets.is_empty() {
            return;
        }
        self.trim_counts();
        let rx = self.core.comment_counts(targets);
        self.pump(rx, cx);
    }

    /// Collect the page's unresolved reply parents and ask core for them
    /// (store first, one by-id relay trip for the misses). Capped per ask.
    /// The parents cap (#31 latent): a long session's whisper maps used
    /// to grow for the process lifetime. Past the cap the OLDEST key
    /// (insertion order — the scroll origin's side) drops, asked-set
    /// included, so a re-scroll back re-asks and re-hydrates it. The
    /// order queue tracks ASKS (not just landings) — a miss would
    /// otherwise sit in `parents_asked` forever.
    fn trim_parents(&mut self) {
        content::fifo_trim(&mut self.parents, &mut self.parents_order, PARENTS_CAP);
        self.parents_asked.retain(|k| self.parents.contains_key(k));
    }

    /// The comment-count cap: `trim_parents`' discipline for the
    /// bubbles' maps.
    fn trim_counts(&mut self) {
        content::fifo_trim(&mut self.counts, &mut self.counts_order, COUNTS_CAP);
        self.counts_asked.retain(|k| self.counts.contains_key(k));
    }

    fn want_parents(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<String> = Vec::new();
        for note in &self.notes {
            if let Some((id, _relays)) = nip10::reply_parent(note) {
                if self.parents.contains_key(&id) || self.parents_asked.contains(&id) {
                    continue;
                }
                self.parents_asked.insert(id.clone());
                self.parents_order.push_back(id.clone());
                ids.push(id);
                if ids.len() >= 60 {
                    break;
                }
            }
        }
        if ids.is_empty() {
            return;
        }
        self.trim_parents();
        let rx = self.core.load_parents(ids);
        let mut rx = rx;
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let live = this
                    .update(cx, |f, cx| {
                        f.on_event(ev, cx);
                        true // keep draining until the channel closes
                    })
                    .unwrap_or(false);
                if !live {
                    break;
                }
            }
        })
        .detach();
    }

    fn absorb_profiles(&mut self, profiles: Vec<Profile>, cx: &mut Context<Self>) {
        for p in profiles {
            self.want_avatar(&p, cx);
            self.profiles.insert(p.pubkey, p);
        }
        // A landing can change a visible row's avatar URL (the picture
        // arrived after the note): re-pin so the new URL rides the
        // pinned set, not just this render's fetch.
        self.pin_window(cx);
    }

    /// Queue core fetches for every media URL we haven't got yet. Results
    /// land in the shared media cache (media.rs) — a `cx.notify()` re-render
    /// picks them up via the snapshot. The og: keys are NOT queued here:
    /// this sweep runs at note ARRIVAL (absorb) — previewing every link a
    /// relay pushes at us before the reader ever scrolls to it turned the
    /// facade rule's worst case up (third-party contacts keyed to what
    /// relays send, not what the user sees). The visible list factory
    /// requests the og: key when the row actually renders — the same
    /// discipline every avatar and picture rides (audit system-usage #1).
    fn want_images(&mut self, note: &Event, cx: &mut Context<Self>) {
        for url in content::media_urls_cached(note).iter().cloned() {
            if url.starts_with("og:") {
                continue;
            }
            media::fetch(&self.core, url, cx.entity_id(), cx);
        }
    }

    /// Tallies for a poll card (cards.rs poll_card): core drains the kind
    /// 1018 votes; the id rides the pump closure (PollVotes carries none).
    fn want_poll(&mut self, poll: &Event, cx: &mut Context<Self>) {
        // Reserve so re-renders don't re-request while loading.
        if let std::collections::hash_map::Entry::Vacant(slot) = self.poll_tallies.entry(poll.id) {
            slot.insert(vec![]);
            self.load_tally(poll, cx);
        }
    }

    fn load_tally(&mut self, poll: &Event, cx: &mut Context<Self>) {
        let id = poll.id;
        let mut rx = self.core.poll_votes(poll);
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| match ev {
                    FeedEvent::PollVotes(t) => {
                        // Gone if the poll was trimmed while this loaded.
                        if let Some(slot) = this.poll_tallies.get_mut(&id) {
                            *slot = t;
                        }
                        this.touch();
                        cx.notify();
                    }
                    // Our own vote turned up among them.
                    ev @ FeedEvent::OwnBallots(_) => this.on_event(ev, cx),
                    _ => {}
                });
            }
        })
        .detach();
    }

    /// A vote went out from some page: show it here if the poll is here.
    fn on_voted(&mut self, id: EventId, cx: &mut Context<Self>) {
        if let Some(poll) = self.notes.iter().filter_map(poll_in).find(|p| p.id == id) {
            self.load_tally(&poll, cx);
            let rx = self.core.own_ballots(vec![poll]);
            self.pump(rx, cx);
        }
    }

    /// Progress for a goal card (cards.rs goal_card): core sums the zap
    /// receipts naming the goal; the id rides the pump closure (GoalMsat
    /// carries the id, but re-requests stay reserved like want_poll).
    fn want_goal(&mut self, note: &Event, cx: &mut Context<Self>) {
        if self.goal_msat.contains_key(&note.id) {
            return;
        }
        // Reserve so re-renders don't re-request while loading.
        self.goal_msat.insert(note.id, 0);
        let mut rx = self.core.goal_progress(note);
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                if let FeedEvent::GoalMsat(gid, msat) = ev {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(slot) = this.goal_msat.get_mut(&gid) {
                            *slot = msat;
                        }
                        this.touch();
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Ballot selection (cards.rs poll_card): replace for single-choice,
    /// toggle for multiple.
    pub(crate) fn toggle_poll_sel(
        &mut self,
        ev: &Event,
        opt: String,
        multiple: bool,
        cx: &mut Context<Self>,
    ) {
        self.touch();
        let sel = self.poll_sel.entry(ev.id).or_default();
        if sel.contains(&opt) {
            sel.retain(|o| *o != opt);
        } else if multiple {
            sel.push(opt);
        } else {
            *sel = vec![opt];
        }
        cx.notify();
    }

    /// Cast the ballot: publish the vote (kind 1018), mark voted on commit,
    /// re-drain the tallies.
    pub(crate) fn cast_vote(&mut self, ev: &Event, cx: &mut Context<Self>) {
        let Some(opts) = self.poll_sel.get(&ev.id).cloned() else {
            return;
        };
        if opts.is_empty() {
            return;
        }
        let id = ev.id;
        let mut rx = self.core.poll_vote(ev, opts);
        cx.spawn(async move |this, cx| {
            while let Some(pv) = rx.recv().await {
                if let PublishEvent::Committed { .. } = pv {
                    let _ = this.update(cx, |this, cx| {
                        this.voted.insert(id);
                        this.touch();
                        // The tally follows on Live::Voted.
                        cx.notify();
                    });
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// RSVP to a calendar event (NIP-52 kind 31925) — engaged on commit.
    pub(crate) fn send_rsvp(&mut self, ev: &Event, status: &'static str, cx: &mut Context<Self>) {
        let id = ev.id;
        let mut rx = self.core.rsvp(ev, status);
        cx.spawn(async move |this, cx| {
            while let Some(pv) = rx.recv().await {
                if let PublishEvent::Committed { .. } = pv {
                    let _ = this.update(cx, |this, cx| {
                        this.rsvped.insert(id, status.into());
                        this.touch();
                        cx.notify();
                    });
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Queue the profile picture fetch (core's guarded, disk-cached path).
    fn want_avatar(&mut self, profile: &Profile, cx: &mut Context<Self>) {
        let url = profile.picture.clone();
        if url.is_empty() {
            return;
        }
        media::remember_author(&url, profile.pubkey);
        media::fetch(&self.core, url, cx.entity_id(), cx);
    }

    /// WS2 (viewport.rs): the settled viewport pulse. The scroll stream
    /// calls this on every wheel tick and every landing; only the LAST
    /// pulse inside the settle window reaches core (the generation guard
    /// drops superseded timers) — fast scrolling coalesces into one
    /// `set_viewport`, no subscription churn (D24).
    fn viewport_pulse(&mut self, cx: &mut Context<Self>) {
        self.viewport_gen += 1;
        let pulse_id = self.viewport_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(
                    satori_core::viewport::SETTLE_MS,
                ))
                .await;
            let _ = this.update(cx, |feed, cx| {
                if feed.viewport_gen != pulse_id {
                    return; // a newer scroll superseded this pulse
                }
                feed.push_viewport(cx);
            });
        })
        .detach();
    }

    /// The settled window → core: the visible range (+ buffer, capped)
    /// becomes the live engagement id set. The per-paint/store loads stay
    /// as the fallback for distant rows — this only ADDS liveness.
    fn push_viewport(&mut self, _cx: &mut Context<Self>) {
        if self.notes.is_empty() {
            self.core.set_viewport(Vec::new());
            return;
        }
        let end = self.last_visible_end.max(self.cursor);
        let (start, stop) = satori_core::viewport::window(
            self.notes.len(),
            self.cursor,
            end,
            satori_core::viewport::VIEWPORT_BUFFER,
            satori_core::viewport::MAX_LIVE_IDS,
        );
        let ids = satori_core::viewport::ids_in_window(&self.notes, start, stop);
        self.core.set_viewport(ids);
    }

    /// A viewport engagement event landed in the store (WS2): re-seed the
    /// own-engagement mirrors (they are the glyphs' render state) and
    /// repaint. The same snapshot invalidation every data change rides —
    /// no new rendering path.
    fn on_engagement(&mut self, cx: &mut Context<Self>) {
        engagement::reseed(self);
        cx.notify();
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // WS2 (viewport.rs): the pane is gone — its viewport ids go with
        // it. The manager's task plans a Drop and closes the subscription;
        // nothing keeps a REQ alive for a feed nobody renders.
        self.core.set_viewport(Vec::new());
    }
}

/// The row's toggles land here (actions.rs): Feed's optimistic mirrors ARE
/// the implementation the timeline has always had — the trait just names
/// it. The behavior itself lives in engagement.rs (the extracted engine);
/// Feed's Host impl carries its two deltas: touch() invalidation and the
/// Bookmarks row-drop.
impl engagement::Host for Feed {
    fn engagement(&mut self) -> &mut engagement::Engagement {
        &mut self.engagement
    }
    fn core(&self) -> &Arc<Core> {
        &self.core
    }
    fn whisper(&mut self, msg: String) {
        self.status = msg;
    }
    fn touched(&mut self) {
        self.touch();
    }
    fn unbookmark_committed(&mut self, ev_id: EventId, cx: &mut Context<Self>) {
        if matches!(self.mode, FeedMode::Bookmarks) {
            self.notes.retain(|n| n.id != ev_id);
            self.note_ids.remove(&ev_id);
            self.list.reset(self.list_len());
            self.touch();
            cx.notify();
        }
    }
}

// The quote engine rides the default no-op `touched`: a quote landing
// must not churn the feed list (the old pump_quote's routing comment).
impl quotes::Host for Feed {
    fn quotes(&mut self) -> &mut content::Quotes {
        &mut self.quotes
    }
    fn core(&self) -> &Arc<Core> {
        &self.core
    }
    fn profiles(&self) -> &HashMap<PublicKey, Profile> {
        &self.profiles
    }
}

impl actions::ActionHost for Feed {
    fn toggle_reaction(&mut self, ev: &Event, content: &str, cx: &mut Context<Self>) {
        engagement::toggle_reaction(self, ev, content, cx)
    }
    fn toggle_repost(&mut self, ev: &Event, cx: &mut Context<Self>) {
        engagement::toggle_repost(self, ev, cx)
    }
    fn toggle_bookmark(&mut self, ev: &Event, cx: &mut Context<Self>) {
        engagement::toggle_bookmark(self, ev, cx)
    }
    fn zap_tap(&mut self, ev: &Event, cx: &mut Context<Self>) {
        engagement::zap_tap(self, ev, cx)
    }
}

/// The chip's label — the count, capped at 99+ (a four-digit count would
/// set the chip's width, and nobody reads the tail of a stampede). What
/// the click does is the tooltip's job, not the label's.
fn new_notes_label(n: usize) -> String {
    if n == 1 {
        "1 new post".to_string()
    } else if n > 99 {
        "99+ new posts".to_string()
    } else {
        format!("{n} new posts")
    }
}

/// The poll a row shows: its own, or the one it reposts.
fn poll_in(note: &Event) -> Option<Event> {
    match u16::from(note.kind) {
        1068 => Some(note.clone()),
        6 | 16 => content::repost_inner_cached(note)
            .filter(|inner| u16::from(inner.kind) == 1068)
            .map(|inner| (*inner).clone()),
        _ => None,
    }
}

/// Where a row's click opens (both open sites — the note row and the
/// repost's inner card — route through this). Articles open the reader;
/// parameterized media (NIP-68/71 with a d tag) threads by ADDRESS
/// (`CommentTarget::for_event`'s rule — the a-tag coordinate survives
/// edits, and the comment thread hangs off it); everything else threads
/// at the conversation's ROOT when the note is a reply (the reference
/// never links the parent).
fn thread_nav(ev: &Event) -> Nav {
    let kind = u16::from(ev.kind);
    if kind == 30023 {
        return Nav::OpenArticle(ev.clone());
    }
    // for_event's Address arm also covers every other addressable kind,
    // but those anchored fine by id before this door existed — only the
    // parameterized media switch (their threads are unreachable by id).
    if matches!(kind, 20..=22)
        && let satori_core::nip::comment::CommentTarget::Address { kind, author, d } =
            satori_core::nip::comment::CommentTarget::for_event(ev)
    {
        return Nav::OpenThreadAddr(kind, author, d);
    }
    // Thread option B (Nov 27 2026): a reply opens FOCUSED on itself,
    // its parent chain above it (the thread pane walks it), not at a
    // root guessed from tags that clients often leave out.
    Nav::OpenThread(ev.id)
}

// The card takes the full render-time snapshot — one struct would hide the
// shape, and GPUI's no-entity-reads-during-render rule makes them explicit.
#[allow(clippy::too_many_arguments)]
fn note_card(
    idx: usize,
    ev: &Event,
    profiles: &HashMap<PublicKey, Profile>,
    parents: &HashMap<String, ParentNote>,
    eng: &engagement::Engagement,
    reduced_motion: bool,
    media: &media::Snapshot,
    quotes: &content::Quotes,
    cards: &cards::CardState,
    // The display timestamp under the current timefmt mode (the item
    // closure computes it — this fn has no cx to read the mode with).
    time: String,
    // The row's comment count (the bubble), from the Feed's counts map.
    replies: usize,
    handle: Entity<Feed>,
) -> impl IntoElement {
    // TODO(port): note_card.rs layout — P0 minimal card; name fallback chain
    // matches Profile::display (render/util.ts style).
    // One owned Arc up front: the eight action closures below each need the
    // event, and cloning the whole Event per closure was eight deep copies
    // of every visible row, every frame — Arc bumps now. (The list hands
    // out &Event; the single clone here is the row's only deep copy.)
    let ev = std::sync::Arc::new(ev.clone());
    let id = ev.id;
    let key = ev.pubkey;
    let profile = profiles.get(&key);
    let name = content::display_name(profile, &key);
    let picture = profile.map(|p| p.picture.clone()).unwrap_or_default();
    let engaged = eng.liked.contains(&id);
    let saved = eng.bookmarked.contains(&id);
    let shared = eng.reposted.contains(&id);
    let zapped = eng.zapped.contains(&id);
    let zapping = eng.zap_pending.contains(&id);
    let ev_for_open = ev.clone();
    let handle_open = handle.clone();

    // No card box: posts sit directly on the washi, separated by whitespace
    // alone (sumi-e — the empty space carries the composition).
    // §2.1 anatomy: py S4 (12px/side, not 16), and the head→body gap (S2,
    // 4px) is TIGHTER than body→actions (S3, 8px) — hierarchy via one
    // exception here, not per-call nudges.
    super::post_menu::on_right_click(div(), &ev, handle.clone())
        .group(super::post_menu::group(&format!("note-{idx}")))
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .px_4()
        .py(px(theme::S4))
        .child(content::actor_header(
            None,
            media,
            &picture,
            name,
            profile.map(|p| p.nip05.as_str()).unwrap_or(""),
            None,
            time,
            format!("note-{idx}"),
            Some(ev.pubkey),
            Some(&ev),
            handle.clone(),
        ))
        // The reply context (nip10.ts replyContext, option B): the parent's
        // author + a snippet, fetched by id once and cached in the feed.
        // A whisper, not a box — one muted line with the elbow glyph; click
        // opens the parent's thread (the thread pane anchors by id, so this
        // works even before the parent resolves).
        .children(reply_whisper(idx, &ev, parents, profiles, &handle))
        .child(
            // Clicking the note body opens its thread (nav via the shell).
            div()
                .id(SharedString::from(format!("open-{idx}")))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let ev = ev_for_open.clone();
                    handle_open.update(cx, |_feed, cx| {
                        // The row's door (thread_nav): reader for articles,
                        // address-thread for parameterized media, root
                        // thread otherwise.
                        cx.emit(thread_nav(&ev));
                    });
                })
                .child(cards::row_body(
                    &ev,
                    &content::Body {
                        media,
                        quotes,
                        profiles,
                        emoji: content::body_parse(&ev).emoji.clone(),
                    },
                    &handle,
                    cards,
                )),
        )
        .child(actions::action_row(
            &id.to_hex(),
            &ev,
            actions::ActionState {
                liked: engaged,
                reposted: shared,
                bookmarked: saved,
                zapped,
                zapping,
                wallet_ready: eng.wallet_ready,
                mine: eng.mine(&id),
                replies,
                reduced_motion,
            },
            handle,
        ))
}

impl Render for Feed {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = cx.entity();
        // #97: a note just collapsed with its start off-screen.
        let notes = &self.notes;
        super::long_note::back_to_start(handle.entity_id(), &self.list, |id| {
            notes.iter().position(|n| {
                n.id == id
                    || (u16::from(n.kind) == 6
                        && content::repost_inner_cached(n).is_some_and(|inner| inner.id == id))
            })
        });
        // The band's line: a whisper when there is one, else (D115) the
        // overdue-first-load admission. The connecting state itself is
        // the placeholder rows below, never words.
        let status = if self.status.is_empty() && self.first_load_slow {
            "Still reaching your relays…".to_string()
        } else {
            self.status.clone()
        };
        let first_load = self.first_load;
        let (loading, unanswered) = (self.gap_loading, self.gap_unanswered);
        let gap_state = move |gap: Span| match loading {
            Some(l) if l.0 <= gap.1 && gap.0 <= l.1 => GapState::Loading,
            None if unanswered.is_some_and(|u| u.1 == gap.1) => GapState::Unanswered,
            _ => GapState::Idle,
        };
        // Rebuild the render snapshot only when the DATA changed (any
        // mutation sets snap_dirty). Media is NOT in the snapshot: render
        // takes the memoized cache snapshot fresh each frame (same epoch =
        // refcount bump), so a landed image repaints its card without
        // deep-copying a thousand events.
        // The pending bolt's breathing honors the desktop's motion pref
        // (desktop.rs: the portal's prefers-reduced-motion).
        let reduced_motion = crate::desktop::Desktop::get(cx).reduced_motion;
        if self.snap.is_none() {
            self.snap_dirty = SnapDirty::ALL;
        }
        let d = std::mem::take(&mut self.snap_dirty);
        if d.any() {
            use std::sync::Arc;
            let prev = self.snap.take();
            let keep = |dirty: bool| if dirty { None } else { prev.as_ref() };
            self.snap = Some(FeedSnap {
                notes: keep(d.notes)
                    .map(|p| p.notes.clone())
                    .unwrap_or_else(|| Arc::new(self.notes.clone())),
                profiles: keep(d.profiles)
                    .map(|p| p.profiles.clone())
                    .unwrap_or_else(|| Arc::new(self.profiles.clone())),
                parents: keep(d.parents)
                    .map(|p| p.parents.clone())
                    .unwrap_or_else(|| Arc::new(self.parents.clone())),
                counts: keep(d.counts)
                    .map(|p| p.counts.clone())
                    .unwrap_or_else(|| Arc::new(self.counts.clone())),
                engagement: keep(d.rest)
                    .map(|p| p.engagement.clone())
                    .unwrap_or_else(|| Arc::new(self.engagement.clone())),
                quotes: keep(d.rest)
                    .map(|p| p.quotes.clone())
                    .unwrap_or_else(|| Arc::new(self.quotes.clone())),
                cards: keep(d.rest).map(|p| p.cards.clone()).unwrap_or_else(|| {
                    Arc::new(cards::CardState {
                        poll_tallies: self.poll_tallies.clone(),
                        poll_sel: self.poll_sel.clone(),
                        voted: self.voted.clone(),
                        rsvped: self.rsvped.clone(),
                        revealed: self.revealed.clone(),
                        goal_msat: self.goal_msat.clone(),
                        newer: self.newer.clone(),
                    })
                }),
            });
        }
        // The round back-to-top button (#101, D161), on every feed.
        let show_top_pill = self.back_to_top.observe(&self.list);
        // Scrolling to the top shows the new posts and clears the count
        // (#94). Only the reader's own scroll: sitting at the top while
        // posts arrive keeps them behind the pill (D164).
        // Asking for the top (the round button, Home, a column header)
        // counts as getting there too, or the pill would keep counting
        // posts already on screen.
        let wheeled = std::mem::take(&mut self.wheeled);
        if (wheeled || self.revealing()) && self.at_top() {
            self.new_above = 0;
            if self.held_restart.is_some() {
                cx.defer_in(_window, |feed, _, cx| feed.show_newest(cx));
            }
        }
        if self.new_above == 0 {
            self.pill_menu = false;
        }
        let show_new_pill = self.new_above > 0 && !new_posts_hidden();
        let (new_above, pill_menu, new_handle) = (self.new_above, self.pill_menu, handle.clone());
        let media = media::Snapshot::new(cx);
        let snap = self.snap.as_ref().unwrap();
        let empty = snap.notes.is_empty();
        let top_handle = handle.clone();

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            // (The 16px top band lives in the shell's content column —
            // every page wears the same padding.)
            .bg(rgb(theme::washi()))
            .text_color(rgb(theme::ink()))
            .font_family(theme::sans())
            .flex()
            .flex_col()
            // Relay status line — the shell header carries the title now, so
            // this only speaks when there's something to say (loading; the
            // errors have their own strip below, §4.3).
            .when(!status.is_empty(), {
                let status = status.clone();
                move |d| {
                    d.child(
                        div()
                            .px_4()
                            .py_2()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::muted()))
                            .border_b_1()
                            .border_color(rgb(theme::hairline()))
                            .child(status),
                    )
                }
            })
            // The kinded error strip (§4.3): dismissible, retryable.
            .when_some(self.error.clone(), |d, err| {
                let retry = handle.clone();
                let dismiss = handle.clone();
                d.child(states::error_strip(
                    &err,
                    // Retry: re-ask, per mode (retry_load).
                    move |_, _, cx| {
                        retry.update(cx, |feed, cx| feed.retry_load(cx));
                    },
                    // Dismiss: quiet, no reload.
                    move |_, _, cx| {
                        dismiss.update(cx, |feed, cx| {
                            feed.error = None;
                            cx.notify();
                        });
                    },
                ))
            })
            .child(
                // The centered timeline column (the web app's reading width).
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .justify_center()
                    .child(if empty {
                        // §4.1: "the relays are still answering" was wrong for
                        // a persistently empty feed — it never resolves. Split:
                        // first load pending → the loading line; loaded, zero
                        // events → the honest quiet.
                        // D115: before the first page, placeholder rows (the
                        // band above carries any words, once); after it, an
                        // empty column is the honest quiet.
                        if first_load {
                            states::skeleton_rows(4)
                        } else if let Some(gap) = self.gaps.last() {
                            // Nobody answered, so this isn't "quiet".
                            div()
                                .w_full()
                                .child(gap_row(*gap, gap_state(*gap), handle.clone()))
                                .into_any_element()
                        } else {
                            states::empty(
                                "Quiet here.",
                                Some("The relays remember nothing from this view."),
                            )
                        }
                    } else {
                        // GPUI rule (D13): an entity can't be read while it renders,
                        // so snapshot the data into the item closure; only the click
                        // handlers touch the entity, later, legally. Arc clones.
                        let notes = snap.notes.clone();
                        let pinned = self.pinned.clone();
                        let profiles = snap.profiles.clone();
                        let parents = snap.parents.clone();
                        let counts = snap.counts.clone();
                        let eng = snap.engagement.clone();
                        let quotes = snap.quotes.clone();
                        let cards = snap.cards.clone();
                        let media = media.clone();
                        let paging = self.paging;
                        let has_more = self.has_more;
                        let times: Vec<u64> = match self.gaps.is_empty() {
                            true => Vec::new(),
                            false => {
                                let ts = |n| self.order_ts(n).as_secs();
                                self.notes.iter().map(ts).collect()
                            }
                        };
                        let gaps: HashMap<usize, (Span, GapState)> = gap_rows(&times, &self.gaps)
                            .into_iter()
                            .map(|(ix, gap)| (ix, (gap, gap_state(gap))))
                            .collect();
                        let core = self.core.clone();
                        list(self.list.clone(), move |idx, _w, cx| {
                            // Re-request what this VISIBLE card paints but
                            // the cache dropped — eviction is the RAM
                            // budget working, and this is what brings an
                            // evicted avatar back the moment its card
                            // scrolls into view. Ready/not-media are silent
                            // no-ops; only a landing notifies, so this
                            // can't loop a render.
                            if let Some(ev) = notes.get(idx) {
                                for url in card_media_urls(ev, &profiles) {
                                    media::fetch(&core, url, handle.entity_id(), cx);
                                }
                            }
                            let row = match notes.get(idx) {
                                Some(ev) if u16::from(ev.kind) == 6 => {
                                    // The stamp reads the current mode +
                                    // blocktime cache per frame; ensure
                                    // refines Block mode from the bridge.
                                    let secs = ev.created_at.as_secs();
                                    let time = crate::timefmt::stamp(secs, cx);
                                    crate::timefmt::ensure(secs, cx);
                                    repost_card(
                                        ev,
                                        &profiles,
                                        &eng,
                                        &counts,
                                        reduced_motion,
                                        &media,
                                        &quotes,
                                        &cards,
                                        time,
                                        handle.clone(),
                                    )
                                    .into_any_element()
                                }
                                Some(ev) => {
                                    let secs = ev.created_at.as_secs();
                                    let time = crate::timefmt::stamp(secs, cx);
                                    crate::timefmt::ensure(secs, cx);
                                    let eng = eng.clone();
                                    let replies = counts.get(&ev.id).copied().unwrap_or(0);
                                    note_card(
                                        idx,
                                        ev,
                                        &profiles,
                                        &parents,
                                        &eng,
                                        reduced_motion,
                                        &media,
                                        &quotes,
                                        &cards,
                                        time,
                                        replies,
                                        handle.clone(),
                                    )
                                    .into_any_element()
                                }
                                // Something is missing below: not caught up.
                                None if gaps.contains_key(&idx) && !paging => {
                                    div().into_any_element()
                                }
                                None => end_cap(paging, has_more).into_any_element(),
                            };
                            let row = match gaps.get(&idx) {
                                Some((gap, state)) => div()
                                    .w_full()
                                    .child(gap_row(*gap, *state, handle.clone()))
                                    .child(row)
                                    .into_any_element(),
                                None => row,
                            };
                            if idx != 0 || pinned.is_empty() {
                                return row;
                            }
                            // A profile's pinned posts (D146) ride above row 0.
                            let mut block = div().w_full().flex().flex_col().child(
                                div()
                                    .px_4()
                                    .pt_3()
                                    .text_size(px(theme::T_SMALL))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme::muted()))
                                    .child("Pinned"),
                            );
                            for (i, ev) in pinned.iter().enumerate() {
                                for url in card_media_urls(ev, &profiles) {
                                    media::fetch(&core, url, handle.entity_id(), cx);
                                }
                                let secs = ev.created_at.as_secs();
                                let time = crate::timefmt::stamp(secs, cx);
                                crate::timefmt::ensure(secs, cx);
                                block = block.child(note_card(
                                    PINNED_IDX + i,
                                    ev,
                                    &profiles,
                                    &parents,
                                    &eng,
                                    reduced_motion,
                                    &media,
                                    &quotes,
                                    &cards,
                                    time,
                                    counts.get(&ev.id).copied().unwrap_or(0),
                                    handle.clone(),
                                ));
                            }
                            block
                                .child(
                                    div()
                                        .mx_4()
                                        .border_b_1()
                                        .border_color(rgb(theme::hairline())),
                                )
                                .child(row)
                                .into_any_element()
                        })
                        // list() has no intrinsic height — it must be told to fill
                        // its container or it lays out at 0px and paints nothing.
                        .w_full()
                        .max_w(px(content::COL_W))
                        .h_full()
                        .into_any_element()
                    }),
            )
            .when(show_top_pill, |d| {
                d.child(super::back_to_top::button("feed-top", move |_, cx| {
                    top_handle.update(cx, |feed, cx| {
                        feed.scroll_top();
                        cx.notify();
                    });
                }))
            })
            // The new posts pill (#94): top center while new posts wait
            // above the reader, as on Android.
            .when(show_new_pill, |d| {
                d.child(new_posts_pill(new_above, pill_menu, new_handle))
            })
    }
}

/// The new posts pill and its right-click menu (#94). Clicking jumps to
/// the newest post; the menu hides the pill until restart or for good.
fn new_posts_pill(n: usize, menu: bool, handle: Entity<Feed>) -> impl IntoElement {
    let click = handle.clone();
    let right = handle.clone();
    let close = handle.clone();
    let item = |id: &'static str, label: &'static str, forever: bool, handle: Entity<Feed>| {
        div()
            .id(id)
            .a11y_button(label)
            .cursor_pointer()
            .px_3()
            .py_1p5()
            .rounded(px(theme::R_INPUT))
            .text_size(px(theme::T_UI))
            .text_color(rgb(theme::ink()))
            .hover(|s| s.bg(theme::hover_wash()))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                hide_new_posts(forever);
                handle.update(cx, |feed, cx| {
                    feed.pill_menu = false;
                    cx.notify();
                });
                cx.refresh_windows();
            })
            .child(label)
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .id("new-posts-pill")
                .a11y_button(new_notes_label(n))
                // A filled chip floating clear of the feed header: drawn
                // in the page's own washi it read as a tag stuck on the
                // post under it (owner report).
                .mt_3()
                .cursor_pointer()
                .flex_none()
                .px_4()
                .py_1p5()
                .rounded_full()
                .bg(rgb(theme::vermilion()))
                .shadow_md()
                .text_size(px(theme::T_UI))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme::washi()))
                .hover(|s| s.opacity(0.88))
                .tooltip(super::shell::tip("Show new posts · right-click to hide"))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    click.update(cx, |feed, cx| {
                        feed.show_newest(cx);
                        // The relays may know posts the live subscription
                        // missed: ask them too, as the old pill did.
                        let rx = feed.core.refresh(feed.mode.kinds(), feed.refresh_anchor());
                        feed.pump_refresh(rx, cx);
                    });
                })
                .on_mouse_down(gpui::MouseButton::Right, move |_, _, cx| {
                    cx.stop_propagation();
                    right.update(cx, |feed, cx| {
                        feed.pill_menu = !feed.pill_menu;
                        cx.notify();
                    });
                })
                .child(format!("↑ {}", new_notes_label(n))),
        )
        .when(menu, |d| {
            // The repost menu's card (actions.rs); a click anywhere else
            // closes it.
            d.child(
                div()
                    .id("new-posts-menu")
                    .occlude()
                    .mt_1()
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .rounded(px(theme::R_INPUT))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::washi()))
                    .shadow_md()
                    .on_mouse_down_out(move |_, _, cx| {
                        close.update(cx, |feed, cx| {
                            feed.pill_menu = false;
                            cx.notify();
                        });
                    })
                    .child(item(
                        "new-posts-hide-session",
                        "Hide until restart",
                        false,
                        handle.clone(),
                    ))
                    .child(item("new-posts-hide-forever", "Hide forever", true, handle)),
            )
        })
}

/// "Hide until restart": every timeline's pill, for this run of Satori.
static NEW_POSTS_HIDDEN_NOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether the new posts pill is hidden (#94): until restart, or for good
/// (Settings, Feed brings it back).
pub(crate) fn new_posts_hidden() -> bool {
    NEW_POSTS_HIDDEN_NOW.load(std::sync::atomic::Ordering::Relaxed)
        || crate::prefs::get_bool_or("new_posts_button_hidden", false)
}

/// Hide the pill until restart, or for good.
fn hide_new_posts(forever: bool) {
    NEW_POSTS_HIDDEN_NOW.store(true, std::sync::atomic::Ordering::Relaxed);
    if forever {
        crate::prefs::set_bool("new_posts_button_hidden", true);
    }
}

/// Settings, Feed: show or hide the pill for good. Showing it also undoes
/// "Hide until restart".
pub(crate) fn set_new_posts_hidden(hidden: bool) {
    NEW_POSTS_HIDDEN_NOW.store(hidden, std::sync::atomic::Ordering::Relaxed);
    crate::prefs::set_bool("new_posts_button_hidden", hidden);
}

/// Every media URL one card paints: the author's avatar, the body's
/// pictures, and for a repost both the booster's line and the boosted
/// card (which paints ITS author too). The lazy list renders only the
/// visible window, so this doubles as the visible re-request set —
/// evicted entries come back exactly when their card is seen.
fn card_media_urls(ev: &Event, profiles: &HashMap<PublicKey, Profile>) -> Vec<String> {
    fn one(note: &Event, profiles: &HashMap<PublicKey, Profile>, urls: &mut Vec<String>) {
        if let Some(p) = profiles.get(&note.pubkey) {
            media::remember_author(&p.picture, p.pubkey);
            urls.push(p.picture.clone());
        }
        urls.extend(content::media_urls_cached(note).iter().cloned());
        // The landed og:image rides the sweep: the card paints it, so an
        // eviction must come back (and pin) like every other picture.
        urls.extend(content::og_image_urls(note));
    }
    let mut urls: Vec<String> = Vec::new();
    if u16::from(ev.kind) == 6 {
        one(ev, profiles, &mut urls);
        if let Some(inner) = content::repost_inner_cached(ev) {
            one(&inner, profiles, &mut urls);
        }
    } else {
        one(ev, profiles, &mut urls);
    }
    urls
}

/// A repost row (NIP-18 kind 6): the reposter in the header slot, the
/// boosted note's card as the body, and the BOOSTED note's action row
/// beneath it — a repost is a delivery envelope, not a different kind
/// of content; its engagement belongs to the note inside (user report:
/// the envelope-only row read as a broken card). Clicking the body
/// opens the note (thread, or reader for articles).
#[allow(clippy::too_many_arguments)]
fn repost_card(
    ev: &Event,
    profiles: &HashMap<PublicKey, Profile>,
    eng: &engagement::Engagement,
    counts: &HashMap<EventId, usize>,
    reduced_motion: bool,
    media: &media::Snapshot,
    quotes: &content::Quotes,
    cards: &cards::CardState,
    time: String,
    handle: Entity<Feed>,
) -> impl IntoElement {
    let key = ev.pubkey;
    let name = content::display_name(profiles.get(&key), &key);
    let picture = profiles
        .get(&key)
        .map(|p| p.picture.clone())
        .unwrap_or_default();
    // An edited post shows its newest version (#104).
    let inner = content::repost_inner_cached(ev).map(|inner| cards.newest_version(inner));
    let open = inner.clone();
    let open_handle = handle.clone();
    inner.map_or_else(
        || {
            // The absorb guard keeps these out of the list; a defensive
            // quiet line in case one slips through a race.
            div()
                .w_full()
                .px_4()
                .py_3()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(format!("{name} reposted"))
        },
        |note| {
            // The action row speaks for the BOOSTED note: mirrors, picker
            // and counts keyed by its id, the same keys the toggles write.
            // Arc bump — the deep-clone discipline note_card keeps.
            let inner_ev = note.clone();
            let inner_id = inner_ev.id;
            let engaged = eng.liked.contains(&inner_id);
            let saved = eng.bookmarked.contains(&inner_id);
            let shared = eng.reposted.contains(&inner_id);
            let zapped = eng.zapped.contains(&inner_id);
            let zapping = eng.zap_pending.contains(&inner_id);
            let replies = counts.get(&inner_id).copied().unwrap_or(0);
            super::post_menu::on_right_click(div(), &note, handle.clone())
                .group(super::post_menu::group(&format!("boost-{}", ev.id)))
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .py_4()
                .child(content::actor_header(
                    // The same glyph slot the notification rows wear: the
                    // boost announces itself before the words.
                    Some(icons::repost_icon(theme::muted()).into_any_element()),
                    media,
                    &picture,
                    name.clone(),
                    profiles.get(&key).map(|p| p.nip05.as_str()).unwrap_or(""),
                    Some(
                        div()
                            .text_size(px(theme::T_UI))
                            .text_color(rgb(theme::muted()))
                            .child("reposted")
                            .into_any_element(),
                    ),
                    time,
                    format!("boost-{}", ev.id),
                    None,
                    // The menu acts on the boosted note (the note on
                    // screen), not the kind-6 envelope.
                    Some(&note),
                    handle.clone(),
                ))
                .child(
                    div()
                        .id(SharedString::from(format!("repost-{}", ev.id)))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let note = open.clone().expect("inner held");
                            open_handle.update(cx, |_feed, cx| {
                                cx.emit(thread_nav(&note));
                            });
                        })
                        .child(cards::row_body(
                            &note,
                            &content::Body {
                                media,
                                quotes,
                                profiles,
                                emoji: content::body_parse(&note).emoji.clone(),
                            },
                            &handle,
                            cards,
                        )),
                )
                .child(actions::action_row(
                    &inner_id.to_hex(),
                    &inner_ev,
                    actions::ActionState {
                        liked: engaged,
                        reposted: shared,
                        bookmarked: saved,
                        zapped,
                        zapping,
                        wallet_ready: eng.wallet_ready,
                        mine: eng.mine(&inner_id),
                        replies,
                        reduced_motion,
                    },
                    handle,
                ))
        },
    )
}

/// The reply context (docs/design.md, Reply context): one muted line,
/// "Replying to Alice and 2 others", above the post's text. A click on the
/// name opens their profile; anywhere else on the line opens the parent.
/// None for non-replies (nip10: quotes and mentions don't count).
fn reply_whisper(
    idx: usize,
    ev: &Event,
    parents: &HashMap<String, ParentNote>,
    profiles: &HashMap<PublicKey, Profile>,
    handle: &Entity<Feed>,
) -> Option<gpui::AnyElement> {
    // Replies are a kind-1 concern; articles/highlights carry their own
    // context headers and comment parents are NIP-22 (not on this feed).
    if u16::from(ev.kind) != 1 {
        return None;
    }
    let (parent_id, _relays) = nip10::reply_parent(ev)?;
    let tagged: Vec<PublicKey> = ev.tags.public_keys().collect();
    let (to, others) = reply_audience(
        ev.pubkey,
        parents.get(&parent_id).map(|p| p.author),
        &tagged,
    );
    let to = to?;
    let name = content::display_name(profiles.get(&to), &to);
    let parent_for_open = parent_id.clone();
    let handle_parent = handle.clone();
    let handle_profile = handle.clone();
    let muted = |text: String| {
        div()
            .text_size(px(theme::T_SMALL))
            .text_color(rgb(theme::muted()))
            .child(text)
    };
    Some(
        div()
            // NOT "reply-{idx}": the action row's reply button owns that id
            // one sibling away, and two elements sharing an id path clobber
            // each other's interaction state.
            .id(SharedString::from(format!("parent-{idx}")))
            .a11y_button(format!("Replying to {name}, open the post"))
            .cursor_pointer()
            .pl(px(36.0)) // under the note's avatar column
            .flex()
            .items_center()
            .gap_1()
            .on_click(move |_, _, cx| {
                let id = parent_for_open.clone();
                handle_parent.update(cx, |_feed, cx| {
                    if let Ok(event_id) = EventId::from_hex(&id) {
                        cx.emit(Nav::OpenThread(event_id));
                    }
                });
            })
            .child(muted("Replying to".to_string()))
            .child(
                div()
                    .id(SharedString::from(format!("parent-who-{idx}")))
                    .a11y_button(format!("Open {name}'s profile"))
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::muted()))
                    .hover(|s| s.text_color(rgb(theme::ink())))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        handle_profile.update(cx, |_, cx| cx.emit(Nav::OpenProfile(to)));
                    })
                    .child(name),
            )
            .children((others > 0).then(|| {
                muted(if others == 1 {
                    "and 1 other".to_string()
                } else {
                    format!("and {others} others")
                })
            }))
            .into_any_element(),
    )
}

/// Who a reply is addressed to, and how many others it names: the
/// parent's author when known, else the first person tagged, never the
/// replier. Others are the rest of the tagged people, once each.
fn reply_audience(
    author: PublicKey,
    parent_author: Option<PublicKey>,
    tagged: &[PublicKey],
) -> (Option<PublicKey>, usize) {
    let to = parent_author
        .filter(|pk| *pk != author)
        .or_else(|| tagged.iter().copied().find(|pk| *pk != author));
    let mut seen: HashSet<PublicKey> = HashSet::new();
    let others = tagged
        .iter()
        .filter(|pk| **pk != author && Some(**pk) != to && seen.insert(**pk))
        .count();
    (to, others)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GapState {
    Idle,
    Loading,
    Unanswered,
}

/// Where the gap rows go (#105): above the first post older than a gap's
/// newest end, so the reader meets it before those posts. A gap that goes
/// on below the last post also has one there, in the end cap's place.
/// `times` is newest first.
fn gap_rows(times: &[u64], gaps: &[Span]) -> Vec<(usize, Span)> {
    let mut rows: Vec<(usize, Span)> = Vec::new();
    for gap in gaps.iter().rev() {
        let ix = times.partition_point(|ts| *ts >= gap.1);
        if rows.last().is_none_or(|(at, _)| *at != ix) {
            rows.push((ix, *gap));
        }
    }
    let end = times.len();
    if let (Some(gap), Some(oldest)) = (gaps.first(), times.last())
        && gap.0 < *oldest
        && rows.last().is_some_and(|(at, _)| *at != end)
    {
        rows.push((end, (gap.0, gap.1.min(*oldest))));
    }
    rows
}

/// A period no relay answered for: posts may be missing here.
fn gap_row(gap: Span, state: GapState, handle: Entity<Feed>) -> Div {
    let line = |words: &'static str| {
        div()
            .text_size(px(theme::T_SMALL))
            .text_color(rgb(theme::muted()))
            .child(words)
    };
    let (note, label) = match state {
        GapState::Loading => ("Loading missing posts…", None),
        GapState::Idle => (
            "Some posts may be missing here.",
            Some("Load missing posts"),
        ),
        GapState::Unanswered => ("The relays didn't answer.", Some("Try again")),
    };
    div()
        .w_full()
        .px_4()
        .py_3()
        .flex()
        .items_center()
        .justify_center()
        .gap_3()
        .border_b_1()
        .border_color(rgb(theme::hairline()))
        .child(line(note))
        .children(label.map(|label| {
            div()
                .id(("load-gap", gap.1))
                .a11y_button(label)
                .cursor_pointer()
                .text_size(px(theme::T_SMALL))
                .child(theme::pressable(div().child(label)))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    handle.update(cx, |feed, cx| feed.load_gap(gap, cx));
                })
        }))
}

/// The list's last row: the round-trip note while paging, the caught-up seal
/// when the relays remember nothing older (the GTK app's caught_up box), and
/// nothing visible while more pages wait quietly. The seal wears a short
/// hairline — the boundary is felt, not announced.
fn end_cap(paging: bool, more: bool) -> Div {
    let words = if paging {
        "… fetching older posts"
    } else if more {
        ""
    } else {
        "Caught up."
    };
    let mut cap = div()
        .w_full()
        .py_4()
        .flex()
        .flex_col()
        .items_center()
        .gap_2();
    if !words.is_empty() {
        cap = cap
            .child(
                div()
                    .w(px(48.))
                    .border_t_1()
                    .border_color(rgb(theme::hairline())),
            )
            .child(
                div()
                    .font_family(theme::sans())
                    .text_size(px(theme::T_UI))
                    .line_height(relative(1.2))
                    .text_color(rgb(theme::muted()))
                    .child(words.to_string()),
            );
    }
    cap
}

/// The window decision, pure for the tests: the index to truncate the
/// timeline to, or None while it's under the ceiling — or while the reader
/// sits too close to the trim line (their anchor row must stay above the
/// removed range, or the splice would yank them).
///
/// CEIL/KEEP: the window oscillates 1000 → 400 notes (~KB each; the snap
/// rebuild clones it). MARGIN: a wheel tick past the trigger can't shrink
/// the visible range retroactively — 80 rows of headroom is generous.
/// Where a load's new rows go (#94): runs of ids in `after` that weren't
/// `shown`, as (index, length) in `after`'s order. Applied in order, each
/// index is already right, since the runs before it are in place.
fn insert_runs(shown: &HashSet<EventId>, after: &[EventId]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, id) in after.iter().enumerate() {
        if shown.contains(id) {
            continue;
        }
        match runs.last_mut() {
            Some((at, len)) if *at + *len == i => *len += 1,
            _ => runs.push((i, 1)),
        }
    }
    runs
}

fn trim_target(len: usize, visible_end: usize) -> Option<usize> {
    const CEIL: usize = 1000;
    const KEEP: usize = 400;
    const MARGIN: usize = 80;
    if len <= CEIL {
        return None;
    }
    let to = len - KEEP;
    (visible_end + MARGIN <= to).then_some(to)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_reply_names_its_parent_and_counts_the_others() {
        let k = || nostr::prelude::Keys::generate().public_key();
        let (me, alice, bob, carol) = (k(), k(), k(), k());
        // The parent's author leads, the rest are counted once, and the
        // replier never counts.
        assert_eq!(
            super::reply_audience(me, Some(alice), &[bob, alice, carol, bob, me]),
            (Some(alice), 2)
        );
        // Parent not loaded yet: the first tagged person stands in.
        assert_eq!(super::reply_audience(me, None, &[me, bob]), (Some(bob), 0));
        // A reply to yourself with nobody tagged: no line.
        assert_eq!(super::reply_audience(me, Some(me), &[]), (None, 0));
    }

    use super::*;
    use crate::og;

    #[test]
    fn new_rows_go_in_runs_where_they_belong() {
        let ids: Vec<EventId> = (0u8..8)
            .map(|i| EventId::from_byte_array([i; 32]))
            .collect();
        let shown: HashSet<EventId> = [ids[2], ids[3], ids[6]].into_iter().collect();
        assert_eq!(
            insert_runs(&shown, &ids),
            vec![(0, 2), (4, 2), (7, 1)],
            "above, between and below the rows shown"
        );
        assert!(insert_runs(&ids.iter().copied().collect(), &ids).is_empty());
        assert_eq!(insert_runs(&HashSet::new(), &ids), vec![(0, 8)]);
    }
    use satori_core::media::LinkPreview;

    fn ev_with(content: &str) -> Event {
        use nostr::prelude::*;
        let keys = Keys::generate();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from_secs(1),
            Kind::TextNote,
            [],
            content.to_string(),
        );
        keys.sign_event(unsigned).unwrap()
    }

    /// The disappearing-image regression (owner, Nov 2026): the og card
    /// paints `preview.image`, a URL NO view's re-request sweep knew — so
    /// once the RAM cache evicted the bytes, nothing ever asked again and
    /// the card's thumbnail went dark for the session. The invariant: a
    /// landed preview's image rides the same sweep every other painted
    /// picture rides (card_media_urls feeds both the feed's item-closure
    /// re-request and pin_window's pin set).
    #[test]
    fn landed_og_image_rides_the_sweep_set() {
        let ev = ev_with("read this\n\nhttps://ex.example/page");
        let image = "https://img.example/thumb.png";
        og::seed_test_preview(
            "https://ex.example/page",
            LinkPreview {
                site: "ex.example".into(),
                title: "A page".into(),
                description: None,
                image: Some(image.to_string()),
            },
        );
        let urls = card_media_urls(&ev, &HashMap::new());
        assert!(
            urls.iter().any(|u| u == image),
            "the landed og:image must ride the visible sweep: {urls:?}"
        );
    }

    #[test]
    fn a_gap_row_sits_where_posts_are_missing() {
        let times = [90, 80, 40, 30];
        // Between two posts, above the newest, and below the last.
        assert_eq!(gap_rows(&times, &[(41, 79)]), [(2, (41, 79))]);
        assert_eq!(gap_rows(&times, &[(85, 200)]), [(0, (85, 200))]);
        assert_eq!(gap_rows(&times, &[(0, 29)]), [(4, (0, 29))]);
        // All of it: a row at the top, and one instead of "Caught up."
        assert_eq!(gap_rows(&times, &[(0, 200)]), [(0, (0, 200)), (4, (0, 30))]);
        // Two gaps between the same posts are one row, the newer first.
        let two = [(45, 50), (60, 70)];
        assert_eq!(gap_rows(&times, &two), [(2, (60, 70))]);
        assert!(gap_rows(&times, &[]).is_empty());
    }

    #[test]
    fn window_stays_while_under_the_ceiling() {
        assert_eq!(trim_target(0, 0), None);
        assert_eq!(trim_target(999, 998), None);
        assert_eq!(trim_target(1000, 999), None);
    }

    #[test]
    fn window_trims_only_when_the_reader_is_clear_of_the_line() {
        // At the top (or anywhere below row 720): 1200 - 400 = 800.
        assert_eq!(trim_target(1200, 0), Some(800));
        // Exactly at the margin's edge (720 + 80 = 800): still clear.
        assert_eq!(trim_target(1200, 720), Some(800));
        // Deep reader — no trim, or the anchor would cross the range.
        assert_eq!(trim_target(1200, 721), None);
        assert_eq!(trim_target(1200, 1199), None);
    }
}

#[cfg(test)]
mod type_tests {
    use super::*;

    #[test]
    fn saved_columns_reopen_on_their_page() {
        for which in FeedType::TYPES {
            assert_eq!(FeedType::from_key(which.key()), Some(which));
            // Each page's posts are kinds the timeline knows how to draw.
            for kind in which.kinds() {
                assert!(satori_core::store::FEED_KINDS.contains(&kind));
            }
        }
        // Saved by every release before Browse.
        assert_eq!(FeedType::from_key("articles"), Some(FeedType::Articles));
        assert_eq!(FeedType::from_key("from-a-later-release"), None);
        // Android's order, after All.
        assert_eq!(FeedType::TYPES[0], FeedType::Notes);
    }
}
