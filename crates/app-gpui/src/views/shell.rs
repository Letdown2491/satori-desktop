//! The window shell: header + navigation stack over the views.
//!
//! TODO(port): crates/app/src/shell.rs (AdwNavigationSplitView + header bar)
//! and main.rs Escape-to-back — P1. The GTK sidebar collapses for now; the
//! sumi-e header carries back/title until P1's sidebar pass. Escape-to-back is
//! ported as a root key-down listener (gpui actions land with the composer in
//! P2, when there are more keys to bind).

use std::str::FromStr;
use std::sync::Arc;

use crate::a11y::A11y;
use gpui::{
    AnyElement, AnyView, App, ClickEvent, Context, Div, DragMoveEvent, Entity, EventEmitter,
    FocusHandle, Focusable, KeyDownEvent, ObjectFit, Pixels, Point, Render, ScrollHandle,
    SharedString, Stateful, Window, anchored, deferred, div, img, prelude::*, px, rgb,
};
use nostr::prelude::*;
use satori_core::manager::{Core, FeedEvent, Profile, PublishEvent};

use super::{
    composer::{Composer, ReplySent, Surface},
    content,
    drafts::DraftsView,
    edit_profile::EditProfileView,
    feed::{Feed, FeedType},
    lists::ListsView,
    nav::Nav,
    nav::WalletTab,
    network::NetworkView,
    notifications::NotificationsView,
    payto::PaymentCard,
    post_menu,
    profile::ProfileView,
    reader::ArticleView,
    search::SearchView,
    settings::SettingsView,
    states,
    thread::ThreadView,
    wallet::WalletView,
    wire::WireView,
    zap::ZapSheet,
};
use crate::{icons, input::Input, media, theme};

impl Pane {
    /// Release the pane's media pins (shell.back: the pane is about to
    /// drop — its pin set must drop with it; D60's close path). The
    /// registry is owner-keyed (D62), so the release is the owner key —
    /// urls still pinned by another surface ride on.
    fn release_media(&self, cx: &mut Context<Shell>) {
        media::release(self.id(), cx);
        crate::room::forget(self.id());
    }

    /// The pane's entity id: which home feed or column a Nav came from.
    fn id(&self) -> gpui::EntityId {
        match self {
            Pane::Feed(e) | Pane::Typed(e) | Pane::Hashtag(e) | Pane::Bookmarks(e) => e.entity_id(),
            Pane::Thread(e) => e.entity_id(),
            Pane::Profile(e) => e.entity_id(),
            Pane::Drafts(e) => e.entity_id(),
            Pane::Lists(e) => e.entity_id(),
            Pane::Network(e) => e.entity_id(),
            Pane::Notifications(e) => e.entity_id(),
            Pane::Search(e) => e.entity_id(),
            Pane::Article(e) => e.entity_id(),
            Pane::EditProfile(e) => e.entity_id(),
            Pane::Settings(e) => e.entity_id(),
            Pane::Composer(e) => e.entity_id(),
            Pane::Wallet(e) => e.entity_id(),
            Pane::Wire(e) => e.entity_id(),
        }
    }
}

#[derive(Clone)]
pub enum Pane {
    Feed(Entity<Feed>),
    /// Follows of one type (D161) — a second Feed entity, one type of post.
    Typed(Entity<Feed>),
    /// A hashtag timeline — a third Feed entity in hashtag mode (Phase 2 §4.2).
    Hashtag(Entity<Feed>),
    Thread(Entity<ThreadView>),
    Profile(Entity<ProfileView>),
    /// The profile edit form (D38) — the own-profile header's button.
    EditProfile(Entity<EditProfileView>),
    /// The Bookmarks page (D38's own set, D81 split from the Library):
    /// a Feed in Bookmarks mode.
    Bookmarks(Entity<Feed>),
    /// The Drafts page (D81): the synced encrypted drafts (NIP-78).
    Drafts(Entity<DraftsView>),
    /// The Lists page (D81): the own NIP-51 lists.
    Lists(Entity<ListsView>),
    /// The Network page (D83): followers seen / following / muted, the
    /// per-row follow+mute management the profile pages couldn't scale to.
    Network(Entity<NetworkView>),
    Notifications(Entity<NotificationsView>),
    Search(Entity<SearchView>),
    Settings(Entity<SettingsView>),
    Article(Entity<ArticleView>),
    Composer(Entity<Composer>),
    /// The NWC wallet connect pane (D20).
    Wallet(Entity<WalletView>),
    /// The live-wire relay column (D68's kind expansion): ONE relay,
    /// subscribed directly, since-launch traffic only.
    Wire(Entity<WireView>),
}

/// The columns workspace's hard cap (D68): six streams is the owner's
/// budget — horizontal scrolling removed the width pressure (PR #73),
/// and six stays well inside the live-receiver and on-screen-pin
/// surface the audits flagged.
const COLUMN_CAP: usize = 6;

/// Per-column width bounds (phase 2 resize): narrower than this a
/// stream is unreadable, wider than this it starves the row.
const COL_MIN_W: f32 = 280.0;
const COL_MAX_W: f32 = 960.0;

/// The drill stack's cap (D67's watch item, closed in D68 phase 3):
/// each stacked pane pins its own notes, quotes and engagement maps
/// for the session; deep nav must not ratchet. Past the cap the
/// OLDEST drill drops (media released with it). The drop is an
/// eviction, not a navigation: back()'s pop semantics (the
/// edit-profile refresh) don't run, though a composer still saves its
/// draft (D127) — a trail deep
/// enough to hit this means twelve panes were left unattended. The
/// base feed (single-pane stack[0]) never drops.
const PANE_CAP: usize = 12;

/// A type's icon: a narrow column's type tab, and the + menu's.
fn type_glyph(which: FeedType, color: u32) -> AnyElement {
    match which {
        FeedType::Notes => icons::stream_icon(color).into_any_element(),
        FeedType::Articles => icons::article_icon(color).into_any_element(),
        FeedType::Photos => icons::photo_icon(color).into_any_element(),
        FeedType::Videos => icons::film_icon(color).into_any_element(),
        FeedType::Polls => icons::poll_icon(color).into_any_element(),
    }
}

/// The stream kinds a column can pin (D68): the ambient surfaces, the
/// hashtag stream (phase 2, pinned from the hashtag drill's title row),
/// and the kind expansion (owner call): @user columns (the profile
/// drill's timeline as a Feed in author mode) and live-wire relay
/// columns (one relay, since-launch traffic — v1 of relay columns; the
/// store-attribution version is documented as the "real" one). The
/// parameterized kinds carry their persistence tag: the author's
/// pubkey hex, the relay's URL.
#[derive(Clone, PartialEq)]
enum ColumnKind {
    Feed,
    Typed(FeedType),
    Notifications,
    Search,
    /// A hashtag, of one type or all (#129).
    Hashtag(String, Option<FeedType>),
    Author(PublicKey),
    Relay(String),
}

/// Where a home feed's posts come from (#129, docs/design.md Home): the
/// source menu's choices in 0.18. Lists, Extended and hashtag sets
/// follow with #95.
#[derive(Clone, PartialEq, Debug)]
enum Source {
    Follows,
    Hashtag(String),
    Relay(String),
}

impl Source {
    /// Its name in a feed's title and the source menu: a relay by its host.
    fn label(&self) -> String {
        match self {
            Source::Follows => "Follows".into(),
            Source::Hashtag(tag) => format!("#{tag}"),
            Source::Relay(url) => url
                .trim_start_matches("wss://")
                .trim_start_matches("ws://")
                .trim_end_matches('/')
                .to_string(),
        }
    }

    fn icon(&self, color: u32) -> AnyElement {
        match self {
            Source::Follows => icons::stream_icon(color).into_any_element(),
            Source::Hashtag(_) => icons::hash_icon(color).into_any_element(),
            Source::Relay(_) => icons::wire_icon(color).into_any_element(),
        }
    }

    /// Its saved shape (prefs `recent_sources`).
    fn pref(&self) -> Option<crate::prefs::ColumnPref> {
        let (kind, tag) = match self {
            Source::Follows => return None,
            Source::Hashtag(tag) => ("hashtag", tag.clone()),
            Source::Relay(url) => ("relay", url.clone()),
        };
        Some(crate::prefs::ColumnPref {
            kind: kind.into(),
            tag: Some(tag),
            width: None,
            ty: None,
        })
    }

    fn from_pref(pref: &crate::prefs::ColumnPref) -> Option<Self> {
        match (pref.kind.as_str(), pref.tag.as_deref()) {
            ("hashtag", Some(tag)) => Some(Source::Hashtag(tag.to_string())),
            ("relay", Some(url)) if satori_core::net_guard::routable_relay(url) => {
                Some(Source::Relay(url.to_string()))
            }
            _ => None,
        }
    }
}

/// Which feed a header menu belongs to (#129, D161): the single-pane
/// home, or a column.
#[derive(Clone, Copy, PartialEq, Debug)]
enum FeedTarget {
    Home,
    Column(usize),
}

/// The element ids of a feed's header controls.
fn target_key(target: FeedTarget) -> String {
    match target {
        FeedTarget::Home => "home".to_string(),
        FeedTarget::Column(i) => format!("col-{i}"),
    }
}

/// Columns narrower than this show the type tabs as icons (D162).
const TABS_AS_ICONS_BELOW: f32 = 440.0;

/// How many other choices a home feed or column keeps alive, so switching
/// back returns the reader where they were (#129).
const STASH_CAP: usize = 4;

/// A home's or column's other recent sources and types, still alive
/// (#129): switching back to one returns the reader where they were.
/// Past [`STASH_CAP`] the oldest goes, and its media is released.
#[derive(Default)]
struct Stash(Vec<(ColumnKind, Pane)>);

impl Stash {
    /// Take out the pane kept for `kind`, if there is one.
    fn take(&mut self, kind: &ColumnKind) -> Option<Pane> {
        let at = self.0.iter().position(|(k, _)| k == kind)?;
        Some(self.0.remove(at).1)
    }

    /// Keep a pane the reader switched away from.
    fn keep(&mut self, kind: ColumnKind, pane: Pane, cx: &mut Context<Shell>) {
        self.0.push((kind, pane));
        if self.0.len() > STASH_CAP {
            let (_, dropped) = self.0.remove(0);
            dropped.release_media(cx);
        }
    }

    /// Drop every kept pane and release its media.
    fn release(&mut self, cx: &mut Context<Shell>) {
        for (_, pane) in self.0.drain(..) {
            pane.release_media(cx);
        }
    }

    /// The kept choices, the most recent first.
    fn newest_first(&self) -> impl Iterator<Item = &ColumnKind> {
        self.0.iter().rev().map(|(kind, _)| kind)
    }
}

/// Hashtags and relays the source menu remembers.
const RECENT_CAP: usize = 6;

impl ColumnKind {
    fn label(&self) -> SharedString {
        match self {
            ColumnKind::Feed => "Home".into(),
            ColumnKind::Typed(which) => which.label().into(),
            ColumnKind::Notifications => "Notifications".into(),
            ColumnKind::Search => "Search".into(),
            ColumnKind::Hashtag(tag, _) => format!("#{tag}").into(),
            // The author column resolves its label through the profile
            // cache at render (Shell::column_label); the hex is the
            // fallback face.
            ColumnKind::Author(pk) => pk.to_string().into(),
            ColumnKind::Relay(url) => url.into(),
        }
    }

    fn icon(&self, color: u32) -> AnyElement {
        match self {
            ColumnKind::Feed => icons::stream_icon(color).into_any_element(),
            ColumnKind::Typed(which) => type_glyph(*which, color),
            ColumnKind::Notifications => icons::bell_icon(color).into_any_element(),
            ColumnKind::Search => icons::search_icon(color).into_any_element(),
            ColumnKind::Hashtag(..) => icons::hash_icon(color).into_any_element(),
            ColumnKind::Author(_) => icons::at_icon(color).into_any_element(),
            ColumnKind::Relay(_) => icons::wire_icon(color).into_any_element(),
        }
    }

    /// The persistence key (prefs.json `columns.cols[].kind`).
    fn key(&self) -> &'static str {
        match self {
            ColumnKind::Feed => "feed",
            ColumnKind::Typed(which) => which.key(),
            ColumnKind::Notifications => "notifications",
            ColumnKind::Search => "search",
            ColumnKind::Hashtag(..) => "hashtag",
            ColumnKind::Author(_) => "author",
            ColumnKind::Relay(_) => "relay",
        }
    }

    /// The parameterized variants' tag (the persistence tag + the dedupe
    /// key): the hashtag's tag, the author's pubkey hex, the relay's URL.
    fn tag(&self) -> Option<String> {
        match self {
            ColumnKind::Hashtag(tag, _) => Some(tag.clone()),
            ColumnKind::Author(pk) => Some(pk.to_string()),
            ColumnKind::Relay(url) => Some(url.clone()),
            _ => None,
        }
    }

    /// A hashtag column's type, saved beside its tag (#129). A follows
    /// column's type is its kind.
    fn ty(&self) -> Option<FeedType> {
        match self {
            ColumnKind::Hashtag(_, ty) => *ty,
            _ => None,
        }
    }

    /// The source and type of a home feed or column (#129); None for the
    /// other surfaces (notifications, search, an author).
    fn choice(&self) -> Option<(Source, Option<FeedType>)> {
        match self {
            ColumnKind::Feed => Some((Source::Follows, None)),
            ColumnKind::Typed(which) => Some((Source::Follows, Some(*which))),
            ColumnKind::Hashtag(tag, ty) => Some((Source::Hashtag(tag.clone()), *ty)),
            ColumnKind::Relay(url) => Some((Source::Relay(url.clone()), None)),
            _ => None,
        }
    }

    /// The feed for a source and type. A follows feed of one type is its
    /// own feed (the old Browse page), so it keeps its place. Relays can't
    /// be filtered yet.
    fn of_choice(source: &Source, ty: Option<FeedType>) -> Self {
        match (source, ty) {
            (Source::Follows, None) => ColumnKind::Feed,
            (Source::Follows, Some(which)) => ColumnKind::Typed(which),
            (Source::Hashtag(tag), ty) => ColumnKind::Hashtag(tag.clone(), ty),
            (Source::Relay(url), _) => ColumnKind::Relay(url.clone()),
        }
    }

    /// Its saved shape (prefs `columns.cols[]` and `home`).
    fn pref(&self, width: Option<f32>) -> crate::prefs::ColumnPref {
        crate::prefs::ColumnPref {
            kind: self.key().to_owned(),
            tag: self.tag(),
            width,
            ty: self.ty().map(|b| b.key().to_owned()),
        }
    }

    /// The + menu's kinds, in order (D163). A feed column can be added
    /// any number of times, since each picks its own source and type in
    /// its title; Notifications and Search once each.
    const MENU: [ColumnKind; 3] = [
        ColumnKind::Feed,
        ColumnKind::Notifications,
        ColumnKind::Search,
    ];
}

/// One pinned column of the workspace (D68): a stream surface living
/// OUTSIDE the navigation stack — its own pane entity, pumping and
/// scrolling independently. Detail views never land here; they stack
/// over the whole workspace (D68's drill-in rule).
struct Column {
    kind: ColumnKind,
    pane: Pane,
    /// The column's other recent sources and types, still alive (#129).
    stash: Stash,
    /// Per-column width px (phase 2 drag handle); None = the flexible
    /// default (equal share capped at the reading column).
    width: Option<f32>,
}

/// A column drag's payload (phase 2 reorder): the source index and the
/// header label for the ghost chip.
#[derive(Clone)]
struct ColumnDrag {
    from: usize,
    label: SharedString,
}

/// A width handle drag's payload (phase 2 resize): which column.
#[derive(Clone, Copy)]
struct WidthDrag {
    col: usize,
}

/// The drag ghost: a small labeled chip riding the cursor (phase 2).
struct DragGhost {
    label: SharedString,
}

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::vermilion()))
            .bg(rgb(theme::washi()))
            .text_size(px(theme::T_UI))
            .text_color(rgb(theme::ink()))
            .child(self.label.clone())
    }
}

/// Shell-to-root events. The root subscribes at both shell-creation sites
/// (startup session resume and Login::Approved) — today only the sign-out
/// handoff, which swaps the window back to the login doors.
#[derive(Debug)]
pub enum ShellEvent {
    SignedOut,
}

/// The open post menu (D146): the post, where it opened, and whether
/// Delete has been clicked once (it asks, the way Sign out does).
/// A picture's or video's menu (#128): Save, and Copy address.
struct MediaMenu {
    url: String,
    video: bool,
    at: Point<Pixels>,
}

/// A video being saved (#128): its file name, progress and a way to stop.
struct VideoSave {
    name: String,
    done: u64,
    total: Option<u64>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct PostMenu {
    ev: Event,
    at: Point<Pixels>,
    delete_armed: bool,
}

/// How long a menu action's confirmation stays up.
const NOTICE_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// How long a newly added column stays highlighted, so the reader sees
/// where the row scrolled to (D163).
const FRESH_COLUMN_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

/// State of the shell's undo toast: the held token + its deadline, or the
/// terminal whisper (undone) / sticky error.
struct HoldToast {
    token: u64,
    deadline: std::time::Instant,
    undone: bool,
    err: Option<String>,
}

pub struct Shell {
    core: Arc<Core>,
    focus: FocusHandle,
    /// First render claims keyboard focus for the shell handle — without it
    /// nothing is focused and the N/escape shortcuts are dead until a click.
    focused_once: bool,
    /// Set when a pane was popped: the popped pane's Input may still hold
    /// window focus, dead-keying the shell until the next render refocuses.
    refocus: bool,
    /// The lightbox overlay — full-screen image viewer over any pane
    /// (lightbox.rs: Esc/‹/› keys, click closes).
    lightbox: Option<(Vec<String>, usize)>,
    /// The sharper copy the open lightbox picture is shown from, when the
    /// window needs more than the display copy (#128). Forgotten the
    /// moment the lightbox moves on or closes.
    lightbox_sharp: Option<String>,
    /// The video overlay (Phase 3) — full-screen player over any pane:
    /// the URL + its imeta mime (the inline gate rode the Nav).
    /// The full-screen video: its address, and whether it came from a
    /// post's player (#99), so it can go back there still playing.
    video_overlay: Option<(String, bool)>,
    /// The zap amount sheet (bolt hold / right-click) — a floating card
    /// over the pane, not a page: zapping never costs you your place.
    zap_overlay: Option<Entity<ZapSheet>>,
    /// The payment card (#138), opened from a payment target chip on a
    /// profile or in the zap sheet; it floats above the zap sheet.
    pay_overlay: Option<Entity<PaymentCard>>,
    /// People zapped from their profile, until we know how it went.
    zapped_people: std::collections::HashSet<String>,
    /// The reply sheet (#21) — the COMPOSER in reply mode floating in a
    /// card (its tab strip is already suppressed for replies): the quick
    /// surface carries everything a note compose does — attachments,
    /// alt text, preview, schedule.
    reply_overlay: Option<Entity<Composer>>,
    /// The undo window's floating toast (compose.ts undo-toast): the
    /// composer pops on Held, so the countdown lives HERE, over any pane.
    /// Undone flashes briefly; a Failed error sticks until the next try.
    hold: Option<HoldToast>,
    /// The post menu (D146), when open.
    post_menu: Option<PostMenu>,
    media_menu: Option<MediaMenu>,
    video_save: Option<VideoSave>,
    /// A post menu action's one-line confirmation ("Copied link"), with
    /// when it appeared; it clears after [`NOTICE_FOR`].
    notice: Option<(String, std::time::Instant)>,
    /// Bell dot: anything newer than the read-state high-water? Polled every
    /// 90s like the GTK shell (poll_notif); cleared when the pane opens.
    notif_unread: bool,
    /// D36's honesty state (research §3.4): pending outbox items — notes
    /// signed and saved but not yet ACKed by any relay. A quiet pill, not
    /// an error (D26's split); the drainer owns the retries.
    outbox_pending: usize,
    /// The signer bar (D103): the last sign failed on transport — the
    /// bunker is unreachable. Amber, status-only; sign_report clears it.
    signer_down: bool,
    /// The rail's live dot left (D56): the failure mode it covered is
    /// either self-healed (the suspend watchdog recycles the sockets) or
    /// discovered at the point of action (publish/zap whispers). The
    /// durable diagnostics live in the settings pane's relay-health rows.
    stack: Vec<Pane>,
    /// The columns workspace (D68): pinned stream surfaces shown while
    /// `columns_on` AND the drill stack is empty. Toggled from the rail
    /// (or `c`); the layout persists in Phase 2.
    columns_on: bool,
    columns: Vec<Column>,
    /// The focused column: owns Esc's target, the j/k feed cursor and
    /// the rail's stream-spot ticking while the workspace is up.
    focused_col: usize,
    /// The add-column menu's open flag (the workspace's + affordance).
    add_menu: bool,
    /// The me menu's open flag (D78): the avatar's click opens the user's
    /// own surfaces — profile, bookmarks, drafts, lists. Sign-out lives
    /// here too (D101): the row is two-step armed — first click asks,
    /// second signs out, any close disarms (a fat-finger next to
    /// Network must not cost a re-login).
    me_menu: bool,
    /// A feed's source menu is open, and which feed's (#129, D162).
    header_menu: Option<FeedTarget>,
    /// The column just added, highlighted for a moment (D163).
    fresh_col: Option<usize>,
    /// The single-pane home's source and type (#129): `stack[0]`'s kind.
    home: ColumnKind,
    /// The home's other recent sources and types, still alive (#129).
    home_stash: Stash,
    /// The source menu's hashtag and relay fields (#129).
    src_tag_input: Entity<Input>,
    src_relay_input: Entity<Input>,
    me_signout_armed: bool,
    /// The column a drag is over right now (phase 2 reorder cue): its
    /// header lights vermilion; cleared on drop.
    reorder_over: Option<usize>,
    /// The workspace row's horizontal scroll (the columns keep their
    /// measure and the row scrolls — the owner's amendment to D68's
    /// collapse fork); h/l and focus moves scroll the target in view.
    row_scroll: ScrollHandle,
    /// The + menu's hashtag and relay-URL inputs (the kind expansion):
    /// type a tag or a wss:// URL, tap Add, the column pins.
    tag_input: Entity<Input>,
    relay_input: Entity<Input>,
    /// The signed-in identity: the rail's top mark is the user's avatar
    /// (replacing the ensō as the home glyph).
    me: Option<PublicKey>,
    me_profile: Option<Profile>,
}

impl Shell {
    pub fn new(core: Arc<Core>, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        crate::video::watch(cx); // repaint on player open/toggle/close
        // The base pane rides the same Nav dispatch as every stacked one
        // (subscribe_pane below) — the hand-written match that used to live
        // here was the forgot-one-copy trap: the next Nav variant would
        // have worked on every pane except the feed. The subscribe is
        // rebuilt below the literal, where `self` methods are borrowable.
        // The home's source and type are remembered on this device (#129).
        let home = crate::prefs::home_choice()
            .and_then(|pref| Self::kind_from_pref(&pref))
            .filter(|kind| kind.choice().is_some())
            .unwrap_or(ColumnKind::Feed);
        let mut shell = Self {
            core,
            focus: cx.focus_handle(),
            focused_once: false,
            refocus: false,
            lightbox: None,
            lightbox_sharp: None,
            video_overlay: None,
            zap_overlay: None,
            pay_overlay: None,
            zapped_people: std::collections::HashSet::new(),
            reply_overlay: None,
            hold: None,
            post_menu: None,
            media_menu: None,
            video_save: None,
            notice: None,
            notif_unread: false,
            outbox_pending: 0,
            signer_down: false,
            stack: vec![],
            columns_on: false,
            columns: Vec::new(),
            focused_col: 0,
            add_menu: false,
            me_menu: false,
            header_menu: None,
            fresh_col: None,
            home,
            home_stash: Stash::default(),
            src_tag_input: cx.new(|cx| Input::single_line("#", cx)),
            src_relay_input: cx.new(|cx| Input::single_line("wss://…", cx)),
            me_signout_armed: false,
            reorder_over: None,
            row_scroll: ScrollHandle::new(),
            tag_input: cx.new(|cx| Input::single_line("#", cx)),
            relay_input: cx.new(|cx| Input::single_line("wss://…", cx)),
            me: None,
            me_profile: None,
        };
        let home = shell.home.clone();
        let base = shell.build_pane(&home, cx);
        // The base pane's Nav dispatch: the same one every stacked pane
        // gets (audit DRY — Shell::new hand-wrote a second copy of this
        // match, the forgot-one-copy trap for the next Nav variant).
        shell.subscribe_pane(&base, cx);
        shell.stack.push(base);
        // The columns workspace restores at launch (phase 2): a persisted
        // on-layout re-enters the mode with its columns rebuilt — the pane
        // entities are session-local, only the layout persists. The fresh
        // base feed above never renders; it drops.
        let layout = crate::prefs::columns_layout();
        if layout.on && !layout.cols.is_empty() {
            shell.columns_on = true;
            shell.stack.clear();
            for pref in layout.cols.iter().take(COLUMN_CAP) {
                if let Some(col) = shell.column_from_pref(pref, cx) {
                    shell.subscribe_pane(&col.pane, cx);
                    shell.columns.push(col);
                }
            }
            shell.focused_col = 0;
        }
        // The rail avatar: session pubkey synchronously, profile via the
        // usual ensure_profiles pump (name/picture arrive from the store or
        // the relays a beat later).
        shell.me = satori_core::session::load()
            .map(|s| s.pubkey)
            .and_then(|hex| PublicKey::from_str(&hex).ok());
        shell.want_avatar(cx);
        shell.watch_notif(cx);
        shell.pump_signer(cx);
        shell.pump_zaps(cx);
        shell.outbox_pending = Core::outbox_pending();
        shell
    }

    /// The signer bar's pump (D103): a watch, not a feed — the state is
    /// singular and idempotent. Every sign call reports through
    /// Active::sign_report; a transport failure lights the bar, the
    /// next success (or even a refusal — the signer answered) clears
    /// it. No dismiss, no action: while it's up every write fails
    /// anyway, and recovery is either the signer returning (self-
    /// clears) or the avatar menu's Sign out (re-paste the URI).
    fn pump_signer(&self, cx: &mut Context<Self>) {
        let mut rx = self.core.signer_health();
        cx.spawn(async move |this, cx| {
            // The value at subscribe time counts as SEEN (tokio watch):
            // without this first read, a session that starts with the
            // bar already warranted (the watch left false by the
            // previous session, five-lens audit Nov 2026) would paint
            // nothing until the next tick.
            let down = !*rx.borrow_and_update();
            let _ = this.update(cx, |this, cx| {
                this.signer_down = down;
                cx.notify();
            });
            while rx.changed().await.is_ok() {
                let down = !*rx.borrow();
                let _ = this.update(cx, |this, cx| {
                    this.signer_down = down;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// How zaps ended, said once and over any page (D188). The bolts have
    /// their own pumps (engagement.rs).
    fn pump_zaps(&self, cx: &mut Context<Self>) {
        use tokio::sync::broadcast::error::RecvError;
        let mut rx = self.core.subscribe_wallet();
        cx.spawn(async move |this, cx| {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => ev,
                    Err(RecvError::Closed) => break,
                    Err(RecvError::Lagged(_)) => continue,
                };
                let alive = this.update(cx, |shell, cx| {
                    let said = super::engagement::outcome(&ev, &mut shell.zapped_people);
                    if let Some(text) = said {
                        shell.show_notice(&text, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// One ensure_profiles pump for the rail avatar. The profiles service
    /// resolves a miss exactly once — and this pump fires at Shell::new, a
    /// beat before the relays connect, so the first ask usually misses.
    /// Retry (2s apart, ~30s ceiling) until the profile lands.
    fn want_avatar(&self, cx: &mut Context<Self>) {
        let Some(me) = self.me else { return };
        cx.spawn(async move |this, cx| {
            for _ in 0..15 {
                let mut rx = this
                    .update(cx, |shell, _| shell.core.clone().ensure_profiles(vec![me]))
                    .expect("shell alive");
                // One resolution per ask (the debouncer drops the waiter
                // after its single send); a miss waits out the 2s, retries.
                if let Some(FeedEvent::Profiles(ps)) = rx.recv().await
                    && let Some(p) = ps.into_iter().find(|p| p.pubkey == me)
                {
                    let _ = this.update(cx, |shell, cx| {
                        shell.me_profile = Some(p);
                        cx.notify();
                    });
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
            }
        })
        .detach();
    }

    fn subscribe_nav<V: EventEmitter<Nav> + 'static>(
        &self,
        view: &Entity<V>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(view, |this, _view, ev: &Nav, cx| match ev {
            Nav::OpenThread(id) => this.open_thread(*id, cx),
            Nav::OpenThreadAddr(kind, who, d) => this.open_thread_addr(*kind, *who, d.clone(), cx),
            Nav::OpenProfile(who) => this.open_profile(*who, cx),
            Nav::OpenEditProfile(me) => this.open_edit_profile(*me, cx),
            Nav::OpenHashtag(tag) => this.open_hashtag(tag.clone(), cx),
            Nav::OpenReply(ev) => this.open_reply_sheet(ev.clone(), cx),
            Nav::OpenDraft(handle, reply, quote) => this.open_draft(
                *handle,
                reply.as_deref().cloned(),
                quote.as_deref().cloned(),
                cx,
            ),
            Nav::OpenQuote(ev) => this.open_composer(None, Some(ev.clone()), cx),
            Nav::OpenArticle(ev) => this.open_article(ev.clone(), cx),
            Nav::OpenLightbox(urls, idx) => this.open_lightbox(urls.clone(), *idx, cx),
            Nav::OpenVideo(url, mime) => this.open_video(url.clone(), mime.clone(), cx),
            Nav::OpenZapSheet(ev) => this.open_zap_sheet(ev.clone(), cx),
            Nav::OpenProfileZap(who) => this.open_profile_zap(*who, cx),
            Nav::OpenPaymentTarget(t) => this.open_payment_card(t.clone(), cx),
            Nav::OpenWallet(tab) => this.open_wallet(*tab, cx),
            Nav::Pop => this.back(cx),
            Nav::SetTheme(dark) => this.set_theme(*dark, cx),
            Nav::SaveVideo(url) => this.save_video(url.clone(), cx),
            Nav::FullScreenVideo(url) => this.full_screen_video(url.clone(), cx),
            Nav::OpenMediaMenu(url, video, at) => {
                this.media_menu = Some(MediaMenu {
                    url: url.clone(),
                    video: *video,
                    at: *at,
                });
                cx.notify();
            }
            Nav::OpenPostMenu(ev, at) => {
                this.post_menu = Some(PostMenu {
                    ev: (**ev).clone(),
                    at: *at,
                    delete_armed: false,
                });
                cx.notify();
            }
        })
        .detach();
    }

    /// Live palette switch (settings.rs SetTheme): persist the pref,
    /// select, and wake every watching view (theme.rs ThemeSignal).
    fn set_theme(&mut self, dark: bool, cx: &mut Context<Self>) {
        let mut p = crate::prefs::load();
        let changed = p.dark != Some(dark);
        p.dark = Some(dark);
        crate::prefs::save(&p);
        theme::select(if dark { theme::DARK } else { theme::LIGHT });
        cx.set_global(theme::ThemeSignal);
        cx.notify();
        // NIP-78: sync the theme slot (Phase 2 §4.1) — fire and forget.
        if changed {
            crate::prefs::sync(&self.core, "dark", serde_json::Value::Bool(dark));
        }
    }

    /// pub(crate): the NIP-21 seam (main.rs) routes incoming `nostr:` URIs
    /// through the same navigation the in-app taps use.
    pub(crate) fn open_thread(&mut self, id: EventId, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ThreadView::new(self.core.clone(), id, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Thread(view), cx);
    }

    /// The address door (NIP-22): a comment notification on an addressable
    /// parent opens the thread by its coordinate; the anchor lands by
    /// address, and a long-form parent redirects into the reader (the
    /// thread's own landing rule).
    pub(crate) fn open_thread_addr(
        &mut self,
        kind: u16,
        who: PublicKey,
        d: String,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| ThreadView::new_addr(self.core.clone(), kind, who, d, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Thread(view), cx);
    }

    pub(crate) fn open_profile(&mut self, who: PublicKey, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ProfileView::new(self.core.clone(), who, self.me == Some(who), cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Profile(view), cx);
    }

    /// The profile edit form (D38): the own-profile header's Edit button.
    fn open_edit_profile(&mut self, who: PublicKey, cx: &mut Context<Self>) {
        let view = cx.new(|cx| EditProfileView::new(self.core.clone(), who, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::EditProfile(view), cx);
    }

    /// The Bookmarks page (D38): the merged own set (private 10003 +
    /// public 30001 d="bookmarks") — a Feed in Bookmarks mode.
    fn open_bookmarks(&mut self, cx: &mut Context<Self>) {
        let view = cx.new(|cx| Feed::bookmarks(self.core.clone(), cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Bookmarks(view), cx);
    }

    /// The Drafts page (D38's sync, D81 its own pane).
    fn open_drafts(&mut self, cx: &mut Context<Self>) {
        let view = cx.new(|cx| DraftsView::new(self.core.clone(), cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Drafts(view), cx);
    }

    /// The Lists page (D38's NIP-51 pass, D81 its own pane).
    fn open_lists(&mut self, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ListsView::new(self.core.clone(), cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Lists(view), cx);
    }

    /// The Network page (D83): followers seen / following / muted.
    fn open_network(&mut self, cx: &mut Context<Self>) {
        let view = cx.new(|cx| NetworkView::new(self.core.clone(), cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Network(view), cx);
    }

    /// Open a draft (D127): the composer with its context back, saving to
    /// the same draft from here.
    fn open_draft(
        &mut self,
        handle: u64,
        reply: Option<Event>,
        quote: Option<Event>,
        cx: &mut Context<Self>,
    ) {
        let mut opened = false;
        let view = cx.new(|cx| {
            let mut composer = Composer::new(self.core.clone(), reply, quote, cx);
            opened = composer.open_draft(handle, cx);
            composer
        });
        // Gone meanwhile (deleted on another device): stay on the list.
        if !opened {
            return;
        }
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Composer(view), cx);
    }

    /// The hashtag timeline: a Feed entity in hashtag mode — a #tag tap in
    /// a note body lands here (Phase 2 §4.2).
    fn open_hashtag(&mut self, tag: String, cx: &mut Context<Self>) {
        let view = cx.new(|cx| Feed::hashtag(self.core.clone(), tag, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Hashtag(view), cx);
    }

    fn open_composer(
        &mut self,
        reply_to: Option<Event>,
        quote: Option<Event>,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| Composer::new(self.core.clone(), reply_to, quote, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Composer(view), cx);
    }

    pub(crate) fn open_article(&mut self, ev: Event, cx: &mut Context<Self>) {
        // A thread that turned out to be an article's: the article takes
        // its place, or Back would lead to an empty page.
        if let Some(Pane::Thread(thread)) = self.stack.last()
            && thread.read(cx).is_waiting()
        {
            self.back(cx);
        }
        let view = cx.new(|cx| ArticleView::new(self.core.clone(), ev, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Article(view), cx);
    }

    /// The zap amount sheet (bolt hold / right-click): a floating card
    /// over the current pane (the overlay layer, like the lightbox) —
    /// zapping keeps you where you were.
    fn open_zap_sheet(&mut self, ev: Event, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ZapSheet::new(self.core.clone(), ev, cx));
        self.subscribe_nav(&view, cx);
        self.zap_overlay = Some(view);
        cx.notify();
    }

    /// The profile zap sheet (the header's Zap button): the same overlay,
    /// the no-e-tag target (D92).
    fn open_profile_zap(&mut self, who: PublicKey, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ZapSheet::new_profile(self.core.clone(), who, cx));
        self.subscribe_nav(&view, cx);
        self.zap_overlay = Some(view);
        cx.notify();
    }

    /// The payment card (#138): a target chip's QR code, address and
    /// wallet hand-off, floating over the pane (and over the zap sheet
    /// when a chip there opened it).
    fn open_payment_card(
        &mut self,
        target: satori_core::nip::payto::PaymentTarget,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| PaymentCard::new(target, cx));
        self.subscribe_nav(&view, cx);
        self.pay_overlay = Some(view);
        cx.notify();
    }

    /// The reply sheet (#21): the composer's reply mode floating over the
    /// current pane (the overlay layer, like the zap sheet) — the action
    /// row's bubble opens this, never the compose page.
    fn open_reply_sheet(&mut self, ev: Event, cx: &mut Context<Self>) {
        let view = cx.new(|cx| {
            let mut composer = Composer::new(self.core.clone(), Some(ev), None, cx);
            composer.surface = Surface::Sheet;
            composer
        });
        self.subscribe_nav(&view, cx);
        cx.subscribe(&view, |shell, _, _: &ReplySent, cx| {
            shell.refresh_replies(cx)
        })
        .detach();
        self.reply_overlay = Some(view);
        cx.notify();
    }

    /// A post just went out: the open thread or article looks for it, so
    /// a reply shows up where it was written.
    fn refresh_replies(&mut self, cx: &mut Context<Self>) {
        match self.stack.last() {
            Some(Pane::Thread(v)) => v.update(cx, |v, cx| v.refresh(cx)),
            Some(Pane::Article(v)) => v.update(cx, |v, cx| v.refresh(cx)),
            _ => {}
        }
    }

    /// The Wallet page. The zap sheet can lead here, and closes.
    fn open_wallet(&mut self, tab: Option<WalletTab>, cx: &mut Context<Self>) {
        self.zap_overlay = None;
        self.pay_overlay = None;
        if let Some(Pane::Wallet(view)) = self.stack.last() {
            if let Some(tab) = tab {
                view.update(cx, |v, cx| v.show_tab(tab, cx));
            }
            cx.notify();
            return;
        }
        let view = cx.new(|cx| WalletView::new(self.core.clone(), tab, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Wallet(view), cx);
        self.refocus = true;
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.open_settings_at(super::settings::SettingsTab::Feed, cx);
    }

    fn open_settings_at(&mut self, tab: super::settings::SettingsTab, cx: &mut Context<Self>) {
        let view = cx.new(|cx| SettingsView::at(self.core.clone(), tab, cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Settings(view), cx);
    }

    /// Settings' sign-out row: clear the session + secrets, then hand the
    /// window back to the login doors (Root swaps on SignedOut).
    /// Save every open composer: once signed out there's no account to
    /// save to.
    fn save_open_composers(&self, cx: &mut Context<Self>) {
        let open = self.stack.iter().filter_map(|pane| match pane {
            Pane::Composer(c) => Some(c),
            _ => None,
        });
        for c in open.chain(&self.reply_overlay) {
            c.update(cx, |c, cx| c.save_before_sign_out(cx));
        }
        for pane in &self.stack {
            match pane {
                Pane::Thread(v) => v.update(cx, |v, cx| v.save_before_sign_out(cx)),
                Pane::Article(v) => v.update(cx, |v, cx| v.save_before_sign_out(cx)),
                _ => {}
            }
        }
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.save_open_composers(cx);
        self.core.sign_out();
        cx.emit(ShellEvent::SignedOut);
    }

    /// Close the open menus (your menu, a feed's source menu) and disarm the
    /// me menu's sign-out row (D101): every
    /// close path goes through here, so a menu reopened after a
    /// near-miss never presents an armed "Really sign out?".
    fn close_me_menu(&mut self) {
        self.header_menu = None;
        self.me_menu = false;
        self.me_signout_armed = false;
    }

    /// The notifications pane. Opening marks seen (the view constructor does
    /// the read-state advance); the dot goes quiet at once and the next poll
    /// confirms.
    fn open_notifications(&mut self, cx: &mut Context<Self>) {
        // Already showing (D113): the bell re-gathers in place instead of
        // stacking a second pane (the keyboard path used to) or doing
        // nothing (the rail path did, so new rows needed a leave-and-
        // return).
        if let Some(Pane::Notifications(view)) = self.stack.last() {
            view.update(cx, |n, cx| n.reload(cx));
            self.notif_unread = false;
            cx.notify();
            return;
        }
        let view = cx.new(|cx| NotificationsView::new(self.core.clone(), cx));
        self.subscribe_nav(&view, cx);
        self.notif_unread = false;
        self.push_drill(Pane::Notifications(view), cx);
    }

    fn open_search(&mut self, cx: &mut Context<Self>) {
        let view = cx.new(|cx| SearchView::new(self.core.clone(), cx));
        self.subscribe_nav(&view, cx);
        self.push_drill(Pane::Search(view), cx);
    }

    /// The drill stack's capped push (D67's watch item, closed): past
    /// PANE_CAP the oldest drill drops, media released with it.
    fn push_drill(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if let Some(Pane::Wallet(view)) = self.stack.last() {
            view.update(cx, |v, cx| v.hide_words(cx));
        }
        if self.stack.len() >= PANE_CAP {
            // Columns mode: the stack holds ONLY drills, so the oldest
            // is stack[0]; single-pane mode keeps the base feed.
            let i = if self.columns_on { 0 } else { 1 };
            let dropped = self.stack.remove(i);
            dropped.release_media(cx);
        }
        self.stack.push(pane);
        cx.notify();
    }

    // --- the columns workspace (D68) --------------------------------------

    /// Wire a pane's Nav dispatch (the same one every pane gets) — only
    /// the stream variants a column can hold.
    fn subscribe_pane(&mut self, pane: &Pane, cx: &mut Context<Self>) {
        match pane {
            Pane::Feed(v) | Pane::Typed(v) | Pane::Hashtag(v) => self.subscribe_nav(v, cx),
            Pane::Notifications(v) => self.subscribe_nav(v, cx),
            Pane::Search(v) => self.subscribe_nav(v, cx),
            Pane::Wire(v) => self.subscribe_nav(v, cx),
            _ => {}
        }
    }

    /// The rail hides a stream button whose surface is already pinned
    /// as a column (columns mode, owner call): the column IS the
    /// affordance, a rail twin would be two doors to the same room.
    fn rail_hides(&self, kind: &ColumnKind) -> bool {
        self.columns_on && self.columns.iter().any(|c| &c.kind == kind)
    }

    /// Rail toggle (or `c`): enter the workspace if off, leave it if on.
    fn toggle_columns(&mut self, cx: &mut Context<Self>) {
        if self.columns_on {
            self.exit_columns(cx);
        } else {
            self.enter_columns(cx);
        }
    }

    /// Enter the workspace: unwind the drill stack with its earned pop
    /// semantics (the edit-profile refresh), release
    /// the base pane's media pins, then rebuild the columns — the
    /// persisted layout first (phase 2), the Home+Notifications seed
    /// once if nothing is saved. The stack drains EMPTY in columns mode
    /// — the base feed entity would sit unrendered but alive (live
    /// receiver, page in memory) otherwise; a fresh one is built on exit.
    fn enter_columns(&mut self, cx: &mut Context<Self>) {
        if self.columns_on {
            return;
        }
        self.columns_on = true;
        while !self.stack.is_empty() {
            self.back(cx);
        }
        self.home_stash.release(cx);
        if self.columns.is_empty() {
            let saved = crate::prefs::columns_layout();
            for pref in saved.cols.iter().take(COLUMN_CAP) {
                if let Some(col) = self.column_from_pref(pref, cx) {
                    self.subscribe_pane(&col.pane, cx);
                    self.columns.push(col);
                }
            }
            if self.columns.is_empty() {
                // The first-run default (D98): the three daily surfaces —
                // Notes, Articles, Notifications, reading order. Only before
                // any saved layout exists; the user's own arrangement (any
                // column set, any order) persists and wins from then on.
                self.pin_column(ColumnKind::Feed, cx);
                self.pin_column(ColumnKind::Typed(FeedType::Articles), cx);
                self.pin_column(ColumnKind::Notifications, cx);
            }
        }
        self.fresh_col = None;
        self.focused_col = 0;
        cx.notify();
    }

    /// Leave the workspace: the layout persists first (mode off, the
    /// live widths), then the columns drop (media released) and a fresh
    /// base feed fills the stack.
    fn exit_columns(&mut self, cx: &mut Context<Self>) {
        if !self.columns_on {
            return;
        }
        self.columns_on = false;
        self.save_layout();
        self.add_menu = false;
        self.close_me_menu();
        for mut col in self.columns.drain(..) {
            col.pane.release_media(cx);
            col.stash.release(cx);
        }
        self.focused_col = 0;
        let home = self.home.clone();
        let base = self.build_pane(&home, cx);
        self.subscribe_pane(&base, cx);
        self.stack.push(base);
        cx.notify();
    }

    /// Pin a new column of the kind (the add menu only offers unpinned
    /// kinds, and the cap bounds the workspace — a full workspace ignores
    /// the ask).
    fn pin_column(&mut self, kind: ColumnKind, cx: &mut Context<Self>) {
        if self.columns.len() >= COLUMN_CAP {
            return;
        }
        self.push_column(kind, cx);
    }

    /// The shared pin tail: build, subscribe, append, focus, scroll,
    /// persist, repaint. pin_column and pin_tagged's push arm had been
    /// two copies of these twelve lines with exactly one line of drift
    /// (the notifications dot clearing) — the kind of implicit invariant
    /// a third copy would have broken (the audit's duplication lens).
    fn push_column(&mut self, kind: ColumnKind, cx: &mut Context<Self>) {
        let pane = self.build_pane(&kind, cx);
        self.subscribe_pane(&pane, cx);
        if kind == ColumnKind::Notifications {
            // Opening notifications marks seen (the constructor does
            // the read-state advance); the dot goes quiet at once,
            // same as the drill-in open below.
            self.notif_unread = false;
        }
        self.columns.push(Column {
            kind,
            pane,
            stash: Stash::default(),
            width: None,
        });
        self.focused_col = self.columns.len() - 1;
        self.scroll_col_into_view(self.focused_col);
        self.save_layout();
        // Adding scrolls the row to the new column; a brief highlight
        // shows where it went, so the jump doesn't read as the columns
        // changing (D163).
        let fresh = self.focused_col;
        self.fresh_col = Some(fresh);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FRESH_COLUMN_FOR).await;
            let _ = this.update(cx, |shell, cx| {
                if shell.fresh_col == Some(fresh) {
                    shell.fresh_col = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Pin (or focus) a hashtag column — the pin affordance on the
    /// hashtag drill's title row, columns mode only.
    fn pin_hashtag(&mut self, tag: &str, cx: &mut Context<Self>) {
        self.pin_tagged(ColumnKind::Hashtag(tag.to_string(), None), cx);
    }

    /// Pin (or focus) an @user column — the profile drill's + Column
    /// affordance (the owner's entry point: a button the reader already
    /// knows from the hashtag drill).
    fn pin_author(&mut self, pk: PublicKey, cx: &mut Context<Self>) {
        self.pin_tagged(ColumnKind::Author(pk), cx);
    }

    /// Pin (or focus) a live-wire relay column — the + menu's URL row.
    fn pin_relay(&mut self, url: String, cx: &mut Context<Self>) {
        self.pin_tagged(ColumnKind::Relay(url), cx);
    }

    /// The parameterized kinds' shared pin: a column with the same tag
    /// focuses instead of a duplicate pin (the hashtag drill's rule,
    /// generalized — the tag IS the dedupe key for author hex and relay
    /// URL alike).
    fn pin_tagged(&mut self, kind: ColumnKind, cx: &mut Context<Self>) {
        match self.columns.iter().position(|c| c.kind.tag() == kind.tag()) {
            Some(i) if i == self.focused_col => self.column_to_top(i, cx),
            Some(i) => {
                self.focused_col = i;
                self.scroll_col_into_view(i);
                cx.notify();
            }
            None => {
                if self.columns.len() >= COLUMN_CAP {
                    return;
                }
                self.push_column(kind, cx);
            }
        }
    }

    /// A column or home pane's entity, per kind (pin, restore-from-prefs,
    /// a source or type picked).
    fn build_pane(&self, kind: &ColumnKind, cx: &mut Context<Self>) -> Pane {
        match kind {
            ColumnKind::Feed => Pane::Feed(cx.new(|cx| Feed::new(self.core.clone(), cx))),
            ColumnKind::Typed(which) => {
                Pane::Typed(cx.new(|cx| Feed::typed(self.core.clone(), *which, cx)))
            }
            // NOTE: the constructor advances the seen marker — a restored
            // notifications column opens quiet at launch (the pre-launch
            // backlog doesn't relight the bell), the same face pinning
            // the column has. Live notes after startup ring as ever.
            ColumnKind::Notifications => {
                Pane::Notifications(cx.new(|cx| NotificationsView::new(self.core.clone(), cx)))
            }
            ColumnKind::Search => Pane::Search(cx.new(|cx| SearchView::new(self.core.clone(), cx))),
            ColumnKind::Hashtag(tag, ty) => Pane::Hashtag(
                cx.new(|cx| Feed::hashtag_of(self.core.clone(), tag.clone(), *ty, cx)),
            ),
            // The author column IS a Feed (profile mode): j/k, the cursor
            // and the paging come free (owner call — pin from the profile
            // drill's title row).
            ColumnKind::Author(pk) => {
                Pane::Feed(cx.new(|cx| Feed::author(self.core.clone(), *pk, cx)))
            }
            ColumnKind::Relay(url) => {
                Pane::Wire(cx.new(|cx| WireView::new(self.core.clone(), url.clone(), cx)))
            }
        }
    }

    /// A column from its persisted pref (phase 2 restore): unknown kind
    /// strings (a future layout) return None — the layout degrades,
    /// never fails.
    fn column_from_pref(
        &self,
        pref: &crate::prefs::ColumnPref,
        cx: &mut Context<Self>,
    ) -> Option<Column> {
        let kind = Self::kind_from_pref(pref)?;
        Some(Column {
            pane: self.build_pane(&kind, cx),
            kind,
            stash: Stash::default(),
            width: pref.width,
        })
    }

    /// A column kind from its saved shape: unknown kinds (a future
    /// layout) and unsafe relay URLs are None.
    fn kind_from_pref(pref: &crate::prefs::ColumnPref) -> Option<ColumnKind> {
        let kind = match (pref.kind.as_str(), pref.tag.as_deref()) {
            ("feed", _) => ColumnKind::Feed,
            ("notifications", _) => ColumnKind::Notifications,
            ("search", _) => ColumnKind::Search,
            ("hashtag", Some(tag)) => ColumnKind::Hashtag(
                tag.to_string(),
                pref.ty.as_deref().and_then(FeedType::from_key),
            ),
            ("author", Some(hex)) => match PublicKey::from_str(hex) {
                Ok(pk) => ColumnKind::Author(pk),
                // A corrupt hex degrades the layout (never fails).
                Err(_) => return None,
            },
            ("relay", Some(url)) => {
                // The prefs entry passes the same core screen the typed
                // path's dial will run (`routable_relay`): a corrupt or
                // hostile prefs.json can never aim the wire transport at
                // a private endpoint — the column degrades out of the
                // layout instead of dialing (the audit's security lens).
                if !satori_core::net_guard::routable_relay(url) {
                    return None;
                }
                ColumnKind::Relay(url.to_string())
            }
            (key, _) => ColumnKind::Typed(FeedType::from_key(key)?),
        };
        Some(kind)
    }

    // --- sources and types (#129, D161) -------------------------------------

    /// The feed the keyboard and the `a` key act on: the focused column in
    /// columns mode, else the home.
    fn focused_target(&self) -> FeedTarget {
        if self.columns_on {
            FeedTarget::Column(self.focused_col)
        } else {
            FeedTarget::Home
        }
    }

    /// A home's or column's source and type; None when it has none (a
    /// notifications, search or author column).
    fn choice_for(&self, target: FeedTarget) -> Option<(Source, Option<FeedType>)> {
        match target {
            FeedTarget::Home => self.home.choice(),
            FeedTarget::Column(i) => self.columns.get(i)?.kind.choice(),
        }
    }

    /// Pick a type for a feed, keeping its source.
    fn choose_type(&mut self, target: FeedTarget, ty: Option<FeedType>, cx: &mut Context<Self>) {
        self.header_menu = None;
        if let Some((source, _)) = self.choice_for(target) {
            self.swap(target, ColumnKind::of_choice(&source, ty), cx);
        }
        cx.notify();
    }

    /// Pick a source for a feed, keeping its type where the new source can
    /// be filtered.
    fn choose_source(&mut self, target: FeedTarget, source: Source, cx: &mut Context<Self>) {
        self.header_menu = None;
        if let Some(pref) = source.pref() {
            crate::prefs::push_recent_source(pref, RECENT_CAP);
        }
        let ty = self.last_type(target);
        self.swap(target, ColumnKind::of_choice(&source, ty), cx);
        cx.notify();
    }

    /// The type a new source starts on: the feed's own, or, on a relay
    /// (which has none), the type it had before the relay. Otherwise
    /// Follows · Articles, then a relay, then Follows lands on All.
    fn last_type(&self, target: FeedTarget) -> Option<FeedType> {
        let (source, ty) = self.choice_for(target)?;
        if !matches!(source, Source::Relay(_)) {
            return ty;
        }
        let stash = match target {
            FeedTarget::Home => &self.home_stash,
            FeedTarget::Column(i) => &self.columns.get(i)?.stash,
        };
        stash
            .newest_first()
            .filter_map(ColumnKind::choice)
            .find(|(source, _)| !matches!(source, Source::Relay(_)))
            .and_then(|(_, ty)| ty)
    }

    fn swap(&mut self, target: FeedTarget, kind: ColumnKind, cx: &mut Context<Self>) {
        match target {
            FeedTarget::Home => self.swap_home(kind, cx),
            FeedTarget::Column(i) => {
                // A drill over the workspace closes, so the change shows.
                while !self.stack.is_empty() {
                    self.back(cx);
                }
                self.focused_col = i;
                self.swap_column(i, kind, cx);
            }
        }
    }

    /// A pane for `kind`: the stashed one, or a new one.
    fn pane_for(
        &mut self,
        stashed: Option<Pane>,
        kind: &ColumnKind,
        cx: &mut Context<Self>,
    ) -> Pane {
        stashed.unwrap_or_else(|| {
            let pane = self.build_pane(kind, cx);
            self.subscribe_pane(&pane, cx);
            pane
        })
    }

    /// Put `kind` in column `i`, from its stash when it was there before
    /// (so the reader is back where they were), and stash what it had.
    fn swap_column(&mut self, i: usize, kind: ColumnKind, cx: &mut Context<Self>) {
        if self.columns.get(i).is_none_or(|c| c.kind == kind) {
            return;
        }
        let stashed = self.columns[i].stash.take(&kind);
        let pane = self.pane_for(stashed, &kind, cx);
        let col = &mut self.columns[i];
        let old_kind = std::mem::replace(&mut col.kind, kind);
        let old_pane = std::mem::replace(&mut col.pane, pane);
        col.stash.keep(old_kind, old_pane, cx);
        self.save_layout();
        cx.notify();
    }

    /// Put `kind` at the home, the same way, and remember it.
    fn swap_home(&mut self, kind: ColumnKind, cx: &mut Context<Self>) {
        while self.stack.len() > 1 {
            self.back(cx);
        }
        if self.home == kind || self.stack.is_empty() {
            return;
        }
        let stashed = self.home_stash.take(&kind);
        let pane = self.pane_for(stashed, &kind, cx);
        let old_pane = std::mem::replace(&mut self.stack[0], pane);
        let old_kind = std::mem::replace(&mut self.home, kind);
        self.home_stash.keep(old_kind, old_pane, cx);
        crate::prefs::save_home_choice(&self.home.pref(None));
        cx.notify();
    }

    /// The source menu's hashtag field: that hashtag as the source.
    fn source_from_tag(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.header_menu else {
            return;
        };
        let raw = self.src_tag_input.read(cx).content.trim().to_string();
        let tag = raw.trim_start_matches('#').trim().to_string();
        if tag.is_empty() {
            return;
        }
        self.src_tag_input.update(cx, Input::clear);
        self.choose_source(target, Source::Hashtag(tag), cx);
    }

    /// The source menu's relay field: that relay as the source, checked
    /// like the + menu's relay row.
    fn source_from_relay(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.header_menu else {
            return;
        };
        let url = self.src_relay_input.read(cx).content.trim().to_string();
        if url.is_empty() {
            return;
        }
        if !satori_core::net_guard::is_relay_url(&url)
            || !url.starts_with("wss://")
            || !satori_core::net_guard::routable_relay(&url)
        {
            self.src_relay_input.update(cx, |input, _| {
                input.set_placeholder("Starts with wss://");
            });
            return;
        }
        self.src_relay_input.update(cx, Input::clear);
        self.choose_source(target, Source::Relay(url), cx);
    }

    /// A feed's title (D162): its source's name with a chevron, opening
    /// the source menu below it. Long names get the whole width. `color`
    /// is the name's ink (a column dims it when another column has
    /// focus). None for surfaces without a source.
    fn feed_title(&self, target: FeedTarget, color: u32, cx: &mut Context<Self>) -> Option<Div> {
        let (source, _) = self.choice_for(target)?;
        let key = target_key(target);
        let open = self.header_menu == Some(target);
        let label = source.label();
        let button = div()
            .id(SharedString::from(format!("{key}-source")))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(4.0))
            .min_w_0()
            .a11y_button(format!("Source: {label}"))
            .tooltip(tip("Choose where posts come from"))
            .on_click(cx.listener(move |shell, _, _, cx| {
                cx.stop_propagation();
                shell.me_menu = false;
                shell.header_menu = Some(target);
                cx.notify();
            }))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(theme::T_NAME))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(label),
            )
            .child(icons::chevron_icon(open, theme::muted()));
        // The menu hangs below the title, above everything (deferred); the
        // shell's catcher closes it.
        Some(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(button)
                .when(open, |d| {
                    d.child(
                        deferred(
                            anchored().snap_to_window_with_margin(px(8.0)).child(
                                div()
                                    .mt(px(6.0))
                                    .child(self.source_menu_card(target, &source, cx)),
                            ),
                        )
                        .with_priority(1),
                    )
                }),
        )
    }

    /// A feed's type tabs (D162), drawn like the profile's: All and each
    /// type, the current one ink and underlined. A narrow column shows
    /// each type's icon instead, named in its tooltip. Greyed out on
    /// relays, which can't be filtered yet.
    fn type_tabs(
        &self,
        target: FeedTarget,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (source, current) = self.choice_for(target)?;
        let relay = matches!(source, Source::Relay(_));
        let key = target_key(target);
        let mut row = div()
            .id(SharedString::from(format!("{key}-types")))
            .flex()
            .items_center()
            .gap(px(if narrow { 12.0 } else { 16.0 }))
            .when(relay, |d| {
                d.tooltip(tip("Relay feeds can't be filtered yet"))
            });
        let types = std::iter::once(None).chain(FeedType::TYPES.into_iter().map(Some));
        for (i, ty) in types.enumerate() {
            let on = ty == current;
            let color = if relay {
                theme::hairline()
            } else if on {
                theme::ink()
            } else {
                theme::muted()
            };
            let name = ty.map(FeedType::label).unwrap_or("All");
            let mut tab = div()
                .id(SharedString::from(format!("{key}-type-{i}")))
                .a11y_toggle(name, on)
                .text_size(px(theme::T_UI))
                .text_color(rgb(color));
            tab = if narrow {
                let glyph = match ty {
                    Some(which) => type_glyph(which, color),
                    None => icons::browse_icon(color).into_any_element(),
                };
                tab.pb(px(2.0))
                    .border_b_2()
                    .border_color(rgb(if on && !relay {
                        theme::ink()
                    } else {
                        theme::washi()
                    }))
                    .child(glyph)
            } else {
                tab.when(on && !relay, |d| d.underline()).child(name)
            };
            if !relay {
                tab = tab
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(theme::ink())))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        cx.stop_propagation();
                        shell.choose_type(target, ty, cx);
                    }));
                if narrow {
                    tab = tab.tooltip(tip(name));
                }
            }
            row = row.child(tab);
        }
        Some(row)
    }

    /// The card a header menu sits on.
    fn header_card() -> Div {
        div()
            .occlude()
            .w(px(240.0))
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::washi()))
            .shadow_md()
            .py(px(4.0))
    }

    /// One header menu row: an icon, a name, and a tick on the current one.
    fn header_row(
        id: String,
        icon: AnyElement,
        label: String,
        on: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .px(px(12.0))
            .py(px(8.0))
            .flex()
            .items_center()
            .gap_2()
            .a11y_toggle(label.clone(), on)
            .text_size(px(theme::T_UI))
            .text_color(rgb(theme::ink()))
            .hover(|s| s.bg(theme::hover_wash()))
            .on_click(on_click)
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
            .when(on, |d| d.child(icons::check_icon(theme::vermilion())))
    }

    /// The source menu: Follows, the hashtags and relays picked before,
    /// and fields for a new one.
    fn source_menu_card(
        &self,
        target: FeedTarget,
        current: &Source,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = Self::header_card().w(px(280.0));
        let mut sources = vec![Source::Follows];
        for source in crate::prefs::recent_sources()
            .iter()
            .filter_map(Source::from_pref)
        {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
        for (i, source) in sources.into_iter().enumerate() {
            let on = &source == current;
            let color = if on {
                theme::vermilion()
            } else {
                theme::muted()
            };
            let label = source.label();
            let icon = source.icon(color);
            card = card.child(Self::header_row(
                format!("source-{i}"),
                icon,
                label,
                on,
                cx.listener(move |shell, _, _, cx| shell.choose_source(target, source.clone(), cx)),
            ));
        }
        card.child(Self::menu_input_row(
            "Hashtag",
            self.src_tag_input.clone(),
            "source-tag-field",
            cx.listener(|shell, _, _, cx| shell.source_from_tag(cx)),
        ))
        .child(Self::menu_input_row(
            "Relay",
            self.src_relay_input.clone(),
            "source-relay-field",
            cx.listener(|shell, _, _, cx| shell.source_from_relay(cx)),
        ))
    }

    /// The layout to prefs.json (phase 2): mode flag, order, widths.
    /// Local-only for now — NIP-78 sync rides later polish.
    fn save_layout(&self) {
        let layout = crate::prefs::ColumnsPref {
            on: self.columns_on,
            cols: self.columns.iter().map(|c| c.kind.pref(c.width)).collect(),
        };
        crate::prefs::save_columns_layout(&layout);
    }

    /// A rail stream tap in columns mode: focus the column of the kind,
    /// pin it if missing (up to the cap). Re-tapping the FOCUSED
    /// column's kind scrolls it back to the top (the re-click affordance).
    fn ensure_column(&mut self, kind: ColumnKind, cx: &mut Context<Self>) {
        match self.columns.iter().position(|c| c.kind == kind) {
            Some(i) if i == self.focused_col => {
                // The notifications column re-gathers on a re-click
                // (D113); the other streams just return to the top.
                if let Some(Pane::Notifications(v)) = self.columns.get(i).map(|c| &c.pane) {
                    v.update(cx, |n, cx| n.reload(cx));
                    self.notif_unread = false;
                    cx.notify();
                } else {
                    self.column_to_top(i, cx);
                }
            }
            Some(i) => {
                self.focused_col = i;
                self.scroll_col_into_view(i);
                if kind == ColumnKind::Notifications {
                    // Focusing it while the dot is lit: gather the news.
                    if self.notif_unread
                        && let Some(Pane::Notifications(v)) = self.columns.get(i).map(|c| &c.pane)
                    {
                        v.update(cx, |n, cx| n.reload(cx));
                    }
                    self.notif_unread = false;
                }
                cx.notify();
            }
            None => self.pin_column(kind, cx),
        }
    }

    /// A column's header label: the fixed kinds' static ones; the author
    /// column's resolved through the profile cache (display name, the
    /// hex as fallback).
    fn column_label(&self, kind: &ColumnKind) -> SharedString {
        match kind {
            ColumnKind::Author(pk) => {
                content::display_name(self.core.profile_of(pk).as_ref(), pk).into()
            }
            _ => kind.label(),
        }
    }

    /// The + menu's hashtag row: pin (or focus) the typed tag. Leading
    /// `#` stripped — the row is a door, not a prefix quiz.
    fn add_tag_column(&mut self, cx: &mut Context<Self>) {
        let raw = self.tag_input.read(cx).content.trim().to_string();
        let tag = raw.trim_start_matches('#').trim().to_string();
        if tag.is_empty() {
            return;
        }
        self.tag_input.update(cx, Input::clear);
        self.add_menu = false;
        self.pin_hashtag(&tag, cx);
    }

    /// The + menu's relay row: the URL is validated and normalized like
    /// settings' add field (the shared `net_guard::is_relay_url` shape
    /// predicate; the CORE gate behind it is the stricter
    /// `routable_relay`, so a ws:// URL would pin a dead column — the
    /// field corrects to wss:// before that). Anything else leaves the
    /// field standing with a corrective placeholder, then the live wire
    /// pins.
    fn add_relay_column(&mut self, cx: &mut Context<Self>) {
        let url = self.relay_input.read(cx).content.trim().to_string();
        if url.is_empty() {
            return;
        }
        if !satori_core::net_guard::is_relay_url(&url) || !url.starts_with("wss://") {
            self.relay_input.update(cx, |input, _| {
                input.set_placeholder("Starts with wss://");
            });
            return;
        }
        self.relay_input.update(cx, Input::clear);
        self.add_menu = false;
        self.pin_relay(url, cx);
    }

    /// Unpin column `i` (the header's ×): media released, focus clamped.
    fn remove_column(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.columns.len() {
            return;
        }
        let mut col = self.columns.remove(i);
        col.pane.release_media(cx);
        col.stash.release(cx);
        // The columns after `i` move left one: the focus follows its
        // column, and per-index state is dropped.
        if i < self.focused_col {
            self.focused_col -= 1;
        }
        self.header_menu = None;
        self.fresh_col = None;
        if self.focused_col >= self.columns.len() {
            self.focused_col = self.columns.len().saturating_sub(1);
        }
        // The invariant every focused_col mutation keeps: the focus
        // scrolls into view (the clamp can land the focus on a column
        // that is partially offscreen after the removal).
        self.scroll_col_into_view(self.focused_col);
        self.save_layout();
        cx.notify();
    }

    /// The focused column's stream back to its top (the re-click
    /// affordance; j/k's cursor lives in the pane).
    fn column_to_top(&self, i: usize, cx: &mut Context<Self>) {
        match self.columns.get(i).map(|c| &c.pane) {
            Some(Pane::Feed(v)) | Some(Pane::Typed(v)) | Some(Pane::Hashtag(v)) => {
                v.update(cx, |feed, _| feed.scroll_top());
            }
            Some(Pane::Notifications(v)) => {
                v.update(cx, |n, _| n.scroll_top());
            }
            Some(Pane::Wire(v)) => {
                v.update(cx, |n, _| n.scroll_top());
            }
            _ => {}
        }
    }

    /// True while the workspace owns the view (columns mode, no drill up).
    fn workspace_up(&self) -> bool {
        self.columns_on && self.stack.is_empty()
    }

    /// Scroll a column into view (h/l hops, pin, focus moves): the row's
    /// children are the columns in order — the scroll handle tracks
    /// them, and scroll_to_item takes the minimal nudge.
    fn scroll_col_into_view(&self, i: usize) {
        if !self.columns.is_empty() {
            self.row_scroll.scroll_to_item(i);
        }
    }

    /// h/l: the focused column steps left/right, clamped at the ends
    /// (phase 3's keyboard column-hopping; nothing to hop below two).
    fn hop_columns(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.columns.len();
        if n < 2 {
            return;
        }
        let next = (self.focused_col as isize + delta).clamp(0, n as isize - 1) as usize;
        if next != self.focused_col {
            self.focused_col = next;
            self.scroll_col_into_view(next);
            cx.notify();
        }
    }

    /// The focused column's stream pane, if the workspace is up.
    fn focused_stream(&self) -> Option<&Pane> {
        self.columns.get(self.focused_col).map(|c| &c.pane)
    }

    /// Bell-dot poll, every 90s (shell.rs poll_notif): one notifications()
    /// drain, kept until the NotifDot verdict.
    fn watch_notif(&self, cx: &mut Context<Self>) {
        // First beat lands at once, not after the first interval (D48):
        // the full notifications computation runs at startup — the
        // store warms (mentions/replies since the last session land in
        // the cache) so the pane's first paint is complete, and the dot
        // reads the truth from boot. The interval loop below stays the
        // correctness net.
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |shell, cx| shell.check_notif_dot(cx));
        })
        .detach();
        // The live subscription is the first line (instant); this poll is
        // only a correctness net for a dead stream — 15 minutes, and the
        // full notifications computation it runs is why it must be rare.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(900))
                    .await;
                // Dead shell (sign-out): stop ticking (no exit at all before).
                if this
                    .update(cx, |shell, cx| shell.check_notif_dot(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // The outbox count's slow poll: the drainer's backoff retries and
        // restart-time queue loads land between publish events — 30s keeps
        // the honesty pill from sticking after a silent drain.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                if this.update(cx, |shell, cx| shell.check_outbox(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Push: any reply/mention tagging me lights the bell at once.
        let mut live_rx = self.core.subscribe_live();
        cx.spawn(async move |this, cx| {
            loop {
                match live_rx.recv().await {
                    Ok(satori_core::manager::Live::Mention) => {
                        if this
                            .update(cx, |shell, cx| {
                                shell.notif_unread = true;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break; // dead shell
                        }
                    }
                    Ok(satori_core::manager::Live::PrefsSynced) => {
                        // NIP-78 login sync landed and remote prefs won —
                        // re-read what the shell renders live (the theme).
                        // Not a user action: no publish, no echo.
                        if this
                            .update(cx, |_shell, cx| {
                                if let Some(dark) = crate::prefs::load().dark {
                                    theme::select(if dark { theme::DARK } else { theme::LIGHT });
                                    cx.set_global(theme::ThemeSignal);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break; // dead shell
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(_) => continue,
                }
            }
        })
        .detach();
        // The undo window's toast: the composer pops on Held, so the
        // countdown floats here — over the feed, like the reference's
        // bottom toast. Undo calls core.undo(token); outcomes resolve it.
        let mut hold_rx = self.core.subscribe_hold();
        cx.spawn(async move |this, cx| {
            loop {
                match hold_rx.recv().await {
                    Ok(PublishEvent::Held {
                        token, hold_secs, ..
                    }) => {
                        if this
                            .update(cx, |shell, cx| {
                                shell.hold = Some(HoldToast {
                                    token,
                                    deadline: std::time::Instant::now()
                                        + std::time::Duration::from_secs(hold_secs),
                                    undone: false,
                                    err: None,
                                });
                                cx.notify();
                            })
                            .is_err()
                        {
                            break; // dead shell
                        }
                        // One tick a second keeps the countdown honest; it
                        // dies when the toast resolves.
                        let weak = this.clone();
                        cx.spawn(async move |cx| {
                            loop {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_secs(1))
                                    .await;
                                let alive = weak
                                    .update(cx, |shell, cx| {
                                        let running = shell
                                            .hold
                                            .as_ref()
                                            .is_some_and(|h| !h.undone && h.err.is_none());
                                        if running {
                                            cx.notify();
                                        }
                                        running
                                    })
                                    .unwrap_or(false);
                                if !alive {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    Ok(PublishEvent::Committed { .. }) => {
                        if this
                            .update(cx, |shell, cx| {
                                shell.hold = None;
                                shell.check_outbox(cx);
                                shell.refresh_replies(cx);
                            })
                            .is_err()
                        {
                            break; // dead shell
                        }
                    }
                    Ok(PublishEvent::Undone { .. }) => {
                        if this
                            .update(cx, |shell, cx| {
                                if let Some(h) = shell.hold.as_mut() {
                                    h.undone = true;
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break; // dead shell
                        }
                        // The undone whisper clears itself.
                        let weak = this.clone();
                        cx.spawn(async move |cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(2500))
                                .await;
                            let _ = weak.update(cx, |shell, cx| {
                                if shell.hold.as_ref().is_some_and(|h| h.undone) {
                                    shell.hold = None;
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                    Ok(PublishEvent::Failed { error, .. }) => {
                        if this
                            .update(cx, |shell, cx| {
                                match shell.hold.as_mut() {
                                    Some(h) => h.err = Some(error),
                                    None => {
                                        shell.hold = Some(HoldToast {
                                            token: 0,
                                            deadline: std::time::Instant::now(),
                                            undone: false,
                                            err: Some(error),
                                        })
                                    }
                                }
                                // Zero-accept publishes keep their outbox item.
                                shell.check_outbox(cx);
                            })
                            .is_err()
                        {
                            break; // dead shell
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(_) => continue,
                }
            }
        })
        .detach();
    }

    fn check_notif_dot(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.core.notifications();
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                match ev {
                    FeedEvent::NotifDot(unread) => {
                        let _ = this.update(cx, |shell, cx| {
                            shell.notif_unread = unread;
                            cx.notify();
                        });
                        break;
                    }
                    FeedEvent::Failed(_) => break,
                    _ => {}
                }
            }
        })
        .detach();
    }

    /// The outbox honesty count (D36): re-read on every publish event and
    /// on a slow poll (the drainer's retries land between events).
    fn check_outbox(&mut self, cx: &mut Context<Self>) {
        let n = Core::outbox_pending();
        if n != self.outbox_pending {
            self.outbox_pending = n;
            cx.notify();
        }
    }

    /// j/k feed navigation (the shell's key handler): the active feed pane
    /// moves its row cursor one note down/up. Quiet — the list scrolls,
    /// nothing else changes.
    fn feed_nav(&mut self, delta: isize, cx: &mut Context<Self>) {
        // The workspace up: the cursor steps the FOCUSED column's feed.
        if self.workspace_up() {
            match self.focused_stream().cloned() {
                Some(Pane::Feed(view)) | Some(Pane::Typed(view)) | Some(Pane::Hashtag(view)) => {
                    view.update(cx, |feed, _| feed.key_nav(delta));
                }
                _ => {}
            }
            return;
        }
        match self.stack.last().cloned() {
            Some(Pane::Feed(view)) | Some(Pane::Typed(view)) | Some(Pane::Hashtag(view)) => {
                view.update(cx, |feed, _| feed.key_nav(delta));
            }
            _ => {}
        }
    }

    /// ←/→ carousel control (content.rs's per-carousel selection): the
    /// active feed pane's cursor row steps if it paints a multi-image
    /// carousel, and the pane repaints; otherwise the key does nothing.
    fn carousel_nav(&mut self, delta: isize, cx: &mut Context<Self>) {
        // The workspace up: the FOCUSED column's carousel steps.
        if self.workspace_up() {
            match self.focused_stream().cloned() {
                Some(Pane::Feed(view)) | Some(Pane::Typed(view)) | Some(Pane::Hashtag(view)) => {
                    view.update(cx, |feed, cx| {
                        feed.carousel_nav(delta, cx);
                    });
                }
                _ => {}
            }
            return;
        }
        match self.stack.last().cloned() {
            Some(Pane::Feed(view)) | Some(Pane::Typed(view)) | Some(Pane::Hashtag(view)) => {
                view.update(cx, |feed, cx| {
                    feed.carousel_nav(delta, cx);
                });
            }
            _ => {}
        }
    }

    /// The lightbox: show `urls[idx]` full-screen (lightbox.rs open). Every
    /// URL is pre-joined into the shared media cache so ‹/› are instant once
    /// tiles have loaded.
    fn open_lightbox(&mut self, urls: Vec<String>, idx: usize, cx: &mut Context<Self>) {
        for url in &urls {
            media::fetch(&self.core, url.clone(), cx.entity_id(), cx);
        }
        self.lightbox = Some((urls, idx));
        cx.notify();
    }

    /// The lightbox's sharper copy (#128, D144): asked for when the window
    /// shows the picture larger than its display copy, in device pixels;
    /// the last one is dropped when the picture, the window or the
    /// lightbox changes. On a 1080p screen nothing changes.
    fn want_lightbox_sharp(&mut self, window: &Window, cx: &mut Context<Self>) {
        let want = self.lightbox.as_ref().and_then(|(urls, idx)| {
            let url = urls.get(*idx)?;
            let snap = media::Snapshot::new(cx);
            let viewport = window.viewport_size();
            sharp_edge(
                (f32::from(viewport.width), f32::from(viewport.height)),
                window.scale_factor(),
                snap.size(url)?,
                snap.original(url)?,
            )
            .map(|edge| media::sharp_key(url, edge))
        });
        if want != self.lightbox_sharp {
            if let Some(old) = self.lightbox_sharp.take() {
                media::forget(&old, cx);
            }
            self.lightbox_sharp = want;
        }
        if let Some(key) = &self.lightbox_sharp {
            media::fetch(&self.core, key.clone(), cx.entity_id(), cx);
        }
    }

    fn lightbox_nav(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some((urls, idx)) = self.lightbox.as_mut()
            && !urls.is_empty()
        {
            *idx = (*idx as isize + delta).rem_euclid(urls.len() as isize) as usize;
            cx.notify();
        }
    }

    /// The video overlay (Phase 3): full-screen player when the URL is
    /// inline-able (video.rs gates strict Tor/YouTube), else the browser
    /// link — the honest pre-Phase-3 behavior.
    fn open_video(&mut self, url: String, mime: Option<String>, cx: &mut Context<Self>) {
        if !crate::views::content::web_url(&url)
            || !crate::video::inline_able(&url, mime.as_deref())
        {
            if crate::views::content::web_url(&url) {
                cx.open_url(&url);
            }
            return;
        }
        self.video_overlay = Some((url.clone(), false));
        crate::video::open(url, mime, cx);
        cx.notify();
    }

    /// A post's playing video goes full screen (#99): the same player,
    /// so it keeps its place and never reloads.
    fn full_screen_video(&mut self, url: String, cx: &mut Context<Self>) {
        if crate::video::active(&url).is_some() {
            crate::video::set_full_screen(Some(url.clone()));
            self.video_overlay = Some((url, true));
            cx.notify();
        }
    }

    /// Back to the post from full screen, still playing. A video that
    /// didn't come from a post has nowhere to go back to, so it closes.
    fn exit_full_screen(&mut self, cx: &mut Context<Self>) {
        crate::video::set_full_screen(None);
        match self.video_overlay.take() {
            Some((_, true)) => cx.notify(),
            Some(_) => {
                crate::video::close(cx);
                cx.notify();
            }
            None => {}
        }
    }

    /// The video overlay closes: the player's pipeline tears down with it
    /// (video.rs close — deferred drop, off the UI thread).
    fn close_video(&mut self, cx: &mut Context<Self>) {
        crate::video::set_full_screen(None);
        if self.video_overlay.take().is_some() {
            crate::video::close(cx);
            cx.notify();
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        // The post menu is the topmost layer: Esc closes it first.
        if self.post_menu.take().is_some() {
            cx.notify();
            return;
        }
        // An overlay owns the back door while it's up: the reply and zap
        // sheets close first (their Nav::Pop and the Esc key both land
        // here), the pane underneath never notices.
        // The payment card sits above the zap sheet, so it closes first.
        if self.pay_overlay.take().is_some() || self.reply_overlay.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(sheet) = self.zap_overlay.clone() {
            // What's open inside the sheet closes before the sheet does.
            if !sheet.update(cx, |s, cx| s.step_back(cx)) {
                let person = sheet.read(cx).zapped_person();
                self.zapped_people.extend(person.map(|p| p.to_string()));
                self.zap_overlay = None;
                self.refocus = true;
            }
            cx.notify();
            return;
        }
        // The me menu owns Esc while it's up (the catcher owns clicks) —
        // in either view mode, before anything pops.
        if self.me_menu || self.header_menu.is_some() {
            self.close_me_menu();
            cx.notify();
            return;
        }
        // The workspace owns the view when no drill is up: Esc closes the
        // add-column menu if it's open, and nothing pops.
        if self.workspace_up() {
            if self.add_menu {
                self.add_menu = false;
                cx.notify();
            }
            return;
        }
        if let Some(Pane::Wallet(view)) = self.stack.last()
            && view.update(cx, |v, cx| v.step_back(cx))
        {
            return;
        }
        // In columns mode the stack holds ONLY drills, so a single pane
        // pops (back to the workspace); single-pane mode keeps the base
        // pane (len 1 is home, nothing to pop).
        if self.stack.len() > 1 || self.columns_on {
            // A closing composer saves its own draft (D127, `close_draft`).
            // D38: closing the edit form — a save may have landed a fresh
            // kind 0 while it was up. Refresh the rail's own-profile copy
            // and the profile pane underneath from the store (the profiles
            // service's 12h TTL cache won't).
            if matches!(self.stack.last(), Some(Pane::EditProfile(_))) {
                let mut rx = self.core.own_profile();
                let target = match self.stack.get(self.stack.len() - 2) {
                    Some(Pane::Profile(v)) => Some(v.clone()),
                    _ => None,
                };
                cx.spawn(async move |this, cx| {
                    if let Some(Some(p)) = rx.recv().await {
                        let _ = this.update(cx, |shell, cx| {
                            if let Some(target) = &target {
                                target.update(cx, |pane, cx| pane.refresh_profile(p.clone(), cx));
                            }
                            shell.me_profile = Some(p);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            // D60: the outgoing pane's media pins release with it — the
            // registry is global, so a popped pane's set would ratchet
            // (its entries skip every eviction sweep) for the session.
            self.stack.last().inspect(|pane| pane.release_media(cx));
            self.stack.pop();
            self.refocus = true;
            cx.notify();
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        match self.stack.last() {
            Some(Pane::Feed(_)) => "Feed".into(),
            Some(Pane::Typed(f)) => f.read(cx).header().into(),
            Some(Pane::Bookmarks(_)) => "Bookmarks".into(),
            Some(Pane::Drafts(_)) => "Drafts".into(),
            Some(Pane::Lists(_)) => "Lists".into(),
            Some(Pane::Network(_)) => "Network".into(),
            Some(Pane::Hashtag(f)) => f.read(cx).header().into(),
            Some(Pane::Thread(_)) => "Thread".into(),
            Some(Pane::Profile(_)) => "Profile".into(),
            Some(Pane::EditProfile(_)) => "Edit profile".into(),
            Some(Pane::Notifications(_)) => "Notifications".into(),
            Some(Pane::Search(_)) => "Search".into(),
            Some(Pane::Settings(_)) => "Settings".into(),
            Some(Pane::Article(_)) => "Read".into(),
            Some(Pane::Composer(_)) => "Compose".into(),
            Some(Pane::Wallet(_)) => "Wallet".into(),
            Some(Pane::Wire(_)) => "Relay wire".into(),
            None => "Satori".into(),
        }
    }
}

/// A rail tooltip: ink chip, washi text, nothing more. gpui paints these
/// itself near the cursor after a hover (window.rs prepaint_tooltip).
struct Tip {
    label: &'static str,
}
impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(theme::R_EMBED))
            .bg(rgb(theme::ink()))
            .text_color(rgb(theme::washi()))
            .text_size(px(theme::T_SMALL))
            .font_family(theme::sans())
            .child(self.label)
    }
}
/// The `.tooltip(...)` builder for a static label.
pub(crate) fn tip(label: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| cx.new(|_| Tip { label }).into()
}

// --- the rail (P1's sidebar pass) ------------------------------------------

/// Which rail spot (if any) the active pane corresponds to — the tick marks
/// the active spot, and re-clicking it is an affordance (feed: back to top).
#[derive(Clone, Copy, PartialEq)]
enum Spot {
    /// The user's avatar (D38) — ticks when the top pane is the OWN
    /// profile; a visit to someone else's profile doesn't tick it.
    Profile,
    Feed,
    Search,
    Notif,
    Compose,
    Settings,
}

impl Shell {
    /// The workspace up: the FOCUSED column's stream ticks; a drill over
    /// the workspace reads like any stacked pane.
    fn active_spot(&self, cx: &App) -> Option<Spot> {
        if self.workspace_up() {
            return match self.focused_stream() {
                Some(Pane::Feed(_)) | Some(Pane::Typed(_)) => Some(Spot::Feed),
                Some(Pane::Search(_)) => Some(Spot::Search),
                Some(Pane::Notifications(_)) => Some(Spot::Notif),
                _ => None,
            };
        }
        // The home is Home, whatever its source and type (#129).
        if self.stack.len() == 1 {
            return Some(Spot::Feed);
        }
        match self.stack.last() {
            Some(Pane::Feed(_)) | Some(Pane::Typed(_)) => Some(Spot::Feed),
            Some(Pane::Search(_)) => Some(Spot::Search),
            Some(Pane::Notifications(_)) => Some(Spot::Notif),
            Some(Pane::Composer(_)) => Some(Spot::Compose),
            Some(Pane::Settings(_)) => Some(Spot::Settings),
            // The avatar spot is the OWN profile only — a visit to someone
            // else's profile pane is not the spot.
            Some(Pane::Profile(view)) if view.read(cx).is_me => Some(Spot::Profile),
            _ => None,
        }
    }

    /// Home: back to the feed, unstacking whatever depth we're at (back()
    /// handles each pop). In columns
    /// mode home is the workspace — every drill pops off.
    fn go_home(&mut self, cx: &mut Context<Self>) {
        if self.columns_on {
            while !self.stack.is_empty() {
                self.back(cx);
            }
            return;
        }
        while self.stack.len() > 1 {
            self.back(cx);
        }
    }

    /// The active pane's scroll-to-top (Home re-clicked, the Home key):
    /// whichever scrollable list is on top of the stack.
    fn pane_to_top(&self, cx: &mut Context<Self>) {
        // The workspace up: the focused column's stream scrolls.
        if self.workspace_up() {
            let i = self.focused_col;
            self.column_to_top(i, cx);
            return;
        }
        match self.stack.last().cloned() {
            Some(Pane::Feed(view))
            | Some(Pane::Typed(view))
            | Some(Pane::Hashtag(view))
            | Some(Pane::Bookmarks(view)) => {
                view.update(cx, |feed, _| feed.scroll_top());
            }
            Some(Pane::Notifications(view)) => {
                view.update(cx, |n, _| n.scroll_top());
            }
            Some(Pane::Profile(view)) => {
                view.update(cx, |p, cx| p.scroll_top(cx));
            }
            Some(Pane::Thread(view)) => {
                view.update(cx, |t, cx| t.scroll_top(cx));
            }
            Some(Pane::Article(view)) => {
                view.update(cx, |a, cx| a.scroll_top(cx));
            }
            _ => {}
        }
    }

    fn rail(&mut self, cx: &mut Context<Self>) -> Div {
        let active = self.active_spot(cx);
        let ink = |on: bool| if on { theme::ink() } else { theme::muted() };
        let feed_active = active == Some(Spot::Feed);

        // The avatar's snapshot comes from the cache's own epoch memo —
        // Snapshot::new is a refcount bump between landings.
        let rail_snap = media::Snapshot::new(cx);
        let (me_pic, me_name) = match (&self.me_profile, self.me) {
            (Some(p), _) => (p.picture.clone(), p.display()),
            (None, Some(pk)) => (String::new(), content::display_name(None, &pk)),
            _ => (String::new(), "You".to_string()),
        };
        // The rail avatar comes back if the cache evicted it (silent no-op
        // when the cache still holds it). Pin it too: the shell only
        // re-renders on events, so while the feed idles or scrolls the
        // LRU touch freezes and the grace expires — photo pressure then
        // flashed the avatar to the ink initial and refetched, repeating.
        // Pinned, eviction skips it for the session.
        //
        // The open lightbox's pictures ride the same owner set: it paints
        // over everything, so an eviction under it (the very pressure a
        // full-screen photo invites) would flash it dark mid-read. Fetch
        // sweeps too — a picture evicted before the lightbox opened comes
        // back from the disk cache on the next render.
        let mut shell_pins = Vec::new();
        if !me_pic.is_empty() {
            media::fetch(&self.core, me_pic.clone(), cx.entity_id(), cx);
            shell_pins.push(me_pic.clone());
        }
        if let Some((urls, idx)) = &self.lightbox
            && let Some(url) = urls.get(*idx)
        {
            media::fetch(&self.core, url.clone(), cx.entity_id(), cx);
            shell_pins.push(url.clone());
        }
        if let Some(key) = &self.lightbox_sharp {
            shell_pins.push(key.clone());
        }
        if !shell_pins.is_empty() {
            // repin, not pin: the shell's owner set is exactly this list
            // (a profile-picture change or a lightbox close must release
            // the old members).
            media::repin(cx.entity_id(), shell_pins, cx);
        }
        let me_avatar = media::avatar(rail_snap.as_ref(), &me_pic, &me_name, 26.0);

        div()
            .flex_none()
            .h_full()
            .w(px(52.0))
            .flex()
            .flex_col()
            .items_center()
            // Glyph top lands at 19+9=28 — level with the feed's first
            // avatar (16px page band + 12px note-card padding).
            .pt(px(19.0))
            .gap_1()
            // The user's avatar is the me menu (D78): the user's own
            // surfaces hang off their mark — profile, bookmarks, drafts,
            // lists — replacing the Library rail slot. Its click toggles
            // the menu in every state (from the own-profile pane too);
            // the tick marks the active spot (Home remains the Feed
            // spot's re-click — go_home below). It
            // LEADS the rail — including in columns mode, where the toggle
            // follows it (owner correction: the toggle-first order was
            // their earlier mistake).
            .child(self.rail_button(
                "rail-profile",
                "Profile",
                me_avatar,
                active == Some(Spot::Profile),
                cx.listener(move |shell, _, _, cx| {
                    // The avatar IS the me menu (D78): the click toggles
                    // it in every state, including from the own-profile
                    // pane (the pre-D78 re-click scroll-to-top remnant
                    // swallowed the toggle there — D80 owner report).
                    // Re-click with the menu open closes it: the catcher
                    // occludes, so the toggle never double-fires.
                    shell.header_menu = None;
                    shell.me_menu = !shell.me_menu;
                    shell.me_signout_armed = false;
                    cx.notify();
                }),
            ))
            // The columns toggle second while the workspace is up (the
            // owner's standing order); off, it sits in its slot by the pen.
            .when(self.columns_on, |d| d.child(self.columns_toggle_button(cx)))
            // No Feed button in columns mode (D169): there it could only
            // add a column, which the + menu does.
            .when(!self.columns_on, |d| {
                d.child(self.rail_button(
                    "rail-feed",
                    "Feed",
                    icons::stream_icon(ink(feed_active)),
                    feed_active,
                    cx.listener(move |shell, _, _, cx| {
                        if feed_active {
                            // Re-click the active spot: back to the top.
                            shell.pane_to_top(cx);
                        } else {
                            shell.go_home(cx);
                        }
                    }),
                ))
            })
            .when(!self.rail_hides(&ColumnKind::Search), |d| {
                d.child(self.rail_button(
                    "rail-search",
                    "Search",
                    icons::search_icon(ink(active == Some(Spot::Search))),
                    active == Some(Spot::Search),
                    cx.listener(move |shell, _, _, cx| {
                        if shell.columns_on {
                            shell.ensure_column(ColumnKind::Search, cx);
                        } else if shell.active_spot(cx) != Some(Spot::Search) {
                            shell.open_search(cx);
                        }
                    }),
                ))
            })
            .when(!self.rail_hides(&ColumnKind::Notifications), |d| {
                d.child(
                    self.rail_button(
                        "rail-notifications",
                        "Notifications",
                        div()
                            .relative()
                            .child(icons::bell_icon(ink(active == Some(Spot::Notif))))
                            .when(self.notif_unread, |dd| {
                                dd.child(
                                    div()
                                        .absolute()
                                        .top(px(-1.))
                                        .right(px(-1.))
                                        .size(px(6.))
                                        .rounded_full()
                                        .bg(rgb(theme::vermilion())),
                                )
                            }),
                        active == Some(Spot::Notif),
                        cx.listener(move |shell, _, _, cx| {
                            if shell.columns_on {
                                shell.ensure_column(ColumnKind::Notifications, cx);
                            } else {
                                shell.open_notifications(cx);
                            }
                        }),
                    ),
                )
            })
            // The columns workspace toggle (D68): the same ink-at-rest /
            // ink-when-active discipline as the other state buttons — the
            // tick carries the state, the glyph needs no second voice.
            // In its slot only when the mode is OFF (on, it leads the
            // rail — see the top of this chain).
            .when(!self.columns_on, |d| {
                d.child(self.columns_toggle_button(cx))
            })
            // The add-column button, above Compose (owner's move: in
            // columns mode the workspace's + slot sat after the last
            // column, so adding one meant scrolling the row first). Only
            // while the workspace owns the view and the cap allows; the
            // menu it opens is the same add_menu card.
            .when(
                self.workspace_up() && self.columns.len() < COLUMN_CAP,
                |d| {
                    d.child(self.rail_button(
                        "rail-add-column",
                        "Add column",
                        icons::plus_icon(if self.add_menu {
                            theme::vermilion()
                        } else {
                            theme::ink()
                        }),
                        self.add_menu,
                        cx.listener(move |shell, _, _, cx| {
                            shell.add_menu = !shell.add_menu;
                            cx.notify();
                        }),
                    ))
                },
            )
            // Compose speaks (it broadcasts) — the pen wears vermilion.
            // Settings lives in your menu now (D143).
            .child(self.rail_button(
                "rail-compose",
                "Compose",
                icons::pen_icon(theme::vermilion()),
                active == Some(Spot::Compose),
                cx.listener(move |shell, _, _, cx| {
                    // Never clobber an open composer (its draft is live).
                    if shell.active_spot(cx) != Some(Spot::Compose) {
                        shell.open_composer(None, None, cx);
                    }
                }),
            ))
    }

    /// The columns toggle's button — built per slot (it renders second
    /// from the top, right under the avatar, while the mode is on, in
    /// its slot by the pen when off; an element can't be Childed twice).
    fn columns_toggle_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.rail_button(
            "rail-columns",
            "Columns",
            icons::columns_icon(if self.columns_on {
                theme::ink()
            } else {
                theme::muted()
            }),
            self.columns_on,
            cx.listener(move |shell, _, _, cx| shell.toggle_columns(cx)),
        )
    }

    fn rail_button(
        &self,
        id: &'static str,
        label: &'static str,
        glyph: impl IntoElement + 'static,
        active: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(SharedString::from(id))
            .relative()
            .cursor_pointer()
            .w(px(52.0))
            .py(px(9.0))
            .flex()
            .justify_center()
            .tooltip(tip(label))
            .a11y_tab(label, active)
            .on_click(on_click)
            // The active tick: a small vermilion brush accent, not a pill.
            .when(active, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(11.0))
                        .top(px(11.0))
                        .bottom(px(11.0))
                        .w(px(2.0))
                        .rounded_full()
                        .bg(rgb(theme::vermilion())),
                )
            })
            .child(glyph)
    }

    /// The deep panes' quiet top row: back + title. The feed (depth 1) has
    /// none — the rail's ensō is home and the stream needs no label.
    fn title_row(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            // Title ink at ~28px — level with the feed's first note (the
            // column's 16px band + 10 here ≈ 26px text box, ~2px leading).
            .pt(px(10.0))
            .pb(px(4.0))
            .child(
                div()
                    .id("back")
                    .cursor_pointer()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::muted()))
                    .on_click(cx.listener(|shell, _, _, cx| shell.back(cx)))
                    .child("‹ Back"),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::ink()))
                    .child(self.title(cx)),
            )
            // The columns workspace (D68 phase 2): a hashtag or profile
            // drill over the workspace offers to pin that stream as a
            // column (the kind expansion's author entry point).
            .children(self.column_pin(cx))
    }

    /// A drill's + Column affordance (columns mode only): the hashtag
    /// drill pins its tag, the profile drill pins its author (the
    /// @user column's entry point — owner call).
    fn column_pin(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        // Columns mode only: in single-pane there are no columns to pin
        // INTO (the + Column pill rendered on every drilled profile
        // otherwise — D80 owner report).
        if !self.columns_on {
            return None;
        }
        let kind = match self.stack.last() {
            Some(Pane::Hashtag(view)) => {
                let tag = view.read(cx).tag()?;
                ColumnKind::Hashtag(tag.to_string(), None)
            }
            Some(Pane::Profile(view)) => ColumnKind::Author(view.read(cx).who),
            _ => return None,
        };
        Some(
            div()
                .id("col-pin-tag")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(theme::R_EMBED))
                .border_1()
                .border_color(rgb(theme::hairline()))
                .text_size(px(theme::T_UI))
                .text_color(rgb(theme::muted()))
                .hover(|s| {
                    s.border_color(rgb(theme::vermilion()))
                        .text_color(rgb(theme::vermilion()))
                })
                .on_click(cx.listener(move |shell, _, _, cx| {
                    cx.stop_propagation();
                    match &kind {
                        ColumnKind::Author(pk) => shell.pin_author(*pk, cx),
                        _ => shell.pin_tagged(kind.clone(), cx),
                    };
                }))
                .child("+ Column"),
        )
    }
}

impl EventEmitter<ShellEvent> for Shell {}

impl Focusable for Shell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Built before the pane borrow: rail() takes &mut self (snapshot
        // memo). The content is the columns workspace while the mode is
        // on and no drill is up; otherwise the single-pane reading
        // column. Narrow windows scroll the row horizontally — the
        // columns keep their measure (the owner's amendment to D68's
        // collapse fork).
        self.want_lightbox_sharp(window, cx);
        let rail = self.rail(cx);
        let content: AnyElement = if self.workspace_up() {
            self.workspace(cx).into_any_element()
        } else {
            self.pane_column(cx).into_any_element()
        };
        if !self.focused_once || self.refocus {
            self.focused_once = true;
            self.refocus = false;
            window.focus(&self.focus, cx);
        }

        div()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|shell, ev: &KeyDownEvent, window, cx| {
                // The video overlay owns Esc while it's up: Esc closes it
                // (and tears the player down) instead of popping the pane.
                if shell.video_overlay.is_some() {
                    if ev.keystroke.key == "escape" {
                        shell.close_video(cx);
                    } else if ev.keystroke.key == "f" && !ev.keystroke.modifiers.modified() {
                        shell.exit_full_screen(cx);
                    } else if !ev.keystroke.modifiers.modified() {
                        // #99: Space, m and the arrows run the player.
                        crate::video::key(&ev.keystroke.key, true);
                        window.refresh();
                    }
                    cx.notify();
                    return;
                }
                // The Wallet page has the keyboard even after a sheet above
                // it closed.
                if matches!(shell.stack.last(), Some(Pane::Wallet(_)))
                    && super::pay::move_focus(ev, window, cx)
                {
                    return;
                }
                // The lightbox owns the keyboard while it's up: Esc closes it
                // instead of popping the pane; arrows page through.
                // An open picture menu (#128) takes Esc first.
                if shell.media_menu.is_some() && ev.keystroke.key == "escape" {
                    shell.media_menu = None;
                    cx.notify();
                    return;
                }
                if shell.lightbox.is_some() {
                    match ev.keystroke.key.as_str() {
                        "escape" => shell.lightbox = None,
                        "left" => shell.lightbox_nav(-1, cx),
                        "right" => shell.lightbox_nav(1, cx),
                        _ => {}
                    }
                    cx.notify();
                    return;
                }
                // Ported: crates/app/src/main.rs escape-to-back — P1.
                if ev.keystroke.key == "escape" {
                    shell.back(cx);
                    return;
                }
                // The single-letter shortcuts are for the SHELL: while any
                // text surface holds focus, typed letters are content, not
                // commands. (The pane-type guard this replaces was whack-
                // a-mole — "an 'n' in 'nostr' opened the composer" via the
                // search field, and D20's wallet URI field relit it. The
                // Input lets plain keys bubble, but it DOES take focus, and
                // that's the honest signal: shortcuts fire only when the
                // shell root itself holds focus — startup, after a pop's
                // refocus, after clicking dead space.)
                if !shell.focus.is_focused(window) {
                    return;
                }
                if !ev.keystroke.modifiers.modified() {
                    // #99: Space plays or pauses the playing video, m mutes it.
                    if matches!(ev.keystroke.key.as_str(), "space" | "m")
                        && crate::video::key(&ev.keystroke.key, false)
                    {
                        window.refresh();
                        return;
                    }
                    // f: the playing video, full screen.
                    if ev.keystroke.key == "f"
                        && let Some(url) = crate::video::playing_url()
                    {
                        shell.full_screen_video(url, cx);
                        return;
                    }
                    if ev.keystroke.key == "n" {
                        shell.open_composer(None, None, cx);
                    }
                    // The columns workspace toggle (D68).
                    if ev.keystroke.key == "c" {
                        shell.toggle_columns(cx);
                    }
                    // No GTK accel — the header seals are unclickable when the
                    // window is CSD-tiled (§9.1 finding), so the keyboard is
                    // the reliable way in.
                    if ev.keystroke.key == "u" {
                        if shell.columns_on {
                            shell.ensure_column(ColumnKind::Notifications, cx);
                        } else {
                            shell.open_notifications(cx);
                        }
                    }
                    // Ported: crates/app/src/main.rs — "/" opens search
                    // (app.goto-search accel).
                    if ev.keystroke.key == "/" {
                        if shell.columns_on {
                            shell.ensure_column(ColumnKind::Search, cx);
                        } else {
                            shell.open_search(cx);
                        }
                    }
                    // j/k: one note down/up in the active feed (the list
                    // model makes it a scroll_to — nothing fancy, §1.3
                    // quiet-by-default; the cursor rides the scroll stream,
                    // so a mouse scroll re-anchors it).
                    if ev.keystroke.key == "j" {
                        shell.feed_nav(1, cx);
                    }
                    if ev.keystroke.key == "k" {
                        shell.feed_nav(-1, cx);
                    }
                    // e: the first folded replies on screen (#102).
                    if ev.keystroke.key == "e" {
                        match shell.stack.last() {
                            Some(Pane::Thread(v)) => v.update(cx, |v, cx| v.open_next_fold(cx)),
                            Some(Pane::Article(v)) => v.update(cx, |v, cx| v.open_next_fold(cx)),
                            _ => {}
                        }
                    }
                    // Home: the open page back to its top, the keyboard's
                    // way to the round back-to-top button (#101).
                    if ev.keystroke.key == "home" {
                        shell.pane_to_top(cx);
                        cx.notify();
                    }
                    // h/l: the focused column steps left/right (phase 3's
                    // keyboard column-hopping; workspace up only).
                    if ev.keystroke.key == "h" && shell.workspace_up() {
                        shell.hop_columns(-1, cx);
                    }
                    if ev.keystroke.key == "l" && shell.workspace_up() {
                        shell.hop_columns(1, cx);
                    }
                    // ←/→: the cursor row's multi-image carousel (the same
                    // selection the ‹ › arrows move). A row without one
                    // leaves the key unhandled.
                    if ev.keystroke.key == "left" {
                        shell.carousel_nav(-1, cx);
                    }
                    if ev.keystroke.key == "right" {
                        shell.carousel_nav(1, cx);
                    }
                    // `a`: the open feed's Articles (D161).
                    if ev.keystroke.key == "a" {
                        let target = shell.focused_target();
                        shell.choose_type(target, Some(FeedType::Articles), cx);
                    }
                    // No GTK accel — same CSD story: the header Settings seal
                    // needs a keyboard way in.
                    if ev.keystroke.key == "s" {
                        shell.open_settings(cx);
                    }
                }
            }))
            .size_full()
            .bg(rgb(theme::washi()))
            .text_color(rgb(theme::ink()))
            .font_family(theme::sans())
            // The rail + content row. The pair is centered as a group —
            // the rail stands to the left of the reading column, not glued
            // to the window edge. The rail sits outside every pane's
            // scroll container, so anchoring is free; the deep panes carry
            // their back+title row above the pane (the feed carries none).
            .flex()
            .flex_row()
            .items_start()
            .justify_center()
            .child(rail)
            .child(content)
            .when(self.hold.is_some(), |d| d.child(self.hold_toast(cx)))
            .when_some(self.lightbox.clone(), |d, (urls, idx)| {
                d.child(lightbox_overlay(
                    &urls,
                    idx,
                    self.lightbox_sharp.as_deref(),
                    window.viewport_size(),
                    cx,
                ))
            })
            .when_some(self.video_overlay.clone(), |d, (url, from_post)| {
                d.child(video_overlay(&url, from_post, window.viewport_size(), cx))
            })
            .when_some(self.zap_overlay.clone(), |d, sheet| {
                d.child(card_overlay(
                    "zap",
                    sheet,
                    420.,
                    // Short windows scroll the sheet.
                    Some(f32::from(window.viewport_size().height) - 32.),
                    cx,
                ))
            })
            .when_some(self.reply_overlay.clone(), |d, sheet| {
                d.child(card_overlay("reply", sheet, 560., Some(560.), cx))
            })
            .when_some(self.pay_overlay.clone(), |d, card| {
                d.child(card_overlay("pay", card, 340., None, cx))
            })
            .when(self.notice.is_some(), |d| d.child(self.notice_toast()))
            .when(self.video_save.is_some(), |d| {
                d.child(self.video_save_bar(cx))
            })
            .when(self.post_menu.is_some(), |d| {
                d.child(self.post_menu_layer(cx))
            })
            .when(self.media_menu.is_some(), |d| {
                d.child(self.media_menu_layer(cx))
            })
            // A feed header menu's catcher (D161): over everything, under
            // the menu (which is deferred), so a click anywhere else,
            // the menu's own button included, just closes it.
            .when(self.header_menu.is_some(), |d| {
                d.child(
                    div()
                        .id("header-menu-catcher")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.header_menu = None;
                            cx.notify();
                        })),
                )
            })
    }
}

impl Shell {
    /// The single-pane reading column (mode off, or a drill over the
    /// workspace): the rail-content contract — capped width, the quiet
    /// top band, the title row over depth 1 (or any drill in columns
    /// mode, whose back door returns to the workspace), the outbox pill,
    /// the pane.
    fn pane_column(&mut self, cx: &mut Context<Self>) -> Div {
        let depth = self.stack.len();
        let pane = self.stack.last().unwrap();
        div()
            .relative()
            .flex_1()
            .max_w(px(content::COL_W))
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            // The quiet band every page starts under (uniform top
            // padding — the feed's first note, the deep panes'
            // title row: all begin 16px down).
            .pt(px(16.0))
            .when(depth > 1 || self.columns_on, |d| {
                d.child(self.title_row(cx))
            })
            // The home's source as its title, and its type tabs (D162).
            .when(depth == 1 && !self.columns_on, |d| {
                d.children(
                    self.feed_title(FeedTarget::Home, theme::ink(), cx)
                        .map(|title| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .px_4()
                                .pb(px(10.0))
                                .border_b_1()
                                .border_color(rgb(theme::hairline()))
                                .child(title)
                                .children(self.type_tabs(FeedTarget::Home, false, cx))
                        }),
                )
            })
            // The outbox honesty pill (D26: a state, not an error; §4.4)
            // floats over any pane — queued notes are the SHELL's
            // news, whatever you're reading.
            .when(self.outbox_pending > 0, |d| {
                let n = self.outbox_pending;
                d.child(states::offline_pill(&format!(
                    "{n} post{} waiting to be sent",
                    if n == 1 { "" } else { "s" }
                )))
            })
            // The signer bar (D103): the bunker didn't answer a sign,
            // twice. Status only — reads work, writes fail until the
            // signer's back (self-clears) or the user re-pastes.
            .when(self.signer_down, |d| {
                d.child(states::offline_pill("Signer unreachable, reads still work"))
            })
            .child(Self::measured(pane))
            // The me menu (D78): catcher + card over the avatar slot. It
            // mounts in BOTH content wrappers (this and workspace) — the
            // wrapper's left edge is the rail's right edge, which a
            // root-level anchor can't know (the root row centers the
            // rail+content group).
            .when(self.me_menu, |d| d.child(self.me_menu_card(cx)))
    }

    /// The columns workspace (D68): the pinned streams side by side, each
    /// its own scrolling pane entity, separated by hairlines (the
    /// no-card-box aesthetic — a hairline, not a card). Equal widths
    /// capped at the reading column for v1; drag-to-reorder and
    /// per-column widths ride Phase 2. Clicking a column focuses it
    /// (sealed child clicks never reach the container); a drill pushes
    /// over the WHOLE workspace and Esc pops back.
    fn workspace(&mut self, cx: &mut Context<Self>) -> Div {
        let focused = self.focused_col;
        let mut row = div()
            .id("columns-row")
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .h_full()
            // The columns keep their measure and the row scrolls
            // horizontally (the owner's amendment to D68's collapse
            // fork): no narrow columns, TweetDeck's own answer.
            // restrict_scroll_to_axis is load-bearing: without it gpui's
            // wheel handler applies the VERTICAL delta to this row's x
            // offset (its "single-axis fallback"), so scrolling a column
            // also slid the row sideways (user report).
            .overflow_x_scroll()
            .track_scroll(&self.row_scroll)
            .restrict_scroll_to_axis();
        if self.columns.is_empty() {
            // The unpinned extreme: a quiet word, the + slot beside it.
            row = row.child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::muted()))
                    .child("No columns — add a stream with +"),
            );
        }
        for i in 0..self.columns.len() {
            let label = self.column_label(&self.columns[i].kind);
            let element = Self::measured(&self.columns[i].pane);
            // The column's measure: the persisted width, else the reading
            // column's — never squeezed by the row (it scrolls instead).
            let col_w = self.columns[i]
                .width
                .unwrap_or(content::COL_W)
                .min(COL_MAX_W);
            let is_last = i + 1 == self.columns.len();
            let is_focused = i == focused;
            let is_drop_target = self.reorder_over == Some(i);
            let is_fresh = self.fresh_col == Some(i);
            row = row.child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(col_w))
                    .h_full()
                    .overflow_hidden()
                    .when(!is_last, |d| {
                        d.border_r_1().border_color(rgb(theme::hairline()))
                    })
                    .when(is_fresh, |d| d.bg(theme::hover_wash()))
                    // The quiet band, level with the single-pane column's.
                    .pt(px(16.0))
                    .px(px(12.0))
                    // Clicking dead space focuses the column.
                    .id(SharedString::from(format!("col-{i}")))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        if shell.focused_col != i {
                            shell.focused_col = i;
                            shell.scroll_col_into_view(i);
                            cx.notify();
                        }
                    }))
                    // The reorder cue (phase 2): a column drag over this
                    // column lights its header; the drop commits.
                    .on_drag_move::<ColumnDrag>(cx.listener(
                        move |shell, ev: &DragMoveEvent<ColumnDrag>, _, cx| {
                            let d = ev.drag(cx);
                            if d.from == i {
                                return;
                            }
                            if ev.bounds.contains(&ev.event.position)
                                && shell.reorder_over != Some(i)
                            {
                                shell.reorder_over = Some(i);
                                cx.notify();
                            }
                        },
                    ))
                    // The drop: the dragged column takes this slot.
                    .on_drop::<ColumnDrag>(cx.listener(move |shell, d: &ColumnDrag, _, cx| {
                        shell.reorder_over = None;
                        if d.from != i && d.from < shell.columns.len() {
                            shell.header_menu = None;
                            shell.fresh_col = None;
                            let col = shell.columns.remove(d.from);
                            shell.columns.insert(i, col);
                            shell.focused_col = i;
                            shell.save_layout();
                        }
                        cx.notify();
                    }))
                    // The width handle's moves: the dragged column's width
                    // follows the pointer, anchored at its own left edge
                    // (these bounds — a column's left never moves under a
                    // right-edge drag, so the width is exact).
                    .on_drag_move::<WidthDrag>(cx.listener(
                        move |shell, ev: &DragMoveEvent<WidthDrag>, _, cx| {
                            let d = ev.drag(cx);
                            if d.col != i {
                                return;
                            }
                            let w = (ev.event.position.x - ev.bounds.origin.x)
                                .clamp(px(COL_MIN_W), px(COL_MAX_W));
                            if shell.columns[i].width != Some(w.into()) {
                                shell.columns[i].width = Some(w.into());
                                cx.notify();
                            }
                        },
                    ))
                    // The column's slim header: the stream's name (ink when
                    // focused, vermilion while a drag targets it, muted
                    // beside it) and the unpin ×. The header is the
                    // reorder drag's grabber.
                    .child(
                        div()
                            .id(SharedString::from(format!("col-h-{i}")))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .pb(px(8.0))
                            .on_drag(
                                ColumnDrag {
                                    from: i,
                                    label: label.clone(),
                                },
                                |value: &ColumnDrag, _, _, cx| {
                                    cx.new(|_| DragGhost {
                                        label: value.label.clone(),
                                    })
                                },
                            )
                            .child({
                                let color = if is_drop_target {
                                    theme::vermilion()
                                } else if is_focused {
                                    theme::ink()
                                } else {
                                    theme::muted()
                                };
                                // A feed column's name is its source, a
                                // menu (D162).
                                match self.feed_title(FeedTarget::Column(i), color, cx) {
                                    Some(header) => header.into_any_element(),
                                    None => div()
                                        .text_size(px(theme::T_UI))
                                        .text_color(rgb(color))
                                        .child(label)
                                        .into_any_element(),
                                }
                            })
                            .child(div().flex_1())
                            .when(self.columns.len() > 1, |d| {
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("col-x-{i}")))
                                        .cursor_pointer()
                                        .text_size(px(theme::T_UI))
                                        // Ink, not muted: an affordance you
                                        // can't see is a broken affordance
                                        // (user report); the hover keeps
                                        // vermilion as the destructive tint.
                                        .text_color(rgb(theme::ink()))
                                        .hover(|s| s.text_color(rgb(theme::vermilion())))
                                        .on_click(cx.listener(move |shell, _, _, cx| {
                                            cx.stop_propagation();
                                            shell.remove_column(i, cx);
                                        }))
                                        .child("×"),
                                )
                            }),
                    )
                    // The column's type tabs, under its header (D162).
                    .children(
                        self.type_tabs(FeedTarget::Column(i), col_w < TABS_AS_ICONS_BELOW, cx)
                            .map(|tabs| div().px_2().pb(px(8.0)).child(tabs)),
                    )
                    .child(element)
                    // The width drag handle: a thin hit strip straddling
                    // the right hairline (the last column has one too —
                    // its drag narrows or widens from its left edge).
                    .child(
                        div()
                            .id(SharedString::from(format!("col-w-{i}")))
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(-3.0))
                            .w(px(6.0))
                            .cursor_ew_resize()
                            .on_drag(WidthDrag { col: i }, |_, _, _, cx| {
                                cx.new(|_| DragGhost {
                                    label: "↔".into()
                                })
                            }),
                    ),
            );
        }
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .pt(px(16.0))
            // A width drag ends here (the row covers the whole
            // workspace): the live widths persist.
            .on_drop::<WidthDrag>(cx.listener(|shell, _, _, cx| {
                shell.save_layout();
                cx.notify();
            }))
            // The outbox honesty pill floats over the workspace too (it is
            // the SHELL's news, D26). The signer bar (D103) rides here as
            // well — same shape, same rules.
            .when(self.outbox_pending > 0, |d| {
                let n = self.outbox_pending;
                d.child(states::offline_pill(&format!(
                    "{n} post{} waiting to be sent",
                    if n == 1 { "" } else { "s" }
                )))
            })
            .when(self.signer_down, |d| {
                d.child(states::offline_pill("Signer unreachable, reads still work"))
            })
            .child(row)
            // The add-column menu: an absolute card over the + slot; Esc
            // closes (back()'s workspace branch), a pick pins and closes.
            .when(self.add_menu, |d| d.child(self.add_menu_card(cx)))
            // The me menu (D78): the second content mount (pane_column
            // carries the other; the wrapper's left edge is the rail's
            // right edge in both modes).
            .when(self.me_menu, |d| d.child(self.me_menu_card(cx)))
    }

    /// The add-column menu: the kinds not already pinned, one row each.
    fn add_menu_card(&self, cx: &mut Context<Self>) -> Div {
        let pinned: Vec<ColumnKind> = self.columns.iter().map(|c| c.kind.clone()).collect();
        let mut card = div()
            .absolute()
            // Anchored to the rail now: the + lives in the sidebar (the
            // workspace row's slot is gone), so the card opens beside it
            // — top of the workspace, just clear of the 52px rail.
            .top(px(52.0))
            .left(px(12.0))
            .w(px(220.0))
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::washi()))
            .py(px(4.0));
        for kind in ColumnKind::MENU {
            if kind != ColumnKind::Feed && pinned.contains(&kind) {
                continue;
            }
            let label: SharedString = if kind == ColumnKind::Feed {
                "New feed column".into()
            } else {
                kind.label()
            };
            let kind = kind.clone();
            let menu_kind = kind.clone();
            card = card.child(
                div()
                    .id(SharedString::from(format!("col-add-{}", kind.key())))
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(8.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::ink()))
                    // A wash, as in every menu: an ink fill hid the ink
                    // text of the row under the pointer.
                    .hover(|s| s.bg(theme::hover_wash()))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.add_menu = false;
                        shell.pin_column(menu_kind.clone(), cx);
                    }))
                    .child(kind.icon(theme::muted()))
                    .child(label),
            );
        }
        // A new feed column with a hashtag or relay as its source, typed
        // straight in (the title's source menu changes it later). The
        // relay column is the live wire: since-launch traffic from that
        // one relay, no history.
        let tag_input = self.tag_input.clone();
        let relay_input = self.relay_input.clone();
        card = card
            .child(Self::menu_input_row(
                "Hashtag",
                tag_input,
                "col-tag-field",
                cx.listener(move |shell, _, _, cx| shell.add_tag_column(cx)),
            ))
            .child(Self::menu_input_row(
                "Relay",
                relay_input,
                "col-relay-field",
                cx.listener(move |shell, _, _, cx| shell.add_relay_column(cx)),
            ));
        card
    }

    /// The me menu (D78): the avatar's click opens the user's own surfaces
    /// — profile, bookmarks, drafts, lists — the Library rail slot retired
    /// (D81: each row opens its own page). A
    /// full-viewport catcher closes on any outside click; Esc closes in
    /// back(). The rows ride add_menu_card's row anatomy (hover tint, not
    /// the ink swap — the text stays readable).
    fn me_menu_card(&self, cx: &mut Context<Self>) -> Div {
        let mut layer = div().absolute().inset_0();
        // The catcher: any click that isn't on the card closes the menu.
        // It sits UNDER the card (the card is a later child), so the
        // card's own rows win — and it OCCLUDES: gpui's hit-test collects
        // every hitbox under the pointer, so a plain catcher let a click
        // on the avatar fire BOTH handlers (catcher closes, avatar
        // toggles back open — the menu never closed). BlockMouse cuts the
        // hit-test at the catcher: the rail under it never sees the
        // click.
        layer = layer.child(div().id("me-menu-catcher").size_full().occlude().on_click(
            cx.listener(|shell, _, _, cx| {
                shell.close_me_menu();
                cx.notify();
            }),
        ));
        let mut card = div()
            // Keeps row clicks from the catcher too: it would close the
            // menu and disarm sign-out right after the first click.
            .occlude()
            .absolute()
            // Anchored under the rail's avatar slot: the menu mounts inside
            // the CONTENT wrapper (pane_column / workspace — whichever mode
            // is up), whose left edge is the rail's right edge. The root
            // row centers the rail+content group, so a root-level offset
            // can't know where the rail is (D80 owner report: the card
            // drifted into the empty left margin in single-pane mode).
            .top(px(52.0))
            .left(px(12.0))
            .w(px(160.0))
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::washi()))
            .py(px(4.0));
        // Your menu (D143): everything about you, in Android's order.
        // Settings comes last after a separator, then Sign out.
        card = card.child(Self::me_row(
            "Profile",
            "me-view-profile",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                if let Some(me) = shell.me {
                    shell.open_profile(me, cx);
                }
            }),
        ));
        card = card.child(Self::me_row(
            "Bookmarks",
            "me-bookmarks",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                shell.open_bookmarks(cx);
            }),
        ));
        card = card.child(Self::me_row(
            "Lists",
            "me-lists",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                shell.open_lists(cx);
            }),
        ));
        card = card.child(Self::me_row(
            "Drafts",
            "me-drafts",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                shell.open_drafts(cx);
            }),
        ));
        card = card.child(Self::me_row(
            "Wallet",
            "me-wallet",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                shell.open_wallet(None, cx);
            }),
        ));
        card = card.child(Self::me_row(
            "Relays",
            "me-relays",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                shell.open_settings_at(super::settings::SettingsTab::Relays, cx);
            }),
        ));
        // Who you follow and who you've muted (D83), desktop's own page.
        card = card.child(Self::me_row(
            "Network",
            "me-network",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                shell.open_network(cx);
            }),
        ));
        card = card.child(
            div()
                .mt(px(4.0))
                .pt(px(4.0))
                .border_t_1()
                .border_color(rgb(theme::hairline())),
        );
        card = card.child(Self::me_row(
            "Settings",
            "me-settings",
            theme::ink(),
            cx.listener(move |shell, _, _, cx| {
                shell.close_me_menu();
                if shell.active_spot(cx) != Some(Spot::Settings) {
                    shell.open_settings(cx);
                }
            }),
        ));
        // Sign out (D101): the account verb, moved out of Settings'
        // Session group. Two-step armed — the first click asks ("Really
        // sign out?"), the second signs; the freeze the old Settings
        // row had is unnecessary here, the SignedOut swap removes the
        // menu with the whole shell.
        card = card.child(
            div()
                .mt(px(4.0))
                .pt(px(4.0))
                .border_t_1()
                .border_color(rgb(theme::hairline())),
        );
        card = card.child(Self::me_row(
            match (
                self.me_signout_armed,
                self.core.unsynced_drafts() > 0,
                self.core.scruple().with_state(|s| s.exists),
            ) {
                (false, ..) => "Sign out",
                (true, false, false) => "Really sign out?",
                // They stay in this account's file, and sync after the
                // next sign-in here.
                (true, true, false) => {
                    "Some drafts haven't synced. They'll stay on this computer. Really sign out?"
                }
                (true, false, true) => {
                    "Your Scruple wallet stays on this computer, encrypted. Really sign out?"
                }
                (true, true, true) => {
                    "Drafts that haven't synced and your Scruple wallet stay on this computer. Really sign out?"
                }
            },
            "me-signout",
            theme::vermilion(),
            cx.listener(move |shell, _, _, cx| {
                if shell.me_signout_armed {
                    shell.me_menu = false;
                    shell.me_signout_armed = false;
                    shell.sign_out(cx);
                } else {
                    // Counted in the warning, and given a chance to sync.
                    shell.save_open_composers(cx);
                    shell.core.push_drafts();
                    shell.me_signout_armed = true;
                    cx.notify();
                }
            }),
        ));
        layer = layer.child(card);
        layer
    }

    /// One me-menu row: text only (the + menu carries the icon duty; the
    /// user's own surfaces need no second glyph language).
    /// The post menu (D146): a catcher that closes it on any outside
    /// click, and the card at the click, kept inside the window.
    fn post_menu_layer(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.post_menu.as_ref() else {
            return div().into_any_element();
        };
        let own = self.me == Some(menu.ev.pubkey);
        let actions = post_menu::items(
            own,
            satori_core::filter::is_thread_muted(&menu.ev),
            self.core.is_pinned(&menu.ev.id),
        );
        let catcher = div()
            .id("post-menu-catcher")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|shell, _, _, cx| {
                    shell.post_menu = None;
                    cx.notify();
                }),
            )
            .on_click(cx.listener(|shell, _, _, cx| {
                shell.post_menu = None;
                cx.notify();
            }));
        let mut card = div()
            .occlude()
            .w(px(200.0))
            .rounded(px(theme::R_INPUT))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::washi()))
            .shadow_md()
            .py(px(4.0));
        for action in actions {
            if action.destructive() {
                card = card.child(
                    div()
                        .mt(px(4.0))
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(rgb(theme::hairline())),
                );
            }
            let label = if action == post_menu::Action::Delete && menu.delete_armed {
                "Really delete?"
            } else {
                action.label()
            };
            let color = if action.destructive() {
                theme::vermilion()
            } else {
                theme::ink()
            };
            card = card.child(Self::me_row(
                label,
                action.label(),
                color,
                cx.listener(move |shell, _, _, cx| shell.post_menu_pick(action, cx)),
            ));
        }
        div()
            .absolute()
            .inset_0()
            .child(catcher)
            .child(deferred(
                anchored()
                    .position(menu.at)
                    .snap_to_window_with_margin(px(8.0))
                    .child(card),
            ))
            .into_any_element()
    }

    /// The picture and video menu (#128): Save, then Copy address, at the
    /// pointer, closed by any outside click.
    fn media_menu_layer(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.media_menu.as_ref() else {
            return div().into_any_element();
        };
        let close = cx.listener(|shell, _, _, cx| {
            shell.media_menu = None;
            cx.notify();
        });
        let catcher = div()
            .id("media-menu-catcher")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|shell, _, _, cx| {
                    shell.media_menu = None;
                    cx.notify();
                }),
            )
            .on_click(close);
        let (save, video) = if menu.video {
            ("Save video…", true)
        } else {
            ("Save image…", false)
        };
        let url = menu.url.clone();
        let copy = menu.url.clone();
        let card = div()
            .occlude()
            .w(px(200.0))
            .rounded(px(theme::R_INPUT))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::washi()))
            .shadow_md()
            .py(px(4.0))
            .child(Self::me_row(
                save,
                "media-menu-save",
                theme::ink(),
                cx.listener(move |shell, _, _, cx| {
                    shell.media_menu = None;
                    if video {
                        shell.save_video(url.clone(), cx);
                    } else {
                        shell.save_picture(url.clone(), cx);
                    }
                }),
            ))
            .when(video, |d| {
                let browser = menu.url.clone();
                d.child(Self::me_row(
                    "Open in browser",
                    "media-menu-browser",
                    theme::ink(),
                    cx.listener(move |shell, _, _, cx| {
                        shell.media_menu = None;
                        if crate::views::content::web_url(&browser) {
                            cx.open_url(&browser);
                        }
                        cx.notify();
                    }),
                ))
            })
            .child(Self::me_row(
                "Copy address",
                "media-menu-copy",
                theme::ink(),
                cx.listener(move |shell, _, _, cx| {
                    shell.media_menu = None;
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                    shell.show_notice("Copied address", cx);
                }),
            ));
        div()
            .absolute()
            .inset_0()
            .child(catcher)
            .child(deferred(
                anchored()
                    .position(menu.at)
                    .snap_to_window_with_margin(px(8.0))
                    .child(card),
            ))
            .into_any_element()
    }

    /// Save image (#128, D144): the original file, which the media cache
    /// usually holds already, through the desktop's save dialog.
    pub(crate) fn save_picture(&mut self, url: String, cx: &mut Context<Self>) {
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let bytes = {
                let mut rx = core.picture_original(url.clone(), crate::media::author_of(&url));
                rx.recv().await
            };
            let Some(Ok(bytes)) = bytes else {
                let _ = this.update(cx, |shell, cx| {
                    shell.show_notice("Couldn't get the image. Try again in a moment.", cx)
                });
                return;
            };
            let name = save_name(&url, satori_core::media::picture_extension(&bytes));
            let path = cx
                .background_executor()
                .spawn(async move { rfd::FileDialog::new().set_file_name(name).save_file() })
                .await;
            let Some(path) = path else {
                return; // cancelled
            };
            let written = cx
                .background_executor()
                .spawn(async move { std::fs::write(&path, &bytes) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.show_notice(
                    if written.is_ok() {
                        "Image saved"
                    } else {
                        "Couldn't save the image there."
                    },
                    cx,
                )
            });
        })
        .detach();
    }

    /// Save video (#128, D144): a real download, since videos stream and
    /// are never stored whole. The bar at the bottom shows its progress
    /// and can stop it. One at a time.
    pub(crate) fn save_video(&mut self, url: String, cx: &mut Context<Self>) {
        if self.video_save.is_some() {
            self.show_notice("A video is already being saved.", cx);
            return;
        }
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let name = save_name(&url, "mp4");
            let shown = name.clone();
            let path = cx
                .background_executor()
                .spawn(async move { rfd::FileDialog::new().set_file_name(name).save_file() })
                .await;
            let Some(path) = path else {
                return; // cancelled
            };
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let started = this.update(cx, |shell, cx| {
                if shell.video_save.is_some() {
                    return false;
                }
                shell.video_save = Some(VideoSave {
                    name: shown,
                    done: 0,
                    total: None,
                    cancel: cancel.clone(),
                });
                cx.notify();
                true
            });
            if !matches!(started, Ok(true)) {
                return;
            }
            let mut rx = core.download_video(url, path, cancel);
            while let Some(step) = rx.recv().await {
                use satori_core::media::Download;
                let ended = this.update(cx, |shell, cx| {
                    match &step {
                        Download::Progress(done, total) => {
                            if let Some(s) = shell.video_save.as_mut() {
                                s.done = *done;
                                s.total = *total;
                            }
                            cx.notify();
                            return false;
                        }
                        Download::Done => shell.show_notice("Video saved", cx),
                        Download::Cancelled => shell.show_notice("Stopped saving the video.", cx),
                        Download::Failed(why) => shell.show_notice(why, cx),
                    }
                    shell.video_save = None;
                    cx.notify();
                    true
                });
                if !matches!(ended, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// The video download's bar (#128): name, progress and Stop.
    fn video_save_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (name, progress) = match &self.video_save {
            Some(s) => {
                let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
                let progress = match s.total {
                    Some(t) if t > 0 => format!("{:.0} of {:.0} MB", mb(s.done), mb(t)),
                    _ => format!("{:.0} MB", mb(s.done)),
                };
                (s.name.clone(), progress)
            }
            None => (String::new(), String::new()),
        };
        div()
            .absolute()
            .left(px(0.))
            .right(px(0.))
            .bottom(px(16.))
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(px(theme::R_EMBED))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::panel()))
                    .px_4()
                    .py_2()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::ink()))
                    .child(format!("Saving {name} · {progress}"))
                    .child(
                        div()
                            .id("video-save-stop")
                            .a11y_button("Stop saving the video")
                            .cursor_pointer()
                            .text_color(rgb(theme::muted()))
                            .hover(|s| s.text_color(rgb(theme::ink())))
                            .on_click(cx.listener(|shell, _, _, _| {
                                if let Some(s) = &shell.video_save {
                                    s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                            }))
                            .child("Stop"),
                    ),
            )
    }

    /// Carry out a post menu pick. Copies are instant; mutes, pins and
    /// deletes publish, and say so if they fail.
    fn post_menu_pick(&mut self, action: post_menu::Action, cx: &mut Context<Self>) {
        use post_menu::Action;
        let Some(menu) = self.post_menu.as_mut() else {
            return;
        };
        if action == Action::Delete && !menu.delete_armed {
            menu.delete_armed = true;
            cx.notify();
            return;
        }
        let ev = menu.ev.clone();
        self.post_menu = None;
        let copy = |text: String, cx: &mut Context<Self>| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        };
        let rx = match action {
            Action::CopyText => {
                copy(ev.content.clone(), cx);
                self.show_notice("Copied text", cx);
                None
            }
            Action::CopyId => {
                copy(satori_core::nip::nip19::entity(&ev), cx);
                self.show_notice("Copied post ID", cx);
                None
            }
            Action::CopyLink => {
                copy(satori_core::nip::nip19::uri(&ev), cx);
                self.show_notice("Copied link", cx);
                None
            }
            Action::CopyJson => {
                copy(ev.as_json(), cx);
                self.show_notice("Copied JSON", cx);
                None
            }
            Action::MuteThread | Action::UnmuteThread => {
                let mute = action == Action::MuteThread;
                self.show_notice(
                    if mute {
                        "Thread muted. Its posts are hidden."
                    } else {
                        "Thread unmuted."
                    },
                    cx,
                );
                Some(self.core.set_mute_rule(
                    satori_core::manager::MuteRule::Thread,
                    satori_core::filter::thread_key(&ev),
                    mute,
                ))
            }
            Action::MuteAuthor => {
                self.show_notice("Author muted. Unmute them from their profile.", cx);
                Some(self.core.set_muted(ev.pubkey, true))
            }
            Action::Pin | Action::Unpin => {
                let pin = action == Action::Pin;
                self.show_notice(
                    if pin {
                        "Pinned to your profile."
                    } else {
                        "Unpinned from your profile."
                    },
                    cx,
                );
                Some(self.core.set_pinned(&ev, pin))
            }
            Action::Delete => {
                self.show_notice("Post deleted. Your relays were asked to remove it.", cx);
                Some(self.core.delete(&ev))
            }
        };
        // A mute or delete changes which rows show and how tall they are.
        cx.set_global(theme::TextSignal);
        cx.notify();
        let Some(mut rx) = rx else {
            return;
        };
        cx.spawn(async move |this, cx| {
            while let Some(pv) = rx.recv().await {
                if let PublishEvent::Failed { error, .. } = pv {
                    let _ = this.update(cx, |shell, cx| {
                        shell.show_notice(&format!("That didn't go through: {error}"), cx);
                        cx.set_global(theme::TextSignal);
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// Show a short message, for at least [`NOTICE_FOR`].
    fn show_notice(&mut self, text: &str, cx: &mut Context<Self>) {
        let at = std::time::Instant::now();
        // What went wrong takes longer to read than "Copied link".
        let time_to_read = NOTICE_FOR.max(std::time::Duration::from_millis(
            80 * text.chars().count() as u64,
        ));
        self.notice = Some((text.to_string(), at));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(time_to_read).await;
            let _ = this.update(cx, |shell, cx| {
                if shell.notice.as_ref().is_some_and(|(_, t)| *t == at) {
                    shell.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The confirmation line, bottom-center like the undo toast (which
    /// takes the spot while it's up).
    fn notice_toast(&self) -> impl IntoElement {
        let text = self
            .notice
            .as_ref()
            .map(|(t, _)| t.clone())
            .unwrap_or_default();
        div()
            .absolute()
            .left(px(0.))
            .right(px(0.))
            .bottom(px(if self.hold.is_some() || self.video_save.is_some() {
                60.
            } else {
                16.
            }))
            .flex()
            .justify_center()
            .px_4()
            .child(
                div()
                    .max_w(px(420.))
                    .rounded(px(theme::R_EMBED))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::panel()))
                    .px_4()
                    .py_2()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::ink()))
                    .child(text),
            )
    }

    fn me_row(
        label: &'static str,
        id: &'static str,
        color: u32,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .px(px(12.0))
            .py(px(8.0))
            .text_size(px(theme::T_UI))
            .text_color(rgb(color))
            .hover(|s| s.bg(rgb(theme::hairline())))
            .on_click(on_click)
            .child(label)
            .into_any_element()
    }

    /// One + menu input row: the label, the field, the Add button.
    fn menu_input_row(
        label: &str,
        input: Entity<Input>,
        id: &'static str,
        on_add: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Div {
        let focus_target = input.clone();
        div()
            .border_t_1()
            .border_color(rgb(theme::hairline()))
            .mt(px(4.0))
            .px(px(12.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::muted()))
                    .child(label.to_string()),
            )
            .child(
                div()
                    .id(id)
                    .cursor_text()
                    .h(px(28.0))
                    .px_2()
                    .rounded(px(theme::R_INPUT))
                    .bg(rgb(theme::panel()))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .child(input)
                    .on_click(move |_, window, cx| {
                        let fh = focus_target.read(cx).focus_handle(cx);
                        window.focus(&fh, cx);
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-add")))
                    .cursor_pointer()
                    .self_start()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(theme::R_EMBED))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::muted()))
                    .hover(|s| {
                        s.border_color(rgb(theme::vermilion()))
                            .text_color(rgb(theme::vermilion()))
                    })
                    .on_click(on_add)
                    .child("Add"),
            )
    }

    /// A pane as an element (the shared match the single-pane column and
    /// every workspace column ride).
    /// A pane with its room tracked (#98): the pictures and videos in it
    /// size to the width it really has.
    fn measured(pane: &Pane) -> AnyElement {
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(crate::room::track(pane.id()))
            .child(Self::pane_element(pane))
            .into_any_element()
    }

    fn pane_element(pane: &Pane) -> AnyElement {
        match pane {
            Pane::Feed(view) => view.clone().into_any_element(),
            Pane::Typed(view) => view.clone().into_any_element(),
            Pane::Bookmarks(view) => view.clone().into_any_element(),
            Pane::Drafts(view) => view.clone().into_any_element(),
            Pane::Lists(view) => view.clone().into_any_element(),
            Pane::Network(view) => view.clone().into_any_element(),
            Pane::Hashtag(view) => view.clone().into_any_element(),
            Pane::Thread(view) => view.clone().into_any_element(),
            Pane::Profile(view) => view.clone().into_any_element(),
            Pane::EditProfile(view) => view.clone().into_any_element(),
            Pane::Notifications(view) => view.clone().into_any_element(),
            Pane::Search(view) => view.clone().into_any_element(),
            Pane::Settings(view) => view.clone().into_any_element(),
            Pane::Article(view) => view.clone().into_any_element(),
            Pane::Composer(view) => view.clone().into_any_element(),
            Pane::Wallet(view) => view.clone().into_any_element(),
            Pane::Wire(view) => view.clone().into_any_element(),
        }
    }

    /// The undo-window toast: floats bottom-center over any pane —
    /// countdown + Undo while held, a brief "undone" whisper, a sticky
    /// failure line (cleared by the next publish).
    fn hold_toast(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let held = self.hold.as_ref().unwrap();
        let text = if let Some(e) = &held.err {
            format!("That failed: {e}")
        } else if held.undone {
            "undone, nothing was sent".to_string()
        } else {
            let left = held
                .deadline
                .saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                // The undo window closed; the commit rides the relays
                // (seconds over Tor). The old fake "1s" read as stuck.
                "sending…".to_string()
            } else {
                format!("publishing in {}s", left.as_secs().max(1))
            }
        };
        div()
            .absolute()
            .left(px(0.))
            .right(px(0.))
            .bottom(px(16.))
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(px(theme::R_EMBED))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::panel()))
                    .px_4()
                    .py_2()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::muted()))
                    .child(text)
                    .when(held.undone || held.err.is_some(), |d| d), // shape only
            )
            .when(!held.undone && held.err.is_none(), |d| {
                d.child(
                    div()
                        .id("hold-undo")
                        .flex()
                        // Center the label in its own box: a plain text
                        // child paints at the top of the button's padded
                        // box and reads as misaligned against the toast's
                        // centered line.
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .px_2()
                        .py(px(2.))
                        .rounded(px(theme::R_EMBED))
                        // Solid, like the Reply/Publish buttons: a
                        // border-only ghost on the pill read as a
                        // transparent non-button.
                        .bg(rgb(theme::vermilion()))
                        .text_color(rgb(theme::washi()))
                        .text_size(px(theme::T_UI))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            if let Some(h) = shell.hold.as_ref() {
                                shell.core.undo(h.token);
                            }
                            cx.notify();
                        }))
                        .child("Undo"),
                )
            })
    }
}

/// A single-line input for the shell's + menu (settings.rs single_line's
/// shape: multiline off, a placeholder that shows the expected shape).
/// A sheet overlay (the zap amount card, the reply box, #21): the card
/// floats centered over a dim scrim — the pane you were reading stays
/// visible underneath. Any click that bubbles to the overlay root closes
/// — the card stops propagation so a stray click inside it doesn't; Esc
/// goes through back(), which the overlay owns. The scrim is a separate
/// visual layer because opacity washes the whole subtree.
fn card_overlay<V: gpui::Render>(
    id: &'static str,
    card: Entity<V>,
    w: f32,
    max_h: Option<f32>,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("{id}-overlay")))
        .absolute()
        .inset_0()
        // A modal: nothing behind the scrim hears the mouse. Without it
        // the timeline under the reply card scrolled along with the
        // card's own scrollers (the gif results), and hovered too.
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|shell, _, _, cx| {
                shell.back(cx);
            }),
        )
        .child(div().absolute().inset_0().bg(rgb(0x000000)).opacity(0.55))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-card")))
                        .w(px(w))
                        .max_w(px(content::COL_W + 120.))
                        // Content-sized: the card HUGS the form (a fixed height
                        // strands dead space under the action bar). A cap turns
                        // the card into the scroller — the form outgrows it, the
                        // card never outgrows the window.
                        .when_some(max_h, |d, h| d.max_h(px(h)))
                        .when(max_h.is_some(), |d| d.overflow_y_scroll())
                        .rounded(px(theme::R_INPUT))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::washi()))
                        .shadow_lg()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(card),
                ),
        )
}

/// The lightbox's top bar height and side pager width, and the margin kept
/// around the picture (lightbox_fit).
const LB_BAR: f32 = 40.0;
const LB_PAGER: f32 = 64.0;
const LB_MARGIN: f32 = 16.0;

/// The picture's size in the lightbox: as large as fits the window below
/// the top bar and between the pagers, never past its own size, aspect
/// kept. None for a picture with no known size.
fn lightbox_fit(window: (f32, f32), picture: (u32, u32)) -> Option<(f32, f32)> {
    let (pw, ph) = (picture.0 as f32, picture.1 as f32);
    if pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let room_w = (window.0 - 2.0 * LB_PAGER - 2.0 * LB_MARGIN).max(1.0);
    let room_h = (window.1 - LB_BAR - 2.0 * LB_MARGIN).max(1.0);
    let scale = (room_w / pw).min(room_h / ph).min(1.0);
    Some((pw * scale, ph * scale))
}

/// The long edge of the sharper copy a lightbox picture needs (#128), in
/// device pixels, rounded up to a 256 step so small resizes reuse it; never
/// past the original. None when the display copy is already (nearly)
/// enough: within a tenth of what the window shows.
fn sharp_edge(
    window: (f32, f32),
    scale: f32,
    shown: (u32, u32),
    original: (u32, u32),
) -> Option<u32> {
    let shown_long = shown.0.max(shown.1);
    let original_long = original.0.max(original.1);
    if original_long <= shown_long {
        return None;
    }
    let (w, h) = lightbox_fit(window, original)?;
    let needed = (w.max(h) * scale).ceil() as u32;
    if needed <= shown_long + shown_long / 10 {
        return None;
    }
    Some((needed.div_ceil(256) * 256).min(original_long))
}

/// A file name for saving `url` (#128): its last path segment, cleaned,
/// with `ext` added when it has none.
fn save_name(url: &str, ext: &str) -> String {
    let last = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit(['/', ':'])
        .next()
        .unwrap_or_default();
    let clean: String = last
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(80)
        .collect();
    let clean = clean.trim_matches('.');
    if clean.is_empty() {
        return format!("satori.{ext}");
    }
    // Keep the address's own extension only when it names a picture or
    // video; anything else ("photo.php") gets the file's real one.
    const MEDIA: [&str; 12] = [
        "jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "mp4", "webm", "mov", "m4v", "mkv",
    ];
    let known = clean
        .rsplit_once('.')
        .is_some_and(|(_, e)| MEDIA.contains(&e.to_ascii_lowercase().as_str()));
    if known {
        clean.to_string()
    } else {
        format!("{clean}.{ext}")
    }
}

/// The lightbox's close click (✕ and the dark area).
fn lightbox_close(
    cx: &mut Context<Shell>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(|shell, _, _, cx| {
        shell.lightbox = None;
        cx.notify();
    })
}

/// A lightbox pager: the ‹ or › strip beside the picture.
fn lightbox_pager(
    id: &'static str,
    glyph: &'static str,
    step: isize,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .a11y_button(if step < 0 {
            "Previous picture"
        } else {
            "Next picture"
        })
        .cursor_pointer()
        .w(px(LB_PAGER))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .on_click(cx.listener(move |shell, _, _, cx| shell.lightbox_nav(step, cx)))
        .child(
            div()
                .text_size(px(22.0))
                .text_color(rgb(0xb8b2a6))
                .child(glyph),
        )
}

/// The image lightbox (D144): the picture as large as the window allows,
/// with the pagers beside it. A click on the dark area around the picture
/// closes it, as do Esc and ✕.
fn lightbox_overlay(
    urls: &[String],
    idx: usize,
    sharp: Option<&str>,
    viewport: gpui::Size<Pixels>,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let snap = media::Snapshot::new(cx);
    let n = urls.len();
    let url = urls.get(idx);
    // The sharper copy once it's here, the display copy until then (#128).
    let png = sharp
        .and_then(|k| snap.png(k))
        .or_else(|| url.and_then(|u| snap.png(u)));
    // Fitted at the original's size, so a shrunk display copy no longer
    // caps how large the picture shows.
    let fit = url.and_then(|u| snap.original(u)).and_then(|size| {
        lightbox_fit(
            (f32::from(viewport.width), f32::from(viewport.height)),
            size,
        )
    });
    let caption = format!("{} / {}", idx + 1, n);
    let close = lightbox_close;
    let save_url = url.cloned().unwrap_or_default();
    let menu_url = save_url.clone();
    let pager = lightbox_pager;
    let picture = match (png, fit) {
        // Sized to fit, so the dark area around it is the backdrop. A
        // click on the picture itself does nothing.
        (Some(p), Some((w, h))) => div()
            .id("lb-picture")
            .w(px(w))
            .h(px(h))
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |shell, down: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    shell.media_menu = Some(MediaMenu {
                        url: menu_url.clone(),
                        video: false,
                        at: down.position,
                    });
                    cx.notify();
                }),
            )
            .child(img(p).size_full().object_fit(ObjectFit::Contain))
            .into_any_element(),
        (Some(p), None) => img(p)
            .size_full()
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        (None, _) => div()
            .text_size(px(theme::T_SMALL))
            .text_color(rgb(0xb8b2a6))
            .child("Loading…")
            .into_any_element(),
    };

    div()
        .absolute()
        .inset_0()
        .bg(rgb(0x000000))
        .opacity(0.94)
        .flex()
        .flex_col()
        .font_family(theme::sans())
        // Top bar: index + close.
        .child(
            div()
                .h(px(LB_BAR))
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .px_4()
                .child(
                    div()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(0xb8b2a6))
                        .child(caption),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("lb-save")
                                .a11y_button("Save image")
                                .cursor_pointer()
                                .px_2()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(0xb8b2a6))
                                .hover(|s| s.text_color(rgb(0xf4efe6)))
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    cx.stop_propagation();
                                    shell.save_picture(save_url.clone(), cx);
                                }))
                                .child("Save…"),
                        )
                        .child(
                            div()
                                .id("lb-close")
                                .a11y_button("Close")
                                .cursor_pointer()
                                .px_2()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(0xb8b2a6))
                                .on_click(close(cx))
                                .child("✕"),
                        ),
                ),
        )
        // The rest of the window: pagers flanking the picture. The middle
        // is the backdrop, so a click beside the picture closes.
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(pager("lb-prev", "‹", -1, cx))
                .child(
                    div()
                        .id("lb-backdrop")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(px(LB_MARGIN))
                        .cursor_pointer()
                        .on_click(close(cx))
                        .child(picture),
                )
                .child(pager("lb-next", "›", 1, cx)),
        )
}

/// The video overlay (Phase 3): dark full-screen player mirroring the
/// lightbox — the crate's element aspect-fit inside a centered box, the
/// control row under it (⏸/▶, ↗ browser), ✕/Esc/backdrop close (the
/// pipeline tears down via close_video).
fn video_overlay(
    url: &str,
    from_post: bool,
    viewport: gpui::Size<Pixels>,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let video = crate::video::active(url);
    // The player as large as the window allows at its own shape, with the
    // controls over its bottom edge (#99), as in a post.
    let room = (
        (f32::from(viewport.width) - 64.0).max(120.0),
        (f32::from(viewport.height) - 96.0).max(120.0),
    );
    let player = match video {
        Some(v) => {
            let ar = v.aspect_ratio();
            let ar = if ar.is_finite() && ar > 0.0 {
                ar
            } else {
                16.0 / 9.0
            };
            let (w, h) = if room.0 / ar <= room.1 {
                (room.0, room.0 / ar)
            } else {
                (room.1 * ar, room.1)
            };
            let shell = cx.entity();
            let (save_shell, save_url) = (shell.clone(), url.to_string());
            let hooks = crate::views::video_controls::Hooks {
                save: std::rc::Rc::new(move |_, cx| {
                    let u = save_url.clone();
                    save_shell.update(cx, |shell, cx| shell.save_video(u, cx));
                }),
                close: {
                    let shell = shell.clone();
                    std::rc::Rc::new(move |_, cx| {
                        shell.update(cx, |shell, cx| shell.close_video(cx));
                    })
                },
                screen: from_post.then(|| {
                    let action: crate::views::video_controls::Action =
                        std::rc::Rc::new(move |_, cx| {
                            shell.update(cx, |shell, cx| shell.exit_full_screen(cx));
                        });
                    (true, action)
                }),
            };
            let toggle = v.clone();
            div()
                .id("vid-player")
                .group(crate::views::video_controls::group(url))
                .on_mouse_move({
                    let u = url.to_string();
                    move |_, window, _| {
                        if crate::views::video_controls::stir(&u) {
                            window.refresh();
                        }
                    }
                })
                .relative()
                .w(px(w))
                .h(px(h))
                .overflow_hidden()
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    if toggle.eos() {
                        let _ = toggle.seek(std::time::Duration::ZERO, false);
                        toggle.set_paused(false);
                    } else {
                        toggle.set_paused(!toggle.paused());
                    }
                    window.refresh();
                })
                .child(crate::video::element(&v, w, h))
                .child(crate::views::video_controls::controls(url, &v, w, hooks))
                .into_any_element()
        }
        None => div()
            .text_size(px(theme::T_SMALL))
            .text_color(rgb(0xb8b2a6))
            .child("Loading the video…")
            .into_any_element(),
    };

    div()
        .absolute()
        .inset_0()
        .bg(rgb(0x000000))
        .opacity(0.94)
        .flex()
        .flex_col()
        .font_family(theme::sans())
        // Top bar: close.
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .px_4()
                .py_2()
                .child(
                    div()
                        .id("vid-close")
                        .a11y_button("Close video")
                        .cursor_pointer()
                        .p(px(4.0))
                        .on_click(cx.listener(|shell, _, _, cx| shell.close_video(cx)))
                        .child(crate::icons::video_icon(
                            crate::icons::VideoGlyph::Close,
                            0xb8b2a6,
                            18.0,
                        )),
                ),
        )
        // The rest: the player centered; a click on the dark around it
        // closes, pipeline with it.
        .child(
            div()
                .id("vid-backdrop")
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|shell, _, _, cx| shell.close_video(cx)))
                .child(player),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_lightbox_fills_the_window_without_upscaling() {
        // A wide picture on a 1920x1080 window: width-bound, between the
        // pagers and margins.
        let (w, h) = super::lightbox_fit((1920.0, 1080.0), (4000, 2000)).expect("sized");
        assert!((w - (1920.0 - 128.0 - 32.0)).abs() < 0.5);
        assert!((h - w / 2.0).abs() < 0.5);
        // A tall one: height-bound, below the bar.
        let (_, h) = super::lightbox_fit((1920.0, 1080.0), (1000, 3000)).expect("sized");
        assert!((h - (1080.0 - 40.0 - 32.0)).abs() < 0.5);
        // A small one keeps its own size.
        assert_eq!(
            super::lightbox_fit((1920.0, 1080.0), (300, 200)),
            Some((300.0, 200.0))
        );
        assert_eq!(super::lightbox_fit((1920.0, 1080.0), (0, 200)), None);
    }

    /// #128: a sharper copy only when the window shows more than the
    /// display copy holds, in device pixels, never past the original.
    #[test]
    fn the_lightbox_asks_for_a_sharper_copy_only_when_it_shows() {
        let shown = (2048, 1024);
        let original = (6000, 3000);
        // 1080p at 1x: the display copy is enough.
        assert_eq!(
            super::sharp_edge((1920.0, 1080.0), 1.0, shown, original),
            None
        );
        // The same window at 2x (4K): about 3520 device pixels wide.
        let edge = super::sharp_edge((1920.0, 1080.0), 2.0, shown, original).unwrap();
        assert!(edge >= 3520 && edge.is_multiple_of(256) && edge <= 6000);
        // Never past the original.
        assert_eq!(
            super::sharp_edge((1920.0, 1080.0), 2.0, shown, (2600, 1300)),
            Some(2600)
        );
        // A picture that wasn't shrunk has nothing sharper.
        assert_eq!(
            super::sharp_edge((1920.0, 1080.0), 2.0, (1200, 800), (1200, 800)),
            None
        );
    }

    #[test]
    fn a_saved_file_is_named_from_its_address() {
        assert_eq!(
            super::save_name("https://cdn.example/a/photo.jpg?x=1", "png"),
            "photo.jpg"
        );
        assert_eq!(
            super::save_name("https://cdn.example/abc123", "mp4"),
            "abc123.mp4"
        );
        assert_eq!(
            super::save_name("https://cdn.example/", "jpg"),
            "satori.jpg"
        );
        assert_eq!(
            super::save_name("https://cdn.example/..%2F..", "jpg"),
            "2F.jpg"
        );
        assert_eq!(
            super::save_name("https://cdn.example/photo.php?id=4", "jpg"),
            "photo.php.jpg"
        );
        assert_eq!(
            super::save_name("https://cdn.example/Clip.MP4", "mp4"),
            "Clip.MP4"
        );
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn a_source_and_type_make_one_feed_and_come_back() {
        let tag = Source::Hashtag("nostr".into());
        let relay = Source::Relay("wss://relay.example.com".into());
        for (source, ty) in [
            (Source::Follows, None),
            (Source::Follows, Some(FeedType::Notes)),
            (Source::Follows, Some(FeedType::Articles)),
            (tag.clone(), None),
            (tag.clone(), Some(FeedType::Photos)),
        ] {
            let kind = ColumnKind::of_choice(&source, ty);
            assert_eq!(kind.choice(), Some((source, ty)));
        }
        // The follows feed of one type is its own feed.
        assert!(
            ColumnKind::of_choice(&Source::Follows, Some(FeedType::Polls))
                == ColumnKind::Typed(FeedType::Polls)
        );
        // Relays can't be filtered yet.
        assert_eq!(
            ColumnKind::of_choice(&relay, Some(FeedType::Videos)).choice(),
            Some((relay, None))
        );
        assert!(ColumnKind::Notifications.choice().is_none());
    }

    #[test]
    fn columns_and_the_home_are_saved_with_their_type() {
        for kind in [
            ColumnKind::Feed,
            ColumnKind::Typed(FeedType::Notes),
            ColumnKind::Hashtag("nostr".into(), None),
            ColumnKind::Hashtag("nostr".into(), Some(FeedType::Videos)),
            ColumnKind::Relay("wss://relay.example.com".into()),
        ] {
            let back = Shell::kind_from_pref(&kind.pref(None));
            assert!(back == Some(kind.clone()), "{:?}", kind.label());
        }
        // Layouts saved before 0.18 have no type: All.
        let old = crate::prefs::ColumnPref {
            kind: "hashtag".into(),
            tag: Some("nostr".into()),
            width: None,
            ty: None,
        };
        assert!(Shell::kind_from_pref(&old) == Some(ColumnKind::Hashtag("nostr".into(), None)));
    }

    #[test]
    fn a_source_names_a_relay_by_its_host() {
        assert_eq!(
            Source::Relay("wss://relay.example.com/".into()).label(),
            "relay.example.com"
        );
        assert_eq!(Source::Hashtag("nostr".into()).label(), "#nostr");
        assert_eq!(Source::Follows.label(), "Follows");
    }
}
