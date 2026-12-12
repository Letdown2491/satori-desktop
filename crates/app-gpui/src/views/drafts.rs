//! The Drafts page (D38, D81, D127): every draft, newest first. A tap
//! opens one in the composer, which keeps saving to the same draft. One
//! that can't be edited without losing something opens here instead,
//! read-only.

use gpui::{
    AnyElement, ClipboardItem, Context, EventEmitter, Render, SharedString, Window, div,
    prelude::*, px, rgb,
};
use satori_core::draft_box::DraftRow;
use satori_core::manager::{Core, DraftsBlocked, Live};
use satori_core::nip::comment::Ref;
use satori_core::nip::nip37::Form;
use std::sync::Arc;

use super::{content, nav::Nav};
use crate::a11y::A11y;
use crate::theme;

pub(crate) struct DraftsView {
    core: Arc<Core>,
    /// Syncing, or waiting on the signer to decrypt.
    loading: bool,
    /// The read-only draft shown in full.
    shown: Option<u64>,
    /// The draft whose context is being found, or that couldn't open,
    /// and why.
    note: Option<(u64, &'static str)>,
    /// Bumped per tap: only the last one tapped opens.
    tap: u64,
}

impl EventEmitter<Nav> for DraftsView {}

impl DraftsView {
    pub(crate) fn new(core: Arc<Core>, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx); // repaint on theme change
        let mut live = core.subscribe_live();
        cx.spawn(async move |this, cx| {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match live.recv().await {
                    // Lagged: one of the missed ones may have been ours.
                    Ok(Live::Drafts) | Err(RecvError::Lagged(_)) => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        })
        .detach();
        let mut this = Self {
            core,
            loading: false,
            shown: None,
            note: None,
            tap: 0,
        };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let mut done = self.core.refresh_drafts();
        cx.spawn(async move |this, cx| {
            while done.recv().await.is_some() {}
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open(&mut self, row: &DraftRow, cx: &mut Context<Self>) {
        let handle = row.handle;
        self.tap += 1;
        self.note = None;
        let Some(inner) = &row.inner else {
            self.note = Some((handle, "Waiting for your signer to decrypt this draft."));
            self.refresh(cx);
            return;
        };
        match inner.form() {
            Ok(form) => self.open_form(handle, &form, cx),
            Err(_) => {
                self.shown = (self.shown != Some(handle)).then_some(handle);
                cx.notify();
            }
        }
    }

    /// Find what the draft replies to and quotes, then open the composer.
    /// Without them it doesn't open: a reply would post as a new note.
    fn open_form(&mut self, handle: u64, form: &Form, cx: &mut Context<Self>) {
        let tap = self.tap;
        let core = self.core.clone();
        let (reply, quote) = (form.reply(), form.quote().map(Ref::Event));
        if reply.is_some() || quote.is_some() {
            self.note = Some((handle, "Finding the post this belongs to…"));
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            let mut found = Vec::new();
            let mut missing = false;
            for target in [reply, quote] {
                found.push(match target {
                    Some(target) => {
                        let event = core.event_by_ref(target).recv().await.flatten();
                        missing |= event.is_none();
                        event.map(Box::new)
                    }
                    None => None,
                });
            }
            let quote = found.pop().flatten();
            let reply = found.pop().flatten();
            let _ = this.update(cx, |this, cx| {
                if this.tap != tap {
                    return;
                }
                this.note = missing.then_some((
                    handle,
                    "Can't find the post this replies to or quotes, so it can't be opened yet. Your draft is safe.",
                ));
                if !missing {
                    cx.emit(Nav::OpenDraft(handle, reply, quote));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// One draft: its type, first line and state, then delete. Under it,
    /// why it didn't open, or its full text when it's read-only.
    fn draft_row(&self, row: &DraftRow, cx: &mut Context<Self>) -> AnyElement {
        let handle = row.handle;
        let form = row.inner.as_ref().map(|inner| inner.form());
        let label = match (&form, row.kind) {
            (Some(Ok(form)), _) if form.reply().is_some() => "Reply",
            (Some(Ok(form)), _) if form.quote().is_some() => "Quote",
            (_, Some(1)) => "Post",
            (_, Some(20)) => "Photo",
            (_, Some(21 | 22)) => "Video",
            (_, Some(1068)) => "Poll",
            (_, Some(1111)) => "Reply",
            (_, Some(30023)) => "Article",
            _ => "Draft",
        };
        let snippet = match (&row.inner, &form) {
            (None, _) => "Encrypted".to_string(),
            (Some(inner), form) => {
                let text = match form {
                    Some(Ok(form)) => form.text.as_str(),
                    _ => inner.content.as_str(),
                };
                let first = text.lines().find(|l| !l.trim().is_empty());
                inner.title().or(first).unwrap_or("No text yet").to_string()
            }
        };
        let locked = match &form {
            Some(Err(why)) => Some(why.clone()),
            _ => None,
        };
        let state = match (&locked, row.synced) {
            (Some(_), _) => Some("Read-only"),
            (None, false) => Some("Not synced"),
            _ => None,
        };
        let full = row
            .inner
            .as_ref()
            .zip(locked)
            .filter(|_| self.shown == Some(handle));
        let note = self.note.filter(|(of, _)| *of == handle).map(|(_, n)| n);
        let tapped = row.clone();
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(rgb(theme::hairline()))
            .child(
                div()
                    .id(SharedString::from(format!("draft-{handle}")))
                    .a11y_button(format!("Open {}: {snippet}", label.to_lowercase()))
                    .cursor_pointer()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .px_4()
                    .hover(|s| s.bg(rgb(theme::panel())))
                    .on_click(cx.listener(move |this, _, _, cx| this.open(&tapped, cx)))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::vermilion()))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(theme::T_UI))
                            .text_color(rgb(if row.inner.is_some() {
                                theme::ink()
                            } else {
                                theme::muted()
                            }))
                            .text_ellipsis()
                            .child(snippet),
                    )
                    .when_some(state, |d, state| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(theme::T_SMALL))
                                .text_color(rgb(theme::muted()))
                                .child(state),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("draft-del-{handle}")))
                            .a11y_button("Delete draft")
                            .flex_none()
                            .cursor_pointer()
                            .px_2()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::muted()))
                            .hover(|s| s.text_color(rgb(theme::err())))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                // The row is tappable too — don't open it.
                                cx.stop_propagation();
                                this.tap += 1;
                                this.core.remove_draft(handle);
                                cx.notify();
                            }))
                            .child("delete"),
                    ),
            )
            .when_some(note, |d, note| d.child(whisper(note.to_string())))
            .when_some(full, |d, (inner, why)| {
                let text = match inner.title() {
                    Some(title) => format!("{title}\n\n{}", inner.content),
                    None => inner.content.clone(),
                };
                let copy = text.clone();
                d.child(whisper(format!("Read-only: {why}.")))
                    .child(
                        div()
                            .px_4()
                            .pb_2()
                            .text_size(px(theme::t_body()))
                            .text_color(rgb(theme::ink()))
                            .child(text),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("draft-copy-{handle}")))
                            .a11y_button("Copy text")
                            .cursor_pointer()
                            .self_start()
                            .px_4()
                            .pb_2()
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::muted()))
                            .hover(|s| s.text_color(rgb(theme::vermilion())))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            })
                            .child("Copy text"),
                    )
            })
            .into_any_element()
    }
}

/// What stopped the last sync, and what to do about it.
fn blocked_text(blocked: DraftsBlocked) -> String {
    match blocked {
        DraftsBlocked::Relays { urls, unread } => {
            let missing = if unread {
                " Drafts from your other devices may be missing."
            } else {
                ""
            };
            format!(
                "Couldn't sync drafts with {}. Drafts here are safe on this computer.{missing} \
                 Satori keeps trying. If this doesn't clear, check your relays in Settings, Relays.",
                urls.join(", ")
            )
        }
        DraftsBlocked::Signer => "Couldn't sync drafts because your signer didn't respond or \
             refused. Drafts here are safe on this computer. Check your signer, then open \
             Drafts again to retry."
            .into(),
        DraftsBlocked::PrivateRelays => "Satori can't use your private relay list, so drafts \
             aren't syncing. Drafts here are safe on this computer. Check your private relays \
             in Settings, Relays."
            .into(),
    }
}

impl Render for DraftsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drafts = self.core.draft_rows();
        let blocked = self.core.drafts_blocked().map(blocked_text);
        div()
            .id("drafts")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::washi()))
            .when(self.core.drafts_unsaved(), |d| {
                d.child(whisper(
                    "Satori can't save drafts on this computer right now.".into(),
                ))
            })
            .when_some(blocked, |d, text| d.child(whisper(text)))
            .when(self.loading, |d| {
                d.child(whisper("Checking your relays…".into()))
            })
            .child(if drafts.is_empty() {
                placeholder(
                    "Drafts",
                    "What you don't post is kept here, and syncs encrypted.",
                )
            } else {
                div()
                    .id("drafts-list")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .max_w(px(content::COL_W))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .children(drafts.iter().map(|d| self.draft_row(d, cx)))
                    .into_any_element()
            })
    }
}

/// A quiet line under the title or a row.
fn whisper(text: String) -> gpui::Div {
    div()
        .flex_none()
        .px_4()
        .py_1()
        .text_size(px(theme::T_SMALL))
        .text_color(rgb(theme::muted()))
        .child(text)
}

/// A quiet empty state.
fn placeholder(title: &'static str, note: &'static str) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            div()
                .text_size(px(theme::t_body()))
                .text_color(rgb(theme::ink()))
                .child(title),
        )
        .child(
            div()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(note),
        )
        .into_any_element()
}
