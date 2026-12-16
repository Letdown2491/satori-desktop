//! Article reader page — the markdown port (TODO(port): crates/app/src/cards.rs
//! `article_reader` — the GTK reader pushed an adw page; here it's a pane).
//! Head: title, byline (avatar, author, published, reading time), cover.
//! Then the markdown blocks: paragraphs through the word flow (entities
//! resolve, markdown styles ride along), headings, quotes, ordered/unordered
//! lists, code, rules, own-line images. The blocks ride a `list` (the feed's
//! scroll machinery; plain overflow divs don't take wheel input), one item
//! per block, built from data inside the item closure. The comments follow
//! in the same list, drawn as a thread draws replies (replies.rs, #102),
//! and the reply box sits under it.

use std::{collections::HashMap, sync::Arc};

use gpui::{
    AnyElement, Context, Div, Entity, EventEmitter, FontWeight, ListAlignment, ListScrollEvent,
    ListState, Render, SharedString, Window, div, img, list, prelude::*, px, relative, rgb,
};
use nostr::prelude::*;
use satori_core::manager::{Core, FeedEvent, Profile};
use satori_core::nip::article;

use super::composer::{Composer, ReplySent};
use super::{actions, content, engagement, nav::Nav, quotes, replies, states};
use crate::{markdown, media, theme};

pub struct ArticleView {
    core: Arc<Core>,
    /// The round back-to-top button (#101, D161).
    back_to_top: super::back_to_top::BackToTop,
    ev: Event,
    data: article::ArticleData,
    profiles: HashMap<PublicKey, Profile>,
    /// The comments and the answers to them.
    replies: replies::Replies,
    quotes: content::Quotes,
    engagement: engagement::Engagement,
    /// What went wrong with a button press, said under the heading.
    status: String,
    /// The comments didn't load.
    error: Option<states::PaneError>,
    /// The reply box at the bottom, as in a thread (#145).
    reply_bar: Entity<Composer>,
    /// What render shares with the rows, copied only after a change.
    snap: Option<Snap>,
    list: ListState,
    /// The comments list's visible range (the scroll handler), so the
    /// avatar fetch/pin window follows the scroll — the whole comment
    /// set must never pin (D60: a viral article's 5000 avatars would
    /// ratchet the registry and starve the gate).
    vis_start: usize,
    vis_end: usize,
    /// The full body's markdown blocks, computed once (#31's rich-card
    /// rider): render re-blocked the whole article per repaint.
    blocks: std::sync::Arc<[markdown::Block]>,
}

struct Snap {
    profiles: Arc<HashMap<PublicKey, Profile>>,
    quotes: Arc<content::Quotes>,
    engagement: Arc<engagement::Engagement>,
}

impl EventEmitter<Nav> for ArticleView {}

impl actions::ActionHost for ArticleView {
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

impl engagement::Host for ArticleView {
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
        self.snap = None;
    }
}

impl quotes::Host for ArticleView {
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
        self.snap = None;
    }
}

impl replies::Host for ArticleView {
    fn replies(&self) -> &replies::Replies {
        &self.replies
    }
    fn replies_mut(&mut self) -> &mut replies::Replies {
        &mut self.replies
    }
    fn post(&self) -> Option<&Event> {
        Some(&self.ev)
    }
    fn on_event(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        self.landed(ev, cx)
    }
}

impl ArticleView {
    pub fn new(core: Arc<Core>, ev: Event, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        crate::theme::watch_list(cx, |v: &Self| &v.list);
        crate::timefmt::watch(cx); // repaint on mode/height change
        let data = article::parse(&ev).unwrap_or_else(|| article::ArticleData {
            title: "Untitled".into(),
            summary: String::new(),
            image: None,
            published_at: None,
            slug: String::new(),
        });
        let blocks: std::sync::Arc<[markdown::Block]> = markdown::blocks(&ev.content).into();
        let engagement = engagement::Engagement::new(&core);
        let reply_bar = {
            let (core, to) = (core.clone(), ev.clone());
            cx.new(|cx| Composer::reply_bar(core, to, cx))
        };
        cx.subscribe(&reply_bar, |this, _, _: &ReplySent, cx| this.refresh(cx))
            .detach();
        let mut view = Self {
            core,
            back_to_top: Default::default(),
            ev,
            data,
            profiles: HashMap::new(),
            replies: Default::default(),
            quotes: HashMap::new(),
            engagement,
            status: String::new(),
            error: None,
            reply_bar,
            snap: None,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            vis_start: 0,
            vis_end: 0,
            blocks,
        };
        // Mentions in the body resolve to @names, same as the feed and
        // thread panes (TODO(port): content.ts mentionPubkeys) — and the
        // author, for the byline.
        let ev = view.ev.clone();
        replies::want_names(&mut view, std::slice::from_ref(&ev), cx);
        view.name_bar(cx);
        // Zaps light the bolts wherever they were sent from.
        engagement::pump_wallet(&view.core, &cx.entity(), cx);
        view.want_media(cx);
        // The comment rows' avatar fetch/pin window: track the visible
        // range (notifications.rs set_scroll_handler, same shape) and let
        // render pin exactly those avatars.
        let this = cx.entity().downgrade();
        view.list
            .set_scroll_handler(move |ev: &ListScrollEvent, _w, cx| {
                let _ = this.update(cx, |r, cx| {
                    if r.back_to_top.scrolled(ev.visible_range.start) {
                        cx.notify();
                    }
                    let seen = (ev.visible_range.start, ev.visible_range.end);
                    if seen != (r.vis_start, r.vis_end) {
                        (r.vis_start, r.vis_end) = seen;
                        cx.notify();
                    }
                });
            });
        view.refresh(cx);
        view
    }

    /// Load the comments, or look for new ones.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        replies::pump(self.core.conversation(&self.ev), cx);
    }

    /// The reply box says who it answers.
    fn name_bar(&self, cx: &mut Context<Self>) {
        let name = self.name_for(&self.ev.pubkey);
        self.reply_bar
            .update(cx, |bar, cx| bar.name_reply(&name, cx));
    }

    /// Signing out with a comment half written: save it while there's
    /// still an account to save to.
    pub(crate) fn save_before_sign_out(&self, cx: &mut Context<Self>) {
        self.reply_bar
            .update(cx, |bar, cx| bar.save_before_sign_out(cx));
    }

    /// The first comment's row: after the title, byline, cover, the
    /// article's blocks and the comments' heading.
    fn first_comment(&self) -> usize {
        self.head_count() + self.blocks.len() + 1
    }

    fn head_count(&self) -> usize {
        2 + content::article_cover(&self.ev).is_some() as usize
    }

    /// The comments on screen, by index.
    fn rows_in_view(&self) -> std::ops::Range<usize> {
        let first = self.first_comment();
        self.vis_start.saturating_sub(first)..self.vis_end.saturating_sub(first)
    }

    /// The `e` key: open the first folded comments on screen.
    pub(crate) fn open_next_fold(&mut self, cx: &mut Context<Self>) {
        // Still above the comments: nothing folded is in view.
        if self.vis_end > self.first_comment() {
            replies::open_next_fold(self, self.rows_in_view(), cx);
        }
    }

    /// Queue fetches for the cover + every own-line image in the body.
    fn want_media(&self, cx: &mut Context<Self>) {
        let mut urls = content::media_urls_cached(&self.ev)
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        if let Some(image) = &self.data.image {
            urls.push(image.clone());
        }
        for block in self.blocks.iter() {
            if let markdown::Block::Image { url } = block {
                urls.push(url.clone());
            }
        }
        for url in urls {
            media::fetch(&self.core, url, cx.entity_id(), cx);
        }
    }

    fn landed(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        match ev {
            FeedEvent::Profiles(profiles) => {
                self.profiles
                    .extend(profiles.into_iter().map(|p| (p.pubkey, p)));
                self.snap = None;
                self.name_bar(cx);
            }
            FeedEvent::Replies(comments, profiles) => {
                self.profiles
                    .extend(profiles.into_iter().map(|p| (p.pubkey, p)));
                self.snap = None;
                self.error = None;
                replies::land(self, comments, cx);
            }
            FeedEvent::MoreReplies(older) => replies::landed_all(&mut self.replies, older),
            FeedEvent::Failed(e) => {
                self.error = Some(states::PaneError::transient("The comments", &e));
            }
            _ => {}
        }
        cx.notify();
    }

    fn name_for(&self, pk: &PublicKey) -> String {
        content::display_name(self.profiles.get(pk), pk)
    }
}

/// One list item: the reading column's width (content::COL_W — the same
/// measure every pane reads at; §1.2) + the block's bottom rhythm
/// (list items carry no gaps of their own; pads are theme::S steps).
pub(crate) fn block_item(el: Div, pad: f32) -> Div {
    div()
        .w_full()
        .max_w(px(content::COL_W))
        .pb(px(pad))
        .child(el)
}

/// Render one markdown block (the free fn stands behind the list's item
/// closure, which rebuilds items from data on each visible row). Generic
/// over the host view (content::body's shape): the composer's preview
/// renders its drafts through this same path, Nav emissions riding the
/// host entity — an image click opens the lightbox over the composer.
pub(crate) fn render_block<V: EventEmitter<Nav> + 'static>(
    block: markdown::Block,
    idx: usize,
    ctx: &content::Body,
    handle: &Entity<V>,
) -> AnyElement {
    match block {
        markdown::Block::Para(text) => block_item(
            md_flow(&text, theme::t_article(), false, ctx, handle),
            theme::S4,
        )
        .into_any_element(),
        markdown::Block::Heading(level, text) => {
            // The ladder sits UNDER the title (H1 just below it, deeper
            // levels stepping down to T_READER then T_BODY — no 14.5/14.0
            // stragglers off the type scale, §1.3); a little air ABOVE each
            // heading separates it from the paragraph it introduces — the
            // reading rhythm hangs on that gap (air on the S scale too).
            let size = [
                18.0,
                16.0,
                theme::t_article(),
                theme::t_article(),
                theme::t_body(),
                theme::t_body(),
            ][(level - 1).clamp(0, 5)];
            let top = [
                theme::S3,
                theme::S3,
                theme::S2,
                theme::S2,
                theme::S1,
                theme::S0,
            ][(level - 1).clamp(0, 5)];
            let head = div()
                .w_full()
                .pt(px(top))
                .font_family(theme::sans())
                .text_size(px(size))
                .line_height(relative(1.2))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::ink()))
                .child(text);
            block_item(head, theme::S3).into_any_element()
        }
        markdown::Block::Quote(text) => {
            let q = div()
                .w_full()
                .pl_3()
                .py_1()
                .border_l_2()
                .border_color(rgb(theme::hairline()))
                .child(md_flow(&text, theme::t_body(), true, ctx, handle));
            block_item(q, theme::S4).into_any_element()
        }
        markdown::Block::List { items, ordered } => {
            let mut list_el = div().w_full().flex().flex_col().gap_1();
            for (n, li) in items.into_iter().enumerate() {
                // A task item's marker is its checkbox: a stroke-drawn
                // square, the check riding the vermilion when done.
                let marker = if let Some(checked) = li.task {
                    div().flex_shrink_0().child(
                        div()
                            .mt(px(2.))
                            .size(px(13.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(rgb(theme::hairline()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.))
                            .text_color(rgb(if checked {
                                theme::vermilion()
                            } else {
                                theme::muted()
                            }))
                            .child(if checked { "✓" } else { "" }),
                    )
                } else if ordered {
                    div()
                        .font_family(theme::sans())
                        .text_size(px(theme::t_article()))
                        .text_color(rgb(theme::muted()))
                        .child(format!("{}.", n + 1))
                } else {
                    div()
                        .font_family(theme::sans())
                        .text_size(px(theme::t_article()))
                        .text_color(rgb(theme::muted()))
                        .child("·")
                };
                let body = md_flow(&li.text, theme::t_article(), false, ctx, handle);
                let body = if li.task == Some(true) {
                    // A checked task reads quiet — it's done.
                    div().opacity(0.65).child(body)
                } else {
                    body
                };
                list_el = list_el.child(div().w_full().flex().gap_2().child(marker).child(body));
            }
            block_item(list_el, theme::S4).into_any_element()
        }
        markdown::Block::Table { head, rows, aligns } => {
            // The grid: hairline row rules, the header semibold over a
            // slightly stronger rule; cells flow markdown like paragraphs.
            let ncol = head.len().max(1);
            let cell_el = |text: String, col: usize, header: bool| {
                let justify = match aligns.get(col) {
                    Some(markdown::Align::Center) => "center",
                    Some(markdown::Align::Right) => "right",
                    _ => "left",
                };
                let cell = md_flow(&text, theme::T_UI, false, ctx, handle);
                div()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .flex()
                    .when(justify == "center", |d| d.justify_center())
                    .when(justify == "right", |d| d.justify_end())
                    .when(header, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(cell)
            };
            let mut table = div()
                .w_full()
                .flex()
                .flex_col()
                .rounded(px(theme::R_EMBED))
                .border_1()
                .border_color(rgb(theme::hairline()))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .border_b_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::panel()))
                        .py_1()
                        .children(
                            head.into_iter()
                                .enumerate()
                                .map(|(c, h)| cell_el(h, c, true)),
                        ),
                );
            for mut row in rows {
                // Pad the body out to the header's column count (jagged
                // rows shouldn't shift the grid).
                row.resize(ncol, String::new());
                table = table.child(
                    div()
                        .w_full()
                        .flex()
                        .border_b_1()
                        .border_color(rgb(theme::hairline()))
                        .py_1()
                        .children(
                            row.into_iter()
                                .enumerate()
                                .map(|(c, cell)| cell_el(cell, c, false)),
                        ),
                );
            }
            // Pad the body out to the header's column count (jagged rows
            // shouldn't shift the grid).
            block_item(table, theme::S4).into_any_element()
        }
        markdown::Block::Code(text) => {
            let code = div()
                .id(SharedString::from(format!("code-{idx}")))
                .overflow_x_scroll()
                .w_full()
                .p_3()
                .rounded(px(theme::R_EMBED))
                .bg(rgb(theme::panel()))
                .font_family(theme::MONO)
                .text_size(px(theme::T_UI))
                .line_height(relative(1.35))
                .text_color(rgb(theme::ink()))
                .child(text);
            block_item(div().w_full().child(code), theme::S4).into_any_element()
        }
        markdown::Block::Break => {
            // An author's own <br>: a quiet spacer, not a rule.
            block_item(div().w_full().h(px(theme::S2)), 0.0).into_any_element()
        }
        markdown::Block::Rule => {
            let rule = div()
                .w_full()
                .py_1()
                .border_b_1()
                .border_color(rgb(theme::hairline()));
            block_item(rule, theme::S4).into_any_element()
        }
        markdown::Block::Image { url } => {
            let room = crate::room::of(handle.entity_id()).0;
            block_item(image_tile(&url, ctx.media, room), theme::S4).into_any_element()
        }
    }
}

/// One markdown paragraph through the word flow: markdown spans carry the
/// styling; plain words classify as entities (urls, mentions) exactly like
/// note bodies. Link spans wrap as one unit — a link is one word to the
/// reader's eye anyway. (Line height 1.35: long-form serif needs the air —
/// the note cards' 1.2 is for short bursts.) Generic over the host view
/// (render_block's shape) — the composer's preview shares it.
pub(crate) fn md_flow<V: EventEmitter<Nav> + 'static>(
    para: &str,
    size: f32,
    quiet: bool,
    ctx: &content::Body,
    handle: &Entity<V>,
) -> Div {
    let mut flow = div().w_full().flex().flex_wrap().gap_1();
    for span in markdown::spans(para) {
        // A <br> span: a full-width spacer — flex-wrap pushes the rest of
        // the flow to the next line (the web's literal line break).
        if span.br {
            flow = flow.child(div().w_full().h(px(theme::S1)));
            continue;
        }
        let is_link = span.link.is_some();
        let label = span.text.clone();
        let styled = |text: String| {
            div()
                .font_family(if span.code {
                    gpui::SharedString::new_static(theme::MONO)
                } else {
                    theme::sans()
                })
                .text_size(px(if span.code { size * 0.88 } else { size }))
                .line_height(relative(1.35))
                .text_color(rgb(if quiet || is_link {
                    theme::muted()
                } else {
                    theme::ink()
                }))
                .when(span.bold, |d| d.font_weight(FontWeight::BOLD))
                .when(span.italic, |d| d.italic())
                .when(span.strike, |d| d.line_through())
                .when(is_link || span.code, |d| d.underline())
                .child(text)
        };
        match span.link {
            Some(url) => {
                let id = SharedString::from(format!("mdlink-{label}-{url}"));
                let openable = crate::views::content::web_url(&url);
                flow = flow.child(styled(label).id(id).cursor_pointer().on_click(
                    move |_, _, cx| {
                        if openable {
                            cx.open_url(&url);
                        }
                    },
                ));
            }
            None => {
                // Plain words ride the entity classifier: bare urls and
                // npub mentions stay clickable inside styled runs.
                for word in span.text.split_whitespace() {
                    let (core, punct) = content::split_trailing(word);
                    match content::classify_token(core) {
                        content::Tok::Word(w) => {
                            flow = flow.child(styled(if punct.is_empty() {
                                w
                            } else {
                                format!("{w}{punct}")
                            }));
                        }
                        tok => {
                            flow =
                                flow.child(content::token_el(tok, punct, core.len(), ctx, handle));
                        }
                    }
                }
            }
        }
    }
    flow
}

/// One image tile: the media frame at a fixed reading height — media_tile
/// semantics, fed by the shared cache. (pub(crate): the composer's article
/// preview renders its cover with the same tile.)
/// An article's picture or cover (#98): its whole shape in the pane's
/// width (`room`, less the frame's padding), never cropped and never
/// enlarged past its own size. An article shows tall pictures whole.
pub(crate) fn image_tile(url: &str, snap: &media::Snapshot, room: f32) -> Div {
    let png = snap.png(url);
    let pb = content::picture_box(
        (room - 32.0).max(120.0),
        snap.size(url),
        snap.original(url),
        true,
    );
    let frame = div()
        .w(px(pb.w))
        .max_w_full()
        .h(px(pb.h))
        .flex_none()
        .overflow_hidden()
        .rounded(px(theme::R_EMBED))
        .border_1()
        .border_color(rgb(theme::hairline()))
        .bg(rgb(theme::panel()));
    match png {
        Some(png) => frame.child(img(png).size_full().object_fit(gpui::ObjectFit::Contain)),
        None => frame,
    }
}

impl Render for ArticleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = cx.entity();
        let first_comment = self.first_comment();
        // #97: a comment just collapsed with its start off-screen.
        let replies = &self.replies;
        super::long_note::back_to_start(handle.entity_id(), &self.list, |id| {
            replies.position(id).map(|i| i + first_comment)
        });
        let media = media::Snapshot::new(cx);
        let snap = self.snap.get_or_insert_with(|| Snap {
            profiles: Arc::new(self.profiles.clone()),
            quotes: Arc::new(self.quotes.clone()),
            engagement: Arc::new(self.engagement.clone()),
        });
        let (profiles, quotes) = (snap.profiles.clone(), snap.quotes.clone());
        let engagement = snap.engagement.clone();
        let drawn = replies::draw(self, quotes.clone(), profiles.clone(), engagement, cx);

        // Data the item closure rebuilds elements from (AnyElement isn't
        // Clone — the thread pane's closure does the same dance).
        let title = self.data.title.clone();
        let author_pk = self.ev.pubkey;
        let author = self.name_for(&author_pk);
        let author_pic = self
            .profiles
            .get(&author_pk)
            .map(|p| p.picture.clone())
            .unwrap_or_default();
        // Evicted media comes back on render (thread.rs render, same
        // shape — fetch is a silent no-op for entries the cache holds, and
        // only a landing notifies, so no render loop): the byline avatar,
        // the cover, and every body image. A long read outlives the
        // cache's photo budget; without the sweep an evicted mid-article
        // image stayed dark for good (want_media only ran at construction).
        // The markdown parses once, at construction: the sweep and the
        // render list share the `blocks` field (render used to re-block
        // the whole article per repaint, and the sweep re-ran the scan).
        let cover = content::article_cover(&self.ev);
        let blocks = std::sync::Arc::clone(&self.blocks);
        let head_count = self.head_count();
        let comments_base = first_comment - 1;
        if !author_pic.is_empty() {
            media::fetch(&self.core, author_pic.clone(), cx.entity_id(), cx);
        }
        if let Some(url) = &cover {
            media::fetch(&self.core, url.clone(), cx.entity_id(), cx);
        }
        for url in content::media_urls_cached(&self.ev).iter().cloned() {
            media::fetch(&self.core, url, cx.entity_id(), cx);
        }
        // The og card's thumbnail paints preview.image — a URL the parse
        // never knew; re-request it like any picture (long-read flash
        // recovery below repins the same set).
        for url in content::og_image_urls(&self.ev) {
            media::fetch(&self.core, url, cx.entity_id(), cx);
        }
        for block in blocks.iter() {
            if let markdown::Block::Image { url } = block {
                media::fetch(&self.core, url.clone(), cx.entity_id(), cx);
            }
        }
        // The long-read flash (media.rs's idle-pane eviction): a reader
        // sits minutes on one article — renders stop, the grace window
        // expires, and foreign landings evict exactly the images on
        // screen. Pin this render's set, release the previous one's
        // (the feed's window discipline): the set is fixed per article,
        // so after the first render every pin is a no-op. EVERYTHING the
        // pane paints pins: the byline avatar rode unpinned once (the
        // render fetched it, the idle fetch never came, the burst took
        // it) — the articles page's disappearing image.
        let mut painted: Vec<String> = content::media_urls_cached(&self.ev)
            .iter()
            .cloned()
            .collect();
        if !author_pic.is_empty() {
            painted.push(author_pic.clone());
        }
        if let Some(c) = &cover
            && !c.is_empty()
            && !painted.contains(c)
        {
            painted.push(c.clone());
        }
        for block in blocks.iter() {
            if let markdown::Block::Image { url } = block
                && !url.is_empty()
                && !painted.contains(url)
            {
                painted.push(url.clone());
            }
        }
        painted.extend(replies::want_visible(self, self.rows_in_view(), cx));
        media::repin(cx.entity_id(), painted, cx);
        // Mode-aware stamp; ensure refines Block mode from the bridge
        // (render-path spawns are silent no-ops when cached — media.rs's
        // eviction re-request is the same pattern).
        let published = self.data.published_at.map(|ts| {
            crate::timefmt::ensure(ts, cx);
            crate::timefmt::stamp(ts, cx)
        });
        // Reading time at ~220 wpm (content.ts's readingMinutes rate).
        let minutes = self.ev.content.split_whitespace().count() / 220 + 1;
        let item_count = first_comment + self.replies.len();
        if self.list.item_count() != item_count || self.replies.changed() {
            // Comments landing must not move the reader (#100).
            self.replies.relist(&self.list, first_comment, item_count);
        }
        let anchor_emoji = content::body_parse(&self.ev).emoji.clone();
        let show_pill = self.back_to_top.observe(&self.list);
        let pill_handle = cx.entity();

        let posts = div()
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().flex().justify_center().child(
                    // list() has no intrinsic height — it must be told to
                    // fill its container or it lays out at 0px and paints
                    // nothing (the feed carries the same comment).
                    list(self.list.clone(), move |idx, _w, cx| {
                        let body_ctx = content::Body {
                            media: &media,
                            quotes: &quotes,
                            profiles: &profiles,
                            // The article's own emoji map (the anchor's
                            // tags); the comment rows below resolve their
                            // per-comment maps in their arm.
                            emoji: anchor_emoji.clone(),
                        };
                        match idx {
                            0 => block_item(
                                div()
                                    .w_full()
                                    .font_family(theme::title_serif())
                                    // Display serif for the h1 (spec
                                    // §1.3: 17–20; top of the ladder).
                                    .text_size(px(20.0))
                                    .line_height(relative(1.25))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ink()))
                                    .child(title.clone()),
                                theme::S3,
                            )
                            .into_any_element(),
                            1 => block_item(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(media::avatar(&media, &author_pic, &author, 24.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_baseline()
                                            .gap_2()
                                            .text_size(px(theme::T_UI))
                                            .text_color(rgb(theme::muted()))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(theme::ink()))
                                                    .child(author.clone()),
                                            )
                                            .children(published.clone().map(|t| {
                                                // The timestamp is
                                                // the third mode
                                                // toggle (timefmt.rs):
                                                // tap cycles.
                                                div()
                                                    .id("reader-published")
                                                    .cursor_pointer()
                                                    .on_click(|_, _, cx| crate::timefmt::cycle(cx))
                                                    .child(format!("· {t}"))
                                            }))
                                            .child(format!("· {minutes} min read")),
                                    ),
                                theme::S5,
                            )
                            .into_any_element(),
                            2 if cover.is_some() => block_item(
                                image_tile(
                                    cover.as_deref().unwrap_or(""),
                                    &media,
                                    crate::room::of(handle.entity_id()).0,
                                ),
                                theme::S5,
                            )
                            .into_any_element(),
                            i if i == comments_base => {
                                handle.update(cx, |view, cx| view.comments_heading(cx))
                            }
                            i if i > comments_base => drawn.row(i - first_comment, cx),
                            i => render_block(
                                blocks[i - head_count].clone(),
                                i - head_count,
                                &body_ctx,
                                &handle,
                            ),
                        }
                    })
                    .w_full()
                    .max_w(px(content::COL_W))
                    .h_full(),
                ),
            )
            .when(show_pill, |d| {
                d.child(super::back_to_top::button("article-top", move |_, cx| {
                    pill_handle.update(cx, |view, cx| view.scroll_top(cx));
                }))
            });
        // The reply box sits under the list, not over it, so it never
        // covers a comment.
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .child(posts)
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .max_w(px(content::COL_W))
                    .border_t_1()
                    .border_color(rgb(theme::hairline()))
                    .child(self.reply_bar.clone()),
            )
    }
}

impl ArticleView {
    /// "Comments", how many, and whether there are more.
    fn comments_heading(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let handle = cx.entity();
        let quiet = |text: String| {
            div()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(text)
        };
        let title = match self.replies.count {
            0 => "Comments".to_string(),
            n => format!("Comments · {n}"),
        };
        let state = if !self.replies.is_empty() || self.error.is_some() {
            None
        } else if self.replies.loaded {
            Some("No comments yet.".to_string())
        } else {
            Some("Loading comments…".to_string())
        };
        let error = self.error.clone().map(|err| {
            let (retry, dismiss) = (handle.clone(), handle.clone());
            states::error_strip(
                &err,
                move |_, _, cx| {
                    retry.update(cx, |view, cx| {
                        view.refresh(cx);
                        cx.notify();
                    })
                },
                move |_, _, cx| {
                    dismiss.update(cx, |view, cx| {
                        view.error = None;
                        cx.notify();
                    })
                },
            )
        });
        let status = (!self.status.is_empty()).then(|| quiet(self.status.clone()));
        let heading = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(theme::T_UI))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::ink()))
                    .child(title),
            )
            .children(status)
            .children(state.map(quiet))
            .children(replies::older_line(self, &handle))
            .children(error);
        block_item(heading, theme::S3).into_any_element()
    }

    /// Back to the title (#101): the round button, or the Home key.
    pub fn scroll_top(&mut self, cx: &mut Context<Self>) {
        self.back_to_top.jump_to_top(&self.list);
        cx.notify();
    }
}
