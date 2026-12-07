//! Add to List (D148): the bookmark button's popup lists your bookmark
//! lists (NIP-51 kind 30003) beneath the Bookmarks row, each with a check
//! that adds the post or takes it out, as Android's dialog does.
//!
//! The action row draws the popup and the Bookmarks row, since the
//! bookmark's state belongs to the pane. Your lists are this small view,
//! made when the popup opens and dropped when it closes: it loads them,
//! and changes them right away, putting a change back if it fails.

use std::cell::RefCell;
use std::sync::Arc;

use crate::a11y::A11y;
use gpui::{App, Context, Entity, SharedString, Window, div, prelude::*, px, rgb};
use nostr::prelude::*;
use satori_core::manager::{BookmarkSet, Core, PublishEvent};

use crate::{icons, theme};

thread_local! {
    /// The open popup's lists, and the post they are for.
    static OPEN: RefCell<Option<(EventId, Entity<ListPicker>)>> = const { RefCell::new(None) };
}

/// The lists view for `id`'s open popup.
pub fn view(id: &EventId) -> Option<Entity<ListPicker>> {
    OPEN.with(|o| {
        o.borrow()
            .as_ref()
            .filter(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
    })
}

/// Make the lists view for `post`, replacing any other.
pub fn open(post: &Event, core: Arc<Core>, cx: &mut App) {
    let view = cx.new(|cx| ListPicker::new(post.clone(), core, cx));
    OPEN.with(|o| *o.borrow_mut() = Some((post.id, view)));
}

/// Drop the lists view.
pub fn close() {
    OPEN.with(|o| *o.borrow_mut() = None);
}

pub struct ListPicker {
    core: Arc<Core>,
    post: Event,
    sets: Option<Vec<BookmarkSet>>,
    error: Option<&'static str>,
}

impl ListPicker {
    fn new(post: Event, core: Arc<Core>, cx: &mut Context<Self>) -> Self {
        let mut rx = core.bookmark_sets();
        cx.spawn(async move |this, cx| {
            while let Some(sets) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.sets = Some(sets);
                    cx.notify();
                });
            }
        })
        .detach();
        Self {
            core,
            post,
            sets: None,
            error: None,
        }
    }

    /// Put the post in list `d`, or take it out: shown at once, published,
    /// and undone if the publish fails.
    fn toggle(&mut self, d: String, cx: &mut Context<Self>) {
        let id = self.post.id;
        let Some(set) = self
            .sets
            .as_mut()
            .and_then(|sets| sets.iter_mut().find(|s| s.d == d))
        else {
            return;
        };
        let add = !set.notes.contains(&id);
        flip(set, id, add);
        self.error = None;
        let mut rx = self.core.set_in_bookmark_set(d.clone(), &self.post, add);
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                if let PublishEvent::Failed { .. } = ev {
                    let _ = this.update(cx, |view, cx| {
                        if let Some(set) = view
                            .sets
                            .as_mut()
                            .and_then(|sets| sets.iter_mut().find(|s| s.d == d))
                        {
                            flip(set, id, !add);
                        }
                        view.error = Some("That didn't go through. Try again.");
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }
}

/// `set` with `id` in it, or not.
fn flip(set: &mut BookmarkSet, id: EventId, add: bool) {
    set.notes.retain(|n| *n != id);
    if add {
        set.notes.push(id);
    }
}

/// One checkable row: the check, the name, and a count on the right.
pub(crate) fn check_row(
    id: SharedString,
    label: String,
    checked: bool,
    count: Option<usize>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .a11y_toggle(label.clone(), checked)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_2()
        .px(px(12.0))
        .py(px(8.0))
        .hover(|s| s.bg(rgb(theme::hairline())))
        .child(
            div()
                .size(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.0))
                .border_1()
                .border_color(rgb(if checked {
                    theme::vermilion()
                } else {
                    theme::muted()
                }))
                .when(checked, |b| {
                    b.bg(rgb(theme::vermilion()))
                        .child(icons::check_icon(theme::washi()))
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(theme::T_UI))
                .text_color(rgb(theme::ink()))
                .child(label),
        )
        .children(count.map(|n| {
            div()
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(n.to_string())
        }))
}

impl Render for ListPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.post.id;
        let mut col = div().flex().flex_col();
        let Some(sets) = self.sets.clone() else {
            return col.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::muted()))
                    .child("Loading your lists…"),
            );
        };
        for set in sets {
            let checked = set.notes.contains(&id);
            let d = set.d.clone();
            col = col.child(
                check_row(
                    SharedString::from(format!("list-{}-{}", id.to_hex(), set.d)),
                    set.name.clone(),
                    checked,
                    Some(set.notes.len()),
                )
                .on_click(cx.listener(move |view, _, _, cx| view.toggle(d.clone(), cx))),
            );
        }
        col.children(self.error.map(|msg| {
            div()
                .px(px(12.0))
                .py(px(6.0))
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::err()))
                .child(msg)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flipping_adds_once_and_removes() {
        let id = EventId::from_byte_array([9; 32]);
        let mut set = BookmarkSet {
            d: "reads".into(),
            name: "Reads".into(),
            notes: vec![],
        };
        flip(&mut set, id, true);
        flip(&mut set, id, true);
        assert_eq!(set.notes, vec![id]);
        flip(&mut set, id, false);
        assert!(set.notes.is_empty());
    }
}
