//! Thread view: the opened post, the posts it answers above it, and its
//! replies under it (replies.rs draws those). Replies open their own
//! threads on click.

use std::{collections::HashMap, sync::Arc};

use gpui::{
    Context, Entity, EventEmitter, FontWeight, ListAlignment, ListScrollEvent, ListState, Render,
    SharedString, Window, div, list, prelude::*, px, rgb,
};
use nostr::prelude::*;
use satori_core::manager::{Core, FeedEvent, Profile};
use satori_core::nip::comment;

use super::composer::{Composer, ReplySent};
use super::{actions, content, engagement, nav::Nav, quotes, replies, states};
use crate::{media, theme};

/// The list's rows (#100): 0 holds the earlier posts, 1 the opened note,
/// and the replies start here.
const FIRST_REPLY: usize = 2;

pub struct ThreadView {
    core: Arc<Core>,
    /// The round back-to-top button (#101, D161).
    pub(crate) back_to_top: super::back_to_top::BackToTop,
    anchor: Option<Event>,
    replies: replies::Replies,
    profiles: HashMap<PublicKey, Profile>,
    quotes: content::Quotes,
    status: String,
    /// §4.3: the kinded error strip (replaces the raw `… {e}` status dump).
    error: Option<states::PaneError>,
    /// The pane's anchor — Retry re-asks it (and the thread) by id.
    /// `None` in the address door's mode (NIP-22): the anchor rides a
    /// coordinate until it lands and learns its id.
    anchor_id: Option<EventId>,
    /// The address the anchor is fetched by (the coordinate door's
    /// variant); Retry re-asks by address while the anchor is unknown.
    addr: Option<(u16, PublicKey, String)>,
    list: ListState,
    /// The action row's mirrors (engagement.rs): seeded from core's
    /// persisted engagement sets at construction, kept optimistic per
    /// toggle.
    engagement: engagement::Engagement,
    /// Render snapshot (feed.rs's FeedSnap discipline, #31's port): the
    /// render used to deep-clone the profiles map and the five engagement
    /// sets per repaint, so a popular thread with images loading paid a
    /// full deep copy per landing. Rebuilt only when the data changed.
    snap: Option<ThreadSnap>,
    snap_dirty: bool,
    /// The visible reply-row window (notifications.rs's fields): the
    /// scroll stream keeps it current; the media pins read it.
    first_visible_start: usize,
    last_visible_end: usize,
    /// Thread option B (Nov 27 2026): a reply opens FOCUSED, its parent
    /// chain (root first, `Core::ancestors`) compact above it, expandable,
    /// with a door to the full thread at the root.
    ancestors: Vec<Event>,
    /// The walk stopped at an unreachable parent.
    ancestors_gap: bool,
    /// The chain is expanded (collapsed to a count line by default).
    ancestors_open: bool,
    /// The walk was started for this anchor (once per pane).
    ancestors_asked: bool,
    /// The reply box at the bottom (#145). It answers the opened post, so
    /// it's built when that lands.
    reply_bar: Option<Entity<Composer>>,
}

/// The render-time snapshot: everything the item closure reads, rebuilt
/// (one deep copy) only when the data changed instead of every frame; the
/// Arcs make the per-frame clone a refcount bump.
struct ThreadSnap {
    profiles: std::sync::Arc<HashMap<PublicKey, Profile>>,
    quotes: std::sync::Arc<content::Quotes>,
    engagement: std::sync::Arc<engagement::Engagement>,
}

impl EventEmitter<Nav> for ThreadView {}

/// The thread's toggles (actions.rs): the optimistic-mirror discipline —
/// flip the glyph now, reconcile against the publish stream later. The
/// behavior itself lives in engagement.rs (the extracted engine); the
/// thread has no deltas, so its Host impl is just the plumbing.
impl actions::ActionHost for ThreadView {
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

impl engagement::Host for ThreadView {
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
}

// A quote embed landing invalidates the snapshot (the reply list may
// re-measure) — the same touch discipline as engagement.
impl quotes::Host for ThreadView {
    fn quotes(&mut self) -> &mut content::Quotes {
        &mut self.quotes
    }
    fn core(&self) -> &Arc<Core> {
        &self.core
    }
    fn profiles(&self) -> &HashMap<PublicKey, Profile> {
        &self.profiles
    }
    fn touched(&mut self) {
        self.touch();
    }
}

impl replies::Host for ThreadView {
    fn replies(&self) -> &replies::Replies {
        &self.replies
    }
    fn replies_mut(&mut self) -> &mut replies::Replies {
        &mut self.replies
    }
    fn post(&self) -> Option<&Event> {
        self.anchor.as_ref()
    }
    fn on_event(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        self.landed(ev, cx)
    }
}

/// Whether a post answers another one, so its thread has earlier posts.
fn is_reply(ev: &Event) -> bool {
    matches!(
        comment::parent_ref(ev),
        Some(comment::Ref::Event(_) | comment::Ref::Address { .. })
    )
}

/// Where a click on a post in the chain goes: an article opens in the
/// reader, anything else as a thread.
fn open_post(ev: &Event) -> Nav {
    if u16::from(ev.kind) == 30023 {
        Nav::OpenArticle(ev.clone())
    } else {
        Nav::OpenThread(ev.id)
    }
}

impl ThreadView {
    /// Still waiting for its post.
    pub(crate) fn is_waiting(&self) -> bool {
        self.anchor.is_none()
    }

    pub fn new(core: Arc<Core>, id: EventId, cx: &mut Context<Self>) -> Self {
        let view = Self::build(core, None, Some(id), cx);
        // The anchor rides in with its author's profile; replies follow.
        replies::pump(view.core.event_by_id(id, Vec::new(), None), cx);
        replies::pump(view.core.thread(id), cx);
        view
    }

    /// The address door (NIP-22): the anchor is an ADDRESSABLE event,
    /// fetched by its coordinate; when it lands it learns its id and the
    /// replies follow (the landing wires that itself). A long-form anchor
    /// redirects into the reader (the thread's landing rule).
    pub fn new_addr(
        core: Arc<Core>,
        kind: u16,
        who: PublicKey,
        d: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = Self::build(core, Some((kind, who, d.clone())), None, cx);
        replies::pump(view.core.event_by_address(kind, who, d), cx);
        view
    }

    /// The pane's bones + the wallet broadcast pump (both constructors).
    fn build(
        core: Arc<Core>,
        addr: Option<(u16, PublicKey, String)>,
        anchor_id: Option<EventId>,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        crate::theme::watch_list(cx, |v: &Self| &v.list);
        crate::timefmt::watch(cx); // repaint on mode/height change
        crate::video::watch(cx); // repaint on player open/toggle/close
        // The opened post shows tall pictures whole (#98).
        crate::room::set_whole(cx.entity_id());
        let engagement = engagement::Engagement::new(&core);
        let view = Self {
            core,
            back_to_top: Default::default(),
            anchor: None,
            replies: Default::default(),
            profiles: HashMap::new(),
            quotes: HashMap::new(),
            status: "Loading the post…".into(),
            error: None,
            anchor_id,
            addr,
            list: ListState::new(FIRST_REPLY + 1, ListAlignment::Top, px(400.)),
            engagement,
            snap: None,
            snap_dirty: true,
            first_visible_start: 0,
            ancestors: Vec::new(),
            ancestors_gap: false,
            ancestors_open: false,
            ancestors_asked: false,
            reply_bar: None,
            last_visible_end: 0,
        };
        // The wallet broadcast (D20): the thread's bolts follow every zap,
        // theirs or the sheet's, wherever it started.
        engagement::pump_wallet(&view.core, &cx.entity(), cx);
        // Open on the opened note: earlier posts wait above it, and
        // landing there later doesn't move it (the list anchors to it).
        view.list.scroll_to(gpui::ListOffset {
            item_ix: 1,
            offset_in_item: px(0.),
        });
        // The visible window (notifications.rs's shape): the scroll stream
        // tracks which reply rows are on screen so the media pins stay
        // window-scoped (D60's rule — the thread was the last whole-set
        // pinner, and a photo thread blew the per-owner cap, leaving the
        // tail unpinned: the flash-then-refetch flicker).
        let this = cx.entity().downgrade();
        view.list
            .set_scroll_handler(move |ev: &ListScrollEvent, _w, cx| {
                let _ = this.update(cx, |n, cx| {
                    if n.back_to_top.scrolled(ev.visible_range.start) {
                        cx.notify();
                    }
                    // Only a real window move runs the sweep: the list
                    // emits scroll events on row patches too, and the
                    // sweep per tick (fetch + LRU rotation + repin) was
                    // this fix's own new cost (D80 perf lens).
                    if ev.visible_range.start == n.first_visible_start
                        && ev.visible_range.end == n.last_visible_end
                    {
                        return;
                    }
                    n.first_visible_start = ev.visible_range.start;
                    n.last_visible_end = ev.visible_range.end;
                    n.pin_window(cx);
                });
            });
        view
    }

    /// Any snapshot-state mutation goes through here so the render
    /// snapshot knows to rebuild (feed.rs's touch discipline).
    fn touch(&mut self) {
        self.snap_dirty = true;
    }

    /// Request-time snapshot invalidation + the shared engine: the thread
    /// touches when a quote fetch is ASKED (its list re-measures) —
    /// landing-side invalidation rides quotes::Host::touched.
    fn want_quotes(&mut self, note: &Event, cx: &mut Context<Self>) {
        self.touch();
        quotes::want_quotes(self, note, cx);
    }

    fn landed(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        match ev {
            FeedEvent::One(Some(note), profile) => {
                // An article landing as a thread anchor (quote embed, reply
                // target) belongs in the reader, not the raw thread.
                if u16::from(note.kind) == 30023 {
                    cx.emit(Nav::OpenArticle(note.clone()));
                    return;
                }
                // The address door's first landing: the anchor learns its
                // id and the replies follow (new_addr has no id to ask).
                if self.anchor_id.is_none() {
                    self.anchor_id = Some(note.id);
                    replies::pump(self.core.conversation(&note), cx);
                }
                // Option B: a reply anchor is a FOCUS; walk its parents.
                if !self.ancestors_asked && is_reply(&note) {
                    self.ancestors_asked = true;
                    replies::pump(self.core.ancestors(note.clone()), cx);
                }
                self.anchor = Some(note.clone());
                if self.reply_bar.is_none() {
                    let (core, to) = (self.core.clone(), note.clone());
                    let bar = cx.new(|cx| Composer::reply_bar(core, to, cx));
                    cx.subscribe(&bar, |this, _, _: &ReplySent, cx| {
                        this.refresh(cx);
                    })
                    .detach();
                    self.reply_bar = Some(bar);
                }
                self.error = None;
                self.status.clear();
                if let Some(p) = profile {
                    self.profiles.insert(p.pubkey, p);
                }
                self.touch();
                self.want_media(&note, cx);
                self.want_quotes(&note, cx);
                replies::want_names(self, std::slice::from_ref(&note), cx);
                replies::want_parents(self, std::slice::from_ref(&note), cx);
                // Replies that landed first waited to learn the post.
                replies::want_tree_parents(self, cx);
            }
            FeedEvent::One(None, _) => {
                self.status = "This post is gone, or no relay we asked has it.".into()
            }
            FeedEvent::Replies(replies, profiles) => {
                for p in profiles {
                    self.profiles.insert(p.pubkey, p);
                }
                self.touch();
                replies::land(self, replies, cx);
            }
            FeedEvent::MoreReplies(older) => replies::landed_all(&mut self.replies, older),
            FeedEvent::Ancestors(chain, profiles, gap) => {
                for p in profiles {
                    self.profiles.insert(p.pubkey, p);
                }
                self.ancestors = chain;
                self.ancestors_gap = gap;
                for i in 0..self.ancestors.len() {
                    let ev = self.ancestors[i].clone();
                    self.want_media(&ev, cx);
                    self.want_quotes(&ev, cx);
                }
                // The chain's names: authors the page didn't carry.
                let missing: Vec<PublicKey> = self
                    .ancestors
                    .iter()
                    .map(|e| e.pubkey)
                    .filter(|pk| !self.profiles.contains_key(pk))
                    .collect();
                if !missing.is_empty() {
                    replies::pump(self.core.ensure_profiles(missing), cx);
                }
                self.touch();
            }
            FeedEvent::Profiles(profiles) => {
                // The snapshot gate (D80 perf lens): only a real patch
                // marks the snap dirty — an empty Profiles landing (core
                // sends one when no session is active) used to force a
                // full ThreadSnap deep clone for nothing.
                if !profiles.is_empty() {
                    for p in profiles {
                        self.profiles.insert(p.pubkey, p);
                    }
                    self.touch();
                }
            }
            FeedEvent::Failed(e) => {
                // §4.3: transient — a relay round trip; Retry re-asks.
                // status/error are read fresh at render, outside the snap:
                // no touch.
                self.error = Some(states::PaneError::transient("The thread", &e));
            }
            _ => {}
        }
        if self.replies.changed() {
            // The replies stream in (store paint, then relay rounds). A
            // later landing must not move the reader.
            self.relist();
        }
        if let (Some(bar), Some(note)) = (&self.reply_bar, &self.anchor) {
            let name = self.name_for(note);
            bar.update(cx, |bar, cx| bar.name_reply(&name, cx));
        }
        cx.notify();
    }

    /// Look for new replies.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(post) = &self.anchor {
            replies::pump(self.core.conversation(post), cx);
        }
    }

    /// Signing out with a reply half written: save it while there's still
    /// an account to save to.
    pub(crate) fn save_before_sign_out(&self, cx: &mut Context<Self>) {
        if let Some(bar) = &self.reply_bar {
            bar.update(cx, |bar, cx| bar.save_before_sign_out(cx));
        }
    }

    /// Queue core fetches for every media URL we haven't got yet (results
    /// land in the shared media cache; notify re-renders pick them up).
    fn want_media(&mut self, note: &Event, cx: &mut Context<Self>) {
        for url in content::media_urls_cached(note).iter().cloned() {
            media::fetch(&self.core, url, cx.entity_id(), cx);
        }
    }

    /// Sweep + pin the visible window's media (feed/notifications.rs's
    /// pin_window discipline). Called at render (landings) and from the
    /// scroll stream — the two moments the on-screen set changes. The set:
    /// the opened note's and earlier posts' media while their rows are on
    /// screen (#100: they scroll now) and what the visible replies show
    /// (replies::want_visible). Avatars are keyed by their ≤128px thumb. D80 (perf + resource lenses): the avatar
    /// loop used to sweep the WHOLE profiles map — the mention pump fills
    /// it with pks that never render here — with a fetch (and its O(cache)
    /// LRU rotation) per profile per scroll tick; and pins rode the
    /// originals' full decodes, so avatar-heavy threads ate the per-owner
    /// budget and lost exactly the on-screen pins the window exists to
    /// protect. Off-screen reply images age out of the cache and return on
    /// scroll-back like any pane's.
    fn pin_window(&mut self, cx: &mut Context<Self>) {
        let viewer = cx.entity_id();
        // Rows 0 and 1 are the head.
        let head_shown = self.first_visible_start < FIRST_REPLY;
        let head: Vec<&Event> = if head_shown {
            self.anchor.iter().chain(self.ancestors.iter()).collect()
        } else {
            Vec::new()
        };
        let mut painted: Vec<String> = Vec::new();
        // On-screen avatars: collect first (the window borrow ends), fetch
        // + pin by thumb key after — the thumb is the entry the avatar
        // paints and it is near-byte-free in the pin budget.
        let mut avatar_urls: Vec<String> = Vec::new();
        for a in head.iter() {
            if let Some(p) = self.profiles.get(&a.pubkey)
                && !p.picture.is_empty()
                && !avatar_urls.contains(&p.picture)
            {
                avatar_urls.push(p.picture.clone());
            }
        }
        for url in avatar_urls {
            media::fetch(&self.core, url.clone(), viewer, cx);
            painted.push(media::thumb_key(&url));
        }
        for a in head.iter() {
            for url in content::note_media_urls(a) {
                if !painted.contains(&url) {
                    media::fetch(&self.core, url.clone(), viewer, cx);
                    painted.push(url);
                }
            }
        }
        painted.extend(replies::want_visible(self, self.rows_in_view(), cx));
        media::repin(viewer, painted, cx);
    }

    /// The replies on screen, by index.
    pub(crate) fn rows_in_view(&self) -> std::ops::Range<usize> {
        self.first_visible_start.saturating_sub(FIRST_REPLY)
            ..self.last_visible_end.saturating_sub(FIRST_REPLY)
    }

    /// The `e` key: open the first folded replies on screen.
    pub(crate) fn open_next_fold(&mut self, cx: &mut Context<Self>) {
        replies::open_next_fold(self, self.rows_in_view(), cx);
    }

    fn name_for(&self, ev: &Event) -> String {
        let key = ev.pubkey;
        content::display_name(self.profiles.get(&key), &key)
    }

    /// Option B's context above a focused reply: the parent chain root
    /// first, each post a compact card (avatar, name, time, its words in
    /// ink) on a hairline thread rail that runs down to the focus. Up to
    /// three show whole; a longer chain shows the direct parent under a
    /// "Show N earlier posts" line. "Full thread" opens the root once the
    /// walk reaches it. None when the anchor is not a reply.
    fn ancestors_block(
        &self,
        handle: &Entity<Self>,
        media: &media::Snapshot,
        quotes: &content::Quotes,
        profiles: &HashMap<PublicKey, Profile>,
    ) -> Option<gpui::AnyElement> {
        let anchor = self.anchor.as_ref()?;
        if !is_reply(anchor) {
            return None;
        }
        let quiet = |text: String| {
            div()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(text)
        };
        if self.ancestors.is_empty() {
            return Some(
                quiet(if self.ancestors_gap {
                    "The earlier posts in this thread are unavailable".into()
                } else {
                    "Loading earlier posts…".into()
                })
                .into_any_element(),
            );
        }
        let n = self.ancestors.len();
        let root_reached = !self.ancestors_gap && !is_reply(&self.ancestors[0]);
        let folded = n > 3 && !self.ancestors_open;
        let link = |id: &'static str, text: String| {
            div()
                .id(id)
                .cursor_pointer()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .hover(|s| s.text_color(rgb(theme::ink())))
                .child(text)
        };
        let unfold = folded.then(|| {
            let handle = handle.clone();
            link(
                "thread-ancestors-toggle",
                format!("Show {} earlier posts", n - 1),
            )
            .on_click(move |_, _, cx| {
                handle.update(cx, |view, cx| {
                    view.ancestors_open = true;
                    cx.notify();
                })
            })
        });
        let full = root_reached.then(|| {
            let handle = handle.clone();
            let root = open_post(&self.ancestors[0]);
            let label = match root {
                Nav::OpenArticle(_) => "Open the article",
                _ => "Full thread",
            };
            link("thread-full", label.into())
                .on_click(move |_, _, cx| handle.update(cx, |_, cx| cx.emit(root.clone())))
        });
        let mut block = div().w_full().flex().flex_col();
        if self.ancestors_gap {
            block = block.child(
                div()
                    .pb_2()
                    .child(quiet("Earlier posts are unavailable".into())),
            );
        }
        if unfold.is_some() || full.is_some() {
            block = block.child(
                div()
                    .w_full()
                    .pb_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .children(unfold)
                    .child(div().flex_1())
                    .children(full),
            );
        }
        let shown = if folded {
            &self.ancestors[n - 1..]
        } else {
            &self.ancestors[..]
        };
        let first = if folded { n - 1 } else { 0 };
        for (k, ev) in shown.iter().enumerate() {
            block = block.child(self.ancestor_card(first + k, ev, handle, media, quotes, profiles));
        }
        Some(block.into_any_element())
    }

    /// One post in the parent chain. The left column carries the avatar
    /// and the rail down to the next post; the body is the real body
    /// (ink, media, mentions), a click on it focusing that post.
    fn ancestor_card(
        &self,
        i: usize,
        ev: &Event,
        handle: &Entity<Self>,
        media: &media::Snapshot,
        quotes: &content::Quotes,
        profiles: &HashMap<PublicKey, Profile>,
    ) -> gpui::AnyElement {
        let picture = profiles
            .get(&ev.pubkey)
            .map(|p| p.picture.clone())
            .unwrap_or_default();
        let name = self.name_for(ev);
        let open = {
            let handle = handle.clone();
            let to = open_post(ev);
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                handle.update(cx, |_, cx| cx.emit(to.clone()))
            }
        };
        let who = {
            let handle = handle.clone();
            let pk = ev.pubkey;
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                handle.update(cx, |_, cx| cx.emit(Nav::OpenProfile(pk)))
            }
        };
        super::post_menu::on_right_click(div(), ev, handle.clone())
            .group(super::post_menu::group(&format!("ancestor-{i}")))
            .w_full()
            .flex()
            .gap_2()
            .child(
                // The rail: avatar, then a hairline to the next post.
                div()
                    .flex_none()
                    .w(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(media::avatar(media, &picture, &name, 28.0))
                    .child(div().flex_1().w(px(2.0)).mt_1().bg(rgb(theme::hairline()))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .id(SharedString::from(format!("ancestor-who-{i}")))
                                    .cursor_pointer()
                                    .text_size(px(theme::T_NAME))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ink()))
                                    .child(name)
                                    .on_click(who),
                            )
                            .children(content::verified_for(
                                &format!("ancestor-{i}"),
                                &ev.pubkey,
                                profiles.get(&ev.pubkey),
                            ))
                            .child(
                                div()
                                    .text_size(px(theme::T_SMALL))
                                    .text_color(rgb(theme::muted()))
                                    .child(crate::timefmt::stamp_text(ev.created_at.as_secs())),
                            )
                            .children(content::pow_for(&format!("ancestor-{i}"), ev))
                            .child(div().flex_1())
                            .child(super::post_menu::button(
                                &format!("ancestor-{i}"),
                                ev,
                                handle.clone(),
                            )),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("ancestor-{i}")))
                            .cursor_pointer()
                            .on_click(open)
                            .child(content::body(
                                ev,
                                &content::Body {
                                    media,
                                    quotes,
                                    profiles,
                                    emoji: content::body_parse(ev).emoji.clone(),
                                },
                                handle.clone(),
                            )),
                    ),
            )
            .into_any_element()
    }
}

impl Render for ThreadView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = cx.entity();
        // #97: a reply just collapsed with its start off-screen.
        let replies = &self.replies;
        super::long_note::back_to_start(handle.entity_id(), &self.list, |id| {
            replies.position(id).map(|i| i + FIRST_REPLY)
        });
        // Under a post that hasn't landed, its own line says enough.
        let empty = match (&self.anchor, self.replies.loaded) {
            (None, _) => "",
            (_, false) => "Loading replies…",
            (_, true) => "No replies yet.",
        };
        let replies_empty = self.replies.is_empty();
        // Rebuild the render snapshot only when the DATA changed (any
        // mutation sets snap_dirty): the reply tree, profiles, quotes and
        // the engagement mirrors used to deep-clone per repaint (the
        // pre-FeedSnap regression class, #31).
        if self.snap_dirty || self.snap.is_none() {
            self.snap = Some(ThreadSnap {
                profiles: std::sync::Arc::new(self.profiles.clone()),
                quotes: std::sync::Arc::new(self.quotes.clone()),
                engagement: std::sync::Arc::new(self.engagement.clone()),
            });
            self.snap_dirty = false;
        }
        let snap = self.snap.as_ref().unwrap();
        let (quotes, profiles, eng) = (
            snap.quotes.clone(),
            snap.profiles.clone(),
            snap.engagement.clone(),
        );
        let drawn = replies::draw(self, quotes, profiles, eng, cx);
        // Pin what's on screen, and only that (D60): a whole photo thread
        // is over the per-owner budget, and what didn't fit flashed.
        self.pin_window(cx);

        let rows = self.row_count();
        if self.list.item_count() != rows || self.replies.changed() {
            self.relist();
        }
        let row_handle = handle.clone();
        // An opened reply starts at the top of the screen, with earlier
        // posts above it. With few replies the list would pull those back
        // into view to fill the window, so the list ends with a window's
        // height of space. A thread's first post needs none.
        let is_reply = self.anchor.as_ref().is_some_and(is_reply);
        let last_row = rows - 1;
        let show_pill = self.back_to_top.observe(&self.list);
        let pill_handle = handle.clone();
        let posts = div()
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            // One scrolling list (#100): earlier posts, the opened note
            // and its buttons, then the replies. Nothing sits outside it,
            // so a long note or chain can always be read to the end.
            .child(
                list(self.list.clone(), move |idx, _w, cx| {
                    if idx < FIRST_REPLY {
                        return row_handle.update(cx, |view, cx| {
                            if idx == 0 {
                                view.ancestors_row(cx)
                            } else {
                                view.opened_row(cx)
                            }
                        });
                    }
                    if idx == last_row {
                        let h = if is_reply {
                            _w.viewport_size().height
                        } else {
                            px(0.)
                        };
                        return div().h(h).into_any_element();
                    }
                    let idx = idx - FIRST_REPLY;
                    if replies_empty {
                        return div()
                            .w_full()
                            .max_w(px(content::COL_W))
                            .p_4()
                            .text_color(rgb(theme::muted()))
                            .child(empty)
                            .into_any_element();
                    }
                    drawn.row(idx, cx)
                })
                .w_full()
                .max_w(px(content::COL_W))
                .h_full(),
            )
            .when(show_pill, |d| {
                d.child(super::back_to_top::button("thread-top", move |_, cx| {
                    pill_handle.update(cx, |view, cx| view.scroll_top(cx));
                }))
            });
        // The reply box sits under the list, not over it, so it never
        // covers a reply.
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .child(posts)
            .when_some(self.reply_bar.clone(), |d, bar| {
                d.child(
                    div()
                        .flex_none()
                        .w_full()
                        .max_w(px(content::COL_W))
                        .border_t_1()
                        .border_color(rgb(theme::hairline()))
                        .child(bar),
                )
            })
    }
}

impl ThreadView {
    /// Back to the first post Satori could load (#101): the round button, or the
    /// Home key.
    pub fn scroll_top(&mut self, cx: &mut Context<Self>) {
        self.back_to_top.jump_to_top(&self.list);
        cx.notify();
    }

    /// Earlier posts, the opened note, the replies (or a line saying
    /// there are none), and the closing space.
    fn row_count(&self) -> usize {
        FIRST_REPLY + self.replies.len().max(1) + 1
    }

    /// Tell the list its rows changed, keeping the reader in place.
    fn relist(&mut self) {
        let rows = self.row_count();
        self.replies.relist(&self.list, FIRST_REPLY, rows);
    }

    /// Row 0: the posts before the opened note, if it's a reply.
    fn ancestors_row(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let handle = cx.entity();
        let media = media::Snapshot::new(cx);
        let (quotes, profiles) = match &self.snap {
            Some(snap) => (snap.quotes.clone(), snap.profiles.clone()),
            None => return div().into_any_element(),
        };
        div()
            .w_full()
            .max_w(px(content::COL_W))
            .pr_4()
            .pt_4()
            .children(self.ancestors_block(&handle, &media, &quotes, &profiles))
            .into_any_element()
    }

    /// Row 1: the opened note and its buttons (or the loading line), and
    /// the error strip.
    fn opened_row(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let handle = cx.entity();
        let reply_all_handle = handle.clone();
        let status = self.status.clone();
        let media = media::Snapshot::new(cx);
        let Some(snap) = self.snap.as_ref() else {
            return div().into_any_element();
        };
        let (quotes, profiles, eng) = (
            snap.quotes.clone(),
            snap.profiles.clone(),
            snap.engagement.clone(),
        );
        let anchor_owned = self.anchor.clone();
        let anchor = &anchor_owned;
        let reduced_motion = actions::reduced_motion(cx);
        let note_state = move |note: &Event| eng.action_state(&note.id, 0, reduced_motion);
        // The chain above the focus names the parent already: the one-line
        // whisper only stands in until it lands.
        let anchor_whisper = anchor
            .as_ref()
            .filter(|_| self.ancestors.is_empty())
            .filter(|note| is_reply(note))
            .and_then(comment::parent_ref)
            .map(|parent| self.replies.parent_line(&parent, &profiles));
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .child(match anchor {
                Some(note) => {
                    let anchor_ev = std::sync::Arc::new(note.clone());
                    super::post_menu::on_right_click(div(), note, handle.clone())
                        .group(super::post_menu::group("thread-opened"))
                        .w_full()
                        .max_w(px(content::COL_W))
                        .flex()
                        .flex_col()
                        .gap_2()
                        // No left inset: the focus and its chain
                        // share the reply rows' left edge.
                        .pr_4()
                        .py_4()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    // The identity opens the profile (the
                                    // reply rows wear the same click): one
                                    // avatar+name target, the user report.
                                    div()
                                        .id(SharedString::from("thread-who"))
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .cursor_pointer()
                                        .on_click({
                                            let handle = handle.clone();
                                            let who = note.pubkey;
                                            move |_, _, cx| {
                                                handle.update(cx, |_, cx| {
                                                    cx.emit(Nav::OpenProfile(who))
                                                })
                                            }
                                        })
                                        .child(media::avatar(
                                            &media,
                                            &self
                                                .profiles
                                                .get(&note.pubkey)
                                                .map(|p| p.picture.clone())
                                                .unwrap_or_default(),
                                            &self.name_for(note),
                                            28.0,
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(theme::T_NAME))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(theme::ink()))
                                                .child(self.name_for(note)),
                                        )
                                        .children(content::verified_for(
                                            "thread-opened",
                                            &note.pubkey,
                                            self.profiles.get(&note.pubkey),
                                        )),
                                )
                                .child(div().flex_1())
                                .children(content::pow_for("thread-opened", note))
                                .child(super::post_menu::button(
                                    "thread-opened",
                                    note,
                                    handle.clone(),
                                )),
                        )
                        .children(anchor_whisper.map(|w| {
                            div()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .child(w)
                        }))
                        .child(content::body_full(
                            note,
                            &content::Body {
                                media: &media,
                                quotes: &quotes,
                                profiles: &profiles,
                                emoji: content::body_parse(note).emoji.clone(),
                            },
                            handle.clone(),
                        ))
                        .child(actions::action_row(
                            &note.id.to_string(),
                            &anchor_ev,
                            note_state(note),
                            reply_all_handle,
                        ))
                        .into_any_element()
                }
                None => div()
                    .w_full()
                    .max_w(px(content::COL_W))
                    .p_4()
                    .text_color(rgb(theme::muted()))
                    .child(status.clone())
                    .into_any_element(),
            })
            .children(
                replies::older_line(self, &handle)
                    .map(|line| div().w_full().max_w(px(content::COL_W)).child(line)),
            )
            // What went wrong with a button press.
            .when(anchor.is_some() && !status.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .max_w(px(content::COL_W))
                        .pb_2()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .child(status.clone()),
                )
            })
            // §4.3: the kinded error strip on the reading column.
            .when_some(self.error.clone(), |d, err| {
                let retry = handle.clone();
                let dismiss = handle.clone();
                d.child(
                    div()
                        .w_full()
                        .max_w(px(content::COL_W))
                        .child(states::error_strip(
                            &err,
                            // Retry: re-ask the anchor and the thread.
                            move |_, _, cx| {
                                retry.update(cx, |view, cx| {
                                    view.error = None;
                                    if let Some(id) = view.anchor_id {
                                        replies::pump(
                                            view.core.event_by_id(id, Vec::new(), None),
                                            cx,
                                        );
                                        replies::pump(view.core.thread(id), cx);
                                    } else if let Some((k, who, d)) = view.addr.clone() {
                                        replies::pump(view.core.event_by_address(k, who, d), cx);
                                    }
                                });
                            },
                            move |_, _, cx| {
                                dismiss.update(cx, |view, cx| {
                                    view.error = None;
                                    cx.notify();
                                });
                            },
                        )),
                )
            })
            .into_any_element()
    }
}
