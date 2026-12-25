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
    /// The Wallet page (D20), on this tab. None picks one that has a wallet.
    OpenWallet(Option<WalletTab>),
    /// A #tag tapped in a note body — the hashtag timeline (Phase 2 §4.2).
    OpenHashtag(String),
    /// The active pane closes itself (composer after commit/undo).
    Pop,
    /// The post menu (D146): the ⋮ button or a right-click on a post. The
    /// shell draws it at the window position and carries out the pick.
    OpenPostMenu(Box<Event>, gpui::Point<gpui::Pixels>),
    /// A picture's or video's own menu (#128): a right-click on it. The
    /// bool says it's a video.
    OpenMediaMenu(String, bool, gpui::Point<gpui::Pixels>),
    /// Save video (#128) from the player's own control (#99).
    SaveVideo(String),
    /// The playing video, full screen (#99): the same player, moved.
    FullScreenVideo(String),
}

/// The Wallet page's tabs (D188).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletTab {
    Lightning,
    Scruple,
}
