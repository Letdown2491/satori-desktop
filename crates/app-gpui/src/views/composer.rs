//! The composer: text, multi-image attach, undo window, draft persistence.
//!
//! TODO(port): crates/app/src/composer.rs (Adw dialog) — P2. Same write path:
//! attachments upload through `blossom_upload` one by one, then the note goes
//! out via `post_note` (text/reply), `post_picture` (kind 20 with imetas),
//! or `post_video` (NIP-71 kind 22, #18), pops on Held — the countdown toast
//! lives in the shell.
//!
//! Drafts (D127): compose starts blank, with a line to resume the newest
//! draft that fits. Changes are saved on this computer every couple of
//! seconds and sync when the composer closes, however it closes. A draft
//! goes only when its post is out (or safely scheduled), or when its
//! emptied composer is closed.

use std::collections::HashMap;
use std::sync::Arc;

use crate::a11y::A11y;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Render, ScrollHandle,
    SharedString, Window, actions, div, img, prelude::*, px, relative, rgb,
};
use nostr::prelude::*;
use satori_core::manager::{Core, FeedEvent, FeedRx, PostKind, Profile, PublishEvent, PublishRx};
use satori_core::nip::nip37::{Form, Shape};

use super::{
    content,
    nav::Nav,
    reader::{block_item, image_tile, render_block},
};
use crate::{input::Input, markdown, media, theme};

actions!(composer, [Publish]);

/// `ctrl-enter` publishes — the web composer's keybinding (composer.rs:307).
/// Bound on the "Input" context, where the composer's focus lives; the action
/// bubbles up the focus path to this view.
pub fn bind_composer_keys(cx: &mut gpui::App) {
    cx.bind_keys([gpui::KeyBinding::new("ctrl-enter", Publish, Some("Input"))]);
}

/// A poll option input: one paragraph (Enter inert, pasted breaks fold) —
/// a choice is a line of text, and its value rides a tag verbatim.
fn new_poll_option(cx: &mut App) -> Entity<Input> {
    let e = cx.new(Input::new);
    e.update(cx, |i, _| i.single_paragraph = true);
    e
}

/// How often an open composer saves its changes on this computer.
const AUTOSAVE: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a draft can become `new` without dropping anything: a Note
/// turned Photo keeps its words, an article turned Note loses its title.
fn carries(old: &Form, new: &Form) -> bool {
    let kept = |old: &str, new: &str| old.trim().is_empty() || old == new;
    kept(&old.text, &new.text)
        && kept(&old.title, &new.title)
        && kept(&old.summary, &new.summary)
        && kept(&old.image, &new.image)
        && kept(&old.identifier, &new.identifier)
        && (old.topics.is_empty() || old.topics == new.topics)
        && (old.options.iter().all(|o| o.trim().is_empty()) || old.options == new.options)
        && (old.imetas.is_empty() || old.imetas == new.imetas)
        && (old.mentions.is_empty() || old.mentions == new.mentions)
        && (old.context.is_empty() || old.context == new.context)
}

struct Attachment {
    /// Stable within the composer — an upload completion finds its tile
    /// by id (the X button can have removed an earlier one meanwhile).
    id: u64,
    name: String,
    /// Raw bytes while composing — the tile preview, and the video
    /// poster grab's source. None on a draft restore (v1.4): no bytes
    /// ride the synced draft; the tile shows the CDN copy through the
    /// media cache instead.
    bytes: Option<Vec<u8>>,
    /// The tile preview: the ORIGINAL encoded bytes handed to gpui (it
    /// decodes on its own asset thread) — the note's gallery, live.
    image: Option<gpui::Image>,
    /// The Blossom imeta once uploaded (v1.4); None while the attach-time
    /// upload chain is still working on it. The synced draft and the
    /// publish both take this verbatim.
    imeta: Option<Vec<String>>,
    /// NIP-68 `alt` — set in the composer's alt editor, written INTO the
    /// imeta (the tag is the single source of truth; drafts, publish and
    /// the render side's badge all read it from there).
    alt: Option<String>,
}

impl Attachment {
    /// Rebuild a tile from a synced draft's imeta (v1.4's restore path):
    /// name/mime parsed from the tag, preview left to the media cache
    /// (fetch kicks in attachment_row's render).
    fn from_imeta(imeta: Vec<String>) -> Option<Self> {
        let url = imeta
            .iter()
            .find(|e| e.starts_with("url "))
            .map(|e| e[4..].to_string())?;
        let name = url.rsplit('/').next().unwrap_or("attachment").to_string();
        let alt = imeta
            .iter()
            .find(|e| e.starts_with("alt "))
            .map(|e| e[4..].to_string());
        Some(Self {
            id: 0,
            name,
            bytes: None,
            image: None,
            alt,
            imeta: Some(imeta),
        })
    }

    /// The CDN url the media cache keys on (the tile's restored preview).
    fn url(&self) -> Option<String> {
        self.imeta
            .as_ref()?
            .iter()
            .find(|e| e.starts_with("url "))
            .map(|e| e[4..].to_string())
    }

    /// The video poster url (D38's imeta `image` entry) — a video tile
    /// can't decode its own bytes, so its face is the first frame's blob.
    /// (The render reads it through the media cache; this is the key.)
    fn poster(&self) -> Option<String> {
        self.imeta
            .as_ref()?
            .iter()
            .find(|e| e.starts_with("image "))
            .map(|e| e[6..].to_string())
    }

    /// The blob's mime, out of the imeta's `m` entry (upload.rs builds it;
    /// fresh picks and restored tiles read the same way).
    fn mime(&self) -> Option<&str> {
        self.imeta
            .as_ref()?
            .iter()
            .find(|e| e.starts_with("m "))
            .map(|e| e[2..].trim())
    }

    /// NIP-68 keeps kind 20 for PICTURES: a video in a picture event's
    /// imeta is off-spec (other clients' galleries won't render it).
    fn is_video(&self) -> bool {
        self.mime().is_some_and(|m| m.starts_with("video/"))
    }
}

/// The compose tab: a note (kind 1), a photo (NIP-68, kind 20), a video
/// (NIP-71, kind 22), a poll (NIP-88, kind 1068), or an article (NIP-23,
/// kind 30023) — the web app's Note · Picture · Poll · Article selector
/// with the Video sibling (#18). Replies carry no tabs — they're
/// notes/comments by nature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Tab {
    #[default]
    Note,
    Photo,
    Video,
    Poll,
    Article,
}

/// Where this composer lives. The PAGE fills the pane: the root scrolls,
/// the two-step Esc saves-and-arms, publish pops. The SHEET floats in a
/// card (shell.rs card_overlay): content-sized — the card hugs the form
/// and scrolls when it outgrows the cap, Esc falls through to back().
/// The BAR is a thread's reply box (#145): a short field and a Reply
/// button at the pane's bottom. It stays after sending, so it empties
/// when the post is held, and fills again if that's undone.
#[derive(PartialEq)]
pub(crate) enum Surface {
    Page,
    Sheet,
    Bar,
}

/// A post went out with no undo window: the page under it reads its
/// replies again.
pub(crate) struct ReplySent;

/// The bar's field grows with its text up to this many lines.
const BAR_LINES_MAX: f32 = 8.0;

/// The compose field's resting height, in lines of text: present without
/// dominating (note.rs composer.rs:114 — the reference's 8 rows grew up).
const LINES_MIN: f32 = 10.0;

/// Wrapped-line estimate for a buffer — the Input element fills its parent
/// (request_layout relative(1)), so intrinsic growth is computed here:
/// one line per break, plus a wrap every `width` characters. Slightly
/// overestimating only adds margin.
/// A quiet field label (the settings group title's voice, 12px semibold
/// muted) — the poll panel's two groups.
fn poll_label(text: &str) -> gpui::Div {
    div()
        .text_size(px(theme::T_SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::muted()))
        .child(text.to_string())
}

fn est_lines(text: &str, width: f32) -> f32 {
    text.split('\n')
        .map(|l| 1.0 + (l.chars().count() as f32 / width).floor())
        .sum()
}

pub struct Composer {
    core: Arc<Core>,
    input: Entity<Input>,
    /// The saved draft behind each tab. A tab switch carries its draft
    /// along only when nothing would be lost, so there can be several.
    drafts: HashMap<Tab, u64>,
    /// The form as last saved, loaded or switched to: only a change from
    /// this is worth saving.
    baseline: Form,
    /// What this replies to and quotes, as draft tags.
    context: (Shape, Vec<Vec<String>>),
    /// The `d` of the article a draft continues. Empty for a new one.
    art_identifier: String,
    /// The draft offered while the form is untouched.
    resume: Option<u64>,
    /// The body box's scroller: handed to the note Input (set_scroll_reveal)
    /// so caret motion reveals the caret — End in a tall article used to
    /// jump somewhere invisible.
    body_scroll: ScrollHandle,
    tab: Tab,
    /// Photo tab (NIP-68, kind 20): the gallery's title. The CAPTION is
    /// the main note buffer (like the article's body); the attachments
    /// strip IS the gallery. Top-level only — replies carry no tabs.
    photo_title: Entity<Input>,
    /// Poll tab: the question, the options (min two), multiple-choices.
    poll_question: Entity<Input>,
    poll_options: Vec<Entity<Input>>,
    poll_multi: bool,
    /// Article tab (NIP-23): the structural fields. The BODY is the main
    /// note buffer (tab switches keep its text — a half-typed body stays);
    /// topics ride one comma-separated input (the web app's shape).
    art_title: Entity<Input>,
    art_summary: Entity<Input>,
    /// Cover image URL — pasted, or the Blossom blob the upload button
    /// writes back when it lands.
    art_cover: Entity<Input>,
    art_cover_busy: bool,
    art_topics: Entity<Input>,
    /// @-mentions: the pubkeys whose p tags ride the publish (content
    /// keeps the human-readable @Name).
    mentions: Vec<PublicKey>,
    /// The live @-suggestions (strip open when non-empty) + the token
    /// being completed.
    suggest: Vec<Profile>,
    mention_token: Option<String>,
    /// The last token detect_mention scanned for: the input observer
    /// fires on cursor moves too, and an unchanged token means the
    /// candidate scan would return the same strip — skip it.
    mention_scanned: Option<String>,
    /// The `:`-emoji typeahead (WS4): the table hits for the token under
    /// the caret, the token, the arrow-key selection.
    emoji_suggest: Vec<&'static satori_core::emoji::Emoji>,
    emoji_token: Option<String>,
    emoji_sel: usize,
    reply_to: Option<Event>,
    /// Where this composer lives (see Surface).
    pub(crate) surface: Surface,
    /// The NIP-18 quote: folded into the content + a q tag at publish; the
    /// preview above the field says what's being quoted.
    quote: Option<Event>,
    attachments: Vec<Attachment>,
    /// Attachment id supply (monotonic; upload completions find their
    /// tile by this).
    next_att: u64,
    // --- GIF picker (D104): gifs.nostr.build over the composer floor ---
    // Stills grid, hover plays the mp4 through the ONE player, a click
    // inserts a no-upload attachment (the imeta is born finished).
    gifs_open: bool,
    gifs_query: Entity<Input>,
    gifs: Vec<satori_core::gifs::Gif>,
    gifs_err: Option<String>,
    gifs_loading: bool,
    /// The typing generation: a late search answer applies only when
    /// its query is still the newest (the guide's §5: don't abort
    /// in-flight requests, ignore late answers instead).
    gifs_seq: u64,
    /// The last query the debounced search actually saw. The observe on
    /// the field fires on EVERY notify — and a focused field notifies
    /// every caret blink (input.rs's blink loop) — so the observe
    /// compares content: without this, each blink re-armed the debounce
    /// and bumped the generation, and every in-flight answer arrived
    /// stale and was dropped. The grid froze on the starter search the
    /// moment you clicked into the field to type. (flatpak field-test,
    /// Nov 21 2026)
    gifs_seen: String,
    /// The open alt-text editor: which attachment id it edits + the one
    /// shared single-line field (research §4.2 — AltTextEditorDialog).
    alt_edit: Option<u64>,
    alt_input: Entity<Input>,
    /// WS4 schedule: the affordance on/off, the when field, the pending
    /// list's disclosure.
    sched_on: bool,
    sched_at: Entity<Input>,
    sched_list_open: bool,
    posting: bool,
    status: String,
    autofocused: bool,
    /// The tab whose field currently holds the caret — a tab switch hands
    /// focus to the new tab's field (the note field's handle dangles when
    /// the poll tab renders, and a dangling focus eats keystrokes).
    focused_tab: Option<Tab>,
    /// Preview mode (the foot's preview pill): the article tab FLIPS to a
    /// reader-faithful preview of the draft; the other tabs reveal the
    /// draft's feed card under the compose box. Esc backs out.
    previewing: bool,
    /// Names/avatars for the preview's byline + body mentions (reader.rs
    /// want_names' shape: pump ensure_profiles, merge on landing).
    preview_profiles: HashMap<PublicKey, Profile>,
    /// The two-step Esc: the content fingerprint the first Esc saved.
    /// A second Esc with the SAME fingerprint passes through to
    /// escape-to-back; typing changes the fingerprint, so the next Esc
    /// saves again instead of discarding.
    esc_arm: Option<u64>,
    focus: FocusHandle,
}

impl EventEmitter<Nav> for Composer {}
impl EventEmitter<ReplySent> for Composer {}

impl Composer {
    pub fn new(
        core: Arc<Core>,
        reply_to: Option<Event>,
        quote: Option<Event>,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        // The nsec strip repaints when a paste trips the wire (input.rs's
        // set_global wakes this).
        cx.observe_global::<crate::input::NsecWarn>(|_, cx| cx.notify())
            .detach();
        let input = cx.new(Input::new);
        let focus = input.read(cx).focus_handle(cx);
        // The body box's scroller doubles as the Input's caret-reveal
        // target: multiline motion scrolls the box to keep the caret in
        // view (input.rs reveal_caret).
        let body_scroll = ScrollHandle::new();
        input.update(cx, |i, _| i.set_scroll_reveal(body_scroll.clone()));
        // Every structural field wraps but never breaks: Enter is inert
        // (a title/URL/question is one paragraph; pasted newlines fold
        // flat). The photo title and the cover URL had the old fixed-row
        // spill (a newline rode the title tag; a URL never survived a
        // paste with a trailing break).
        let art_title = cx.new(Input::new);
        let art_summary = cx.new(Input::new);
        let art_topics = cx.new(Input::new);
        let art_cover = cx.new(Input::new);
        let photo_title = cx.new(Input::new);
        let poll_question = cx.new(Input::new);
        for f in [
            &art_title,
            &art_summary,
            &art_topics,
            &art_cover,
            &photo_title,
            &poll_question,
        ] {
            f.update(cx, |i, _| i.single_paragraph = true);
        }
        // Poll options share the shape (a choice is one line of text).
        let poll_options = (0..2).map(|_| new_poll_option(cx)).collect::<Vec<_>>();
        // D17 tripwire: the note field and the alt field are not places a
        // private key belongs — a pasted nsec is intercepted with a strip.
        input.update(cx, |i, _| i.tripwire = true);
        // @-mention detection: watch the buffer, find an active `@token`.
        cx.observe(&input, |this, _input, cx| this.detect_mention(cx))
            .detach();
        // The schedule field and the alt editor are single-line.
        let sched_at = cx.new(|cx| {
            let mut i = Input::new(cx);
            i.multiline = false;
            i.placeholder("YYYY-MM-DD HH:MM (your time)")
        });
        let alt_input = cx.new(|cx| {
            let mut i = Input::new(cx);
            // Wrapping but one paragraph: alt text is exactly where people
            // paste sentences, and a typed newline would corrupt the imeta
            // `alt` entry (single key=value line per entry).
            i.single_paragraph = true;
            i.tripwire = true;
            i.placeholder("Describe the image, for readers who can't see it")
        });
        // The GIF picker's search field (D104): single line, harmless.
        let gifs_query = cx.new(|cx| {
            let mut i = Input::new(cx);
            i.multiline = false;
            i.placeholder("Search GIFs")
        });
        // The GIF picker's search (D104): the field is watched the same
        // way — every CONTENT change re-arms the debounced query. The
        // raw observe would also fire on every caret blink while the
        // field is focused (the blink loop's own cx.notify), and each
        // of those bumped the generation: every answer arrived stale
        // and was dropped, the grid frozen on the starter search the
        // moment you clicked in to type. So the observe filters by
        // content (gifs_seen's note).
        cx.observe(&gifs_query, |this, input, cx| {
            let q = input.read(cx).content.trim().to_string();
            if q == this.gifs_seen {
                return;
            }
            this.gifs_seen = q;
            this.gifs_query_changed(cx);
        })
        .detach();
        let context = core.draft_context(reply_to.as_ref(), quote.as_ref());
        let mut this = Self {
            core,
            input,
            body_scroll,
            tab: Tab::Note,
            drafts: HashMap::new(),
            baseline: Form::default(),
            context,
            art_identifier: String::new(),
            resume: None,
            photo_title,
            poll_question,
            poll_options,
            poll_multi: false,
            art_title,
            art_summary,
            art_cover,
            art_cover_busy: false,
            art_topics,
            mentions: vec![],
            suggest: vec![],
            mention_token: None,
            mention_scanned: None,
            reply_to,
            surface: Surface::Page,
            quote,
            next_att: 0,
            attachments: Vec::new(),
            gifs_open: false,
            gifs_query,
            gifs: vec![],
            gifs_err: None,
            gifs_loading: false,
            gifs_seq: 0,
            gifs_seen: String::new(),
            alt_edit: None,
            alt_input,
            sched_on: false,
            sched_at,
            sched_list_open: false,
            emoji_suggest: vec![],
            emoji_token: None,
            emoji_sel: 0,
            posting: false,
            status: String::new(),
            autofocused: false,
            focused_tab: None,
            previewing: false,
            preview_profiles: HashMap::new(),
            esc_arm: None,
            focus,
        };
        this.baseline = this.form(cx);
        this.resume = this.find_resume();
        // Every way a composer can go: Esc, Back, a closed reply sheet, a
        // pane dropped from a full stack.
        cx.on_release(|this, cx| this.close_draft(cx)).detach();
        // Quitting isn't closing: an emptied draft is left as it was.
        cx.on_app_quit(|this, cx| {
            this.save_draft(cx);
            this.core.flush_drafts();
            async {}
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTOSAVE).await;
                if this.update(cx, |this, cx| this.save_draft(cx)).is_err() {
                    break; // closed
                }
            }
        })
        .detach();
        this
    }

    /// A thread's reply box, answering `to`. It doesn't take the caret:
    /// the reader came to read.
    pub fn reply_bar(core: Arc<Core>, to: Event, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(core, Some(to), None, cx);
        this.surface = Surface::Bar;
        this.autofocused = true;
        this.focused_tab = Some(Tab::Note);
        this
    }

    /// The bar's placeholder, once the author's name is known.
    pub fn name_reply(&mut self, name: &str, cx: &mut Context<Self>) {
        let text = format!("Reply to {name}");
        self.input.update(cx, |i, cx| {
            if i.placeholder.as_ref() != text {
                i.set_placeholder(&text);
                cx.notify();
            }
        });
    }

    /// The bar's post is held: make room for the next reply. Words typed
    /// since it was sent stay, as a draft of their own.
    fn empty_bar(&mut self, cx: &mut Context<Self>) {
        self.posting = false;
        self.status.clear();
        self.drafts.remove(&Tab::Note);
        if self.form(cx) == self.baseline {
            self.input.update(cx, |i, cx| i.clear(cx));
            self.mentions.clear();
            self.attachments.clear();
        }
        self.baseline = Form::default();
        cx.notify();
    }

    /// The held post didn't go out: put it back, unless the reader has
    /// started another. Then it waits in Drafts.
    fn refill_bar(
        &mut self,
        draft: Option<u64>,
        text: &str,
        status: String,
        cx: &mut Context<Self>,
    ) {
        self.status = status;
        let blank = self.blank(&self.form(cx));
        if !blank && draft.is_some() {
            self.status.push_str(" It's in Drafts.");
        } else if !draft.is_some_and(|d| self.open_draft(d, cx)) {
            // It couldn't be saved as a draft: the words are only here.
            let now = self.input.read(cx).content.clone();
            let text = if blank {
                text.to_string()
            } else {
                format!("{text}\n\n{now}")
            };
            self.input.update(cx, |i, cx| i.set_text(&text, cx));
        }
        cx.notify();
    }

    fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        if self.posting {
            return;
        }
        self.status = "Choosing files…".into();
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            // Blocking portal dialog on the background executor; one thread
            // parked while the user picks is fine.
            let picked = cx
                .background_executor()
                .spawn(async move {
                    rfd::FileDialog::new()
                        .add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif"])
                        // Video rides the note (WS1: media-in-note, D38's
                        // poster grab already in the chain) — the filter
                        // was the only thing keeping it out.
                        .add_filter("Video", &["mp4", "webm", "mov", "mkv", "m4v"])
                        .pick_files()
                })
                .await;
            // v1.4: attachments upload NOW, at attach time — the blobs
            // land on Blossom while the user keeps typing, the publish
            // embeds the finished imetas, and the synced draft (which
            // carries no bytes) can reference them. The chain stays
            // sequential within a batch (one blob at a time, the
            // publish-time discipline); two overlapping pick batches run
            // two chains — a deliberate user act, still bounded.
            let mut fresh: Vec<(u64, String, Vec<u8>)> = Vec::new();
            let _ = this.update(cx, |this, cx| {
                this.status.clear();
                for path in picked.into_iter().flatten() {
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    let content_type = match ext.as_str() {
                        "png" => "image/png",
                        "jpg" | "jpeg" => "image/jpeg",
                        "webp" => "image/webp",
                        "gif" => "image/gif",
                        "mp4" | "m4v" => "video/mp4",
                        "webm" => "video/webm",
                        "mov" => "video/quicktime",
                        "mkv" => "video/x-matroska",
                        _ => continue,
                    };
                    match std::fs::read(&path) {
                        Ok(bytes) => {
                            // Video bytes never become a gpui::Image (the
                            // decoder would reject them): the tile's face
                            // is the D38 poster once its upload lands.
                            let format = match content_type {
                                "image/png" => gpui::ImageFormat::Png,
                                "image/jpeg" => gpui::ImageFormat::Jpeg,
                                "image/webp" => gpui::ImageFormat::Webp,
                                _ => gpui::ImageFormat::Gif,
                            };
                            let image = if content_type.starts_with("video/") {
                                None
                            } else {
                                Some(gpui::Image::from_bytes(format, bytes.clone()))
                            };
                            let id = this.next_att;
                            this.next_att += 1;
                            this.attachments.push(Attachment {
                                id,
                                name: path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default(),
                                bytes: Some(bytes.clone()),
                                image,
                                imeta: None,
                                alt: None,
                            });
                            fresh.push((id, content_type.into(), bytes));
                        }
                        Err(e) => this.status = format!("Couldn't read {}: {e}", path.display()),
                    }
                }
                cx.notify();
            });
            // The chain: per attachment — upload, then the video poster
            // grab rides its OWN upload (the D38 order, moved here from
            // the publish); a failed blob removes the tile with a word.
            for (id, content_type, bytes) in fresh {
                let mut rx = core.blossom_upload(bytes.clone(), content_type.clone());
                let mut imeta: Option<Vec<String>> = None;
                while let Some(ev) = rx.recv().await {
                    match ev {
                        PublishEvent::Uploaded { imeta: m, .. } => {
                            imeta = Some(m);
                            break;
                        }
                        PublishEvent::Failed { error, .. } => {
                            let _ = this.update(cx, |this, cx| {
                                this.attachments.retain(|a| a.id != id);
                                this.status = format!("The upload failed: {error}");
                                cx.notify();
                            });
                            break;
                        }
                        _ => {}
                    }
                }
                let Some(mut imeta) = imeta else { continue };
                // D38: a video carries its first frame as a second blob —
                // the imeta gains `image` + `blurhash` so every client (and
                // our own tile) paints it with no runtime sniff. The grab
                // runs on the background pool (a GStreamer demux has no
                // place on the UI thread); a failed grab or poster upload
                // DEGRADES to the bare imeta — never blocks the attach.
                if content_type.starts_with("video/") {
                    let grabbed = cx
                        .background_executor()
                        .spawn(async move { crate::poster::grab(&bytes) })
                        .await;
                    if let Some((png, hash)) = grabbed {
                        let mut rx = core.blossom_upload(png, "image/png".to_string());
                        let mut poster_url: Option<String> = None;
                        while let Some(ev) = rx.recv().await {
                            match ev {
                                PublishEvent::Uploaded { url, .. } => {
                                    poster_url = Some(url);
                                    break;
                                }
                                PublishEvent::Failed { .. } => break,
                                _ => {}
                            }
                        }
                        if let Some(poster_url) = poster_url {
                            imeta.push(format!("image {poster_url}"));
                            imeta.push(format!("blurhash {hash}"));
                        }
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some(a) = this.attachments.iter_mut().find(|a| a.id == id) {
                        a.imeta = Some(imeta);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // --- GIF picker (D104) --------------------------------------------------

    /// The GIF button: open or close the picker. Opening with an empty
    /// grid (first open, or a previous failure) seeds the starter term —
    /// the observe on the field runs the debounced search (one request,
    /// never two: the direct call double-fired it, five-lens audit Nov
    /// 2026). Closing takes the preview player down with it — a preview
    /// without its tile is a pipeline nobody paints.
    fn toggle_gifs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gifs_open = !self.gifs_open;
        if self.gifs_open {
            if self.gifs.is_empty() {
                // Re-seed: the seen-value clears first or the observe
                // would ignore a starter identical to the last query
                // (an errored grid would stay empty forever).
                self.gifs_seen.clear();
                let starter = satori_core::gifs::STARTERS[0];
                self.gifs_query.update(cx, |i, cx| i.set_text(starter, cx));
            }
            // The picker takes the caret: the composer autofocuses the
            // NOTE field on render, so an open that left focus alone
            // sent every typed character into the note draft while the
            // search field sat there unsearched. (flatpak field-test,
            // Nov 21 2026)
            let h = self.gifs_query.read(cx).focus_handle(cx);
            window.focus(&h, cx);
        } else {
            crate::video::close_gif_preview(cx);
        }
        cx.notify();
    }

    fn gifs_query_changed(&mut self, cx: &mut Context<Self>) {
        // Debounce (the guide's §5, ~250ms): the newest generation's
        // task runs the search; its elders die on wake.
        self.gifs_seq += 1;
        let seq = self.gifs_seq;
        self.gifs_loading = !self.gifs_query.read(cx).content.trim().is_empty();
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.gifs_seq != seq {
                    return; // a newer generation owns the grid
                }
                let q = this.gifs_query.read(cx).content.trim().to_string();
                // Skip one-letter Latin queries (noise, and the guide
                // says the budget is real); one emoji or any two
                // characters run.
                if q.chars().count() == 1
                    && q.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                {
                    this.gifs_loading = false;
                    cx.notify();
                    return;
                }
                this.gifs_search(&q, cx);
            });
        })
        .detach();
    }

    /// The search itself: one request per query, the answer applied
    /// only when its generation is still newest. The request runs on
    /// core's runtime — reqwest needs the tokio IO driver, and polled
    /// from gpui's executor it panicked thread 'main' (the crash the
    /// day D32 shipped, media.rs's note); the channel is the fetch
    /// seam. The grid changed either way: any open preview retires.
    fn gifs_search(&mut self, q: &str, cx: &mut Context<Self>) {
        if q.is_empty() {
            self.gifs.clear();
            self.gifs_loading = false;
            self.gifs_err = None;
            cx.notify();
            return;
        }
        let seq = self.gifs_seq;
        self.gifs_loading = true;
        cx.notify();
        let mut rx = self.core.gifs_search(q.to_string());
        let q = q.to_string();
        cx.spawn(async move |this, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or(Err(satori_core::gifs::GifError::Unavailable));
            let _ = this.update(cx, |this, cx| {
                crate::video::close_gif_preview(cx);
                if this.gifs_seq != seq {
                    return; // a newer query owns the grid
                }
                this.gifs_loading = false;
                match res {
                    Ok(page) => {
                        this.gifs = page.items;
                        this.gifs_err = if this.gifs.is_empty() {
                            Some(format!("No GIFs for \u{201c}{q}\u{201d}"))
                        } else {
                            None
                        };
                    }
                    Err(e) => {
                        this.gifs.clear();
                        this.gifs_err = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A starter chip: set the field — the observe on the field runs
    /// the debounced search (a direct call double-fired the request).
    fn gifs_chip(&mut self, term: &str, cx: &mut Context<Self>) {
        self.gifs_query.update(cx, |i, cx| i.set_text(term, cx));
    }

    /// A pick: the imeta is born finished — no upload, no bytes (the
    /// guide's §9: never re-host, never a preview URL). The attachment
    /// rides whatever tab is open; publish, synced draft and the render
    /// side all read the one tag verbatim.
    fn pick_gif(&mut self, gif: satori_core::gifs::Gif, cx: &mut Context<Self>) {
        let mut a = Attachment::from_imeta(satori_core::gifs::imeta_for(&gif))
            .expect("imeta_for always builds a url entry");
        a.id = self.next_att;
        self.next_att += 1;
        self.attachments.push(a);
        self.gifs_open = false;
        crate::video::close_gif_preview(cx);
        self.status.clear();
        cx.notify();
    }

    /// The picker card (D104): search field + starter chips + the grid.
    /// Tiles are the service's STILL previews (a PNG first frame through
    /// the media cache — the grid never re-hosts and never fetches the
    /// multi-MB originals); HOVER plays that tile's mp4 through the one
    /// player (video.rs loops the /mp4/orig/ namespace); a click inserts.
    /// The attribution line is a condition of use (the guide's §2) — it
    /// stays, visible, at the header.
    fn gif_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let snap = media::Snapshot::new(cx);
        let core = self.core.clone();
        let query = self.gifs_query.clone();
        let err = self.gifs_err.clone();
        let loading = self.gifs_loading;

        let mut grid = div().flex().flex_wrap().gap_2().w_full();
        for gif in &self.gifs {
            let tile_w = 180.0_f32;
            let tile_h = (tile_w * gif.height as f32 / gif.width as f32).clamp(90.0, 240.0);
            let mp4 = satori_core::gifs::mp4_for_grid(gif);
            let still = gif.previews.medium.still.clone();
            let picked = gif.clone();
            let mp4_hover = mp4.clone();
            media::fetch(&core, still.clone(), cx.entity_id(), cx);
            grid = grid.child(
                div()
                    .id(SharedString::from(format!("gif-{}", gif.id)))
                    .cursor_pointer()
                    .w(px(tile_w))
                    .h(px(tile_h))
                    .rounded(px(theme::R_EMBED))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::panel()))
                    .overflow_hidden()
                    // Hover previews the animation: the pick must show
                    // the GIF moving before it lands in the note. A
                    // DWELL gates the open (300ms): a sweep across the
                    // grid retires its want at every leave and never
                    // builds a pipeline per tile crossed (five-lens
                    // audit Nov 2026). The preview path never opens a
                    // browser tab — a refused preview is a still.
                    .on_hover(cx.listener(move |_this, hovered: &bool, _, cx| {
                        if *hovered {
                            crate::video::want_preview(&mp4_hover);
                            let mp4 = mp4_hover.clone();
                            cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(300))
                                    .await;
                                if crate::video::preview_want().as_deref() != Some(mp4.as_str()) {
                                    return; // the cursor moved on during the dwell
                                }
                                let _ = this.update(cx, |_, cx| {
                                    crate::video::open_preview(mp4.clone(), cx)
                                });
                            })
                            .detach();
                        } else {
                            crate::video::unwant_preview(&mp4_hover, cx);
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_gif(picked.clone(), cx);
                    }))
                    .child(match crate::video::active(&mp4) {
                        Some(video) => {
                            crate::video::element(&video, tile_w, tile_h).into_any_element()
                        }
                        None => match snap.png(&still) {
                            Some(png) => img(png).size_full().into_any_element(),
                            None => div().size_full().into_any_element(),
                        },
                    }),
            );
        }

        div()
            // Scroll containment: gpui hands a wheel event to EVERY
            // hovered scroll container (none stops it), so scrolling the
            // results also scrolled the composer pane and whatever sat
            // behind it. The grid inside scrolls first (it is painted
            // above this root, so it hears the bubble first); the root
            // then ends the event.
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::panel()))
            .p_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .rounded(px(theme::R_EMBED))
                            .border_1()
                            .border_color(rgb(theme::hairline()))
                            .bg(rgb(theme::washi()))
                            .p_1()
                            .child(query),
                    )
                    // Attribution (the guide's §2): visible, a real link,
                    // wherever the GIFs appear.
                    .child(
                        div()
                            .id("gif-attribution")
                            .cursor_pointer()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::muted()))
                            .on_click(|_, _, cx| cx.open_url(satori_core::gifs::ATTRIBUTION_URL))
                            .child(satori_core::gifs::ATTRIBUTION),
                    ),
            )
            .child(div().w_full().flex().flex_wrap().gap_1().children(
                satori_core::gifs::STARTERS.iter().map(|term| {
                    let term = term.to_string();
                    let label = term.clone();
                    div()
                        .id(SharedString::from(format!("gif-chip-{term}")))
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.gifs_chip(term.as_str(), cx);
                        }))
                        .child(label)
                }),
            ))
            .child(
                div()
                    .id("gif-grid")
                    .w_full()
                    .max_h(px(420.0))
                    .overflow_y_scroll()
                    .when(loading, |d| {
                        d.child(
                            div()
                                .w_full()
                                .py_4()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child("Searching…"),
                        )
                    })
                    .when(!loading && err.is_some(), |d| {
                        d.child(
                            div()
                                .w_full()
                                .py_4()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child(err.clone().unwrap_or_default()),
                        )
                    })
                    .when(!loading && err.is_none(), |d| d.child(grid)),
            )
    }

    /// The @-token under the caret, if any: `@handle` with no whitespace
    /// between the @ and the cursor.
    fn mention_under_caret(&self, cx: &mut Context<Self>) -> Option<String> {
        let i = self.input.read(cx);
        let text = &i.content;
        let cursor = i.cursor_offset().min(text.len());
        let before = &text[..cursor];
        let at = before.rfind('@')?;
        let token = &before[at + 1..];
        (token.len() <= 30 && !token.contains(char::is_whitespace)).then(|| token.to_string())
    }

    fn detect_mention(&mut self, cx: &mut Context<Self>) {
        let token = self.mention_under_caret(cx);
        if token == self.mention_scanned {
            // The token under the caret didn't change since the last
            // scan (cursor moves re-fire the observer): the strip stays
            // exactly as it was.
            self.detect_emoji(cx);
            return;
        }
        self.mention_scanned = token.clone();
        match &token {
            Some(q) if !q.is_empty() => {
                let candidates = self.core.mention_candidates(q);
                if candidates.is_empty() {
                    self.mention_token = None;
                    self.suggest.clear();
                } else {
                    self.mention_token = Some(q.clone());
                    self.suggest = candidates;
                }
            }
            _ => {
                self.mention_token = None;
                self.suggest.clear();
            }
        }
        self.detect_emoji(cx);
        cx.notify();
    }

    /// A suggestion was picked: replace the @token in the buffer with the
    /// chosen name, remember the pubkey for the p tags. On the ARTICLE tab
    /// the insert is the `nostr:` npub URI instead — an article carries no
    /// p tags, so a bare `@Name` would decorate the text and resolve
    /// nowhere; the URI is what the reader's classifier (and every other
    /// client) links on.
    fn pick_mention(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(profile) = self.suggest.get(idx).cloned() else {
            return;
        };
        let article = self.tab == Tab::Article;
        if let Some(q) = self.mention_token.clone() {
            let insert = if article {
                // The resolvable form; the display name stays for note
                // bodies, where the p tag carries the identity.
                match profile.pubkey.to_bech32() {
                    Ok(npub) => format!("nostr:{npub} "),
                    Err(_) => format!("@{} ", profile.display()),
                }
            } else {
                format!("@{} ", profile.display())
            };
            let i = self.input.read(cx);
            let text = i.content.clone();
            let cursor = i.cursor_offset().min(text.len());
            let needle = format!("@{q}");
            let at = text[..cursor].rfind(&needle).unwrap_or(cursor);
            let mut next = String::with_capacity(text.len());
            next.push_str(&text[..at]);
            next.push_str(&insert);
            next.push_str(&text[cursor..]);
            self.input.update(cx, |i, cx| i.set_text(&next, cx));
        }
        let pk = profile.pubkey;
        if !self.mentions.contains(&pk) {
            self.mentions.push(pk);
        }
        self.suggest.clear();
        self.mention_token = None;
        self.mention_scanned = None;
        cx.notify();
    }

    /// The `:token` under the caret, if any — no whitespace, no `/` (a
    /// URL's `://` must not open the strip), bounded length.
    fn emoji_under_caret(&self, cx: &mut Context<Self>) -> Option<String> {
        let i = self.input.read(cx);
        let text = &i.content;
        let cursor = i.cursor_offset().min(text.len());
        let before = &text[..cursor];
        let colon = before.rfind(':')?;
        let token = &before[colon + 1..];
        (token.len() <= 24
            && !token.contains(char::is_whitespace)
            && !token.contains('/')
            && !token.contains(':'))
        .then(|| token.to_string())
    }

    /// The emoji side of the same buffer watch: the strip's candidates,
    /// and Enter's allegiance while it's open (the typeahead inserts the
    /// shortcode; the field must not add a newline under it).
    fn detect_emoji(&mut self, cx: &mut Context<Self>) {
        let token = self.emoji_under_caret(cx);
        match &token {
            Some(t) => {
                self.emoji_suggest = satori_core::emoji::candidates(t);
                self.emoji_token = Some(t.clone());
                // Emoji wins the buffer tail: both typeaheads watch the
                // same text, and a strip showing @names over a `:token`
                // would insert the wrong thing on Enter. Last detected
                // owns the keys.
                self.suggest.clear();
                self.mention_token = None;
                self.mention_scanned = None;
            }
            None => {
                self.emoji_suggest.clear();
                self.emoji_token = None;
                self.emoji_sel = 0;
            }
        }
        let open = !self.emoji_suggest.is_empty();
        self.input.update(cx, |i, _| i.suppress_newline = open);
        cx.notify();
    }

    /// A suggestion was picked (click, Enter, Tab): replace the `:token`
    /// with the unicode CHAR (the port's origin: suggest.ts line 72,
    /// `h-insert="${em.char}"` — the webapp inserted the glyph, never a
    /// shortcode). The NIP-30 `:shortcode:` text form only renders as an
    /// image when the event carries a matching `emoji` tag (custom image
    /// emoji, the word_flow path); a bare `:rofl:` without the tag is
    /// literal text in EVERY client, which is how the aliens note went
    /// out the door.
    fn pick_emoji(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(e) = self.emoji_suggest.get(idx).copied() else {
            return;
        };
        let Some(q) = self.emoji_token.clone() else {
            return;
        };
        let i = self.input.read(cx);
        let text = i.content.clone();
        let cursor = i.cursor_offset().min(text.len());
        let needle = format!(":{q}");
        let Some(at) = text[..cursor].rfind(&needle) else {
            return;
        };
        let mut next = String::with_capacity(text.len());
        next.push_str(&text[..at]);
        next.push_str(e.char);
        next.push(' ');
        next.push_str(&text[cursor..]);
        self.input.update(cx, |i, cx| i.set_text(&next, cx));
        self.emoji_suggest.clear();
        self.emoji_token = None;
        self.emoji_sel = 0;
        self.input.update(cx, |i, _| i.suppress_newline = false);
        cx.notify();
    }

    /// Schedule parse — honest validation: `YYYY-MM-DD HH:MM` local time
    /// (or a bare date, noon), at least a minute ahead. Ambiguous DST
    /// times are refused (chrono's `single()`), not guessed.
    fn parse_schedule(s: &str) -> Option<u64> {
        use chrono::TimeZone as _;
        let t = s.trim();
        let dt = chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M")
            .ok()
            .or_else(|| {
                chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| d.and_hms_opt(12, 0, 0))
            })?;
        let secs = chrono::Local.from_local_datetime(&dt).single()?.timestamp();
        let secs = u64::try_from(secs).ok()?;
        // At least a minute ahead (scheduled.rs refuses to date-past).
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        (secs > now + 60).then_some(secs)
    }

    /// The scheduled publish: sign-at-compose (core schedule_note), the
    /// sweep fires it. Replies and quotes ride along; polls don't
    /// schedule (v1, like drafting).
    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.posting {
            return;
        }
        let text = self.input.read(cx).content.trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            self.status = "Write something first.".into();
            cx.notify();
            return;
        }
        let when_field = self.sched_at.read(cx).content.clone();
        let Some(at) = Self::parse_schedule(&when_field) else {
            self.status =
                "when? enter a future date and time, YYYY-MM-DD HH:MM, at least a minute ahead"
                    .into();
            cx.notify();
            return;
        };
        self.posting = true;
        self.status.clear();
        let reply = self.reply_to.clone();
        let quote = self.quote.clone();
        let mentions = self.mentions.clone();
        // Pending uploads keep the schedule from sealing, same as an
        // instant post — the imetas must be final before signing.
        if self.attachments.iter().any(|a| a.imeta.is_none()) {
            self.posting = false;
            self.status = "Waiting for the upload to finish…".into();
            cx.notify();
            return;
        }
        let imetas: Vec<Vec<String>> = self.ready_imetas();
        let core = self.core.clone();
        cx.notify();
        let rx = core.schedule_note(
            String::new(),
            text,
            reply,
            mentions,
            quote,
            imetas,
            PostKind::Note,
            at,
        );
        self.track_schedule(rx, cx);
    }

    /// The pending scheduled notes (soonest first), the "Scheduled"
    /// surface's rows. Empty when logged out (core gates on the session).
    fn scheduled(&self) -> Vec<satori_core::scheduled::ScheduledPost> {
        self.core.scheduled_list()
    }

    /// Write an attachment's alt into its imeta (NIP-68): one `alt` entry,
    /// replaced on edit, dropped when emptied. The imeta stays the single
    /// source of truth — publish, drafts and the reader-side badge read it.
    /// Whitespace folds flat: an imeta entry is one `key value` line, so a
    /// stray newline (paste paths that bypass the field's fold) would
    /// corrupt the tag.
    fn save_alt(&mut self, id: u64, cx: &mut Context<Self>) {
        let text = self
            .alt_input
            .read(cx)
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(a) = self.attachments.iter_mut().find(|a| a.id == id) {
            if let Some(imeta) = a.imeta.as_mut() {
                imeta.retain(|e| !e.starts_with("alt "));
                if !text.is_empty() {
                    imeta.push(format!("alt {text}"));
                }
            }
            a.alt = (!text.is_empty()).then_some(text);
        }
        self.alt_edit = None;
        self.alt_input.update(cx, |i, cx| i.clear(cx));
        cx.notify();
    }

    /// Switch tabs: buffers keep their text; the mention
    /// strip belongs to the note buffer.
    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab && !self.posting {
            self.save_draft(cx);
            let (from, old) = (self.tab, self.form(cx));
            self.tab = tab;
            let new = self.form(cx);
            // The draft follows the switch if it stays whole. If not it
            // stays as it is, and a change here starts another.
            if !self.drafts.contains_key(&tab)
                && carries(&old, &new)
                && let Some(handle) = self.drafts.remove(&from)
            {
                self.drafts.insert(tab, handle);
            } else {
                self.baseline = new;
            }
            self.suggest.clear();
            self.mention_token = None;
            self.mention_scanned = None;
            // Each tab's preview is its own draft shape — a switch starts
            // flat again (the pill is one click to restore).
            self.previewing = false;
            cx.notify();
        }
    }

    /// Publish settled: the pane pops (page and sheet alike — the card's
    /// Nav::Pop closes it), the toast floats over whatever is under it.
    fn settled(this: &gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp) {
        let _ = this.update(cx, |this, cx| match this.surface {
            Surface::Bar => this.empty_bar(cx),
            _ => cx.emit(Nav::Pop),
        });
    }

    /// Follow a publish to its end, for every tab. Held pops the pane NOW
    /// (publish.ts: the composer closes and the shell's toast floats the
    /// countdown and Undo), but this keeps listening: the draft goes only
    /// when the post is out. Undone or Failed keeps it. `fail_word` is the
    /// pane's verdict prefix (the poll's "failed", the rest's "couldn't
    /// post").
    fn track_publish(
        &mut self,
        mut rx: PublishRx,
        fail_word: &'static str,
        cx: &mut Context<Self>,
    ) {
        let (core, draft) = (self.core.clone(), self.keep_draft(cx));
        if self.surface == Surface::Bar {
            // What was sent, even if it couldn't be saved.
            self.baseline = self.form(cx);
        }
        let text = self.input.read(cx).content.clone();
        cx.spawn(async move |this, cx| {
            let mut held = false;
            while let Some(ev) = rx.recv().await {
                match ev {
                    PublishEvent::Held { .. } => {
                        held = true;
                        Self::settled(&this, cx);
                    }
                    PublishEvent::Committed { .. } => {
                        if let Some(draft) = draft {
                            core.remove_draft(draft);
                        }
                        if !held {
                            // Before the sheet closes, while there is
                            // something to say it. A held post is said by
                            // the undo window's own stream.
                            let _ = this.update(cx, |_, cx| cx.emit(ReplySent));
                            Self::settled(&this, cx);
                        }
                        return;
                    }
                    PublishEvent::Undone { .. } => {
                        core.push_drafts();
                        let _ = this.update(cx, |this, cx| {
                            let status = "Undone. Nothing was sent.".to_string();
                            if held && this.surface == Surface::Bar {
                                this.refill_bar(draft, &text, status, cx);
                                return;
                            }
                            this.posting = false;
                            this.status = status;
                            cx.notify();
                        });
                        return;
                    }
                    PublishEvent::Failed { error, .. } => {
                        core.push_drafts();
                        let _ = this.update(cx, |this, cx| {
                            if held && this.surface == Surface::Bar {
                                let status =
                                    format!("Couldn't reply: {}.", error.trim_end_matches('.'));
                                this.refill_bar(draft, &text, status, cx);
                                return;
                            }
                            this.posting = false;
                            this.status = format!("{fail_word}: {error}");
                            cx.notify();
                        });
                        return;
                    }
                    _ => {}
                }
            }
            if !held {
                Self::unanswered(&this, cx);
            }
        })
        .detach();
    }

    /// The work ended without saying how: give the composer back. It may
    /// have gone out, so don't invite a second send.
    fn unanswered(this: &gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp) {
        let _ = this.update(cx, |this, cx| {
            this.posting = false;
            this.status =
                "No answer from the relays. Check whether it went out before trying again.".into();
            cx.notify();
        });
    }

    /// Follow a schedule, for every tab that has one: one receipt.
    /// Scheduled pops the pane (the post is on disk, the sweep owns it, so
    /// the draft goes); Failed settles back with a word.
    fn track_schedule(
        &mut self,
        mut rx: tokio::sync::mpsc::UnboundedReceiver<satori_core::manager::ScheduleEvent>,
        cx: &mut Context<Self>,
    ) {
        let (core, draft) = (self.core.clone(), self.keep_draft(cx));
        cx.spawn(async move |this, cx| match rx.recv().await {
            Some(satori_core::manager::ScheduleEvent::Scheduled { .. }) => {
                if let Some(draft) = draft {
                    core.remove_draft(draft);
                }
                Self::settled(&this, cx);
            }
            Some(satori_core::manager::ScheduleEvent::Failed { error }) => {
                let _ = this.update(cx, |this, cx| {
                    this.posting = false;
                    this.status = format!("Couldn't schedule it: {error}");
                    cx.notify();
                });
            }
            None => Self::unanswered(&this, cx),
        })
        .detach();
    }

    /// The poll publish: question + at least two options (NIP-88).
    /// No attachments, no mentions — v1 keeps the surface small.
    fn post_poll(&mut self, cx: &mut Context<Self>) {
        let question = self.poll_question.read(cx).content.trim().to_string();
        let options: Vec<String> = self
            .poll_options
            .iter()
            .map(|e| e.read(cx).content.trim().to_string())
            .filter(|o| !o.is_empty())
            .collect();
        if question.is_empty() || options.len() < 2 {
            self.status = "A poll needs a question and two options.".into();
            cx.notify();
            return;
        }
        self.posting = true;
        self.status.clear();
        cx.notify();
        let core = self.core.clone();
        let rx = core.post_poll(question, options, self.poll_multi, None);
        self.track_publish(rx, "failed", cx);
    }

    /// The article fields off the inputs (the body is the note buffer).
    /// Title/summary fold flat: the single-paragraph fields can't take a
    /// typed newline, but a paste lands through a path that already folded
    /// it — this is the last line of defense before the tag rides publish.
    fn article_draft(&self, cx: &Context<Self>) -> satori_core::nip::article::ArticleDraft {
        let cover = self.art_cover.read(cx).content.trim().to_string();
        let title = self
            .art_title
            .read(cx)
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let summary = self
            .art_summary
            .read(cx)
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        satori_core::nip::article::ArticleDraft {
            title,
            summary,
            image: (!cover.is_empty()).then_some(cover),
            topics: self
                .art_topics
                .read(cx)
                .content
                .split(',')
                .map(|t| t.trim().trim_start_matches('#').to_string())
                .filter(|t| !t.is_empty())
                .collect(),
            body: self.input.read(cx).content.clone(),
            // Empty for a new article: the publish mints a random d.
            identifier: self.art_identifier.clone(),
        }
    }

    fn article_valid(&mut self, cx: &mut Context<Self>) -> bool {
        let draft = self.article_draft(cx);
        if draft.title.is_empty() || draft.body.trim().is_empty() {
            self.status = "An article needs a title and a body.".into();
            cx.notify();
            return false;
        }
        true
    }

    /// The article publish (NIP-23): pump mirrors the poll's — Held pops
    /// the pane (the toast carries Undo), the rest report in place.
    fn post_article(&mut self, cx: &mut Context<Self>) {
        if !self.article_valid(cx) {
            return;
        }
        self.posting = true;
        self.status.clear();
        cx.notify();
        let core = self.core.clone();
        let draft = self.article_draft(cx);
        let rx = core.post_article(draft);
        self.track_publish(rx, "couldn't post", cx);
    }

    /// The scheduled article: sign-at-compose (core schedule_article), the
    /// sweep fires it — the note schedule's discipline, article-shaped.
    fn schedule_article(&mut self, cx: &mut Context<Self>) {
        if self.posting {
            return;
        }
        if !self.article_valid(cx) {
            return;
        }
        let when_field = self.sched_at.read(cx).content.clone();
        let Some(at) = Self::parse_schedule(&when_field) else {
            self.status =
                "when? enter a future date and time, YYYY-MM-DD HH:MM, at least a minute ahead"
                    .into();
            cx.notify();
            return;
        };
        self.posting = true;
        self.status.clear();
        cx.notify();
        let draft = self.article_draft(cx);
        let core = self.core.clone();
        let rx = core.schedule_article(draft, at);
        self.track_schedule(rx, cx);
    }

    /// The cover's Blossom upload: pick one image, the blob URL lands in
    /// the cover field when the upload completes (the imeta half is
    /// unused — the article carries the bare `image` tag).
    /// The photo publish (NIP-68, kind 20): the strip is the gallery, the
    /// buffer the caption, the title field the `title` tag (blank derives
    /// from the caption's first line — picture_tags' rule). Top-level only
    /// (replies carry no tabs). Pump mirrors the article's.
    fn post_photo(&mut self, cx: &mut Context<Self>) {
        if self.attachments.is_empty() {
            self.status = "A photo post needs at least one image.".into();
            cx.notify();
            return;
        }
        // NIP-68 spec guard (the attach strip is shared across tabs, so a
        // video picked on the note tab rides along): refuse with the way
        // out. Attachments survive the switch.
        if self.attachments.iter().any(Attachment::is_video) {
            self.status =
                "A photo post takes images. To send a video, switch to the Post or Video tab."
                    .into();
            cx.notify();
            return;
        }
        if self.attachments.iter().any(|a| a.imeta.is_none()) {
            self.status = "Waiting for the upload to finish…".into();
            cx.notify();
            return;
        }
        self.posting = true;
        self.status.clear();
        cx.notify();
        let core = self.core.clone();
        let title = self.photo_title.read(cx).content.trim().to_string();
        let caption = self.input.read(cx).content.trim().to_string();
        let imetas = self.ready_imetas();
        let rx = core.post_picture(title, caption, imetas, None);
        self.track_publish(rx, "couldn't post", cx);
    }

    /// The scheduled photo: schedule_note with photo_post=true — core
    /// signs the SAME kind-20 event an instant post makes, the sweep
    /// fires it.
    fn schedule_photo(&mut self, cx: &mut Context<Self>) {
        if self.posting {
            return;
        }
        if self.attachments.is_empty() {
            self.status = "A photo post needs at least one image.".into();
            cx.notify();
            return;
        }
        // Same NIP-68 guard as the instant path.
        if self.attachments.iter().any(Attachment::is_video) {
            self.status =
                "A photo post takes images. To send a video, switch to the Post or Video tab."
                    .into();
            cx.notify();
            return;
        }
        if self.attachments.iter().any(|a| a.imeta.is_none()) {
            self.status = "Waiting for the upload to finish…".into();
            cx.notify();
            return;
        }
        let when_field = self.sched_at.read(cx).content.clone();
        let Some(at) = Self::parse_schedule(&when_field) else {
            self.status =
                "when? enter a future date and time, YYYY-MM-DD HH:MM, at least a minute ahead"
                    .into();
            cx.notify();
            return;
        };
        self.posting = true;
        self.status.clear();
        cx.notify();
        let core = self.core.clone();
        let title = self.photo_title.read(cx).content.trim().to_string();
        let caption = self.input.read(cx).content.trim().to_string();
        let imetas = self.ready_imetas();
        let rx = core.schedule_note(
            title,
            caption,
            None,
            vec![],
            None,
            imetas,
            PostKind::Photo,
            at,
        );
        self.track_schedule(rx, cx);
    }

    /// The video publish (NIP-71 kind 22, issue #18): the strip is the
    /// video list, the buffer the caption, the title field the `title`
    /// tag (blank derives from the caption's first line — video_tags'
    /// rule). Videos only; a picture riding the strip is refused with the
    /// way out (the NIP-68 guard's mirror). Top-level only. Pump mirrors
    /// the photo's.
    fn post_video(&mut self, cx: &mut Context<Self>) {
        if self.attachments.is_empty() {
            self.status = "A video post needs at least one video.".into();
            cx.notify();
            return;
        }
        // NIP-71 spec guard: images ride a note or the photo tab.
        if self.attachments.iter().any(|a| !a.is_video()) {
            self.status =
                "A video post takes videos. To send images, switch to the Post or Photo tab."
                    .into();
            cx.notify();
            return;
        }
        if self.attachments.iter().any(|a| a.imeta.is_none()) {
            self.status = "Waiting for the upload to finish…".into();
            cx.notify();
            return;
        }
        self.posting = true;
        self.status.clear();
        cx.notify();
        let core = self.core.clone();
        let title = self.photo_title.read(cx).content.trim().to_string();
        let caption = self.input.read(cx).content.trim().to_string();
        let imetas = self.ready_imetas();
        let rx = core.post_video(title, caption, imetas, None);
        self.track_publish(rx, "couldn't post", cx);
    }

    /// The scheduled video: schedule_note with video_post=true — core
    /// signs the SAME kind-22 event an instant post makes, the sweep
    /// fires it.
    fn schedule_video(&mut self, cx: &mut Context<Self>) {
        if self.posting {
            return;
        }
        if self.attachments.is_empty() {
            self.status = "A video post needs at least one video.".into();
            cx.notify();
            return;
        }
        // Same NIP-71 guard as the instant path.
        if self.attachments.iter().any(|a| !a.is_video()) {
            self.status =
                "A video post takes videos. To send images, switch to the Post or Photo tab."
                    .into();
            cx.notify();
            return;
        }
        if self.attachments.iter().any(|a| a.imeta.is_none()) {
            self.status = "Waiting for the upload to finish…".into();
            cx.notify();
            return;
        }
        let when_field = self.sched_at.read(cx).content.clone();
        let Some(at) = Self::parse_schedule(&when_field) else {
            self.status =
                "when? enter a future date and time, YYYY-MM-DD HH:MM, at least a minute ahead"
                    .into();
            cx.notify();
            return;
        };
        self.posting = true;
        self.status.clear();
        cx.notify();
        let core = self.core.clone();
        let title = self.photo_title.read(cx).content.trim().to_string();
        let caption = self.input.read(cx).content.trim().to_string();
        let imetas = self.ready_imetas();
        let rx = core.schedule_note(
            title,
            caption,
            None,
            vec![],
            None,
            imetas,
            PostKind::Video,
            at,
        );
        self.track_schedule(rx, cx);
    }

    fn upload_cover(&mut self, cx: &mut Context<Self>) {
        if self.posting || self.art_cover_busy {
            return;
        }
        self.status = "Choosing a cover…".into();
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async {
                    rfd::FileDialog::new()
                        .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                        .pick_file()
                })
                .await;
            let Some(path) = picked else {
                let _ = this.update(cx, |this, cx| {
                    this.status.clear();
                    cx.notify();
                });
                return;
            };
            let content_type = match path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase()
                .as_str()
            {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                _ => {
                    let _ = this.update(cx, |this, cx| {
                        this.status = "That's not an image.".into();
                        cx.notify();
                    });
                    return;
                }
            };
            let Ok(bytes) = std::fs::read(&path) else {
                let _ = this.update(cx, |this, cx| {
                    this.status = format!("Couldn't read {}.", path.display());
                    cx.notify();
                });
                return;
            };
            let Ok((_, mut rx)) = this.update(cx, |this, cx| {
                this.art_cover_busy = true;
                this.status = "Uploading the cover…".into();
                cx.notify();
                let core = this.core.clone();
                let rx = core.blossom_upload(bytes, content_type.into());
                (core, rx)
            }) else {
                return;
            };
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| match ev {
                    PublishEvent::Uploaded { url, .. } => {
                        this.art_cover_busy = false;
                        this.status.clear();
                        this.art_cover.update(cx, |i, cx| i.set_text(&url, cx));
                        cx.notify();
                    }
                    PublishEvent::Failed { error, .. } => {
                        this.art_cover_busy = false;
                        this.status = format!("The cover upload failed: {error}");
                        cx.notify();
                    }
                    _ => {}
                });
            }
        })
        .detach();
    }

    fn post(&mut self, cx: &mut Context<Self>) {
        if self.posting {
            return;
        }
        // The poll tab publishes a poll, not the note buffer.
        if self.tab == Tab::Poll {
            self.post_poll(cx);
            return;
        }
        // The photo tab publishes a picture (kind 20): the buffer is the
        // caption, the strip the gallery. The schedule affordance reroutes
        // it like a note's.
        if self.tab == Tab::Photo {
            if self.sched_on {
                self.schedule_photo(cx);
            } else {
                self.post_photo(cx);
            }
            return;
        }
        // The video tab publishes a NIP-71 kind 22 (issue #18): same shape,
        // videos only.
        if self.tab == Tab::Video {
            if self.sched_on {
                self.schedule_video(cx);
            } else {
                self.post_video(cx);
            }
            return;
        }
        // The article tab publishes an article: the buffer IS the
        // markdown body, the fields panel carries the structural tags.
        // The schedule affordance reroutes it like a note's.
        if self.tab == Tab::Article {
            if self.sched_on {
                self.schedule_article(cx);
            } else {
                self.post_article(cx);
            }
            return;
        }
        // The schedule affordance reroutes the seal: same content path,
        // signed now, broadcast later (scheduled.rs).
        if self.sched_on {
            self.schedule(cx);
            return;
        }
        let text = self.input.read(cx).content.trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            self.status = "Write something first.".into();
            cx.notify();
            return;
        }
        self.posting = true;
        self.status.clear();
        let reply = self.reply_to.clone();
        let quote = self.quote.clone();
        let core = self.core.clone();
        // v1.4: the attachments uploaded at ATTACH time — the publish
        // embeds the finished imetas. Anything still in flight keeps the
        // note unposted for the moment (the seal re-arms when the chain
        // lands; a failed blob already removed its tile with a word).
        if self.attachments.iter().any(|a| a.imeta.is_none()) {
            self.posting = false;
            self.status = "Waiting for the upload to finish…".into();
            cx.notify();
            return;
        }
        let mentions = self.mentions.clone();
        let imetas = self.ready_imetas();
        cx.notify();
        // A note with media IS a note (issue #3 WS1) — kind 1 + imeta via
        // post_note, signNote's semantics; the imetas ride comments (kind
        // 1111) the same way when the root isn't a note. kind 20
        // (post_picture) belongs to the Photo tab (WS2), never to "a note
        // happened to carry an attachment". Amethyst's migration rule
        // still routes replies: kind-1 roots keep kind-1 replies + NIP-10
        // tags (every client reads those); every other root (articles,
        // pictures, highlights…) goes out as a NIP-22 kind-1111 comment
        // with scope tags.
        let rx = match reply {
            Some(r) if u16::from(r.kind) != 1 => core.comment(
                text,
                satori_core::nip::comment::CommentTarget::for_event(&r),
                Some(r),
                mentions,
                imetas,
            ),
            reply => core.post_note(text, reply, mentions, quote, imetas),
        };
        self.track_publish(rx, "failed", cx);
    }

    /// The composer's typed-content fingerprint — the two-step Esc's
    /// "did you type since I saved" check. None when nothing is typed
    /// anywhere: an empty form's Esc pops at once, as it always did.
    fn draft_hash(&self, cx: &App) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.tab.hash(&mut h);
        for src in [
            &self.input,
            &self.photo_title,
            &self.art_title,
            &self.art_summary,
            &self.art_cover,
            &self.art_topics,
            &self.poll_question,
        ] {
            src.read(cx).content.hash(&mut h);
        }
        for o in &self.poll_options {
            o.read(cx).content.hash(&mut h);
        }
        self.poll_multi.hash(&mut h);
        for a in &self.attachments {
            a.name.hash(&mut h);
            if let Some(m) = &a.imeta {
                for e in m {
                    e.hash(&mut h);
                }
            }
        }
        // The toggle alone isn't "typed": an untouched form with the
        // multi box flipped still pops on the first Esc.
        let typed = !self.input.read(cx).content.trim().is_empty()
            || !self.photo_title.read(cx).content.trim().is_empty()
            || !self.art_title.read(cx).content.trim().is_empty()
            || !self.art_summary.read(cx).content.trim().is_empty()
            || !self.art_cover.read(cx).content.trim().is_empty()
            || !self.art_topics.read(cx).content.trim().is_empty()
            || !self.poll_question.read(cx).content.trim().is_empty()
            || self
                .poll_options
                .iter()
                .any(|o| !o.read(cx).content.trim().is_empty())
            || !self.attachments.is_empty();
        typed.then(|| h.finish())
    }

    /// The two-step Esc's first press: save on this computer, say whether
    /// that worked, and hold the pane.
    fn stash_now(&mut self, cx: &mut Context<Self>) {
        self.save_draft(cx);
        self.status = if self.core.flush_drafts() {
            "draft saved · esc again to close".into()
        } else {
            "couldn't save this draft on this computer · esc again to close anyway".into()
        };
    }

    /// The current tab as a draft. Fields other tabs use stay out.
    fn form(&self, cx: &App) -> Form {
        let get = |e: &Entity<Input>| e.read(cx).content.to_string();
        let form = Form {
            text: get(&self.input),
            imetas: self.ready_imetas(),
            ..Form::default()
        };
        match self.tab {
            Tab::Note => {
                let (shape, context) = self.context.clone();
                // Who the reply is to comes first, as in the post.
                let mut mentions: Vec<PublicKey> = Vec::new();
                for pk in self
                    .reply_to
                    .iter()
                    .map(|r| r.pubkey)
                    .chain(self.mentions.iter().copied())
                {
                    if !mentions.contains(&pk) {
                        mentions.push(pk);
                    }
                }
                Form {
                    shape,
                    context,
                    mentions,
                    ..form
                }
            }
            Tab::Photo | Tab::Video => Form {
                shape: if self.tab == Tab::Photo {
                    Shape::Photo
                } else {
                    Shape::Video
                },
                title: get(&self.photo_title),
                ..form
            },
            Tab::Poll => Form {
                shape: Shape::Poll,
                text: get(&self.poll_question),
                options: self.poll_options.iter().map(get).collect(),
                multi: self.poll_multi,
                ..Form::default()
            },
            Tab::Article => Form {
                shape: Shape::Article,
                text: form.text,
                title: get(&self.art_title),
                summary: get(&self.art_summary),
                image: get(&self.art_cover),
                topics: get(&self.art_topics)
                    .split(',')
                    .map(|t| t.trim().trim_start_matches('#').to_string())
                    .filter(|t| !t.is_empty())
                    .collect(),
                identifier: self.art_identifier.clone(),
                ..Form::default()
            },
        }
    }

    /// Nothing typed or attached on this tab (an upload still running
    /// counts as attached).
    fn blank(&self, form: &Form) -> bool {
        form.is_blank() && (self.tab == Tab::Poll || self.attachments.is_empty())
    }

    /// Save changes on this computer. A blank form is left alone: it may
    /// be blank for a moment between two thoughts.
    fn save_draft(&mut self, cx: &App) {
        if !self.posting {
            self.keep_draft(cx);
        }
    }

    /// Save, even mid-send, and return this tab's draft: what a finished
    /// publish removes.
    fn keep_draft(&mut self, cx: &App) -> Option<u64> {
        let form = self.form(cx);
        let held = self.drafts.get(&self.tab).copied();
        if self.blank(&form) || form == self.baseline {
            return held;
        }
        let handle = self.core.put_draft(held, &form)?;
        self.drafts.insert(self.tab, handle);
        self.baseline = form;
        Some(handle)
    }

    /// The composer is closing: discard a draft the user emptied, save
    /// anything else, and sync. Mid-send the draft is already saved, and
    /// `track_publish` decides.
    pub(crate) fn close_draft(&mut self, cx: &App) {
        if self.posting {
            return;
        }
        if self.blank(&self.form(cx)) {
            if let Some(handle) = self.drafts.remove(&self.tab) {
                self.core.remove_draft(handle);
            }
        } else {
            self.keep_draft(cx);
        }
        if !self.drafts.is_empty() {
            self.core.push_drafts();
        }
    }

    /// Signing out with this composer open: save while there's still an
    /// account to save to.
    pub(crate) fn save_before_sign_out(&mut self, cx: &App) {
        self.save_draft(cx);
    }

    /// The newest draft this composer could hold: same parent, same
    /// quote, already decrypted, and editable.
    fn find_resume(&self) -> Option<u64> {
        let reply = self.reply_to.as_ref().map(|r| r.id.to_hex());
        let quote = self.quote.as_ref().map(|q| q.id);
        self.core.draft_rows().into_iter().find_map(|row| {
            let form = row.inner?.form().ok()?;
            let to = form.reply().map(|r| r.value());
            (to == reply && form.quote() == quote && !form.is_blank()).then_some(row.handle)
        })
    }

    /// Fill the form from a draft and keep saving to it. The caller has
    /// already resolved what it replies to and quotes. False when it's
    /// gone, or can't be edited.
    pub(crate) fn open_draft(&mut self, handle: u64, cx: &mut Context<Self>) -> bool {
        let rows = self.core.draft_rows();
        let Some(form) = rows
            .into_iter()
            .find(|r| r.handle == handle)
            .and_then(|r| r.inner?.form().ok())
        else {
            return false;
        };
        self.tab = match form.shape {
            Shape::Note | Shape::Comment => Tab::Note,
            Shape::Photo => Tab::Photo,
            Shape::Video => Tab::Video,
            Shape::Poll => Tab::Poll,
            Shape::Article => Tab::Article,
        };
        let set = |field: &Entity<Input>, text: &str, cx: &mut Context<Self>| {
            field.update(cx, |i, cx| i.set_text(text, cx));
        };
        match self.tab {
            Tab::Poll => {
                set(&self.poll_question, &form.text, cx);
                self.poll_options = (0..form.options.len().max(2))
                    .map(|_| new_poll_option(cx))
                    .collect();
                for (field, text) in self.poll_options.iter().zip(&form.options) {
                    set(field, text, cx);
                }
                self.poll_multi = form.multi;
            }
            Tab::Article => {
                set(&self.input, &form.text, cx);
                set(&self.art_title, &form.title, cx);
                set(&self.art_summary, &form.summary, cx);
                set(&self.art_cover, &form.image, cx);
                set(&self.art_topics, &form.topics.join(", "), cx);
                self.art_identifier = form.identifier.clone();
            }
            Tab::Photo | Tab::Video => {
                set(&self.input, &form.text, cx);
                set(&self.photo_title, &form.title, cx);
            }
            Tab::Note => set(&self.input, &form.text, cx),
        }
        self.mentions = form.mentions.clone();
        self.attachments.clear();
        for imeta in form.imetas {
            if let Some(mut a) = Attachment::from_imeta(imeta) {
                a.id = self.next_att;
                self.next_att += 1;
                self.attachments.push(a);
            }
        }
        self.drafts.insert(self.tab, handle);
        self.baseline = self.form(cx);
        self.resume = None;
        cx.notify();
        true
    }

    /// The uploaded imetas, verbatim — the publish's gallery, the synced
    /// draft's attachment list (pending tiles contribute nothing).
    fn ready_imetas(&self) -> Vec<Vec<String>> {
        self.attachments
            .iter()
            .filter_map(|a| a.imeta.clone())
            .collect()
    }
}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.tab {
            Tab::Poll => self.poll_question.read(cx).focus_handle(cx),
            Tab::Article => self.art_title.read(cx).focus_handle(cx),
            // Photo and Video share the field: the media title (NIP-68's
            // gallery title, NIP-71's video title).
            Tab::Photo | Tab::Video => self.photo_title.read(cx).focus_handle(cx),
            Tab::Note => self.focus.clone(),
        }
    }
}

/// The composer dies: retire any preview state (the want and a landed
/// preview player). Without this, a picker closed by a keyboard pop —
/// no hover-out, no Esc into the composer's own handler — leaves a
/// build that lands afterward looping forever (five-lens audit,
/// memory lens).
impl Drop for Composer {
    fn drop(&mut self) {
        crate::video::abandon_previews();
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.autofocused {
            self.autofocused = true;
            window.focus(&self.focus, cx);
            self.focused_tab = Some(Tab::Note);
        }
        if self.focused_tab != Some(self.tab) {
            // A tab switch moves the caret: the poll's question, the
            // article's title, or back to the note field. (The note handle
            // dangles on the other tabs — its div isn't rendered — and a
            // dangling focus eats keys.)
            self.focused_tab = Some(self.tab);
            match self.tab {
                Tab::Poll => window.focus(&self.poll_question.read(cx).focus_handle(cx), cx),
                Tab::Article => window.focus(&self.art_title.read(cx).focus_handle(cx), cx),
                Tab::Photo | Tab::Video => {
                    window.focus(&self.photo_title.read(cx).focus_handle(cx), cx)
                }
                Tab::Note => window.focus(&self.focus, cx),
            }
        }
        let replying = self.reply_to.is_some();
        let bar = self.surface == Surface::Bar;
        let quote_prev = self.quote.as_ref().map(|q| {
            let prof = self.core.profile_of(&q.pubkey);
            (
                content::display_name(prof.as_ref(), &q.pubkey),
                q.content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(240)
                    .collect::<String>(),
                prof.map(|p| p.picture).unwrap_or_default(),
            )
        });
        let reply_prev = self.reply_to.as_ref().map(|r| {
            let prof = self.core.profile_of(&r.pubkey);
            (
                content::display_name(prof.as_ref(), &r.pubkey),
                r.content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(240)
                    .collect::<String>(),
            )
        });
        let status = self.status.clone();
        let input = self.input.clone();
        let posting = self.posting;
        let suggest = self.suggest.clone();
        let tab = self.tab;
        let poll_question = self.poll_question.clone();
        let poll_options = self.poll_options.clone();
        let poll_multi = self.poll_multi;
        let art_title = self.art_title.clone();
        let art_summary = self.art_summary.clone();
        let art_cover = self.art_cover.clone();
        let art_topics = self.art_topics.clone();
        let art_cover_busy = self.art_cover_busy;
        let photo_title = self.photo_title.clone();
        let emoji_suggest = self.emoji_suggest.clone();
        let emoji_sel = self.emoji_sel;
        let sched_on = self.sched_on;
        let sched_list_open = self.sched_list_open;
        let scheduled = self.scheduled();
        let nsec_warn = cx
            .try_global::<crate::input::NsecWarn>()
            .map(|w| w.0)
            .unwrap_or(false);
        let field_lines = est_lines(input.read(cx).content.as_str(), 72.0);
        // D9's quiet companion: live reading time under the article body —
        // the preview computes it, the form whispers it while you write.
        let body_text = input.read(cx).content.clone();
        let read_minutes = satori_core::nip::article::reading_minutes(&body_text);
        let body_empty = body_text.trim().is_empty();
        let quote_snap = media::Snapshot::new(cx);
        // The quote card's avatar comes back if the cache evicted it
        // (fetch is a silent no-op when the cache still holds it).
        if let Some((_, _, picture)) = quote_prev.as_ref()
            && !picture.is_empty()
        {
            media::fetch(&self.core, picture.clone(), cx.entity_id(), cx);
        }
        // The cover preview's image: fetched as soon as a URL exists
        // (pasted, or the upload's write-back), silent no-op while cached.
        let cover_url = self.art_cover.read(cx).content.trim().to_string();
        if !cover_url.is_empty() {
            media::fetch(&self.core, cover_url.clone(), cx.entity_id(), cx);
        }
        // Only over an untouched form: resuming fills it.
        let resume = self
            .resume
            .filter(|_| !posting && self.drafts.is_empty() && self.draft_hash(cx).is_none());
        let previewing = self.previewing;
        let gifs_open = self.gifs_open;
        // The article flip: fields AND body box give way to the preview.
        let art_previewing = previewing && tab == Tab::Article;

        div()
            .id("composer")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Publish, _, cx| this.post(cx)))
            // The `:`-typeahead's keys: up/down move the selection, Enter
            // (or Tab) inserts, Escape closes. Fires in the bubble phase —
            // the Input has had its chance (its newline is suppressed
            // while the strip is open); stop_propagation keeps the
            // keystroke from going further up.
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                // Esc backs OUT of the preview before it backs out of the
                // composer (escape-to-back would pop the whole pane — the
                // preview wants the first dance). The emoji strip's keys
                // still come first when it's up.
                if this.previewing
                    && this.emoji_suggest.is_empty()
                    && ev.keystroke.key == "escape"
                {
                    this.previewing = false;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                // Esc is the PAGE's two-step save (B3): a typed-but-unsent
                // form's first Esc saves exactly what a close would and
                // HOLDS the pane; the second passes through to
                // escape-to-back. Typing changes the fingerprint, so a
                // save is never stale. An untouched form pops on the first
                // Esc, as it always did. The SHEET's Esc falls through —
                // the shell's back() closes the card.
                // The GIF picker (D104) takes the first Esc: close it (and
                // its preview player) before the page's two-step save.
                if ev.keystroke.key == "escape" && this.gifs_open {
                    this.gifs_open = false;
                    crate::video::close_gif_preview(cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if ev.keystroke.key == "escape" && !this.posting && this.emoji_suggest.is_empty() {
                    match this.surface {
                        Surface::Sheet => {}
                        // The bar too: leaving the thread closes it.
                        Surface::Page | Surface::Bar => {
                            if let Some(h) = this.draft_hash(cx) {
                                if this.esc_arm == Some(h) {
                                    this.esc_arm = None;
                                    // fall through: the shell's escape-to-back pops
                                } else {
                                    this.esc_arm = Some(h);
                                    this.stash_now(cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                    return;
                                }
                            }
                        }
                    }
                }
                if this.emoji_suggest.is_empty() {
                    return;
                }
                let n = this.emoji_suggest.len();
                match ev.keystroke.key.as_str() {
                    "up" => {
                        this.emoji_sel = this.emoji_sel.saturating_sub(1);
                        cx.notify();
                    }
                    "down" => {
                        this.emoji_sel = (this.emoji_sel + 1).min(n - 1);
                        cx.notify();
                    }
                    "enter" | "tab" => {
                        let sel = this.emoji_sel;
                        this.pick_emoji(sel, cx);
                    }
                    "escape" => {
                        this.emoji_suggest.clear();
                        this.emoji_token = None;
                        this.emoji_sel = 0;
                        this.input.update(cx, |i, _| i.suppress_newline = false);
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            // (No root click hand-off: every Input focuses itself on mouse
            // down now — a pane-wide handler would steal the caret back
            // from the poll's question and options.)
            // The PAGE fills the pane and the ROOT scrolls: stacked
            // strips (quote card, attachments, alt editor, schedule, the
            // emoji strip) can't push the Publish button off a short
            // window anymore. The body box keeps its own internal
            // scroller (nested scroll is fine — the inner only overflows
            // when the essay does). The SHEET and INLINE surfaces are
            // content-sized — the host (card / thread column) hugs the
            // form and scrolls when the form outgrows its cap.
            .when(matches!(self.surface, Surface::Page), |d| {
                d.flex_1().min_h_0().overflow_y_scroll()
            })
            .flex()
            .flex_col()
            .font_family(theme::sans())
            .text_color(rgb(theme::ink()))
            .gap_2()
            .map(|d| if bar { d.w_full().px_4().py_2() } else { d.p_4() })
            // The post-type selector as a segmented control (prototype
            // variant C): one bounded strip, the active segment wearing
            // the wash. First thing the eye meets — the form it shapes
            // follows. Replies carry no tabs.
            .when(!replying, |d| {
                let seg = |id: &str, label: &'static str, on: bool| {
                    div()
                        .id(SharedString::from(id))
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(if on {
                            theme::ink()
                        } else {
                            theme::muted()
                        }))
                        .when(on, |d| {
                            d.font_weight(gpui::FontWeight::SEMIBOLD)
                                .bg(rgb(theme::washi()))
                        })
                        .child(label)
                };
                d.child(
                    div()
                        .flex()
                        .self_start()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::panel()))
                        .overflow_hidden()
                        .child(
                            seg("tab-note", "Post", tab == Tab::Note)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_tab(Tab::Note, cx)
                                })),
                        )
                        .child(
                            seg("tab-photo", "Photo", tab == Tab::Photo)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_tab(Tab::Photo, cx)
                                })),
                        )
                        .child(
                            seg("tab-video", "Video", tab == Tab::Video)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_tab(Tab::Video, cx)
                                })),
                        )
                        .child(
                            seg("tab-poll", "Poll", tab == Tab::Poll)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_tab(Tab::Poll, cx)
                                })),
                        )
                        .child(
                            seg("tab-article", "Article", tab == Tab::Article)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_tab(Tab::Article, cx)
                                })),
                        ),
                )
            })
            .when_some(resume, |d, handle| {
                d.child(
                    div()
                        .id("resume-draft")
                        .a11y_button("Resume draft")
                        .cursor_pointer()
                        .self_start()
                        .px_1()
                        .text_size(px(theme::T_UI))
                        .text_color(rgb(theme::muted()))
                        .hover(|s| s.text_color(rgb(theme::vermilion())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.open_draft(handle, cx) {
                                this.resume = None;
                                this.status = "That draft is gone.".into();
                                cx.notify();
                            }
                        }))
                        .child("Resume draft"),
                )
            })
            // The bar's placeholder names them, and the post is above it.
            .when_some(reply_prev.filter(|_| !bar), |d, (name, snippet)| {
                // The reply context (the quick-reply sheet's header, now
                // that the sheet IS this view): replying to WHOM, about
                // WHAT — a whisper line, never a card (the quote carries
                // the card; a reply is conversation, not attribution).
                // The INLINE embed skips the snippet: it sits inside the
                // thread itself — the post is right there above the box.
                d.child(
                    div()
                        .flex_col()
                        .gap_0p5()
                        .px_1()
                        .child(
                            div()
                                .text_size(px(theme::T_UI))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::ink()))
                                .child(format!("Replying to {name}")),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(snippet),
                        ),
                )
            })
            .when_some(quote_prev, |d, (name, snippet, picture)| {
                // The quoted note as a card: the same frame a quote wears
                // out in the feed, so the composer answers "quoting WHOM,
                // about WHAT" before a word is typed.
                d.child(
                    div()
                        .flex_col()
                        .gap_1()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::washi()))
                        .p_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(media::avatar(&quote_snap, &picture, &name, 20.0))
                                .child(
                                    div()
                                        .text_size(px(theme::T_UI))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme::ink()))
                                        .child(name),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .child(snippet),
                        ),
                )
            })
            .when(matches!(tab, Tab::Photo | Tab::Video), |d| {
                // The media field: the gallery's title (NIP-68) or the
                // video's title (NIP-71, #18). The caption is the buffer
                // below; the attachments strip is the gallery/video list.
                d.child(
                    div()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::panel()))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(poll_label("Title (optional)"))
                        .child(
                            // Wrap-and-grow (single-paragraph input): a
                            // long title rides its real wrap count, not a
                            // fixed row.
                            div()
                                .flex()
                                .min_h(window.line_height() + px(theme::S5))
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(theme::hairline()))
                                .bg(rgb(theme::washi()))
                                .p_2()
                                .child(photo_title),
                        )
                        .child(
                            div()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .child("The caption goes in the box below."),
                        ),
                )
            })
            .when(tab == Tab::Article && !art_previewing, |d| {
                // The NIP-23 structural fields; the body rides the note
                // buffer's box below. Title/summary WRAP (single-paragraph
                // Inputs: Enter inert, pasted newlines fold) — a min keeps
                // the empty box a line tall and the content-sized Input
                // grows it; the real wrap count drives the height, so a
                // long title can't clip the way the old fixed row did.
                // (art_wrap_field below: Enter-inert content-sized rows —
                // the real wrap count drives the height.)
                let art_wrap_field = |input: Entity<Input>, window: &Window| -> gpui::Div {
                    div()
                        .flex()
                        .min_h(window.line_height() + px(theme::S5))
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::washi()))
                        .p_2()
                        .child(input)
                };
                d.child(
                    div()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::panel()))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(poll_label("Title"))
                        .child(art_wrap_field(art_title, window))
                        .child(poll_label("Summary (optional)"))
                        .child(art_wrap_field(art_summary, window))
                        .child(poll_label("Cover image (optional)"))
                        .child(
                            div().flex().gap_2().child(
                                art_wrap_field(art_cover, window).flex_1(),
                            )
                            .child(
                                div()
                                    .id("cover-upload")
                                    .cursor_pointer()
                                    .when(!art_cover_busy, |d| d.hover(|s| s.bg(rgb(theme::washi()))))
                                    .flex()
                                    .items_center()
                                    .px_3()
                                    .rounded(px(theme::R_EMBED))
                                    .border_1()
                                    .border_color(rgb(theme::hairline()))
                                    .bg(rgb(theme::panel()))
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(if art_cover_busy {
                                        theme::muted()
                                    } else {
                                        theme::ink()
                                    }))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.upload_cover(cx);
                                    }))
                                    .child(if art_cover_busy {
                                        "uploading…"
                                    } else {
                                        "upload"
                                    }),
                            ),
                        )
                        .child(poll_label("Topics (optional, comma separated)"))
                        .child(art_wrap_field(art_topics, window))
                        // The cover preview: the URL rendered the moment it
                        // exists, through the same media cache the cards
                        // read (a broken URL says so instead of staring).
                        .when(!cover_url.is_empty(), |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .h(px(120.))
                                    .flex_none()
                                    .overflow_hidden()
                                    .rounded(px(theme::R_EMBED))
                                    .border_1()
                                    .border_color(rgb(theme::hairline()))
                                    .bg(rgb(theme::panel()))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(match quote_snap.png(&cover_url) {
                                        Some(png) => img(png)
                                            .size_full()
                                            .into_any_element(),
                                        None => div()
                                            .text_size(px(theme::T_SMALL))
                                            .text_color(rgb(theme::muted()))
                                            .child(if art_cover_busy {
                                                "uploading…"
                                            } else if quote_snap.not_media(&cover_url) {
                                                "that url didn't come back as an image"
                                            } else {
                                                "loading cover…"
                                            })
                                            .into_any_element(),
                                    }),
                            )
                        }),
                )
            })
            .when(bar, |d| {
                let line = window.line_height();
                let tall = input.read(cx).content_height().unwrap_or(line).max(line);
                let edges = px(18.);
                d.child(
                    div()
                        .w_full()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(
                            div()
                                .id("reply-bar-scroll")
                                .track_scroll(&self.body_scroll)
                                .flex_1()
                                .min_w_0()
                                .h(tall.min(line * BAR_LINES_MAX) + edges)
                                .overflow_y_scroll()
                                .border_1()
                                .border_color(rgb(theme::hairline()))
                                .bg(rgb(theme::panel()))
                                .p_2()
                                .flex()
                                .flex_col()
                                .rounded(px(theme::R_EMBED))
                                .child(input.clone()),
                        )
                        .child(
                            div()
                                .id("reply-bar-send")
                                .a11y_button(if posting { "Sending reply" } else { "Reply" })
                                .cursor_pointer()
                                .flex_none()
                                .h(line + edges)
                                .flex()
                                .items_center()
                                .px_4()
                                .rounded(px(theme::R_EMBED))
                                .bg(rgb(theme::vermilion()))
                                .text_size(px(theme::t_body()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::washi()))
                                .on_click(cx.listener(|this, _, _, cx| this.post(cx)))
                                .child(if posting { "…" } else { "Reply" }),
                        ),
                )
            })
            .when(tab != Tab::Poll && !art_previewing && !bar, |d| {
                d.child(
                    div()
                        .id("composer-scroll")
                        .track_scroll(&self.body_scroll)
                        // Ten quiet lines of breathing room; it grows
                        // with the text and scrolls when it outgrows the
                        // pane — the window never fills with an empty box.
                        // No max: flex-shrink squeezes it against the
                        // pane instead (min keeps the foot visible), and
                        // the content-sized Input overflows INTO it —
                        // that's where the wheel gets its overflow.
                        .h(window.line_height() * field_lines.max(LINES_MIN))
                        .min_h(window.line_height() * LINES_MIN)
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::panel()))
                        .p_2()
                        .flex()
                        .flex_col()
                        // Full rounding: the segmented control stands
                        // free above — nothing squares this box's
                        // shoulders anymore.
                        .rounded(px(theme::R_EMBED))
                        .child(input),
                )
            })
            // The quiet reading-time line under the body box — EDIT ONLY:
            // the preview's byline carries it ("· draft · N min read"),
            // and a leftover form line above the tabs would squat in the
            // flipped view.
            .when(tab == Tab::Article && !art_previewing && !body_empty, |d| {
                d.child(
                    div()
                        .px_1()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .child(format!(
                            "{} min read",
                            read_minutes
                        )),
                )
            })
            .when(tab == Tab::Poll, |d| {
                d.child(
                    div()
                        .id("poll-scroll")
                        // Content-sized: the panel is as tall as the poll,
                        // not as tall as the window (scrolls when it must).
                        .max_h_full()
                        .min_h_0()
                        .overflow_y_scroll()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::hairline()))
                        .bg(rgb(theme::panel()))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(poll_label("Question"))
                        .child(
                            // The question wears the same washi box as the
                            // options — an unboxed bare input reads as blank
                            // panel until typed. The min keeps the empty box
                            // a line tall; the content-sized Input grows it
                            // (a long question wraps now instead of clipping
                            // the est_lines guess).
                            div()
                                .flex()
                                .min_h(window.line_height() + px(theme::S5))
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(theme::hairline()))
                                .bg(rgb(theme::washi()))
                                .p_2()
                                .child(poll_question),
                        )
                        .child(poll_label("Options"))
                        .children(poll_options.iter().enumerate().map(|(i, opt)| {
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                // The choice mark says what kind of poll this
                                // is before the toggle needs reading: a ring
                                // picks one, a square picks many.
                                .child(if poll_multi {
                                    div()
                                        .size(px(13.))
                                        .rounded(px(theme::R_EMBED))
                                        .border_1()
                                        .border_color(rgb(theme::hairline()))
                                        .flex_shrink_0()
                                } else {
                                    div()
                                        .size(px(13.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(rgb(theme::hairline()))
                                        .flex_shrink_0()
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        // Wraps and grows like the question
                                        // (single-paragraph input) — no
                                        // est_lines guess to clip a long
                                        // choice.
                                        .min_h(window.line_height() + px(theme::S5))
                                        .rounded(px(theme::R_EMBED))
                                        .border_1()
                                        .border_color(rgb(theme::hairline()))
                                        .bg(rgb(theme::washi()))
                                        .p_2()
                                        .child(opt.clone()),
                                )
                                // × on EVERY option while there's a spare
                                // (len > 2): with three options you could
                                // once only delete the third — retyping to
                                // fix a typo in option one was the old way.
                                .when(poll_options.len() > 2, |d| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!("rm-opt-{i}")))
                                            .cursor_pointer()
                                            .text_size(px(theme::t_body()))
                                            .text_color(rgb(theme::muted()))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.posting && this.poll_options.len() > 2 {
                                                    this.poll_options.remove(i);
                                                    cx.notify();
                                                }
                                            }))
                                            .child("×"),
                                    )
                                })
                        }))
                        .child(
                            div()
                                .id("add-option")
                                .a11y_button("Add another option")
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap_2()
                                .pl(px(21.))
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.posting && this.poll_options.len() < 6 {
                                        this.poll_options.push(new_poll_option(cx));
                                        cx.notify();
                                    }
                                }))
                                .child("+ add another option"),
                        )
                        .child(
                            div()
                                .id("poll-multi")
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(if poll_multi {
                                    theme::vermilion()
                                } else {
                                    theme::muted()
                                }))
                                .child(
                                    div()
                                        .size(px(13.))
                                        .rounded(px(theme::R_EMBED))
                                        .border_1()
                                        .border_color(rgb(if poll_multi {
                                            theme::vermilion()
                                        } else {
                                            theme::hairline()
                                        }))
                                        .flex_shrink_0(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.poll_multi = !this.poll_multi;
                                    cx.notify();
                                }))
                                .child(if poll_multi {
                                    "multiple choices ✓"
                                } else {
                                    "multiple choices"
                                }),
                        ),
                )
            })
            .when(!suggest.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(suggest.iter().enumerate().map(|(i, p)| {
                            div()
                                .id(SharedString::from(format!("mention-{i}")))
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(theme::hairline()))
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::ink()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pick_mention(i, cx);
                                }))
                                .child(format!("@{}", p.display()))
                        })),
                )
            })
            .when(!emoji_suggest.is_empty(), |d| {
                // The `:`-typeahead strip (dark-wisp EmojiShortcodePopup):
                // glyph + shortcode, the selection ringed in vermilion —
                // the seal marks the engaged row, arrows move it.
                d.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(emoji_suggest.iter().enumerate().map(|(i, e)| {
                            let on = i == emoji_sel;
                            div()
                                .id(SharedString::from(format!("emoji-{i}")))
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(if on {
                                    theme::vermilion()
                                } else {
                                    theme::hairline()
                                }))
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::ink()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pick_emoji(i, cx);
                                }))
                                // The glyph rides the color emoji face as its
                                // primary font (theme::EMOJI): through the UI
                                // face it paints as DejaVu/Adwaita monochrome
                                // outlines. The shortcode stays on the UI
                                // face — it is plain text.
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .font_family(theme::EMOJI)
                                        .child(e.char),
                                )
                                .child(format!(":{}:", e.name))
                        })),
                )
            })
            .when(nsec_warn, |d| {
                // D17 tripwire strip (dark-wisp NsecPasteGuard): the value
                // is never shown, never logged — only the fact of it.
                d.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded(px(theme::R_EMBED))
                        .border_1()
                        .border_color(rgb(theme::err()))
                        .px_3()
                        .py_2()
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::err()))
                                .child(
                                    "That looks like a private key (nsec…). Nothing was inserted, a pasted key here could sign as its owner.",
                                ),
                        )
                        .child(
                            div()
                                .id("nsec-dismiss")
                                .a11y_button("Dismiss")
                                .cursor_pointer()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .hover(|s| s.text_color(rgb(theme::ink())))
                                .on_click(|_, _, cx| {
                                    // set_global wakes every observing view
                                    // (ThemeSignal's discipline) — no direct
                                    // entity notify from a plain closure.
                                    cx.set_global(crate::input::NsecWarn(false));
                                })
                                .child("×"),
                        ),
                )
            })
            // A resumed draft may bring attachments to the bar.
            .when(matches!(tab, Tab::Note | Tab::Photo | Tab::Video)
                && !(bar && self.attachments.is_empty()), |d| {
                d.child(self.attachment_row(cx))
            })
            .when(tab != Tab::Poll && sched_on, |d| {
                // The schedule affordance: the when field + the pending
                // list. Honest validation lives in parse_schedule; the
                // status line carries its refusals.
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .child("Broadcast at:"),
                        )
                        .child(
                            div()
                                .id("sched-when")
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .h(px(34.))
                                .px_2()
                                .pt_1()
                                .rounded(px(theme::R_EMBED))
                                .bg(rgb(theme::washi()))
                                .border_1()
                                .border_color(rgb(theme::hairline()))
                                .cursor(gpui::CursorStyle::IBeam)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let focus = this.sched_at.read(cx).focus_handle(cx);
                                    window.focus(&focus, cx);
                                }))
                                .child(self.sched_at.clone()),
                        ),
                )
            })
            .when(tab != Tab::Poll && !bar && !scheduled.is_empty(), |d| {
                // The "Scheduled" surface: pending notes, soonest first,
                // each with its time and a cancel (cancelScheduled).
                d.child(
                    div()
                        .id("sched-list-toggle")
                        .cursor_pointer()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sched_list_open = !this.sched_list_open;
                            cx.notify();
                        }))
                        .child(format!(
                            "{} scheduled, {} waiting",
                            if sched_list_open { "▾" } else { "▸" },
                            scheduled.len()
                        )),
                )
            })
            .when(tab != Tab::Poll && sched_list_open, |d| {
                d.child(div().w_full().flex().flex_col().gap_1().children(
                    scheduled.iter().map(|p| {
                        let token = p.token.clone();
                        let when = fmt_sched_time(p.scheduled_at);
                        let snippet: String = p
                            .event
                            .content
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(80)
                            .collect();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(theme::T_SMALL))
                                    .text_color(rgb(theme::muted()))
                                    .child(when),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_size(px(theme::T_SMALL))
                                    .text_color(rgb(theme::ink()))
                                    .whitespace_nowrap()
                                    .child(snippet),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("sched-cancel-{}", p.token)))
                                    .cursor_pointer()
                                    .text_size(px(theme::T_SMALL))
                                    .child(theme::pressable(div().child("cancel")))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.core.scheduled_cancel(&token) {
                                            cx.notify();
                                        }
                                    })),
                            )
                    }),
                ))
            })
            .when(art_previewing, |d| d.child(self.article_preview(cx)))
            .when(previewing && tab != Tab::Article, |d| {
                d.child(self.compose_preview(cx))
            })
            // The GIF picker (D104): a card over the form's floor, the
            // search + the grid + the attribution the service requires.
            .when(gifs_open, |d| d.child(self.gif_picker(cx)))
            // The action bar (prototype variant C): every affordance in
            // one bounded band — the form's floor, not loose words.
            // Attach and schedule stand left as quiet toggles; the seal
            // is the pane's only FILLED element, so the eye lands there
            // first. (The bar has its own button beside the field.)
            .when(!bar, |d| d.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(theme::R_EMBED))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::panel()))
                    .p_2()
                    .when(tab != Tab::Article, |d| {
                        d.child(
                            div()
                                .id("attach")
                                .a11y_button("Attach media")
                                .cursor_pointer()
                                .px_3()
                                .py_1()
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(theme::hairline()))
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(theme::muted()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pick_attachments(cx);
                                }))
                                .child("+ attach media"),
                        )
                        // The GIF button (D104), only where the service's
                        // key was baked in (build.rs): an unconfigured
                        // build hides the door instead of showing a
                        // broken one.
                        .when(satori_core::gifs::configured(), |d| {
                            d.child(
                                div()
                                    .id("gif")
                                    .a11y_toggle("GIF picker", gifs_open)
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded(px(theme::R_EMBED))
                                    .border_1()
                                    .border_color(rgb(if gifs_open {
                                        theme::vermilion()
                                    } else {
                                        theme::hairline()
                                    }))
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(if gifs_open {
                                        theme::vermilion()
                                    } else {
                                        theme::muted()
                                    }))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_gifs(window, cx);
                                    }))
                                    .child(if gifs_open { "GIF ✓" } else { "GIF" }),
                            )
                        })
                    })
                    .when(tab != Tab::Poll, |d| {
                        d.child(
                            div()
                                .id("schedule-toggle")
                                .a11y_toggle("Schedule", sched_on)
                                .cursor_pointer()
                                .px_3()
                                .py_1()
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(if sched_on {
                                    theme::vermilion()
                                } else {
                                    theme::hairline()
                                }))
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(if sched_on {
                                    theme::vermilion()
                                } else {
                                    theme::muted()
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sched_on = !this.sched_on;
                                    cx.notify();
                                }))
                                .child(if sched_on { "schedule ✓" } else { "schedule" }),
                        )
                    })
                    .child(div().flex_1())
                    .when(self.draft_hash(cx).is_some(), |d| {
                        d.child(
                            div()
                                .id("preview-toggle")
                                .a11y_toggle("Preview", previewing)
                                .cursor_pointer()
                                .px_3()
                                .py_1()
                                .rounded(px(theme::R_EMBED))
                                .border_1()
                                .border_color(rgb(if previewing {
                                    theme::vermilion()
                                } else {
                                    theme::hairline()
                                }))
                                .text_size(px(theme::T_UI))
                                .text_color(rgb(if previewing {
                                    theme::vermilion()
                                } else {
                                    theme::muted()
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.previewing {
                                        this.previewing = false;
                                    } else {
                                        this.show_preview(cx);
                                    }
                                    cx.notify();
                                }))
                                .child(if previewing { "Preview ✓" } else { "Preview" }),
                        )
                    })
                    .child(
                        div()
                            .id("send")
                            .a11y_button(if posting { "Publishing" } else if sched_on { "Schedule" } else if replying { "Reply" } else { "Publish" })
                            .cursor_pointer()
                            .px_4()
                            .py_1()
                            .rounded(px(theme::R_EMBED))
                            // Filled: the one solid element in the pane.
                            .bg(rgb(theme::vermilion()))
                            .text_size(px(theme::t_body()))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::washi()))
                            .on_click(cx.listener(|this, _, _, cx| this.post(cx)))
                            .child(if posting {
                                "…"
                            } else if sched_on {
                                "Schedule"
                            } else if replying {
                                "Reply"
                            } else {
                                "Publish"
                            }),
                    ),
            ))
            .when(!status.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .child(status),
                )
            })
    }
}

impl Composer {
    /// A well-formed, UNSIGNED event for the preview renderers. The render
    /// path never verifies signatures (that's relay ingestion's job), but
    /// the id must be CONTENT-derived: content::body's parse cache keys on
    /// the event id, and a constant id would cross-contaminate drafts.
    fn draft_event(&self, kind: Kind, tags: Vec<Tag>, content: &str) -> Option<Event> {
        let pk = self.core.me().and_then(|m| m.parse::<PublicKey>().ok())?;
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        u16::from(kind).hash(&mut h);
        content.hash(&mut h);
        for t in &tags {
            for v in t.as_slice() {
                v.hash(&mut h);
            }
        }
        let a = h.finish();
        // Stretch the u64s to the 32-byte id (two hashes, different salts).
        let mut h2 = std::collections::hash_map::DefaultHasher::new();
        a.hash(&mut h2);
        u16::from(kind).hash(&mut h2);
        content.hash(&mut h2);
        let b = h2.finish();
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&a.to_be_bytes());
        bytes[8..16].copy_from_slice(&b.to_be_bytes());
        bytes[16..24].copy_from_slice(&a.to_le_bytes());
        bytes[24..].copy_from_slice(&b.to_le_bytes());
        Some(Event::new(
            EventId::from_slice(&bytes).ok()?,
            pk,
            Timestamp::now(),
            kind,
            tags,
            content,
            Signature::from_byte_array([0u8; 64]),
        ))
    }

    /// The preview pill's on-switch: resolve the byline/mention names
    /// first (reader.rs want_names' shape), then flip.
    fn show_preview(&mut self, cx: &mut Context<Self>) {
        self.previewing = true;
        let mut want: Vec<PublicKey> = Vec::new();
        if let Ok(pk) = self.core.me().unwrap_or_default().parse::<PublicKey>() {
            want.push(pk);
        }
        // The note tab's mentions ride the p tags; the body's own tokens
        // (article @-inserts are nostr: URIs, note bodies can carry them
        // too) resolve through the same sweep the reader uses.
        want.extend(self.mentions.iter().cloned());
        want.extend(content::mention_pks(&self.input.read(cx).content));
        let seen = self.preview_profiles.clone();
        let missing: Vec<PublicKey> = want
            .into_iter()
            .filter(|pk| !seen.contains_key(pk))
            .collect();
        self.pump_profiles(missing, cx);
    }

    /// Queue a profile fetch and merge the landings (reader.rs pump).
    fn pump_profiles(&self, pks: Vec<PublicKey>, cx: &mut Context<Self>) {
        if pks.is_empty() {
            return;
        }
        let mut rx: FeedRx = self.core.ensure_profiles(pks);
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if let FeedEvent::Profiles(profiles) = ev {
                        for p in profiles {
                            this.preview_profiles.insert(p.pubkey, p);
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// The article preview: the flip target. The draft renders through the
    /// READER's own path — reader.rs render_block over the markdown blocks,
    /// the same byline/cover/summary head. What you check here is what
    /// readers get, because it IS the reader's code.
    fn article_preview(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let snap = media::Snapshot::new(cx);
        let draft = self.article_draft(cx);
        let body = self.input.read(cx).content.clone();
        let title = draft.title.clone();
        let summary = draft.summary.clone();
        let cover = draft.image.clone();
        let minutes = satori_core::nip::article::reading_minutes(&body);
        let me = self.core.me().and_then(|m| m.parse::<PublicKey>().ok());
        let prof = me.and_then(|pk| self.preview_profiles.get(&pk));
        let name = prof.map(|p| p.display()).unwrap_or_else(|| "you".into());
        let pic = prof.map(|p| p.picture.clone()).unwrap_or_default();
        let empty = body.trim().is_empty();

        // Media the preview needs: the byline avatar, the cover, every
        // own-line image in the body (reader.rs render's sweep).
        if !pic.is_empty() {
            media::fetch(&self.core, pic.clone(), cx.entity_id(), cx);
        }
        if let Some(c) = &cover {
            media::fetch(&self.core, c.clone(), cx.entity_id(), cx);
        }
        let blocks: Vec<markdown::Block> = markdown::blocks(&body);
        for b in &blocks {
            if let markdown::Block::Image { url } = b {
                media::fetch(&self.core, url.clone(), cx.entity_id(), cx);
            }
        }
        let profiles = self.preview_profiles.clone();
        let quotes: content::Quotes = HashMap::new();
        let body_ctx = content::Body {
            media: &snap,
            quotes: &quotes,
            profiles: &profiles,
            emoji: std::sync::Arc::default(),
        };
        let handle = cx.entity();

        div()
            .id("article-preview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(content::COL_W))
                    .flex()
                    .flex_col()
                    .child(
                        // The flip controls: a quiet label left, the way
                        // back right (the foot's pill toggles too; Esc).
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pb_2()
                            .child(
                                div()
                                    .text_size(px(theme::T_SMALL))
                                    .text_color(rgb(theme::muted()))
                                    .child("preview"),
                            )
                            .child(
                                div()
                                    .id("preview-edit")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded(px(theme::R_EMBED))
                                    .border_1()
                                    .border_color(rgb(theme::hairline()))
                                    .text_size(px(theme::T_UI))
                                    .text_color(rgb(theme::muted()))
                                    .hover(|s| s.text_color(rgb(theme::ink())))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.previewing = false;
                                        cx.notify();
                                    }))
                                    .child("✕ back to edit"),
                            ),
                    )
                    .child(block_item(
                        div()
                            .font_family(theme::title_serif())
                            .text_size(px(20.0))
                            .line_height(relative(1.25))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ink()))
                            .child(title),
                        theme::S3,
                    ))
                    .child(block_item(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(media::avatar(&snap, &pic, &name, 24.0))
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
                                            .child(name.clone()),
                                    )
                                    .child(format!("· draft · {minutes} min read")),
                            ),
                        theme::S5,
                    ))
                    .children(cover.map(|c| {
                        block_item(
                            image_tile(&c, &snap, crate::room::of(cx.entity_id()).0),
                            theme::S5,
                        )
                    }))
                    .when(!summary.is_empty(), |d| {
                        d.child(block_item(
                            div()
                                .font_family(theme::sans())
                                .italic()
                                .text_size(px(theme::t_reader()))
                                .line_height(relative(1.35))
                                .text_color(rgb(theme::muted()))
                                .child(summary),
                            theme::S4,
                        ))
                    })
                    .when(empty, |d| {
                        d.child(block_item(
                            div()
                                .text_size(px(theme::t_reader()))
                                .text_color(rgb(theme::muted()))
                                .child("(the body is empty — flip back and write)"),
                            theme::S4,
                        ))
                    })
                    .when(!empty, |d| {
                        d.children(
                            blocks
                                .iter()
                                .enumerate()
                                .map(|(i, b)| render_block(b.clone(), i, &body_ctx, &handle)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The under-box preview: the draft as its feed card, through the same
    /// body pipeline the feed renders with (media folding, mentions, the
    /// works). Photo shows the gallery + title + caption; poll shows a
    /// static ballot (nobody can vote on an unpublished poll).
    fn compose_preview(&self, cx: &mut Context<Self>) -> gpui::Div {
        let Some(pk) = self.core.me().and_then(|m| m.parse::<PublicKey>().ok()) else {
            return div()
                .w_full()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child("Sign in to preview.");
        };
        let snap = media::Snapshot::new(cx);
        let tab = self.tab;
        let imetas = self.ready_imetas();

        // The synthetic event, publish-shaped (note_tags/picture_tags are
        // the publish builders themselves — the preview shows the tags
        // publish signs, imetas included).
        let ev = match tab {
            Tab::Note => {
                let text = self.input.read(cx).content.clone();
                let (content, tags) = Core::note_tags(
                    text,
                    self.reply_to.clone(),
                    self.mentions.clone(),
                    self.quote.clone(),
                    &imetas,
                    pk,
                );
                self.draft_event(Kind::TextNote, tags, &content)
            }
            Tab::Photo => {
                let title = self.photo_title.read(cx).content.trim().to_string();
                let caption = self.input.read(cx).content.clone();
                let tags = Core::picture_tags(&title, &caption, &imetas, None);
                self.draft_event(Kind::Custom(20), tags, &caption)
            }
            Tab::Video => {
                let title = self.photo_title.read(cx).content.trim().to_string();
                let caption = self.input.read(cx).content.clone();
                let tags = Core::video_tags(&title, &caption, &imetas, None);
                self.draft_event(Kind::Custom(22), tags, &caption)
            }
            Tab::Poll => {
                let question = self.poll_question.read(cx).content.trim().to_string();
                let mut tags: Vec<Tag> = self
                    .poll_options
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| {
                        let label = e.read(cx).content.trim().to_string();
                        (!label.is_empty()).then(|| Tag::custom("option", [i.to_string(), label]))
                    })
                    .collect();
                tags.push(Tag::custom(
                    "polltype",
                    [if self.poll_multi {
                        "multiplechoice"
                    } else {
                        "singlechoice"
                    }],
                ));
                self.draft_event(Kind::Custom(1068), tags, &question)
            }
            Tab::Article => None, // unreachable: the flip gates this tab out
        };
        let prof = self.preview_profiles.get(&pk);
        let name = prof.map(|p| p.display()).unwrap_or_else(|| "you".into());
        let pic = prof.map(|p| p.picture.clone()).unwrap_or_default();
        if !pic.is_empty() {
            media::fetch(&self.core, pic.clone(), cx.entity_id(), cx);
        }

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::washi()))
            .p_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(media::avatar(&snap, &pic, &name, 20.0))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .text_size(px(theme::T_UI))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ink()))
                                    .child(name.clone()),
                            )
                            .child(div().text_color(rgb(theme::muted())).child("· preview")),
                    ),
            );
        // The media header title (the typed one; a blank title derives
        // from the caption at publish — the preview shows what's typed).
        // Video's title display rides Photo's (#18: same field, same rule).
        if matches!(tab, Tab::Photo | Tab::Video) {
            let title = self.photo_title.read(cx).content.trim().to_string();
            if !title.is_empty() {
                card = card.child(
                    div()
                        .text_size(px(theme::t_body()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::ink()))
                        .child(title),
                );
            }
        }
        match ev {
            Some(ev) if tab == Tab::Poll => {
                // The question FIRST (it's the event content — the ballot
                // rows mean nothing without it), then the static marks: the
                // feed's ballot, no vote affordance.
                let question = ev.content.trim().to_string();
                if !question.is_empty() {
                    card = card.child(
                        div()
                            .w_full()
                            .text_size(px(theme::t_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ink()))
                            .child(question),
                    );
                }
                if let Some(data) = satori_core::nip::poll::parse(&ev) {
                    let mut rows = div().w_full().flex().flex_col().gap_1();
                    for (_, label) in data.options {
                        rows = rows.child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .size(px(13.))
                                        .flex_shrink_0()
                                        .border_1()
                                        .border_color(rgb(theme::hairline()))
                                        .when(data.multiple, |d| d.rounded(px(theme::R_EMBED)))
                                        .when(!data.multiple, |d| d.rounded_full()),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme::t_body()))
                                        .text_color(rgb(theme::ink()))
                                        .child(label),
                                ),
                        );
                    }
                    card = card.child(rows);
                }
            }
            Some(ev) if !ev.content.trim().is_empty() => {
                let quotes: content::Quotes = HashMap::new();
                let profiles = self.preview_profiles.clone();
                let body_ctx = content::Body {
                    media: &snap,
                    quotes: &quotes,
                    profiles: &profiles,
                    emoji: content::body_parse(&ev).emoji.clone(),
                };
                card = card.child(content::body(&ev, &body_ctx, cx.entity()));
            }
            _ => {}
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::muted()))
                    .child("As the feed will show it"),
            )
            .child(card)
    }

    fn attachment_row(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let tiles = self.attachments.len();
        let alt_edit = self.alt_edit;
        // Restored attachments (v1.4) have no bytes — their preview is the
        // CDN copy through the media cache (fetch + Snapshot, the quote
        // card's pattern; fetch is a silent no-op while it's cached).
        let snap = media::Snapshot::new(cx);
        for a in &self.attachments {
            // The preview source: restored tiles (no bytes) show the CDN
            // copy; video tiles (no decodable image) show the D38 poster.
            // Fetch is a silent no-op while the cache still holds it.
            if a.image.is_none()
                && let Some(url) = a.poster().or_else(|| a.url())
            {
                media::fetch(&self.core, url, cx.entity_id(), cx);
            }
        }
        let mut grid = div().w_full().flex().flex_wrap().gap_2().children(
            self.attachments.iter().enumerate().map(|(i, a)| {
                let att_id = a.id;
                let has_alt = a.alt.is_some();
                let open = alt_edit == Some(att_id);
                let remove = cx.listener(move |this, _, _, cx| {
                    if !this.posting {
                        this.attachments.retain(|x| x.id != att_id);
                        cx.notify();
                    }
                });
                let toggle_alt = cx.listener(move |this, _, _, cx| {
                    this.alt_edit = if open { None } else { Some(att_id) };
                    if let Some(prev) = this
                        .attachments
                        .iter()
                        .find(|a| a.id == att_id)
                        .and_then(|a| a.alt.clone())
                    {
                        this.alt_input.update(cx, |inp, cx| inp.set_text(&prev, cx));
                    }
                    cx.notify();
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .size(px(72.))
                            .rounded(px(theme::R_EMBED))
                            .border_1()
                            .border_color(rgb(theme::hairline()))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(theme::panel()))
                            .child(match &a.image {
                                Some(image) => img(std::sync::Arc::new(image.clone()))
                                    .size_full()
                                    .object_fit(gpui::ObjectFit::Cover)
                                    .into_any_element(),
                                // No gpui image: the poster (video) or the
                                // CDN copy (restored) through the cache; a
                                // still-uploading tile says so instead of
                                // staring at an ellipsis.
                                None => {
                                    match a.poster().or_else(|| a.url()).and_then(|u| snap.png(&u))
                                    {
                                        Some(png) => img(png)
                                            .size_full()
                                            .object_fit(gpui::ObjectFit::Cover)
                                            .into_any_element(),
                                        None => div()
                                            .text_size(px(theme::T_SMALL))
                                            .text_color(rgb(theme::muted()))
                                            .child(if a.bytes.is_some() && a.imeta.is_none() {
                                                "uploading…"
                                            } else {
                                                "…"
                                            })
                                            .into_any_element(),
                                    }
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id(SharedString::from(format!("alt-{att_id}")))
                                    .cursor_pointer()
                                    .rounded(px(theme::R_EMBED))
                                    .border_1()
                                    .border_color(rgb(if has_alt {
                                        theme::ok()
                                    } else {
                                        theme::hairline()
                                    }))
                                    .px_1()
                                    .text_size(px(theme::T_SMALL))
                                    .text_color(rgb(if has_alt {
                                        theme::ok()
                                    } else {
                                        theme::muted()
                                    }))
                                    .on_click(toggle_alt)
                                    .child(if has_alt { "alt ✓" } else { "alt" }),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("rm-att-{i}")))
                                    .cursor_pointer()
                                    .text_size(px(theme::T_SMALL))
                                    .text_color(rgb(theme::muted()))
                                    .on_click(remove)
                                    .when(i < tiles, |d| {
                                        d.child(format!("× {}", truncate_name(&a.name)))
                                    }),
                            ),
                    )
            }),
        );
        // The one shared alt editor opens under the tile that asked for
        // it (research §4.2's editor dialog, inline — no modal needed).
        if let Some(id) = alt_edit {
            grid = grid.child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .id("alt-field")
                            .flex_1()
                            .min_w_0()
                            // Wraps and grows (single-paragraph input):
                            // pasted alt text rides the real wrap count,
                            // not a 34px window onto its middle.
                            .min_h(px(34.))
                            .px_2()
                            .py_1()
                            .rounded(px(theme::R_EMBED))
                            .bg(rgb(theme::washi()))
                            .border_1()
                            .border_color(rgb(theme::hairline()))
                            .cursor(gpui::CursorStyle::IBeam)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let focus = this.alt_input.read(cx).focus_handle(cx);
                                window.focus(&focus, cx);
                            }))
                            .child(self.alt_input.clone()),
                    )
                    .child(
                        div()
                            .id("alt-save")
                            .a11y_button("Save alt text")
                            .cursor_pointer()
                            .text_size(px(theme::T_SMALL))
                            .child(theme::pressable(div().child("save")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.save_alt(id, cx);
                            })),
                    ),
            );
        }
        grid
    }
}

/// The scheduled time, local: "Nov 8 09:30" (chrono Local; a schedule the
/// list can't render is a schedule the user can't trust).
fn fmt_sched_time(at: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_opt(at as i64, 0)
        .single()
        .map(|dt| dt.format("%b %-d %H:%M").to_string())
        .unwrap_or_else(|| format!("{at}"))
}

/// Trim a file name to a tile label without splitting a glyph.
fn truncate_name(name: &str) -> String {
    if name.chars().count() <= 18 {
        return name.to_string();
    }
    let cut: String = name.chars().take(15).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod draft_tests {
    use super::*;

    /// #145: the box empties when its reply is held, and an undo puts the
    /// words back without losing what was typed since.
    #[gpui::test]
    fn the_reply_bar_empties_and_refills(cx: &mut gpui::TestAppContext) {
        let keys = Keys::generate();
        let to = EventBuilder::new(Kind::TextNote, "hi")
            .finalize(&keys)
            .unwrap();
        let core = Arc::new(Core::new());
        let bar = cx.new(|cx| Composer::reply_bar(core, to, cx));
        bar.update(cx, |bar, cx| {
            let text = |bar: &Composer, cx: &App| bar.input.read(cx).content.clone();
            let set = |bar: &Composer, t: &str, cx: &mut Context<Composer>| {
                bar.input.update(cx, |i, cx| i.set_text(t, cx));
            };
            bar.name_reply("Alice", cx);
            assert_eq!(bar.input.read(cx).placeholder.as_ref(), "Reply to Alice");
            assert!(bar.autofocused, "it must not take the caret");

            let send = |bar: &mut Composer, cx: &mut Context<Composer>| {
                bar.posting = true;
                bar.baseline = bar.form(cx);
            };
            set(bar, "one", cx);
            send(bar, cx);
            bar.empty_bar(cx);
            assert_eq!(text(bar, cx), "");
            assert!(!bar.posting);
            bar.refill_bar(None, "one", "Undone.".into(), cx);
            assert_eq!(text(bar, cx), "one");

            // Typed while the signer was asked, then undone.
            send(bar, cx);
            set(bar, "two", cx);
            bar.empty_bar(cx);
            assert_eq!(text(bar, cx), "two");
            bar.refill_bar(None, "one", "Undone.".into(), cx);
            assert_eq!(text(bar, cx), "one\n\ntwo");
        });
    }

    #[test]
    fn a_tab_switch_carries_a_draft_only_when_it_stays_whole() {
        let note = Form {
            text: "words".into(),
            ..Form::default()
        };
        let photo = Form {
            shape: Shape::Photo,
            ..note.clone()
        };
        assert!(carries(&note, &photo));
        let titled = Form {
            title: "A title".into(),
            ..photo
        };
        assert!(!carries(&titled, &note));
        // A poll has its own question: the note's words would go.
        let poll = Form {
            shape: Shape::Poll,
            options: vec![String::new(); 2],
            ..Form::default()
        };
        assert!(!carries(&note, &poll));
        assert!(carries(&poll, &note));
        // An article a draft continues keeps its identifier.
        let article = Form {
            identifier: "post".into(),
            ..note.clone()
        };
        assert!(!carries(&article, &note));
    }
}
