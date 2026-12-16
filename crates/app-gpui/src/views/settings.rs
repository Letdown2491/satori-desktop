//! Settings — port of `crates/app/src/settings.rs` (General/Content/Media/
//! Relays pages) as one quiet scroll: the relay editor (NIP-65, kind 10002),
//! media servers (Blossom, kind 10063), the undo window, the feed-content
//! catalog, and list backup (export/import of the signed events via rfd's
//! portal dialogs).
//!
//! TODO(port): theme choice waits for P4 (both themes).

use std::sync::Arc;
use std::time::Duration;

use crate::a11y::A11y;
use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, Focusable, KeyDownEvent, Render,
    SharedString, Stateful, Window, div, prelude::*, px, rgb,
};
use nostr::prelude::*;
use satori_core::manager::{Core, FeedEvent, MuteRule, PrivateRelayList, PublishEvent};
use satori_core::wallet::{self, Status};

use std::str::FromStr;

use gpui::EventEmitter;

use crate::{input::Input, prefs, theme};

use super::{nav::Nav, states};

pub struct SettingsView {
    core: Arc<Core>,
    focus: FocusHandle,
    // Relays (the NIP-65 editor): local edits; Publish commits as kind 10002.
    relays: Vec<RelayEntry>,
    /// The (read, write) lists those edits started from.
    relays_seen: (Vec<String>, Vec<String>),
    /// Hosts the user allowed onto private space via a pasted URI's
    /// screen (issue #11) — the revocation surface (review Tier 2.1).
    direct_relays: Vec<String>,
    add_relay: Entity<Input>,
    relay_read: bool,
    relay_write: bool,
    // Private relays (NIP-37, kind 10013, D132): the list as loaded, and
    // local edits; Save commits them.
    private_list: Option<PrivateRelayList>,
    private_relays: Vec<String>,
    add_private: Entity<Input>,
    /// Loading or saving, or why the last one failed.
    private_note: Option<String>,
    private_busy: bool,
    /// Saving an empty list asks first.
    private_confirm: bool,
    // Media servers (Blossom): local edits; Publish commits as kind 10063.
    servers: Vec<String>,
    add_server: Entity<Input>,
    // Composing: the undo window (the Input holds the seconds; the cached
    // value is what a toggle applies without re-parsing).
    dark: Option<bool>,
    undo_enabled: bool,
    undo_secs_val: u32,
    undo_secs: Entity<Input>,
    // Content: the feed catalog.
    machine_hidden: bool,
    hidden_kinds: Vec<u16>,
    // Notifications: reactions behind the bell's pref (core reads it
    // per stream — applies the next time the stream opens).
    reaction_notifs: bool,
    // Bookmarks (D38): what the star WRITES — private kind 10003 (the
    // default) or the public NIP-51 list. Read back per star click.
    bookmark_public: bool,
    // Wallet (D20): mirrored status for the row (the broadcast is truth;
    // the manage pane owns the detail).
    wallet: Status,
    // Zap prefs (D92): the instant amount (the cached value is what
    // Enter applies), the strip as a snapshot field (refreshed by every
    // mutation — the audit's per-render re-read), and the add fields.
    zap_instant_sats_val: u64,
    zap_instant_sats: Entity<Input>,
    zap_presets: Vec<prefs::ZapPreset>,
    zap_add_sats: Entity<Input>,
    zap_add_msg: Entity<Input>,
    // Relay-health pane (session-scoped): the "show all N relays" expand,
    // collapsed by default — flagged rows render inline, the full table hides.
    show_all_relays: bool,
    show_spam: bool,
    // Filters (D110): snapshots of core's rules, refreshed after every
    // edit (words/hashtags publish to the mute list; patterns are a
    // synced pref), and the three add fields.
    filter_words: Vec<String>,
    filter_tags: Vec<String>,
    filter_patterns: Vec<String>,
    add_word: Entity<Input>,
    add_tag: Entity<Input>,
    add_pattern: Entity<Input>,
    // Storage (D99): the store's (bytes, event count) and the media
    // cache's bytes, fetched once at open (the pane is not a live meter);
    // the rebuild scheduling is sticky for the pane's life.
    storage: Option<(u64, u64)>,
    media_bytes: Option<u64>,
    rebuild_scheduled: bool,
    // The retention lever's snapshot (None = forever): the pills write
    // the pref AND this field, so no render re-reads the file.
    retention: Option<u64>,
    // The Text group (D123): the installed families (read once when the
    // pane opens), the picker's open state and filter.
    font_names: Vec<String>,
    font_picker_open: bool,
    font_query: Entity<Input>,
    // A font clicked in the picker, shown in the sample only until
    // "Use this font" applies it app-wide (Some(None) = the default).
    font_preview: Option<Option<String>>,
    // Toast equivalent (the pane has no header seal to hang one on).
    status: String,
    status_err: bool,
    // The active tab: session-scoped only. The pane reopens on Feed, or
    // on Relays from your menu; nothing persists.
    tab: SettingsTab,
}

/// The settings tabs (D143's regroup, after docs/design.md's groups and
/// the owner's mapping, Dec 6 2026): what you see (Feed), what you write
/// (Posting), the plumbing you set once (Relays, Wallet), how it looks
/// (Appearance), and your data (Data). Desktop has nothing yet for the
/// doc's Account, Privacy and About groups, so they're left out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsTab {
    Feed,
    Posting,
    Relays,
    Wallet,
    Appearance,
    Data,
}

impl SettingsTab {
    /// Row order.
    const ALL: [SettingsTab; 6] = [
        SettingsTab::Feed,
        SettingsTab::Posting,
        SettingsTab::Relays,
        SettingsTab::Wallet,
        SettingsTab::Appearance,
        SettingsTab::Data,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::Feed => "Feed",
            SettingsTab::Posting => "Posting",
            SettingsTab::Relays => "Relays",
            SettingsTab::Wallet => "Wallet",
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Data => "Data",
        }
    }
}

#[derive(Clone)]
struct RelayEntry {
    url: String,
    read: bool,
    write: bool,
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsView {
    /// Settings opened at `tab` (your menu's Relays row, D143).
    pub(crate) fn at(core: Arc<Core>, tab: SettingsTab, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        let p = prefs::load();
        let undo_secs_val = p.undo_seconds.unwrap_or(5);
        let undo_secs = cx.new(|cx| {
            let mut i = Input::new(cx);
            i.multiline = false;
            i.content = undo_secs_val.to_string();
            i.placeholder("")
        });
        let font_query = cx.new(|cx| Input::single_line("filter fonts", cx));
        cx.observe(&font_query, |_, _, cx| cx.notify()).detach();
        let view = Self {
            core: core.clone(),
            focus: cx.focus_handle(),
            relays: relay_rows(core.current_relays()),
            relays_seen: core.current_relays(),
            direct_relays: satori_core::net_guard::direct_relays(),
            add_relay: cx.new(|cx| Input::single_line("wss://…", cx)),
            relay_read: true,
            relay_write: true,
            private_list: None,
            private_relays: vec![],
            add_private: cx.new(|cx| Input::single_line("wss://…", cx)),
            private_note: None,
            private_busy: false,
            private_confirm: false,
            servers: vec![],
            add_server: cx.new(|cx| Input::single_line("https://…", cx)),
            dark: p.dark,
            undo_enabled: p.undo_enabled.unwrap_or(true),
            undo_secs_val,
            undo_secs,
            zap_instant_sats_val: prefs::zap_instant_sats(),
            zap_instant_sats: cx.new(|cx| {
                let mut i = Input::new(cx);
                i.multiline = false;
                i.content = prefs::zap_instant_sats().to_string();
                i.placeholder("")
            }),
            zap_presets: prefs::zap_presets(),
            zap_add_sats: cx.new(|cx| Input::single_line("sats", cx)),
            zap_add_msg: cx.new(|cx| Input::single_line("message (optional)", cx)),
            machine_hidden: satori_core::store::machine_notes_hidden(),
            hidden_kinds: prefs::content_hidden(),
            reaction_notifs: prefs::get_bool("reactionNotifs"),
            bookmark_public: prefs::get_bool("bookmarkPublic"),
            wallet: core.wallet().status(),
            status: String::new(),
            status_err: false,
            show_all_relays: false,
            show_spam: false,
            filter_words: satori_core::filter::words(),
            filter_tags: satori_core::filter::hashtags(),
            filter_patterns: satori_core::filter::patterns(),
            add_word: cx.new(|cx| Input::single_line("word or phrase", cx)),
            add_tag: cx.new(|cx| Input::single_line("#hashtag", cx)),
            add_pattern: cx.new(|cx| Input::single_line("regular expression", cx)),
            storage: None,
            media_bytes: None,
            rebuild_scheduled: false,
            retention: prefs::retention_days(),
            font_names: cx
                .text_system()
                .all_font_names()
                .into_iter()
                .filter(|n| is_text_face(n))
                .collect(),
            font_picker_open: false,
            font_preview: None,
            font_query: font_query.clone(),
            tab,
        };
        view.pump_feed(core.fetch_media_servers(), cx);
        view.pump_wallet(cx);
        // The storage readout (D99): fetched once at open — the pane is
        // not a live meter, and a stale number on a long-open pane is
        // honest enough for a size.
        let stats_core = core.clone();
        cx.spawn(async move |this, cx| {
            let stats = stats_core.store_stats().await.ok();
            let media = crate::media::cache_bytes();
            let _ = this.update(cx, |this, cx| {
                this.storage = stats;
                this.media_bytes = Some(media);
                cx.notify();
            });
        })
        .detach();
        // Relay health (D33/D36) refreshes on a slow poll: the latency
        // profiles update as queries run, and this pane is the only reader.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                // Dead pane: stop ticking (the timer had no exit at all).
                if this.update(cx, |_this, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        // The pane is a projection — bootstrap may still be landing the
        // NIP-65 (settings.rs catch-up poll: 30 × 800ms).
        cx.spawn(async move |this, cx| {
            for _ in 0..15 {
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                let done = this
                    .update(cx, |this, cx| {
                        if this.relays.is_empty() {
                            this.reload_relays(cx);
                        }
                        !this.relays.is_empty()
                    })
                    .is_ok_and(|done| done);
                if done {
                    break;
                }
            }
        })
        .detach();
        // Opened straight at Relays (your menu): load what the tab's
        // click would.
        let mut view = view;
        if tab == SettingsTab::Relays {
            view.load_private(cx);
        }
        view
    }

    // --- pumps --------------------------------------------------------------

    /// The wallet broadcast → the Wallet row's status (one line; the
    /// manage pane owns the detail).
    fn pump_wallet(&self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let mut rx = self.core.subscribe_wallet();
        cx.spawn(async move |_, cx| {
            loop {
                match rx.recv().await {
                    Ok(wallet::WalletEvent::Status(s)) => {
                        if this
                            .update(cx, |this, cx| {
                                this.wallet = s;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break; // dead pane
                        }
                    }
                    // An event this pane ignores still proves the pump
                    // alive: exit if the pane is gone, rather than wait
                    // for the next Status to notice (review Nov 27 2026).
                    Ok(_) => {
                        if this.upgrade().is_none() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(_) => continue,
                }
            }
        })
        .detach();
    }

    fn pump_feed(&self, mut rx: satori_core::manager::FeedRx, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.on_feed_event(ev, cx));
            }
        })
        .detach();
    }

    fn on_feed_event(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        match ev {
            FeedEvent::MediaServers(servers) => {
                for url in servers {
                    if !self.servers.contains(&url) {
                        self.servers.push(url);
                    }
                }
            }
            // §4.3: kinded copy, not a raw "… {e}" dump — the relays didn't
            // answer. Settings is a form pane, so the strip rides the pane's
            // existing err-styled status line (set_status(_, true)).
            FeedEvent::Failed(e) => self.set_status(format!("The relays didn't answer, {e}"), true),
            _ => {}
        }
        cx.notify();
    }

    fn pump_publish(
        &self,
        mut rx: satori_core::manager::PublishRx,
        done: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let stop = this
                    .update(cx, |this, _cx| match ev {
                        PublishEvent::Committed { .. } => {
                            this.set_status(done.to_string(), false);
                            true
                        }
                        PublishEvent::Failed { error, .. } => {
                            this.set_status(format!("Publish failed: {error}"), true);
                            true
                        }
                        _ => false,
                    })
                    .is_ok_and(|stop| stop);
                if stop {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    // --- filters (D110) -------------------------------------------------------

    /// Re-snapshot core's rules (after an edit lands or fails).
    fn refresh_filters(&mut self) {
        self.filter_words = satori_core::filter::words();
        self.filter_tags = satori_core::filter::hashtags();
        self.filter_patterns = satori_core::filter::patterns();
    }

    /// A word/hashtag edit: publish the mute list, then re-snapshot
    /// (core applied the change optimistically and reverts on failure).
    fn pump_rule(&mut self, mut rx: satori_core::manager::PublishRx, cx: &mut Context<Self>) {
        self.refresh_filters();
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let stop = this
                    .update(cx, |this, cx| {
                        let stop = match ev {
                            PublishEvent::Committed { .. } => {
                                this.set_status("Mute list saved".to_string(), false);
                                true
                            }
                            PublishEvent::Failed { error, .. } => {
                                this.set_status(format!("Publish failed: {error}"), true);
                                true
                            }
                            _ => false,
                        };
                        if stop {
                            this.refresh_filters();
                            cx.notify();
                        }
                        stop
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn add_mute_rule(&mut self, rule: MuteRule, cx: &mut Context<Self>) {
        let input = match rule {
            MuteRule::Word => &self.add_word,
            MuteRule::Hashtag => &self.add_tag,
            // Threads are muted from a post's menu, never typed in.
            MuteRule::Thread => return,
        };
        let raw = input.read(cx).content.trim().to_string();
        let value = match rule {
            MuteRule::Word => satori_core::filter::normalize_word(&raw),
            MuteRule::Hashtag => satori_core::filter::normalize_hashtag(&raw),
            MuteRule::Thread => satori_core::filter::normalize_thread(&raw),
        };
        if value.is_empty() {
            return;
        }
        if rule == MuteRule::Hashtag && value.contains(char::is_whitespace) {
            self.set_status("A hashtag is a single word".into(), true);
            cx.notify();
            return;
        }
        input.clone().update(cx, Input::clear);
        let rx = self.core.set_mute_rule(rule, value, true);
        self.pump_rule(rx, cx);
    }

    fn remove_mute_rule(&mut self, rule: MuteRule, value: String, cx: &mut Context<Self>) {
        let rx = self.core.set_mute_rule(rule, value, false);
        self.pump_rule(rx, cx);
    }

    /// Patterns are a synced pref (`filter_regex`, NIP-78): validate,
    /// write locally, publish forward. Core re-reads the pref within
    /// half a second.
    fn save_patterns(&mut self, patterns: Vec<String>, cx: &mut Context<Self>) {
        let value = serde_json::json!(patterns);
        prefs::set_value("filter_regex", value.clone());
        prefs::sync(&self.core, "filter_regex", value);
        self.filter_patterns = patterns;
        cx.notify();
    }

    fn add_pattern(&mut self, cx: &mut Context<Self>) {
        let raw = self.add_pattern.read(cx).content.trim().to_string();
        if raw.is_empty() {
            return;
        }
        if let Err(e) = satori_core::filter::validate_pattern(&raw) {
            self.set_status(e, true);
            cx.notify();
            return;
        }
        if self.filter_patterns.len() >= satori_core::filter::MAX_PATTERNS {
            self.set_status(
                format!("At most {} patterns", satori_core::filter::MAX_PATTERNS),
                true,
            );
            cx.notify();
            return;
        }
        if self.filter_patterns.contains(&raw) {
            return;
        }
        let mut next = self.filter_patterns.clone();
        next.push(raw);
        self.add_pattern.update(cx, Input::clear);
        self.set_status(String::new(), false);
        self.save_patterns(next, cx);
    }

    fn remove_pattern(&mut self, pattern: &str, cx: &mut Context<Self>) {
        let next: Vec<String> = self
            .filter_patterns
            .iter()
            .filter(|p| *p != pattern)
            .cloned()
            .collect();
        self.save_patterns(next, cx);
    }

    fn toggle_spam_signals(&mut self, cx: &mut Context<Self>) {
        let on = !prefs::get_bool_or("spam_signals", true);
        prefs::set_bool("spam_signals", on);
        prefs::sync(&self.core, "spam_signals", serde_json::json!(on));
        cx.notify();
    }

    fn set_status(&mut self, msg: String, err: bool) {
        self.status = msg;
        self.status_err = err;
    }

    // --- actions ------------------------------------------------------------

    fn add_relay(&mut self, cx: &mut Context<Self>) {
        let url = self.add_relay.read(cx).content.trim().to_string();
        if url.is_empty() {
            return;
        }
        let Some(url) = satori_core::outbox::normalize_relay_url(&url) else {
            self.set_status("Relay URLs start with wss://".into(), true);
            cx.notify();
            return;
        };
        if self.relays.iter().any(|r| r.url == url) {
            self.set_status("That relay is already in the list".into(), true);
            cx.notify();
            return;
        }
        self.relays.push(RelayEntry {
            url,
            read: self.relay_read,
            write: self.relay_write,
        });
        self.add_relay.update(cx, Input::clear);
        cx.notify();
    }

    fn add_server(&mut self, cx: &mut Context<Self>) {
        // normalizeMediaInput: trim, assume https, strip trailing slashes,
        // reject junk, drop duplicates.
        let raw = self.add_server.read(cx).content.trim().to_string();
        if raw.is_empty() {
            return;
        }
        let mut url = raw;
        if !url.starts_with("http://") && !url.starts_with("https://") {
            url = format!("https://{url}");
        }
        while url.ends_with('/') {
            url.pop();
        }
        let host = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or("");
        if host.is_empty() || !host.contains('.') || host.contains(' ') {
            self.set_status("That doesn't look like a URL".into(), true);
            cx.notify();
            return;
        }
        if self.servers.contains(&url) {
            return;
        }
        self.servers.push(url);
        self.add_server.update(cx, Input::clear);
        cx.notify();
    }

    fn remove_server(&mut self, url: &str, cx: &mut Context<Self>) {
        self.servers.retain(|s| s != url);
        cx.notify();
    }

    fn revoke_direct_relay(&mut self, host: &str, cx: &mut Context<Self>) {
        satori_core::net_guard::disallow_direct_relay(host);
        self.direct_relays = satori_core::net_guard::direct_relays();
        cx.notify();
    }

    fn remove_relay(&mut self, url: &str, cx: &mut Context<Self>) {
        self.relays.retain(|r| r.url != url);
        cx.notify();
    }

    fn toggle_relay(&mut self, url: &str, read: bool, cx: &mut Context<Self>) {
        if let Some(entry) = self.relays.iter_mut().find(|r| r.url == url) {
            if read {
                entry.read = !entry.read;
            } else {
                entry.write = !entry.write;
            }
        }
        cx.notify();
    }

    /// Load the private relays: the first visit to the tab, and Reload
    /// (which drops unsaved edits).
    fn load_private(&mut self, cx: &mut Context<Self>) {
        if self.private_busy {
            return;
        }
        self.private_busy = true;
        self.private_confirm = false;
        self.private_list = None;
        self.private_relays.clear();
        self.private_note = Some("Checking your relays…".into());
        let mut rx = self.core.private_relay_list();
        cx.spawn(async move |this, cx| {
            let got = rx.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.private_busy = false;
                this.private_note = None;
                match got {
                    Some(Ok(list)) => {
                        this.private_relays = list.urls.clone();
                        this.private_list = Some(list);
                    }
                    Some(Err(e)) => this.private_note = Some(format!("Couldn't load: {e}")),
                    None => this.private_note = Some("Couldn't load the list.".into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn add_private(&mut self, cx: &mut Context<Self>) {
        let url = self.add_private.read(cx).content.trim().to_string();
        if url.is_empty() || self.private_busy || self.private_list.is_none() {
            return;
        }
        self.private_confirm = false;
        let key = satori_core::outbox::relay_key(&url);
        if !satori_core::outbox::routable_relay(&key) {
            self.private_note = Some("Use a public relay address that starts with wss://".into());
        } else {
            self.private_note = None;
            let have = |u: &String| satori_core::outbox::relay_key(u) == key;
            if !self.private_relays.iter().any(have) {
                self.private_relays.push(url);
            }
            self.add_private.update(cx, Input::clear);
        }
        cx.notify();
    }

    fn remove_private(&mut self, url: &str, cx: &mut Context<Self>) {
        if !self.private_busy {
            self.private_confirm = false;
            self.private_relays.retain(|u| u != url);
            cx.notify();
        }
    }

    fn save_private(&mut self, cx: &mut Context<Self>) {
        let Some(list) = self.private_list.clone().filter(|_| !self.private_busy) else {
            return;
        };
        if self.private_relays.is_empty() && !self.private_confirm {
            self.private_confirm = true;
            cx.notify();
            return;
        }
        self.private_confirm = false;
        self.private_busy = true;
        self.private_note = Some("Saving. Your signer may ask you to approve it.".into());
        let urls = self.private_relays.clone();
        let mut rx = self.core.set_private_relays(list, urls);
        cx.spawn(async move |this, cx| {
            let got = rx.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.private_busy = false;
                match got {
                    Some(PublishEvent::Committed { .. }) => {
                        this.set_status("Private relays saved".into(), false);
                        // The next save needs the new list, not this one.
                        this.load_private(cx);
                    }
                    Some(PublishEvent::Failed { error, .. }) => {
                        this.private_note = Some(format!("Not saved: {error}"));
                    }
                    _ => {
                        this.private_note =
                            Some("No answer. Reload to check whether it was saved.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Show the current relay list, dropping unpublished edits.
    fn reload_relays(&mut self, cx: &mut Context<Self>) {
        self.relays_seen = self.core.current_relays();
        self.relays = relay_rows(self.relays_seen.clone());
        cx.notify();
    }

    fn publish_relays(&mut self, cx: &mut Context<Self>) {
        // Neither means gone from the list: that's what × is for.
        if let Some(off) = self.relays.iter().find(|r| !r.read && !r.write) {
            let url = off.url.clone();
            self.set_status(
                format!("{url} has read and write off. Turn one on, or remove it with ×."),
                true,
            );
            cx.notify();
            return;
        }
        let read: Vec<String> = self
            .relays
            .iter()
            .filter(|r| r.read)
            .map(|r| r.url.clone())
            .collect();
        let write: Vec<String> = self
            .relays
            .iter()
            .filter(|r| r.write)
            .map(|r| r.url.clone())
            .collect();
        if read.is_empty() && write.is_empty() {
            self.set_status("Nothing to publish, add a relay first".into(), true);
            cx.notify();
            return;
        }
        let published = (read.clone(), write.clone());
        let mut rx = self.core.set_relays(self.relays_seen.clone(), read, write);
        self.set_status("Checking for a newer relay list…".into(), false);
        cx.spawn(async move |this, cx| {
            let got = rx.recv().await;
            let _ = this.update(cx, |this, cx| {
                match got {
                    Some(PublishEvent::Committed { .. }) => {
                        // Edits made meanwhile stay on screen.
                        this.relays_seen = published;
                        this.set_status("Relay list published".into(), false);
                    }
                    Some(PublishEvent::Failed { error, .. }) => {
                        this.set_status(format!("Publish failed: {error}"), true);
                    }
                    _ => this.set_status("No answer, so reload to check".into(), true),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn publish_servers(&mut self, cx: &mut Context<Self>) {
        let servers = self.servers.clone();
        if servers.is_empty() {
            self.set_status("Nothing to publish, add a media server first".into(), true);
            cx.notify();
            return;
        }
        let rx = self.core.set_media_servers(servers);
        self.pump_publish(rx, "Media server list published", cx);
    }

    fn set_undo(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.undo_enabled = enabled;
        let mut p = prefs::load();
        p.undo_enabled = Some(enabled);
        p.undo_seconds = Some(self.undo_secs_val);
        prefs::save(&p);
        prefs::stamp("undo_enabled");
        prefs::stamp("undo_seconds");
        self.core.set_undo(enabled, self.undo_secs_val);
        cx.notify();
    }

    fn apply_undo_secs(&mut self, cx: &mut Context<Self>) {
        let raw = self.undo_secs.read(cx).content.trim().to_string();
        match raw.parse::<u32>() {
            Ok(secs) if (1..=30).contains(&secs) => {
                self.undo_secs_val = secs;
                self.set_undo(self.undo_enabled, cx);
            }
            _ => {
                self.set_status("Hold is 1–30 seconds".into(), true);
                cx.notify();
            }
        }
    }

    /// The instant zap's amount (D92): Enter on the field applies (same
    /// pattern as the undo window's seconds).
    fn apply_zap_instant(&mut self, cx: &mut Context<Self>) {
        let raw = self.zap_instant_sats.read(cx).content.trim().to_string();
        match raw.parse::<u64>() {
            Ok(sats) if (1..=100_000).contains(&sats) => {
                self.zap_instant_sats_val = sats;
                prefs::set_zap_instant_sats(sats);
                self.set_status(format!("Bolt taps now send {sats} sats"), false);
            }
            _ => {
                self.set_status("Instant zap is 1–100000 sats".into(), true);
            }
        }
        cx.notify();
    }

    /// Add a preset from the two fields (same sats replaces); the sheet's
    /// "+ save preset" writes the same store.
    fn add_zap_preset(&mut self, cx: &mut Context<Self>) {
        let sats_raw = self.zap_add_sats.read(cx).content.trim().to_string();
        let msg = self.zap_add_msg.read(cx).content.trim().to_string();
        let Ok(sats) = sats_raw.parse::<u64>() else {
            self.set_status("Preset amount is a number of sats".into(), true);
            cx.notify();
            return;
        };
        if sats == 0 {
            self.set_status("Preset amount must be positive".into(), true);
            cx.notify();
            return;
        }
        let mut presets = prefs::zap_presets();
        presets.retain(|p| p.sats != sats);
        presets.insert(0, prefs::ZapPreset { sats, message: msg });
        prefs::save_zap_presets(&presets);
        self.zap_add_sats.update(cx, |i, cx| i.clear(cx));
        self.zap_add_msg.update(cx, |i, cx| i.clear(cx));
        self.set_status("Preset added".into(), false);
        cx.notify();
    }

    fn remove_zap_preset(&mut self, sats: u64, cx: &mut Context<Self>) {
        let mut presets = prefs::zap_presets();
        presets.retain(|p| p.sats != sats);
        prefs::save_zap_presets(&presets);
        self.set_status("Preset removed".into(), false);
        cx.notify();
    }

    fn toggle_machine_notes(&mut self, cx: &mut Context<Self>) {
        self.machine_hidden = !self.machine_hidden;
        prefs::set_bool("machine_notes_hidden", self.machine_hidden);
        prefs::sync(
            &self.core,
            "machine_notes_hidden",
            self.machine_hidden.into(),
        );
        cx.notify();
    }

    fn toggle_reaction_notifs(&mut self, cx: &mut Context<Self>) {
        self.reaction_notifs = !self.reaction_notifs;
        prefs::set_bool("reactionNotifs", self.reaction_notifs);
        prefs::sync(&self.core, "reactionNotifs", self.reaction_notifs.into());
        cx.notify();
    }

    /// Bookmarks scope (D38): local-only for now — the star reads the file
    /// per click, so a flip applies to the next star with no sync hop.
    fn toggle_bookmark_public(&mut self, cx: &mut Context<Self>) {
        self.bookmark_public = !self.bookmark_public;
        prefs::set_bool("bookmarkPublic", self.bookmark_public);
        cx.notify();
    }

    fn toggle_kind(&mut self, kinds: &[u16], cx: &mut Context<Self>) {
        // "On" means no kind of the group is hidden; toggling flips that.
        let hidden_now = kinds.iter().any(|k| self.hidden_kinds.contains(k));
        prefs::set_kinds_hidden(kinds, !hidden_now);
        self.hidden_kinds = prefs::content_hidden();
        // Local recency first (the NIP-78 login overlay defers to it) —
        // a lost publish must not resurrect a stale slot next login and
        // silently revert the toggles (the all-kinds-checked report).
        prefs::sync(
            &self.core,
            "content_hidden",
            serde_json::json!(self.hidden_kinds),
        );
        cx.notify();
    }

    /// A WoT pref flips (WS4): `notif_wot_tier`, `thread_collapse`,
    /// `profile_badge`, `dedup_enabled` — all default ON (core reads the
    /// same keys per call, so a flip lands on the next event / stream).
    fn toggle_wot_pref(&mut self, key: &'static str, cx: &mut Context<Self>) {
        prefs::set_bool(key, !prefs::get_bool_or(key, true));
        cx.notify();
    }

    /// The SpammingUsers surface's un-hide: clear one author's spammer
    /// record so their events store again (the threshold re-arms on a
    /// fresh duplicate streak).
    fn unhide_spammer(&mut self, hex: &str, cx: &mut Context<Self>) {
        self.core.unhide_spammer(hex);
        cx.notify();
    }

    /// The WoT settings group (WS4): the three honest switches plus the
    /// graph's own status — size, qualified set, last rebuild, staleness.
    /// Feature-off is a first-class state: every switch explains what its off
    /// position means.
    fn wot_settings_group(&self, cx: &mut Context<Self>) -> Div {
        use satori_core::wot::{self, WotStatus};
        let tier_on = prefs::get_bool_or("notif_wot_tier", true);
        let collapse_on = prefs::get_bool_or("thread_collapse", true);
        let badge_on = prefs::get_bool_or("profile_badge", true);
        let attestr_on = prefs::get_bool_or("attestr_relay", false);
        let status_line = match self.core.wot_status() {
            WotStatus::SignedOut => "Signed out, every verdict reads unknown.".to_string(),
            WotStatus::OverCap => format!(
                "Over the {}-follow cap, the graph is off, every verdict reads unknown.",
                wot::MAX_FOLLOWS
            ),
            WotStatus::Live(follows, qualified, rebuilt) => {
                let mut line = format!("{follows} follows · {qualified} qualified");
                // D109's switch, shown: whether "nobody you follow follows
                // them" is evidence yet.
                let (applied, _, decisive) = wot::coverage();
                line.push_str(&format!(
                    " · {applied} contact lists loaded · {}",
                    if decisive {
                        "strangers count as outside"
                    } else {
                        "strangers read as unknown for now"
                    }
                ));
                match rebuilt {
                    Some(at) => {
                        line.push_str(&format!(" · rebuilt {}", ago(at)));
                        if std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs().saturating_sub(at) > wot::STALE_SECS)
                            .unwrap_or(false)
                        {
                            line.push_str(" · stale, waiting for fresh contact lists");
                        }
                    }
                    None => line.push_str(" · rebuilding from your follows…"),
                }
                line
            }
        };
        group(
            "Trust (web of trust)",
            "Ten or more of your follows following someone puts them in your \
         network. Once enough of your follows' contact lists are loaded, \
         someone none of your follows follow counts as outside your network. \
         Until then they read as unknown, which is never treated as outside.",
        )
        .child(
            div()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(status_line),
        )
        .child(
            wot_row(
                "notif-tier",
                "Gate out-of-network notifications",
                "Replies, mentions, reactions and reposts from people outside your \
             network stay out of the bell, listed under the hidden count at the \
             bottom of the pane with a Show anyway. Zaps always come through.",
                tier_on,
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_wot_pref("notif_wot_tier", cx))),
        )
        .child(
            wot_row(
                "thread-collapse",
                "Collapse out-of-network thread replies",
                "Replies from authors outside your network start collapsed with a \
             count; one click expands them. Nothing is ever deleted.",
                collapse_on,
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_wot_pref("thread_collapse", cx))),
        )
        .child(
            wot_row(
                "profile-badge",
                "Show the profile trust badge",
                "A quiet pill under the name: In your network / Outside your network. \
             People you follow and unknown show nothing; the Follow button already \
             says you follow them.",
                badge_on,
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_wot_pref("profile_badge", cx))),
        )
        .child(
            wot_row(
                "attestr-relay",
                "Also use Attestr's relay for attestations",
                "Profiles also look for attestations on wss://relay.attestr.xyz, which \
             collects them from public relays, and your vouches are published there \
             too. It's a relay you didn't choose: each profile you open tells it \
             whose attestations you're looking at.",
                attestr_on,
            )
            .on_click(cx.listener(|_, _, _, cx| {
                let on = !prefs::get_bool_or("attestr_relay", false);
                prefs::set_bool("attestr_relay", on);
                satori_core::nip::attestation::set_use_attestr_relay(on);
                cx.notify();
            })),
        )
    }

    /// The SpammingUsers group (WS2's surface, Amethyst SpammingUsersScreen
    /// shape): caught spammers as data — author, duplicate count, per-relay
    /// attribution, last seen — each with an un-hide. Receipts, never labels.
    fn spam_group(&self, cx: &mut Context<Self>) -> Div {
        let report = self.core.spam_report();
        let rows: Vec<AnyElement> = report
            .iter()
            .map(|rec| {
                let relays = rec
                    .relays
                    .iter()
                    .map(|(url, n)| format!("{url} ×{n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let hex = rec.pubkey.clone();
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap_2()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(theme::hairline()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(theme::ink()))
                                    .child(format!(
                                        "{}, {} duplicate(s) · last {}",
                                        short_author(&rec.pubkey),
                                        rec.count,
                                        ago(rec.last_seen)
                                    )),
                            )
                            .child(muted(match relays.is_empty() {
                                true => "no per-relay attribution".to_string(),
                                false => relays,
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("unhide-{hex}")))
                            .cursor_pointer()
                            .text_size(px(theme::T_UI))
                            .child(theme::pressable(div().child("Unhide")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.unhide_spammer(&hex, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let (title, desc) = (
            "Spam receipts",
            "Authors whose duplicate content the filter caught, with per-relay \
         attribution and un-hide on every row.",
        );
        // Collapsible independently of the dedup toggle (the ledger outlives
        // the filter being switched off: switching dedup off stops catching,
        // it doesn't burn the receipts). Collapsed to a count by default.
        let toggle_label = if self.show_spam {
            "hide".to_string()
        } else {
            format!("Show ({})", report.len())
        };
        let show = self.show_spam;
        group(title, desc)
            .child(
                div()
                    .id("spam-receipts-toggle")
                    .cursor_pointer()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::muted()))
                    .child(theme::pressable(div().child(toggle_label)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_spam = !this.show_spam;
                        cx.notify();
                    })),
            )
            .when(show, |g| {
                g.when(rows.is_empty(), |g| {
                    g.child(muted("No one caught this session."))
                })
                .child(div().w_full().flex().flex_col().children(rows))
            })
    }

    // --- Backup: the signed list events, out and back -------------------------

    fn export_backup(&mut self, cx: &mut Context<Self>) {
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let mut rx = core.export_lists();
            if let Some(FeedEvent::BackupJson(json)) = rx.recv().await {
                // Blocking portal dialog on the background executor
                // (composer.rs attachments pattern).
                let path = cx
                    .background_executor()
                    .spawn(async move {
                        rfd::FileDialog::new()
                            .set_file_name("satori-backup.json")
                            .save_file()
                    })
                    .await;
                let _ = this.update(cx, |this, _cx| {
                    if let Some(path) = path {
                        match std::fs::write(&path, json.as_bytes()) {
                            Ok(()) => this.set_status("Backup saved".into(), false),
                            Err(_) => this.set_status("Could not write backup".into(), true),
                        }
                    } // else: cancelled
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn import_backup(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    rfd::FileDialog::new()
                        .add_filter("JSON", &["json"])
                        .pick_file()
                })
                .await;
            let Some(path) = picked else {
                return; // cancelled
            };
            let json = std::fs::read_to_string(&path).ok();
            let Some(json) = json else {
                let _ = this.update(cx, |this, _cx| {
                    this.set_status("Could not read file".into(), true)
                });
                return;
            };
            let mut rx = match this.update(cx, |this, _| this.core.import_lists(json)) {
                Ok(rx) => rx,
                Err(_) => return,
            };
            while let Some(ev) = rx.recv().await {
                let stop = this
                    .update(cx, |this, _cx| match ev {
                        PublishEvent::Restored(n) => {
                            this.set_status(format!("Restored {n} list(s)"), false);
                            true
                        }
                        PublishEvent::Failed { error, .. } => {
                            this.set_status(format!("Import failed: {error}"), true);
                            true
                        }
                        _ => false,
                    })
                    .is_ok_and(|stop| stop);
                if stop {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    // --- tabs (issue #2 IA) ---------------------------------------------------
    //
    // The pane's group bodies are untouched — this is a pure IA restructure:
    // the old one long .child(...) chain is cut into per-tab builders, each
    // returning the groups its tab owns.

    /// The active tab's group column (current_tab is the only dispatch point).
    fn current_tab(&self, cx: &mut Context<Self>) -> Div {
        match self.tab {
            // Feed: what the feed carries, then what it holds back, then
            // whose posts count as in your network, then the bell.
            SettingsTab::Feed => div()
                .flex()
                .flex_col()
                .child(self.content_tab(cx))
                .child(self.new_posts_group(cx))
                .child(self.filters_tab(cx))
                .child(self.trust_tab(cx))
                .child(self.notifications_tab(cx)),
            SettingsTab::Posting => self.composing_tab(cx),
            SettingsTab::Relays => self.relays_tab(cx),
            SettingsTab::Wallet => self.wallet_tab(cx),
            SettingsTab::Appearance => self.appearance_tab(cx),
            SettingsTab::Data => self.data_tab(cx),
        }
    }

    /// The new posts pill (#94): its right-click menu hides it, and this
    /// brings it back, as Android's setting does.
    fn new_posts_group(&self, cx: &mut Context<Self>) -> Div {
        let hidden = super::feed::new_posts_hidden();
        group(
            "New posts",
            "What happens when new posts arrive while you read.",
        )
        .child(
            wot_row(
                "hide-new-posts",
                "Hide the new posts button",
                "Hide the button that appears at the top when new posts arrive. \
                 They still load above where you are reading.",
                hidden,
            )
            .on_click(cx.listener(move |_this, _, _, cx| {
                super::feed::set_new_posts_hidden(!hidden);
                cx.refresh_windows();
            })),
        )
    }

    /// The read side (D102): what the feed carries. The kind catalog is
    /// the densest group in the pane — a tab of its own, named for the
    /// domain, instead of a bury-in-General.
    fn content_tab(&self, cx: &mut Context<Self>) -> Div {
        let machine_hidden = self.machine_hidden;
        let hidden_kinds = self.hidden_kinds.clone();
        div()
            .flex()
            .flex_col()
            // --- Content (the feed catalog) ----------------------------------
            .child(
                group(
                    "Content",
                    "What kinds your feed carries. Applies on the next home refresh.",
                )
                .child(
                    div()
                        .id("machine-notes-row")
                        .w_full()
                        .flex()
                        .items_start()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(theme::T_UI))
                                        .text_color(rgb(theme::ink()))
                                        .child("Hide machine notes"),
                                )
                                .child(muted(
                                    "Kind 1 notes whose whole content is JSON: data apps \
                                     send each other, not something anyone wrote.",
                                )),
                        )
                        .child(toggle("machine-notes", machine_hidden))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_machine_notes(cx))),
                )
                .children(satori_core::store::CATALOG.iter().map(|(label, kinds)| {
                    let kinds: Vec<u16> = kinds.to_vec();
                    let on = !kinds.iter().any(|k| hidden_kinds.contains(k));
                    div()
                        .id(SharedString::from(format!("kind-row-{label}")))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child(label.to_string()),
                        )
                        .child(toggle(format!("kind-{label}"), on))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_kind(&kinds, cx);
                        }))
                })),
            )
    }

    /// Apply a reading face/size change: persist, set, wake every view.
    fn set_text_style(
        &mut self,
        font: Option<Option<String>>,
        scale: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if let Some(font) = font {
            prefs::set_value(
                "text_font",
                serde_json::Value::String(font.clone().unwrap_or_default()),
            );
            theme::set_text_font(font);
            self.font_picker_open = false;
            self.font_preview = None;
        }
        if let Some(scale) = scale {
            prefs::set_value("text_scale", serde_json::Value::from(scale));
            theme::set_text_scale(scale);
        }
        cx.set_global(theme::TextSignal);
        cx.set_global(theme::ThemeSignal);
        cx.notify();
    }

    /// The Text group (D123): face (a filterable list of the installed
    /// families), size (pills), and a live sample.
    fn text_group(&self, cx: &mut Context<Self>) -> Div {
        let current = theme::text_font();
        let scale = theme::text_scale();
        let label = current
            .as_ref()
            .map(|f| f.to_string())
            .unwrap_or_else(|| format!("Default ({})", theme::SANS));
        let mut g = group(
            "Text",
            "The font is used across the app. The size applies to posts, replies and articles. Menus and labels keep theirs.",
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::ink()))
                        .child("Font"),
                )
                .child(
                    div()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::muted()))
                        .child(label),
                )
                .child(
                    seal(
                        "text-font-change",
                        if self.font_picker_open { "Close" } else { "Change…" },
                        theme::muted(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.font_picker_open = !this.font_picker_open;
                        this.font_preview = None;
                        cx.notify();
                    })),
                ),
        );
        // What the sample shows: the previewed face while browsing, else
        // the applied one.
        let shown: Option<String> = match &self.font_preview {
            Some(p) => p.clone(),
            None => current.as_ref().map(|f| f.to_string()),
        };
        if self.font_picker_open {
            let query = self.font_query.read(cx).content.trim().to_lowercase();
            let matches: Vec<String> = self
                .font_names
                .iter()
                .filter(|n| query.is_empty() || n.to_lowercase().contains(&query))
                .take(200)
                .cloned()
                .collect();
            let row = |id: SharedString, text: String, on: bool| {
                div()
                    .id(id)
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded(px(theme::R_EMBED))
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(if on { theme::ink() } else { theme::muted() }))
                    .when(on, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                    .hover(|d| d.bg(theme::hover_wash()))
                    .child(text)
            };
            g = g
                .child(
                    div()
                        .flex()
                        .py_1()
                        .child(field(self.font_query.clone(), "text-font-query")),
                )
                .child(
                    div()
                        .id("text-font-list")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .child(
                            row(
                                "text-font-default".into(),
                                format!("Default ({})", theme::SANS),
                                shown.is_none(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.font_preview = Some(None);
                                cx.notify();
                            })),
                        )
                        .children(matches.into_iter().enumerate().map(|(i, name)| {
                            let on = shown.as_deref() == Some(name.as_str());
                            let pick = name.clone();
                            row(SharedString::from(format!("text-font-{i}")), name, on).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.font_preview = Some(Some(pick.clone()));
                                    cx.notify();
                                }),
                            )
                        })),
                );
        }
        g.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::ink()))
                        .child("Size"),
                )
                .children(theme::TEXT_SCALES.iter().map(|&pct| {
                    let on = scale == pct;
                    div()
                        .id(SharedString::from(format!("text-scale-{pct}")))
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(if on { theme::ink() } else { theme::hairline() }))
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(if on { theme::ink() } else { theme::muted() }))
                        .when(on, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                        .child(format!("{pct}%"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_text_style(None, Some(pct), cx);
                        }))
                })),
        )
        .child(
            div()
                .pt_1()
                .font_family(
                    shown
                        .clone()
                        .map(SharedString::from)
                        .unwrap_or(SharedString::new_static(theme::SANS)),
                )
                .text_size(px(theme::t_body()))
                .line_height(gpui::relative(1.35))
                .text_color(rgb(theme::ink()))
                .child("A quiet place to read. The quick brown fox jumps over the lazy dog."),
        )
        .when(
            self.font_preview.is_some()
                && self.font_preview.clone().flatten() != current.as_ref().map(|f| f.to_string()),
            |d| {
                d.child(div().flex().justify_end().py_1().child(
                    seal("text-font-apply", "Use this font", theme::vermilion()).on_click(
                        cx.listener(|this, _, _, cx| {
                            let pick = this.font_preview.clone().flatten();
                            this.set_text_style(Some(pick), None, cx);
                        }),
                    ),
                ))
            },
        )
    }

    fn appearance_tab(&self, cx: &mut Context<Self>) -> Div {
        let dark = self.dark.unwrap_or(true); // None = night (today's default)
        div()
            .flex()
            .flex_col()
            // --- Appearance (light / dark) ----------------------------------
            .child(
                group(
                    "Appearance",
                    "Ink on paper, the day palette or the night one. Applies at once.",
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .py_1()
                        .child(
                            div()
                                .id("theme-light")
                                .cursor_pointer()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(if !dark { theme::ink() } else { theme::muted() }))
                                .when(!dark, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                .on_click(cx.listener(|_this, _, _, cx| {
                                    cx.emit(Nav::SetTheme(false));
                                }))
                                .child("Light"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::hairline()))
                                .child("·"),
                        )
                        .child(
                            div()
                                .id("theme-dark")
                                .cursor_pointer()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(if dark { theme::ink() } else { theme::muted() }))
                                .when(dark, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                .on_click(cx.listener(|_this, _, _, cx| {
                                    cx.emit(Nav::SetTheme(true));
                                }))
                                .child("Dark"),
                        ),
                ),
            )
            // --- Text (D123): the reading face and size --------------------
            .child(self.text_group(cx))
            // --- Posts: what a post's header shows ----------------------------
            .child(
                group("Posts", "What shows in a post's header.").child(
                    wot_row(
                        "show-pow",
                        "Show proof of work",
                        "A \"PoW 21\" chip after the time on posts made with real \
                     proof of work: how hard the author's app worked to make the \
                     post, which some relays ask for to keep out spam.",
                        super::content::show_pow(),
                    )
                    .on_click(cx.listener(|_this, _, _, cx| {
                        super::content::set_show_pow(!super::content::show_pow());
                        cx.refresh_windows();
                    })),
                ),
            )
    }

    /// Your data: the list backup and the local store.
    fn data_tab(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            // --- List backup: the signed list events ------------------------
            .child(
                group(
                    "List backup",
                    "Your follows, mutes, bookmarks and relay lists as signed events. Restoring re-publishes them fresh.",
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Export"),
                        )
                        .child(
                            seal("export-backup", "Save…", theme::muted())
                                .on_click(cx.listener(|this, _, _, cx| this.export_backup(cx))),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Import & restore"),
                        )
                        .child(
                            seal("import-backup", "Choose file…", theme::muted())
                                .on_click(cx.listener(|this, _, _, cx| this.import_backup(cx))),
                        ),
                ),
            )
            // --- Storage (D99): the retention lever + the footprint --------
            .child(
                group(
                    "Storage",
                    "The store is a cache; the relays are the archive. Feed content older than the window is removed locally and returns from your relays when you scroll. Your zaps, messages and lists are never touched.",
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_none()
                                .w(px(160.0))
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Keep feed history"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .children(RETENTION_CHOICES.iter().map(|(label, days)| {
                                    let on = self.retention == *days;
                                    div()
                                        .id(SharedString::from(format!("retention-{label}")))
                                        .cursor_pointer()
                                        .px_2()
                                        .py_0p5()
                                        .rounded(px(theme::R_EMBED))
                                        .border_1()
                                        .border_color(rgb(if on {
                                            theme::ink()
                                        } else {
                                            theme::hairline()
                                        }))
                                        .text_size(px(theme::T_SMALL))
                                        .text_color(rgb(if on {
                                            theme::ink()
                                        } else {
                                            theme::muted()
                                        }))
                                        .when(on, |d| {
                                            d.font_weight(gpui::FontWeight::SEMIBOLD)
                                        })
                                        .child(*label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.retention = *days;
                                            prefs::set_retention_days(*days);
                                            cx.notify();
                                        }))
                                })),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Store"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child(match self.storage {
                                    Some((bytes, count)) => format!(
                                        "{} · {} events",
                                        format_bytes(bytes),
                                        format_count(count)
                                    ),
                                    None => "…".to_string(),
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Media cache"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child(self
                                    .media_bytes
                                    .map(format_bytes)
                                    .unwrap_or_else(|| "…".into())),
                        )
                        .child(
                            seal("media-cache-clear", "Clear", theme::muted())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    crate::media::cache_clear();
                                    this.media_bytes = Some(0);
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Rebuild"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .child("Compacts the store's file"),
                        )
                        .child(
                            seal("store-rebuild", "Next launch", theme::muted())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.rebuild_scheduled =
                                        satori_core::store::schedule_rebuild().is_ok();
                                    cx.notify();
                                }))
                                .when(self.rebuild_scheduled, |d| d.child("Scheduled")),
                        ),
                ),
            )
    }

    fn composing_tab(&self, cx: &mut Context<Self>) -> Div {
        let undo_enabled = self.undo_enabled;
        let undo_secs = self.undo_secs.clone();
        let servers = self.servers.clone();
        let add_server = self.add_server.clone();
        div()
            .flex()
            .flex_col()
            // --- Composing (the undo window) --------------------------------
            .child(
                group(
                    "Composing",
                    "The undo window is the breath before speech: posts are held before they go out.",
                )
                .child(
                    div()
                        .id("undo-row")
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Undo window"),
                        )
                        .child(toggle("undo-toggle", undo_enabled))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_undo(!this.undo_enabled, cx);
                        })),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .when(undo_enabled, |d| {
                            d.child(field(undo_secs, "undo-secs-field"))
                                .child(muted("seconds (1–30, Enter applies)"))
                        })
                        .when(!undo_enabled, |d| {
                            d.child(
                                div()
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(theme::muted()))
                                    .child("Posts publish immediately."),
                            )
                        }),
                ),
            )
            // --- Media servers (Blossom, kind 10063) -------------------------
            .child(
                group(
                    "Media servers",
                    "Where your pictures upload (Blossom). With no list, uploads use \
                     blossom.primal.net.",
                )
                .child(div().w_full().flex().flex_col().gap_0p5().children(
                    servers.iter().map(|url| {
                        let url_for_x = url.clone();
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .py_0p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(theme::ink()))
                                    .child(url.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("media-remove-{url}")))
                                    .cursor_pointer()
                                    .px_1()
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(theme::muted()))
                                    .child("×")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_server(&url_for_x, cx);
                                    })),
                            )
                    }),
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pt_1()
                        .child(field(add_server, "add-server-field"))
                        .child(
                            seal("add-server", "Add", theme::vermilion())
                                .on_click(cx.listener(|this, _, _, cx| this.add_server(cx))),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .pt_1()
                        .child(
                            seal("publish-media", "Publish media server list", theme::vermilion())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.publish_servers(cx);
                                })),
                        ),
                ),
            )
            // --- Bookmarks (D38) ---------------------------------------------
            .child(
                group(
                    "Bookmarks",
                    "Private bookmarks are nip44-encrypted (kind 10003). Public ones \
                     are a plain NIP-51 list (kind 30001) anyone can read; both show \
                     in the Bookmarks page.",
                )
                .child(
                    div()
                        .id("bookmark-public-row")
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Stars write public bookmarks"),
                        )
                        .child(toggle("bookmark-public", self.bookmark_public))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_bookmark_public(cx);
                        })),
                ),
            )
    }

    fn relays_tab(&self, cx: &mut Context<Self>) -> Div {
        let relays = self.relays.clone();
        let relay_read = self.relay_read;
        let relay_write = self.relay_write;
        let add_relay = self.add_relay.clone();
        div()
            .flex()
            .flex_col()
            // --- Relays (NIP-65, kind 10002) ---------------------------------
            .child(
                group(
                    "Relays",
                    "Where your events go and come from, published as your NIP-65 list. \
                     Five indexers always serve reads.",
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .children(relays.iter().map(|relay| {
                            let url_t = relay.url.clone();
                            let url_w = relay.url.clone();
                            let url_for_x = relay.url.clone();
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .py_0p5()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(theme::T_UI))
                                        .text_color(rgb(theme::ink()))
                                        .child(relay.url.clone()),
                                )
                                .child(
                                    toggle(
                                        SharedString::from(format!("relay-r-{}", relay.url)),
                                        relay.read,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.toggle_relay(&url_t, true, cx);
                                        },
                                    )),
                                )
                                .child(
                                    toggle(
                                        SharedString::from(format!("relay-w-{}", relay.url)),
                                        relay.write,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.toggle_relay(&url_w, false, cx);
                                        },
                                    )),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "relay-remove-{}",
                                            relay.url
                                        )))
                                        .cursor_pointer()
                                        .px_1()
                                        .text_size(px(theme::T_UI))
                                        .text_color(rgb(theme::muted()))
                                        .child("×")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove_relay(&url_for_x, cx);
                                        })),
                                )
                        })),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pt_1()
                        .child(field(add_relay, "add-relay-field"))
                        .child(toggle("relay-add-read", relay_read).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.relay_read = !this.relay_read;
                                cx.notify();
                            },
                        )))
                        .child(toggle("relay-add-write", relay_write).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.relay_write = !this.relay_write;
                                cx.notify();
                            },
                        )))
                        .child(
                            seal("add-relay", "Add", theme::vermilion())
                                .on_click(cx.listener(|this, _, _, cx| this.add_relay(cx))),
                        ),
                )
                .child(muted(
                    "the two toggles set read / write for the relay you add",
                ))
                .child(div().w_full().flex().justify_end().gap_2().pt_1().child(
                    seal("reload-relays", "Reload", theme::muted())
                        .on_click(cx.listener(|this, _, _, cx| this.reload_relays(cx))),
                ).child(
                    seal("publish-relays", "Publish relay list", theme::vermilion()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.publish_relays(cx);
                        }),
                    ),
                )),
            )
            .child(self.private_relays_group(cx))
            // --- Direct-relay exemptions (issue #11, review Tier 2.1) ------
            // Consent granted from a pasted URI's screening dialog: these
            // hosts dial directly, bypassing screening, for every relay
            // use. The pane is the revocation surface. The field, not the
            // global: the render body would otherwise clone+sort the set
            // 2-3 times per paint.
            .child(
                group(
                    "Direct-relay exemptions",
                    "Hosts you allowed from a wallet or bunker URI's private-address warning. They dial directly, bypassing relay screening, for every use. Revoke to screen them again.",
                )
                .when(self.direct_relays.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::muted()))
                            .child("none"),
                    )
                })
                .children(self.direct_relays.iter().map(|host| {
                    let host_rm = host.clone();
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_0p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child(host.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "direct-revoke-{}",
                                    host
                                )))
                                .cursor_pointer()
                                .px_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child("revoke")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.revoke_direct_relay(&host_rm, cx);
                                })),
                        )
                })),
            )
            // --- Relay health (D33/D36 learned state, WS1's last item) ------
            .child(self.relay_health_group(cx))
    }

    /// The private relays (NIP-37, kind 10013, D132). An old list can
    /// hold a relay that's gone, and drafts never go around it.
    fn private_relays_group(&self, cx: &mut Context<Self>) -> Div {
        let loaded = self.private_list.as_ref();
        let changed = loaded.is_some_and(|list| list.urls != self.private_relays);
        group(
            "Private relays",
            "Where your drafts sync, encrypted. With none, they use your write \
             relays. Other apps can use this list too. The addresses are \
             encrypted.",
        )
        .when(loaded.is_some() && self.private_relays.is_empty(), |d| {
            d.child(muted("none"))
        })
        .children(self.private_relays.iter().map(|url| {
            let gone = url.clone();
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .py_0p5()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::ink()))
                        .child(url.clone()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("private-remove-{url}")))
                        .a11y_button(format!("Remove {url}"))
                        .cursor_pointer()
                        .px_1()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::muted()))
                        .child("×")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_private(&gone, cx);
                        })),
                )
        }))
        .when(loaded.is_some() && !self.private_busy, |d| {
            d.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .child(field(self.add_private.clone(), "add-private-field"))
                    .child(
                        seal("add-private", "Add", theme::vermilion())
                            .on_click(cx.listener(|this, _, _, cx| this.add_private(cx))),
                    ),
            )
        })
        .when(changed, |d| {
            d.child(muted(
                "Not saved yet. Drafts already synced stay on the old relays, \
                 and move when you next edit them.",
            ))
        })
        .when(self.private_confirm, |d| {
            d.child(muted(
                "With no private relays, drafts sync to your write relays. They \
                 stay encrypted, but those relays can see that you have drafts \
                 and when they change. This also changes the list for your \
                 other apps.",
            ))
        })
        .when_some(self.private_note.clone(), |d, note| d.child(muted(note)))
        .when(!self.private_busy, |d| {
            let save = match self.private_confirm {
                true => "Use my write relays",
                false => "Save private relays",
            };
            d.child(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .pt_1()
                    .child(
                        seal("reload-private", "Reload", theme::muted())
                            .on_click(cx.listener(|this, _, _, cx| this.load_private(cx))),
                    )
                    .when(changed, |d| {
                        d.child(
                            seal("save-private", save, theme::vermilion())
                                .on_click(cx.listener(|this, _, _, cx| this.save_private(cx))),
                        )
                    }),
            )
        })
    }

    fn trust_tab(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            // --- Trust (web of trust, WS4): the network only (D111) -------
            .child(self.wot_settings_group(cx))
    }

    /// The Filters tab (D110): the spam-signal switch, then the user's
    /// own rules. Every match collapses with its reason (feeds, threads)
    /// or moves to the notification receipts; nothing is deleted.
    fn filters_tab(&self, cx: &mut Context<Self>) -> Div {
        let spam_on = prefs::get_bool_or("spam_signals", true);
        let dedup_on = prefs::get_bool_or("dedup_enabled", true);
        div()
            .flex()
            .flex_col()
            .child(
                group(
                    "Spam signals",
                    "Checks that need no word lists. Lookalike and copy-paste spam only \
                     counts for people outside your follows and your network; the \
                     duplicate filter spares you and your follows.",
                )
                .child(
                    wot_row(
                        "spam-signals",
                        "Hide lookalike and copy-paste spam",
                        "Notes that disguise words with lookalike letters (Cyrillic, Greek \
                         or Cherokee letters posing as Latin ones), or the same message sent \
                         by several accounts, collapse with the reason. Notifications move \
                         them to the hidden list.",
                        spam_on,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_spam_signals(cx))),
                )
                // The duplicate filter moved here from Trust (D111): it
                // judges content, not the graph.
                .child(
                    wot_row(
                        "dedup",
                        "Duplicate-content filter",
                        "An account that sends identical content five times stops \
                         showing. Caught accounts are listed below with the relays \
                         that delivered them, each with an un-hide.",
                        dedup_on,
                    )
                    .on_click(
                        cx.listener(|this, _, _, cx| this.toggle_wot_pref("dedup_enabled", cx)),
                    ),
                ),
            )
            // The receipts ledger is independent of the dedup switch:
            // switching the filter off stops the catching, not the ledger.
            .child(self.spam_group(cx))
            .child(self.rule_group(
                "Muted words",
                "Notes containing these collapse with the reason, from anyone but you. \
                 A single word matches whole words only; a phrase matches anywhere. \
                 Lookalike letters are seen through. Saved privately in your mute list, \
                 so other clients can use it too.",
                "word",
                self.filter_words.clone(),
                self.add_word.clone(),
                |s| s.to_string(),
                |this, v, cx| this.remove_mute_rule(MuteRule::Word, v, cx),
                |this, cx| this.add_mute_rule(MuteRule::Word, cx),
                cx,
            ))
            .child(self.rule_group(
                "Muted hashtags",
                "Notes tagged with these collapse with the reason. Saved privately in \
                 your mute list.",
                "tag",
                self.filter_tags.clone(),
                self.add_tag.clone(),
                |s| format!("#{s}"),
                |this, v, cx| this.remove_mute_rule(MuteRule::Hashtag, v, cx),
                |this, cx| this.add_mute_rule(MuteRule::Hashtag, cx),
                cx,
            ))
            .child(self.rule_group(
                "Patterns",
                "Regular expressions, case-insensitive, matched against the note text \
                 (for example air\\s*drop). Synced to your other Satori installs as \
                 encrypted app data; other clients don't read these.",
                "pattern",
                self.filter_patterns.clone(),
                self.add_pattern.clone(),
                |s| s.to_string(),
                |this, v, cx| this.remove_pattern(&v, cx),
                |this, cx| this.add_pattern(cx),
                cx,
            ))
    }

    /// One rule list: the entries with a remove ×, then the add field.
    #[allow(clippy::too_many_arguments)]
    fn rule_group(
        &self,
        title: &str,
        description: &str,
        id: &'static str,
        items: Vec<String>,
        input: Entity<Input>,
        show: fn(&str) -> String,
        remove: fn(&mut Self, String, &mut Context<Self>),
        add: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Div {
        let empty = items.is_empty();
        group(title, description)
            .child(div().w_full().flex().flex_col().gap_0p5().children(
                items.into_iter().enumerate().map(|(i, item)| {
                    let label = show(&item);
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_0p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child(label.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("rule-remove-{id}-{i}")))
                                .a11y_button(format!("Remove {label}"))
                                .cursor_pointer()
                                .px_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child("×")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    remove(this, item.clone(), cx);
                                })),
                        )
                }),
            ))
            .when(empty, |d| d.child(muted("None yet.")))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .child(field(input, &format!("add-{id}-field")))
                    .child(
                        seal(format!("add-{id}"), "Add", theme::vermilion())
                            .on_click(cx.listener(move |this, _, _, cx| add(this, cx))),
                    ),
            )
    }

    fn notifications_tab(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            // --- Notifications (the bell's content) --------------------------
            .child(
                group(
                    "Notifications",
                    "What the bell counts. Applies the next time the stream opens.",
                )
                .child(
                    div()
                        .id("reaction-notifs-row")
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Show reactions in notifications"),
                        )
                        .child(toggle("reaction-notifs", self.reaction_notifs))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_reaction_notifs(cx);
                        })),
                ),
            )
    }

    fn wallet_tab(&self, cx: &mut Context<Self>) -> Div {
        let zap_instant_sats = self.zap_instant_sats.clone();
        let zap_add_sats = self.zap_add_sats.clone();
        let zap_add_msg = self.zap_add_msg.clone();
        let zap_presets_snapshot = self.zap_presets.clone();
        div()
            .flex()
            .flex_col()
            // --- Wallet (NWC zaps, D20) --------------------------------------
            .child(
                group(
                    "Wallet",
                    "Connect a lightning wallet (NIP-47) and the bolt on every post zaps.",
                )
                .child(
                    div()
                        .id("wallet-row")
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child(match &self.wallet {
                                    Status::Disconnected => "No wallet connected".to_string(),
                                    Status::Connecting => "Reaching the wallet…".to_string(),
                                    Status::Ready(info) => {
                                        let mut line = if info.alias.is_empty() {
                                            "Wallet connected".to_string()
                                        } else {
                                            format!("Wallet connected, {}", info.alias)
                                        };
                                        if let Some(msat) = info.balance_msat {
                                            line.push_str(&format!(" · {} sats", msat / 1000));
                                        }
                                        line
                                    }
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::vermilion()))
                                .child("Manage"),
                        )
                        .on_click(cx.listener(|_this, _, _, cx| {
                            cx.emit(Nav::OpenWallet);
                        })),
                ),
            )
            // --- Zap presets (D92) ------------------------------------------
            .child(
                group(
                    "Zap presets",
                    "The zap sheet's pill strip. Add here or save from the sheet (right-click a pill removes it); a preset's message autofills only an empty message field.",
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::ink()))
                                .child("Instant zap amount"),
                        )
                        .child(field(zap_instant_sats, "zap-instant-field"))
                        .child(muted("sats (1–100000, Enter applies)")),
                )
                .child({
                    let mut col = div().w_full().flex().flex_col();
                    for p in zap_presets_snapshot.iter() {
                        let sats = p.sats;
                        col = col.child(
                            div()
                                .id(SharedString::from(format!("zap-preset-{sats}")))
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .py_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(theme::T_UI))
                                        .text_color(rgb(theme::ink()))
                                        .child(if p.message.is_empty() {
                                            format!("{} sats", p.sats)
                                        } else {
                                            format!("{} sats · {}", p.sats, p.message)
                                        }),
                                )
                                .child(
                                    seal(
                                        format!("zap-preset-remove-{sats}"),
                                        "Remove",
                                        theme::muted(),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_zap_preset(sats, cx);
                                    })),
                                ),
                        );
                    }
                    col
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(field(zap_add_sats, "zap-add-sats-field"))
                        .child(field(zap_add_msg, "zap-add-msg-field"))
                        .child(
                            seal("zap-preset-add", "Add", theme::muted()).on_click(
                                cx.listener(|this, _, _, cx| this.add_zap_preset(cx)),
                            ),
                        ),
                ),
            )
    }

    /// The segmented tab row: label-sized segments sharing the width, a hairline under the row,
    /// and the active marker is the seal's state-marking role (0.2 spec
    /// §1.1: vermilion marks active state) — a 2px vermilion underline laid
    /// over that hairline. Muted text for inactive tabs, ink for the active
    /// one. The row sits OUTSIDE the scrolled region (see render), so the
    /// groups scroll under it.
    fn tab_row(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .rounded(px(theme::R_EMBED))
            .border_b_1()
            .border_color(rgb(theme::hairline()))
            .children(SettingsTab::ALL.iter().map(|tab| {
                let tab = *tab;
                let active = tab == self.tab;
                div()
                    .id(SharedString::from(format!("settings-tab-{}", tab.label())))
                    .cursor_pointer()
                    // Sized to the label, the leftover width shared
                    // equally: every label gets the same gap. Equal
                    // cells (flex_1) crowded the long labels (Notifications
                    // against Composing) and stranded the short ones.
                    .flex_auto()
                    .flex()
                    .justify_center()
                    .px_1()
                    .py_1()
                    .whitespace_nowrap()
                    .relative()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(if active { theme::ink() } else { theme::muted() }))
                    .when(active, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.tab != tab {
                            this.tab = tab;
                            if tab == SettingsTab::Relays && this.private_list.is_none() {
                                this.load_private(cx);
                            }
                            cx.notify();
                        }
                    }))
                    .child(tab.label())
                    .when(active, |d| {
                        // The seal's state-marking role, not decoration:
                        // 2px vermilion over the row's hairline.
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(2.))
                                .bg(rgb(theme::vermilion())),
                        )
                    })
            }))
    }
}
/// The relay-health group (WS4): surface what core already LEARNS about
/// each relay (D33 latency EWMA + read-dead, D36 write-dead) as a passive
/// pane — no probing, no edits; everyday queries did the measuring.
/// Presentation-layer triage (maintainer-approved): with dozens of relays
/// the full table was a wall of noise, so — all healthy renders ONE
/// whisper line, and only flagged rows (read-dead, write-dead, latency
/// outliers) render inline, with a collapsed-by-default "show all" toggle
/// for the full table. All configured relays read-dead renders §4.4's
/// degraded pill (a state, not an error — D26's split).
impl SettingsView {
    fn relay_health_group(&self, cx: &mut Context<Self>) -> Div {
        use satori_core::relay_latency::RelayHealth;
        let health: Vec<RelayHealth> = satori_core::manager::Core::relay_health();
        let lookup = |url: &str| health.iter().find(|h| h.url == url).cloned();
        // Configured relays first, in list order; profiled-but-dropped ones
        // (the LRU still remembers them) append, alphabetically for stable order.
        let mut extras: Vec<RelayHealth> = health
            .iter()
            .filter(|h| !self.relays.iter().any(|r| r.url == h.url))
            .cloned()
            .collect();
        extras.sort_by(|a, b| a.url.cmp(&b.url));

        let degraded = !self.relays.is_empty()
            && self
                .relays
                .iter()
                .all(|r| lookup(&r.url).is_some_and(|h| h.read_dead));

        let stat_line = |h: &RelayHealth| {
            if h.n == 0 {
                "no samples yet".to_string()
            } else {
                format!("{} ms · {} queries", h.ms, h.n)
            }
        };

        // Configured relays first, in list order; profiled-but-dropped ones
        // (the LRU still remembers them) append, alphabetically for stability.
        let mut rows: Vec<(String, Option<RelayHealth>)> = self
            .relays
            .iter()
            .map(|r| (r.url.clone(), lookup(&r.url)))
            .collect();
        rows.extend(extras.into_iter().map(|h| (h.url.clone(), Some(h))));

        // Latency-outlier threshold (named, deliberate): a relay counts as
        // an outlier only when its median-relative latency exceeds 2× the
        // median — a simple "meaningfully slower than typical" gate, slowest
        // 3 among those. Well under doubles read as noise (scheduling jitter
        // alone); anything past 2× dominates the query's critical path.
        const OUTLIER_MEDIAN_MULTIPLE: u64 = 2;
        const OUTLIER_MAX: usize = 3;
        let mut mss: Vec<u64> = rows
            .iter()
            .filter_map(|(_, h)| h.as_ref().filter(|h| h.n > 0).map(|h| h.ms))
            .collect();
        mss.sort_unstable();
        let median = mss
            .get(mss.len() / 2)
            .copied()
            .filter(|m| *m > 0)
            .unwrap_or(0);
        let mut outliers: Vec<(usize, u64)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, (_, h))| {
                let h = h.as_ref()?;
                (h.n > 0 && h.ms > OUTLIER_MEDIAN_MULTIPLE * median).then_some((i, h.ms))
            })
            .collect::<Vec<(usize, u64)>>();
        outliers.sort_by_key(|a| std::cmp::Reverse(a.1));
        outliers.truncate(OUTLIER_MAX);
        let outlier_rows: Vec<usize> = outliers.into_iter().map(|(i, _)| i).collect();

        // Flagged = dead (read or write) or a latency outlier.
        let flagged: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, (_, h))| {
                let h = h.as_ref()?;
                (h.read_dead || h.write_dead || outlier_rows.contains(&i)).then_some(i)
            })
            .collect();

        // The one healthy line (T_SMALL, muted, `muted()`-shaped): relay
        // count, an answering summary, and the slowest sampled latency.
        let all_healthy = |d: Div| {
            let n = rows.len();
            let slowest = mss.last().copied().unwrap_or(0);
            let summary = if mss.is_empty() {
                format!("{n} relays · no samples yet")
            } else {
                format!("{n} relays · all answering · slowest {slowest} ms")
            };
            d.child(muted(summary))
        };

        let row_el = |(url, h): &(String, Option<RelayHealth>)| {
            let mut row = div().w_full().flex().items_center().gap_2().py_0p5().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme::T_UI))
                    .text_color(rgb(theme::ink()))
                    .child(url.clone()),
            );
            if let Some(h) = h {
                if h.read_dead {
                    row = row.child(
                        div()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::err()))
                            .child("Not answering reads"),
                    );
                }
                if h.write_dead {
                    row = row.child(
                        div()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::warn()))
                            .child("Not taking posts"),
                    );
                }
                row = row.child(
                    div()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .child(stat_line(h)),
                );
            }
            row
        };

        let mut pane = group(
            "Relay health",
            "What everyday queries have learned about each relay, response \
             times, and relays that stopped answering reads or writes.",
        );
        if flagged.is_empty() {
            pane = all_healthy(pane);
        } else {
            pane = pane
                .when(degraded, |d| {
                    d.child(div().py_1().child(states::offline_pill(
                        "the relays didn't answer, reading is degraded",
                    )))
                })
                // Only the flagged rows render inline, in table order.
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .children(flagged.iter().map(|&i| row_el(&rows[i]))),
                )
                // The quiet session-scoped expand, collapsed by default.
                .child(
                    div()
                        .id("relay-health-show-all")
                        .cursor_pointer()
                        .pt_1()
                        .text_size(px(theme::T_SMALL))
                        .child(theme::pressable(div().child(if self.show_all_relays {
                            format!("Hide the full list ({} relays)", rows.len())
                        } else {
                            format!("Show all {} relays", rows.len())
                        })))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_all_relays = !this.show_all_relays;
                            cx.notify();
                        })),
                )
                .when(self.show_all_relays, |d| {
                    d.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .pt_1()
                            .children(rows.iter().map(row_el)),
                    )
                });
        }
        pane
    }
}

fn relay_rows((read, write): (Vec<String>, Vec<String>)) -> Vec<RelayEntry> {
    let mut rows: Vec<RelayEntry> = read
        .iter()
        .map(|url| RelayEntry {
            url: url.clone(),
            read: true,
            write: write.contains(url),
        })
        .collect();
    for url in write {
        if !rows.iter().any(|r| r.url == url) {
            rows.push(RelayEntry {
                url,
                read: false,
                write: true,
            });
        }
    }
    rows
}

/// The quiet pill switch (sumi-e: a dot moving between two states).
fn toggle(id: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id.into())
        .cursor_pointer()
        .w(px(30.))
        .h(px(16.))
        .rounded_full()
        .border_1()
        .border_color(rgb(if on {
            theme::vermilion()
        } else {
            theme::muted()
        }))
        .bg(rgb(theme::washi()))
        .flex()
        .items_center()
        .when(on, |d| d.justify_end())
        .when(!on, |d| d.justify_start())
        .p(px(2.))
        .child(div().size(px(10.)).rounded_full().bg(rgb(if on {
            theme::vermilion()
        } else {
            theme::muted()
        })))
}

/// The retention lever's choices (D99): the label and the window in
/// days (None = forever, the prune is off). The order is the pill row's.
const RETENTION_CHOICES: [(&str, Option<u64>); 5] = [
    ("2 weeks", Some(14)),
    ("1 month", Some(30)),
    ("3 months", Some(90)),
    ("1 year", Some(365)),
    ("forever", None),
];

/// Bytes as the readout shows them: MB below a thousand, GB past it.
/// Whether a family belongs in the text font list (D123): hidden faces,
/// emoji, symbol, dingbat and icon fonts are left out. They carry no
/// letters, so every glyph of a note falls back through the system's
/// fonts (slow on first use, and unreadable as a choice).
fn is_text_face(name: &str) -> bool {
    if name.starts_with('.') || name == theme::EMOJI {
        return false;
    }
    let lower = name.to_lowercase();
    const NOT_TEXT: [&str; 9] = [
        "emoji", "symbol", "dingbat", "icon", "awesome", "d050000l", "wingding", "webding", "math",
    ];
    !NOT_TEXT.iter().any(|w| lower.contains(w))
}

fn format_bytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1048576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{} MB", mb.round() as u64)
    }
}

/// Thousands-separated count (the readout's "38,210 events").
fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A settings group: title + description + rows chained as children.
fn group(title: &str, description: &str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .p_4()
        .pt_3()
        // The group's inner separator: hairline at FULL strength — this is
        // a rule inside the pane's composed surface, not a panel border
        // (theme::hairline_strong, 0.2 spec §1.1's two-stroke discipline).
        .border_b_1()
        .border_color(rgb(theme::hairline_strong()))
        .child(
            div()
                .text_size(px(theme::T_SMALL))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme::muted()))
                .child(title.to_string()),
        )
        .when(!description.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::muted()))
                    .child(description.to_string()),
            )
        })
}

fn field(input: Entity<Input>, id: &str) -> impl IntoElement {
    let focus_target = input.clone();
    div()
        .id(SharedString::from(id.to_string()))
        .cursor_text()
        .flex_1()
        .min_w_0()
        .h(px(30.))
        .px_2()
        .rounded(px(theme::R_INPUT))
        .bg(rgb(theme::panel()))
        .border_1()
        .border_color(rgb(theme::hairline()))
        .child(input)
        // Click-to-focus, explicitly: the Input's own hitbox didn't win the
        // focus transfer in this pane (login/search autofocus instead).
        .on_click(move |_, window, cx| {
            let fh = focus_target.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        })
}

fn seal(id: impl Into<SharedString>, label: &str, color: u32) -> Stateful<Div> {
    div()
        .id(id.into())
        .a11y_button(label.to_string())
        .cursor_pointer()
        .px_2()
        .py_1()
        .text_size(px(theme::T_UI))
        .text_color(rgb(color))
        .child(label.to_string())
}

fn muted(text: impl Into<String>) -> Div {
    div()
        .text_size(px(theme::T_SMALL))
        .text_color(rgb(theme::muted()))
        .child(text.into())
}

/// Relative staleness for the WoT status lines ("rebuilt 5m ago").
fn ago(secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let d = now.saturating_sub(secs);
    match d {
        0..=90 => "just now".to_string(),
        _ if d < 3600 => format!("{}m ago", d / 60),
        _ if d < 86_400 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86_400),
    }
}

/// The shared bech32-prefix shape: an npub's first 12 chars + ellipsis.
/// The blocked/spam author rows (short_author) render it — one spelling,
/// or the callers drift. `None` when the hex doesn't parse; each caller
/// owns its miss tail.
fn bech32_short(hex: &str) -> Option<String> {
    PublicKey::from_str(hex)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .map(|full| format!("{}…", &full[..12]))
}

/// A caught spammer's short display key: npub prefix when the hex
/// parses, the hex prefix otherwise.
fn short_author(hex: &str) -> String {
    bech32_short(hex).unwrap_or_else(|| format!("{}…", hex.chars().take(8).collect::<String>()))
}

/// One WoT settings row: label + the quiet pill toggle, the undo row's
/// shape (the group() helpers' most common child).
fn wot_row(id: &str, label: &str, sub: &str, on: bool) -> gpui::Stateful<Div> {
    div()
        .id(SharedString::from(format!("wot-row-{id}")))
        .w_full()
        .flex()
        .items_start()
        .gap_2()
        .py_1()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::ink()))
                        .child(label.to_string()),
                )
                .child(muted(sub)),
        )
        .child(toggle(SharedString::from(format!("wot-toggle-{id}")), on))
}

impl EventEmitter<Nav> for SettingsView {}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        let status_err = self.status_err;

        div()
            .id("settings-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                // Enter acts on whichever row is focused (single-line Inputs
                // don't bind enter, so it bubbles here).
                if ev.keystroke.key == "enter" {
                    if this.add_relay.read(cx).focus_handle(cx).is_focused(window) {
                        this.add_relay(cx);
                    } else if this.add_server.read(cx).focus_handle(cx).is_focused(window) {
                        this.add_server(cx);
                    } else if this.add_word.read(cx).focus_handle(cx).is_focused(window) {
                        this.add_mute_rule(MuteRule::Word, cx);
                    } else if this.add_tag.read(cx).focus_handle(cx).is_focused(window) {
                        this.add_mute_rule(MuteRule::Hashtag, cx);
                    } else if this
                        .add_pattern
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                    {
                        this.add_pattern(cx);
                    } else if this.undo_secs.read(cx).focus_handle(cx).is_focused(window) {
                        this.apply_undo_secs(cx);
                    } else if this
                        .zap_instant_sats
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                    {
                        this.apply_zap_instant(cx);
                    } else if this
                        .zap_add_sats
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                        || this
                            .zap_add_msg
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window)
                    {
                        this.add_zap_preset(cx);
                    }
                }
            }))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            // The tab row is FIXED: it lives outside the scrolled region, so
            // the groups scroll beneath it. Esc-to-back and the Enter
            // handlers above are unaffected by the tab state (shell.rs owns
            // escape-to-back at a higher level).
            .child(self.tab_row(cx))
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(self.current_tab(cx))
                    // --- status --------------------------------------------------
                    .when(!status.is_empty(), |d| {
                        d.child(
                            div()
                                .p_4()
                                .pt_2()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(if status_err {
                                    theme::err()
                                } else {
                                    theme::muted()
                                }))
                                .child(status),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_order_is_the_approved_ia() {
        // D143's regroup: Feed, Posting, Relays, Wallet, Appearance, Data.
        assert_eq!(
            SettingsTab::ALL,
            [
                SettingsTab::Feed,
                SettingsTab::Posting,
                SettingsTab::Relays,
                SettingsTab::Wallet,
                SettingsTab::Appearance,
                SettingsTab::Data,
            ]
        );
        for tab in SettingsTab::ALL {
            assert!(!tab.label().is_empty());
        }
    }
}
