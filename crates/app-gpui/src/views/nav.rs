//! Navigation events emitted by content views, handled by the shell.
//!
//! TODO(port): crates/app/src/main.rs `open_thread`/`open_profile` nav calls —
//! P1. The GTK app navigates through a Ctx nav stack; here content views emit
//! `Nav` and the shell owns the stack.

use nostr::prelude::*;

/// Clone by design: views that host another view (the profile's embedded
/// notes feed) forward child navs upward with `cx.emit(ev.clone())`.
#[derive(Clone)]
pub enum Nav {
    /// Settings picked a palette (true = dark). The shell persists the
    /// pref, selects the palette and signals the watchers (theme.rs).
    SetTheme(bool),
    OpenThread(EventId),
    /// A thread whose anchor is an ADDRESSABLE event (NIP-22 address
    /// parents: the coordinate, not an id). The anchor lands by address,
    /// then the thread rides its event id like any other.
    OpenThreadAddr(u16, PublicKey, String),
    OpenProfile(PublicKey),
    /// The profile edit form (D38) for the given (own) pubkey.
    OpenEditProfile(PublicKey),
    /// The reply sheet (#21): a floating card over the current pane —
    /// the action row's bubble opens THIS, never the compose page.
    OpenReply(Event),
    /// Open a draft by its handle (D127), with the posts it replies to
    /// and quotes already found (boxed — Nav must not carry a
    /// two-event-sized variant).
    OpenDraft(u64, Option<Box<Event>>, Option<Box<Event>>),
    /// The composer quoting a note (NIP-18 quote repost).
    OpenQuote(Event),
    /// The article reader page (markdown).
    OpenArticle(Event),
    /// The lightbox overlay: full-screen image viewer (lightbox.rs), the
    /// URL list plus the starting index.
    OpenLightbox(Vec<String>, usize),
    /// The video overlay (Phase 3): full-screen player for a video URL —
    /// inline when video.rs allows (strict Tor/YouTube degrade to the
    /// browser); the mime gates extension-less blossom URLs.
    OpenVideo(String, Option<String>),
    /// The zap amount sheet for a note (bolt long-press / right-click).
    OpenZapSheet(Event),
    /// The zap sheet for a PROFILE (the header's Zap button) — the same
    /// sheet, the no-e-tag variant (D92).
    OpenProfileZap(PublicKey),
    /// The payment card for one NIP-A3 target (#138): QR code, Copy,
    /// and "Open in wallet".
    OpenPaymentTarget(satori_core::nip::payto::PaymentTarget),
    /// The NWC wallet connect pane (D20).
    OpenWallet,
    /// A #tag tapped in a note body — the hashtag timeline (Phase 2 §4.2).
    OpenHashtag(String),
    /// A scrollable list pane crossed the deep-scroll threshold (or came
    /// back — the feed, articles shelf, hashtag timeline, notifications):
    /// the shell shows/hides the floating back-to-top whisper for the
    /// ACTIVE pane. Payloadless on purpose — the shell re-reads the view's
    /// `deep` field at render (a stored copy goes stale across switches);
    /// this event is only the repaint signal.
    PaneDeep,
    /// The active pane closes itself (composer after commit/undo).
    Pop,
    /// The post menu (D146): the ⋮ button or a right-click on a post. The
    /// shell draws it at the window position and carries out the pick.
    OpenPostMenu(Box<Event>, gpui::Point<gpui::Pixels>),
}

/// The deep-scroll threshold, in visible-list items: the whisper appears
/// once the reader is a few items down (a dozen was too deep — the
/// owner kept scrolling before thinking "where is it"). Was a hardcoded
/// literal in each pane's scroll handler (feed, notifications, profile).
pub(crate) const PANE_DEEP_AT: usize = 3;
